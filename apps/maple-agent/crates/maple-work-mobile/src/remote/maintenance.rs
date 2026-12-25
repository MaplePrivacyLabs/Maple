//! One explicit check or installation on the selected computer. The host
//! does all release verification. An ambiguous reply is never retried.
use super::{ControllerStore, Failure, Issue, Link, Problem, Update};
use crate::{Storage, storage::updates::Journal};
use maple_work_remote::{
    tasks::management as requests,
    update::{
        BlockedReason, InstallAccepted, InstallRequest, OperationState, PeerInfo, UpdateState,
    },
};
use std::sync::Arc;
use uuid::Uuid;

#[derive(uniffi::Enum)]
pub enum UpdateAction {
    Status,
    Check,
    Install {
        token: String,
        confirmed: bool,
    },
    Acknowledge {
        token: String,
        checked_computer: bool,
    },
}

pub enum Command {
    Status,
    Check,
    Install(InstallRequest),
    Acknowledge(InstallRequest),
}

#[derive(Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum HostUpdateState {
    Disabled,
    Idle,
    Checking,
    Current,
    Available,
    Downloading,
    Ready,
    Installing,
    RestartRequired,
    Error,
    Unknown,
}

impl From<UpdateState> for HostUpdateState {
    fn from(v: UpdateState) -> Self {
        match v {
            UpdateState::Disabled => Self::Disabled,
            UpdateState::Idle => Self::Idle,
            UpdateState::Checking => Self::Checking,
            UpdateState::Current => Self::Current,
            UpdateState::Available => Self::Available,
            UpdateState::Downloading => Self::Downloading,
            UpdateState::Ready => Self::Ready,
            UpdateState::Installing => Self::Installing,
            UpdateState::RestartRequired => Self::RestartRequired,
            UpdateState::Error => Self::Error,
            UpdateState::Unknown => Self::Unknown,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum UpdateBlock {
    Password,
    Unsupported,
    Disabled,
    NotReady,
    Busy,
    Desktop,
    Coordinator,
    Pairing,
    Other,
}

impl From<BlockedReason> for UpdateBlock {
    fn from(v: BlockedReason) -> Self {
        match v {
            BlockedReason::PasswordProtected => Self::Password,
            BlockedReason::UnsupportedInstallation => Self::Unsupported,
            BlockedReason::UpdatesDisabled => Self::Disabled,
            BlockedReason::UpdateNotReady => Self::NotReady,
            BlockedReason::Busy => Self::Busy,
            BlockedReason::DesktopUnavailable => Self::Desktop,
            BlockedReason::CoordinatorUnavailable => Self::Coordinator,
            BlockedReason::PairingConfirmationRequired => Self::Pairing,
            BlockedReason::Unknown => Self::Other,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum InstallOutcome {
    Accepted,
    Installing,
    Succeeded,
    Failed,
    Unconfirmed,
    Refused,
    NeedsDownload,
    OfferChanged,
    StorageUnavailable,
}

#[derive(Clone, uniffi::Record)]
pub struct UpdateInfo {
    pub version: String,
    pub build: Option<String>,
    pub source: String,
    pub platform: String,
    pub controller: String,
    pub offered: Option<String>,
    pub offered_build: Option<String>,
    pub offered_source: Option<String>,
    pub state: HostUpdateState,
    pub blocked: Option<UpdateBlock>,
    pub outcome: Option<InstallOutcome>,
    pub requested: Option<String>,
    pub can_check: bool,
    pub can_update: bool,
    pub watch: bool,
    pub stale: bool,
    // Opaque display nonce, unrelated to the host's operation ID or grant.
    pub confirmation: Option<String>,
    pub acknowledge: Option<String>,
}

/// Share the immutable display record across frames. Keeping the full set of
/// version strings inline in Panel makes optimized arm64 Swift emit an invalid
/// retain when copying the enum. Installation authority stays on Screen.
#[derive(Clone, uniffi::Object)]
pub struct UpdateSnapshot {
    info: UpdateInfo,
}

#[uniffi::export]
impl UpdateSnapshot {
    pub fn details(&self) -> UpdateInfo {
        self.info.clone()
    }
}

pub struct Screen {
    pub snapshot: Arc<UpdateSnapshot>,
    candidate: Option<InstallRequest>,
    missing: Option<InstallRequest>,
}

impl Screen {
    fn new(
        peer: &PeerInfo,
        outcome: Option<InstallOutcome>,
        attempted: Option<&InstallRequest>,
    ) -> Self {
        use InstallOutcome as Outcome;
        let offer = peer.update.offered.as_ref();
        let candidate = offer
            .filter(|_| {
                outcome.is_none() && peer.supports_remote_updates() && peer.install_requestable()
            })
            .map(|target| InstallRequest {
                operation_id: Uuid::new_v4().to_string(),
                target: target.clone(),
            });
        let missing = attempted
            .filter(|_| outcome == Some(Outcome::Unconfirmed))
            .cloned();
        let nonce = || Uuid::new_v4().to_string();
        let watch = matches!(outcome, Some(Outcome::Accepted | Outcome::Installing))
            || matches!(
                peer.update.state,
                UpdateState::Checking | UpdateState::Downloading | UpdateState::Installing
            );
        let info = UpdateInfo {
            version: peer.running.version.clone(),
            build: peer.running.build.clone(),
            source: peer.running.source_sha.clone(),
            platform: peer.running.platform.clone(),
            controller: env!("CARGO_PKG_VERSION").into(),
            offered: offer.map(|t| t.version.clone()),
            offered_build: offer.map(|t| t.build.clone()),
            offered_source: offer.map(|t| t.source_sha.clone()),
            state: peer.update.state.into(),
            blocked: peer.update.blocked.map(Into::into),
            outcome,
            requested: attempted.map(|r| r.target.version.clone()),
            can_check: peer.supports_remote_refresh(),
            can_update: peer.supports_remote_updates(),
            watch,
            stale: false,
            confirmation: candidate.is_some().then(nonce),
            acknowledge: missing.is_some().then(nonce),
        };
        Self {
            snapshot: Arc::new(UpdateSnapshot { info }),
            candidate,
            missing,
        }
    }

    /// Consume the old screen before any await. Even a failed feed refresh
    /// leaves no path from a cached offer to an installation request.
    pub fn take(&mut self, action: UpdateAction) -> Result<Command, Issue> {
        let info = &self.snapshot.info;
        let command = match action {
            UpdateAction::Status => Command::Status,
            UpdateAction::Check if info.can_check => Command::Check,
            UpdateAction::Install {
                token,
                confirmed: true,
            } if info.confirmation.as_ref() == Some(&token) => {
                Command::Install(self.candidate.take().ok_or(Problem::Changed)?)
            }
            UpdateAction::Acknowledge {
                token,
                checked_computer: true,
            } if info.acknowledge.as_ref() == Some(&token) => {
                Command::Acknowledge(self.missing.take().ok_or(Problem::Changed)?)
            }
            _ => return Err(Problem::Changed.into()),
        };
        let info = &mut Arc::make_mut(&mut self.snapshot).info;
        info.confirmation = None;
        info.acknowledge = None;
        info.stale = true;
        info.watch = false;
        Ok(command)
    }
}

fn observed(peer: &PeerInfo, pending: &InstallRequest) -> InstallOutcome {
    use InstallOutcome as Outcome;
    let Some(operation) = peer
        .update
        .operation
        .as_ref()
        .filter(|op| op.operation_id == pending.operation_id && op.target == pending.target)
    else {
        return Outcome::Unconfirmed;
    };
    match operation.state {
        OperationState::PendingAck | OperationState::Queued => Outcome::Accepted,
        OperationState::Installing => Outcome::Installing,
        OperationState::Succeeded => Outcome::Succeeded,
        OperationState::Failed => Outcome::Failed,
        OperationState::Unknown => Outcome::Unconfirmed,
    }
}

fn admission(
    peer: &PeerInfo,
    request: &InstallRequest,
    reply: Result<InstallAccepted, Failure>,
) -> InstallOutcome {
    match reply {
        Ok(receipt)
            if receipt.operation_id == request.operation_id && receipt.target == request.target =>
        {
            InstallOutcome::Accepted
        }
        Err(Failure::Rejected) if peer.needs_local_download() => InstallOutcome::NeedsDownload,
        Err(Failure::Rejected) => InstallOutcome::Refused,
        _ => InstallOutcome::Unconfirmed,
    }
}

impl Link {
    pub(super) async fn update_host(
        &self,
        store: &ControllerStore,
        storage: &Storage,
        user: Uuid,
        action: Command,
    ) -> Result<Update, Issue> {
        let mut peer = self.client.request(requests::status()).await?;
        peer.validate().map_err(|_| Problem::Invalid)?;
        if matches!(action, Command::Check) {
            let check = requests::check(&peer).ok_or(Problem::Incompatible)?;
            self.check(store)?;
            peer = self.client.request(check).await?;
            peer.validate().map_err(|_| Problem::Invalid)?;
        }
        let screen = match storage.updates(user, &self.host, self.grant) {
            Ok(mut journal) => {
                self.with_journal(store, &peer, &mut journal, action)
                    .await?
            }
            Err(_) => Screen::new(&peer, Some(InstallOutcome::StorageUnavailable), None),
        };
        Ok(Update::Maintenance(Box::new(screen)))
    }

    async fn with_journal(
        &self,
        store: &ControllerStore,
        peer: &PeerInfo,
        journal: &mut Journal,
        action: Command,
    ) -> Result<Screen, Issue> {
        use InstallOutcome as Outcome;
        if let Some(request) = journal.pending.clone() {
            let outcome = observed(peer, &request);
            if outcome == Outcome::Unconfirmed
                && let Command::Acknowledge(verified) = action
                && verified == request
            {
                journal.clear(&request)?;
                return Ok(Screen::new(peer, None, None));
            }
            if matches!(outcome, Outcome::Succeeded | Outcome::Failed) {
                journal.clear(&request)?;
            }
            return Ok(Screen::new(peer, Some(outcome), Some(&request)));
        }
        let Command::Install(request) = action else {
            return Ok(Screen::new(peer, None, None));
        };
        let Some(call) = requests::install(peer, self.grant, &request) else {
            return Ok(Screen::new(
                peer,
                Some(Outcome::OfferChanged),
                Some(&request),
            ));
        };
        if store.uncertain(&self.host).is_some() {
            return Err(Problem::PendingSend.into());
        }
        self.check(store)?;
        // Persist before transmission. If the process is suspended at any
        // point after this, the next view can only check the same operation.
        journal.begin(&request)?;
        let outcome = admission(peer, &request, self.client.request(call).await);
        if matches!(outcome, Outcome::NeedsDownload | Outcome::Refused) {
            journal.clear(&request)?;
        }
        Ok(Screen::new(peer, Some(outcome), Some(&request)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use maple_work_remote::update::{ProtocolInfo, RemoteUpdateOperation};
    use serde_json::json;

    fn offered() -> PeerInfo {
        serde_json::from_value(json!({
            "protocol":ProtocolInfo::current(),
            "running":{"version":"1.0.0","platform":"darwin-aarch64","source_sha":"c".repeat(40)},
            "update":{"state":"ready","offered":{"version":"1.1.0","build":"8","source_sha":"a".repeat(40),"manifest_sha256":"b".repeat(64)}}
        })).unwrap()
    }

    #[test]
    fn a_confirmation_does_not_survive_a_refresh_or_new_screen() {
        let host = offered();
        let mut screen = Screen::new(&host, None, None);
        let shown = screen.snapshot.clone();
        let token = shown.details().confirmation.unwrap();
        let action = || UpdateAction::Install {
            token: token.clone(),
            confirmed: true,
        };
        assert!(
            screen
                .take(UpdateAction::Install {
                    token: token.clone(),
                    confirmed: false
                })
                .is_err()
        );
        assert!(screen.take(UpdateAction::Check).is_ok());
        let stale = screen.snapshot.details();
        assert!(stale.stale && stale.confirmation.is_none() && !stale.watch);
        // A retained native view can still show the old offer. Its token
        // cannot authorize an install after the refresh.
        assert_eq!(shown.details().confirmation.as_ref(), Some(&token));
        assert!(!shown.details().stale);
        assert!(screen.take(action()).is_err());
        let mut fresh = Screen::new(&host, None, None);
        assert!(fresh.take(action()).is_err());
        let exact = || UpdateAction::Install {
            token: fresh.snapshot.details().confirmation.unwrap(),
            confirmed: true,
        };
        let (once, twice) = (exact(), exact());
        assert!(matches!(fresh.take(once), Ok(Command::Install(_))));
        assert!(fresh.take(twice).is_err());
    }

    #[test]
    fn a_matching_running_version_is_not_a_receipt_and_refusal_is_definite() {
        let mut host = offered();
        let saved = Screen::new(&host, None, None).candidate.unwrap();
        host.running.version = saved.target.version.clone();
        host.running.source_sha = saved.target.source_sha.clone();
        assert!(host.running.matches_release(&saved.target));
        assert_eq!(observed(&host, &saved), InstallOutcome::Unconfirmed);
        host.update.operation = Some(RemoteUpdateOperation {
            operation_id: Uuid::new_v4().to_string(),
            target: saved.target.clone(),
            state: OperationState::Succeeded,
            message: None,
        });
        assert_eq!(observed(&host, &saved), InstallOutcome::Unconfirmed);
        host.update.operation.as_mut().unwrap().operation_id = saved.operation_id.clone();
        assert_eq!(observed(&host, &saved), InstallOutcome::Succeeded);
        host.update
            .operation
            .as_mut()
            .unwrap()
            .target
            .manifest_sha256 = "d".repeat(64);
        assert_eq!(observed(&host, &saved), InstallOutcome::Unconfirmed);
        let mismatched = InstallAccepted {
            operation_id: Uuid::new_v4().to_string(),
            target: saved.target.clone(),
        };
        assert_eq!(
            admission(&host, &saved, Ok(mismatched)),
            InstallOutcome::Unconfirmed
        );
        assert_eq!(
            admission(&host, &saved, Err(Failure::Offline)),
            InstallOutcome::Unconfirmed
        );
        assert_eq!(
            admission(&host, &saved, Err(Failure::Rejected)),
            InstallOutcome::Refused
        );
        let mut uncertain = Screen::new(&host, Some(InstallOutcome::Unconfirmed), Some(&saved));
        let details = uncertain.snapshot.details();
        assert!(details.confirmation.is_none());
        let token = details.acknowledge.unwrap();
        assert!(
            uncertain
                .take(UpdateAction::Acknowledge {
                    token: token.clone(),
                    checked_computer: false
                })
                .is_err()
        );
        assert!(
            matches!(uncertain.take(UpdateAction::Acknowledge{token,checked_computer:true}), Ok(Command::Acknowledge(found)) if found==saved)
        );
    }
}
