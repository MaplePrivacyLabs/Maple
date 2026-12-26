//! Execution-side authority and metadata. Controller and daemon share the
//! same update documents, validation and capability gates.
use super::manager::Node;
use iroh::EndpointId;
pub use maple_work_remote::update::*;
#[cfg(test)]
use semver::Version;
use std::sync::{Arc, Weak};

pub(crate) fn running_application() -> RunningApplication {
    let info = crate::profile::build_info();
    let value = |name: &str| info[name].as_str().unwrap_or("unknown").to_owned();
    RunningApplication {
        version: value("version"),
        build: None,
        source_sha: value("source_sha"),
        platform: match (std::env::consts::OS, std::env::consts::ARCH) {
            ("macos", "aarch64") => "darwin-aarch64".into(),
            (os, arch) => format!("{os}-{arch}"),
        },
    }
}

#[derive(Clone)]
pub(crate) struct RemoteInstallAuthority {
    node: Weak<Node>,
    account: String,
    peer: String,
    grant: [u8; 16],
}

/// The incoming, durable pairing policy used at capture and final consumption.
/// Authentication/session and lease checks remain with their existing owners.
pub(super) fn capture_install_grant(
    store: &super::store::Store,
    peer: EndpointId,
    expected_grant: [u8; 16],
) -> Result<(), String> {
    if !store.permits(peer)
        || !store
            .peers()
            .get(&peer.to_string())
            .is_some_and(|value| value.controls_this_computer && value.grant == expected_grant)
    {
        return Err("Remote update authorization changed. Reopen this computer.".into());
    }
    Ok(())
}

impl RemoteInstallAuthority {
    pub(super) fn capture(
        node: &Arc<Node>,
        peer: EndpointId,
        expected_grant: [u8; 16],
    ) -> Result<Self, String> {
        let store = node.store.read().map_err(|_| "Remote grant unavailable")?;
        capture_install_grant(&store, peer, expected_grant)?;
        Ok(Self {
            node: Arc::downgrade(node),
            account: node.account.clone(),
            peer: peer.to_string(),
            grant: expected_grant,
        })
    }

    pub(crate) fn account(&self) -> &str {
        &self.account
    }

    pub(crate) fn peer(&self) -> &str {
        &self.peer
    }

    pub(crate) fn grant_binding(&self) -> String {
        use sha2::{Digest, Sha256};
        format!("{:x}", Sha256::digest(self.grant))
    }

    pub(crate) async fn ensure_current(&self) -> Result<(), String> {
        let node = self.node.upgrade().ok_or("Remote access ended")?;
        node.ensure_valid().await?;
        self.with_current_grant(|| Ok(()))
    }

    /// Serialize final consumption with revoke/re-pair writes to this grant.
    /// No async work or re-entry into the grant store belongs in `effect`.
    pub(crate) fn with_current_grant<T>(
        &self,
        effect: impl FnOnce() -> Result<T, String>,
    ) -> Result<T, String> {
        let node = self.node.upgrade().ok_or("Remote access ended")?;
        let peer = self.peer.parse().map_err(|_| "Remote access ended")?;
        let store = node.store.read().map_err(|_| "Remote grant unavailable")?;
        if node.stopped.is_cancelled()
            || node.backend.saved_user_id().as_deref() != Some(&self.account)
        {
            return Err("Remote update authorization changed. Reopen this computer.".into());
        }
        capture_install_grant(&store, peer, self.grant)?;
        effect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn target() -> ReleaseIdentity {
        ReleaseIdentity {
            version: "0.0.7".into(),
            build: "551".into(),
            source_sha: "a".repeat(40),
            manifest_sha256: "b".repeat(64),
        }
    }

    #[test]
    fn a_cached_peer_status_is_not_remote_refresh_support() {
        let mut info = current_peer_for_compatibility();
        assert!(info.supports_remote_refresh());
        info.protocol.version = "7.0.0".into();
        info.protocol
            .capabilities
            .retain(|value| value != REFRESH_CAPABILITY);
        assert!(info.supports_remote_updates());
        assert!(!info.supports_remote_refresh());
        info.protocol.capabilities.push(REFRESH_CAPABILITY.into());
        assert!(info.supports_remote_refresh());
        info.protocol.version = "6.1.0".into();
        assert!(!info.supports_remote_refresh());
    }

    #[test]
    fn a_definite_local_refusal_cannot_decode_as_an_accepted_wire_receipt() {
        let refused = InstallReply::Refused {
            reason: InstallRefusal::AuthorizationChanged,
        };
        let encoded = serde_json::to_value(&refused).unwrap();
        assert!(serde_json::from_value::<InstallAccepted>(encoded.clone()).is_err());
        assert_eq!(
            serde_json::from_value::<InstallReply>(encoded).unwrap(),
            refused
        );
        let accepted = InstallAccepted {
            operation_id: "11111111-1111-4111-8111-111111111111".into(),
            target: target(),
        };
        assert!(
            serde_json::from_value::<InstallReply>(serde_json::to_value(&accepted).unwrap())
                .is_err()
        );
        assert_eq!(
            serde_json::from_value::<InstallReply>(
                serde_json::to_value(InstallReply::Accepted {
                    receipt: accepted.clone(),
                })
                .unwrap()
            )
            .unwrap(),
            InstallReply::Accepted { receipt: accepted },
        );
    }

    #[test]
    fn install_requests_reject_unknown_nested_fields_and_noncanonical_identities() {
        let value =
            json!({"operation_id":"11111111-1111-4111-8111-111111111111", "target":target()});
        assert!(serde_json::from_value::<InstallRequest>(value.clone()).is_ok());
        let command = json!({"expected_grant":vec![0u8;16],"request":value.clone()});
        assert!(serde_json::from_value::<InstallCommand>(command.clone()).is_ok());
        let mut unknown_command = command;
        unknown_command["force"] = json!(true);
        assert!(serde_json::from_value::<InstallCommand>(unknown_command).is_err());
        let mut changed = value.clone();
        changed["url"] = json!("https://example.invalid/package");
        assert!(serde_json::from_value::<InstallRequest>(changed).is_err());
        let mut changed = value.clone();
        changed["target"]["force"] = json!(true);
        assert!(serde_json::from_value::<InstallRequest>(changed).is_err());
        for id in [
            "",
            "not-a-uuid",
            "11111111-1111-1111-8111-111111111111",
            "11111111-1111-4111-1111-111111111111",
        ] {
            let mut changed = value.clone();
            changed["operation_id"] = json!(id);
            assert!(serde_json::from_value::<InstallRequest>(changed).is_err());
        }
        for (field, invalid) in [
            ("build", "0551"),
            ("source_sha", "ABC"),
            ("manifest_sha256", "bad"),
            ("version", "0.0.7-beta.1"),
        ] {
            let mut changed = value.clone();
            changed["target"][field] = json!(invalid);
            assert!(serde_json::from_value::<InstallRequest>(changed).is_err());
        }
    }

    #[test]
    fn management_protocol_major_matches_the_control_wire() {
        let current = ProtocolInfo::current();
        assert_eq!(
            Version::parse(&current.version).unwrap().major,
            u64::from(super::super::wire::VERSION)
        );
        assert!(current.supports(INSTALL_CAPABILITY));
        assert!(current.supports(REFRESH_CAPABILITY));
        assert!(current.supports(PROJECT_FOLDERS_CAPABILITY));
        assert!(current.supports(SCRATCH_PROJECT_CAPABILITY));
        let mut legacy = current.clone();
        legacy
            .capabilities
            .retain(|value| value != SCRATCH_PROJECT_CAPABILITY);
        assert!(!legacy.supports(SCRATCH_PROJECT_CAPABILITY));
        assert!(legacy.supports(PROJECT_FOLDERS_CAPABILITY));
        assert!(current.supports(DOWNLOAD_CAPABILITY));
    }

    #[test]
    fn available_offers_are_requestable_from_download_capable_and_older_hosts() {
        use UpdateState::*;
        let mut info = current_peer_for_compatibility();
        info.update.operation = None;
        for (state, blocked, requestable) in [
            (Ready, None, true),
            (Available, None, true),
            (Ready, Some(BlockedReason::Busy), false),
            (Available, Some(BlockedReason::PasswordProtected), false),
            (
                Available,
                Some(BlockedReason::UnsupportedInstallation),
                false,
            ),
            (Downloading, Some(BlockedReason::Busy), false),
            (Error, Some(BlockedReason::UpdateNotReady), false),
            (Current, None, false),
        ] {
            info.update.state = state;
            info.update.blocked = blocked;
            assert_eq!(
                info.install_requestable(),
                requestable,
                "{state:?} {blocked:?}"
            );
            assert!(!info.needs_local_download());
        }
        // A download-capable host never reports an Available offer as not
        // ready; if it does, that block is authoritative.
        info.update.state = Available;
        info.update.blocked = Some(BlockedReason::UpdateNotReady);
        assert!(!info.install_requestable());

        // An older host (0.0.14: management 7.1.0 without the capability)
        // reports Available as not ready. It is still asked, and the
        // controller knows its refusal means "download there first".
        info.protocol
            .capabilities
            .retain(|value| value != DOWNLOAD_CAPABILITY);
        assert!(info.supports_remote_updates());
        assert!(!info.supports_remote_download());
        assert!(info.install_requestable());
        assert!(info.needs_local_download());
        for blocked in [
            BlockedReason::PasswordProtected,
            BlockedReason::UnsupportedInstallation,
            BlockedReason::Busy,
        ] {
            info.update.blocked = Some(blocked);
            assert!(!info.install_requestable(), "{blocked:?}");
        }
        info.update.state = Ready;
        info.update.blocked = None;
        assert!(info.install_requestable());
        assert!(!info.needs_local_download());
    }

    #[test]
    fn responses_accept_future_fields_and_unknown_status_without_enabling_mutation() {
        let value = json!({
            "protocol":{"version":"7.1.0","capabilities":[INSTALL_CAPABILITY,"future_feature"],"future":true},
            "running":{"version":"0.0.6","source_sha":"a".repeat(40),"platform":"linux-x86_64","future":true},
            "update":{"state":"future_state","future":true},
            "future":true
        });
        let info: PeerInfo = serde_json::from_value(value).unwrap();
        info.validate().unwrap();
        assert_eq!(info.update.state, UpdateState::Unknown);
        assert!(info.supports_remote_updates());
        let mut next_major = info.clone();
        next_major.protocol.version = "8.0.0".into();
        assert!(!next_major.supports_remote_updates());
        let mut previous_major = info.clone();
        previous_major.protocol.version = "6.2.0".into();
        assert!(!previous_major.supports_remote_updates());
        let mut no_capability = info;
        no_capability.protocol.capabilities.clear();
        assert!(!no_capability.supports_remote_updates());
    }

    // Frozen response decoder and validation rules from the 0.0.7 source at
    // 87c05bbdf3d6897a6428fc3022458bab4c5acb94, remote/update.rs (6.1.0).
    // Keep these types independent of the production DTOs and capability
    // constants: changing both ends together would hide compatibility breaks.
    mod released_v6_1 {
        use semver::Version;
        use serde::{Deserialize, Serialize};
        use uuid::Uuid;

        #[derive(Debug, Serialize, Deserialize)]
        pub struct ProtocolInfo {
            pub version: String,
            #[serde(default)]
            pub capabilities: Vec<String>,
        }

        #[derive(Debug, Serialize, Deserialize)]
        pub struct RunningApplication {
            pub version: String,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub build: Option<String>,
            pub source_sha: String,
            pub platform: String,
        }

        #[derive(Debug, Serialize, Deserialize)]
        pub struct ReleaseIdentity {
            pub version: String,
            pub build: String,
            pub source_sha: String,
            pub manifest_sha256: String,
        }

        impl ReleaseIdentity {
            fn valid(&self) -> bool {
                if self.version.len() > 64 {
                    return false;
                }
                let Ok(version) = Version::parse(&self.version) else {
                    return false;
                };
                version.pre.is_empty()
                    && version.build.is_empty()
                    && version.to_string() == self.version
                    && self
                        .build
                        .parse::<u64>()
                        .ok()
                        .filter(|build| *build > 0)
                        .is_some_and(|build| build.to_string() == self.build)
                    && lower_hex(&self.source_sha, 40)
                    && lower_hex(&self.manifest_sha256, 64)
            }
        }

        #[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum UpdateState {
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
            #[default]
            #[serde(other)]
            Unknown,
        }

        #[derive(Debug, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum BlockedReason {
            PasswordProtected,
            UnsupportedInstallation,
            UpdatesDisabled,
            UpdateNotReady,
            Busy,
            DesktopUnavailable,
            CoordinatorUnavailable,
            #[serde(other)]
            Unknown,
        }

        #[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
        #[serde(rename_all = "snake_case")]
        pub enum OperationState {
            PendingAck,
            Queued,
            Installing,
            Succeeded,
            Failed,
            #[serde(other)]
            Unknown,
        }

        #[derive(Debug, Serialize, Deserialize)]
        pub struct RemoteUpdateOperation {
            pub operation_id: String,
            pub target: ReleaseIdentity,
            pub state: OperationState,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub message: Option<String>,
        }

        #[derive(Debug, Default, Serialize, Deserialize)]
        pub struct RemoteUpdateStatus {
            #[serde(default)]
            pub state: UpdateState,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub offered: Option<ReleaseIdentity>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub blocked: Option<BlockedReason>,
            #[serde(default, skip_serializing_if = "Option::is_none")]
            pub operation: Option<RemoteUpdateOperation>,
        }

        #[derive(Debug, Deserialize)]
        pub struct PeerInfo {
            pub protocol: ProtocolInfo,
            pub running: RunningApplication,
            #[serde(default)]
            pub update: RemoteUpdateStatus,
        }

        impl PeerInfo {
            pub fn supports_remote_updates(&self) -> bool {
                Version::parse(&self.protocol.version).is_ok_and(|version| version.major == 6)
                    && self
                        .protocol
                        .capabilities
                        .iter()
                        .any(|value| value == "remote_update_install_v1")
            }

            pub fn valid(&self) -> bool {
                text(&self.protocol.version, 64)
                    && Version::parse(&self.protocol.version).is_ok()
                    && self.protocol.capabilities.len() <= 32
                    && self
                        .protocol
                        .capabilities
                        .iter()
                        .all(|value| text(value, 64))
                    && text(&self.running.version, 64)
                    && text(&self.running.source_sha, 64)
                    && text(&self.running.platform, 64)
                    && self
                        .running
                        .build
                        .as_ref()
                        .is_none_or(|value| text(value, 64))
                    && self
                        .update
                        .offered
                        .as_ref()
                        .is_none_or(ReleaseIdentity::valid)
                    && self.update.operation.as_ref().is_none_or(|operation| {
                        Uuid::parse_str(&operation.operation_id).is_ok_and(|id| {
                            operation.operation_id.len() == 36
                                && id.hyphenated().to_string() == operation.operation_id
                                && id.get_version_num() == 4
                                && id.get_variant() == uuid::Variant::RFC4122
                        }) && operation.target.valid()
                            && operation
                                .message
                                .as_ref()
                                .is_none_or(|value| text(value, 512))
                    })
            }
        }

        fn lower_hex(value: &str, length: usize) -> bool {
            value.len() == length
                && value
                    .bytes()
                    .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
        }

        fn text(value: &str, maximum: usize) -> bool {
            !value.is_empty() && value.len() <= maximum && !value.chars().any(char::is_control)
        }
    }

    fn current_peer_for_compatibility() -> PeerInfo {
        let installed = target();
        let offered = ReleaseIdentity {
            version: "0.0.8".into(),
            build: "552".into(),
            source_sha: "c".repeat(40),
            manifest_sha256: "d".repeat(64),
        };
        PeerInfo {
            protocol: ProtocolInfo::current(),
            running: RunningApplication {
                version: installed.version.clone(),
                build: Some(installed.build.clone()),
                source_sha: installed.source_sha.clone(),
                platform: "linux-x86_64".into(),
            },
            update: RemoteUpdateStatus {
                state: UpdateState::Ready,
                offered: Some(offered),
                blocked: None,
                operation: Some(RemoteUpdateOperation {
                    operation_id: "11111111-1111-4111-8111-111111111111".into(),
                    target: installed,
                    state: OperationState::Succeeded,
                    message: Some("Requested release was running after this update".into()),
                }),
            },
        }
    }

    #[test]
    fn released_v6_decoder_recognizes_a_new_major_without_install_authority() {
        let mut current = current_peer_for_compatibility();
        for state in [UpdateState::Ready, UpdateState::RestartRequired] {
            current.update.state = state;
            current.validate().unwrap();
            let bytes = serde_json::to_vec(&current).unwrap();
            assert!(
                bytes.len() < 16 * 1024,
                "the released management reply limit"
            );
            let legacy: released_v6_1::PeerInfo = serde_json::from_slice(&bytes).unwrap();
            assert!(legacy.valid());
            assert_eq!(legacy.protocol.version, PROTOCOL_VERSION);
            assert!(
                !legacy.supports_remote_updates(),
                "no cross-major management bridge"
            );
            assert!(
                legacy
                    .protocol
                    .capabilities
                    .iter()
                    .any(|value| value == "project_folders_v1")
            );
            assert_eq!(
                serde_json::to_value(&legacy.running).unwrap(),
                serde_json::to_value(&current.running).unwrap()
            );
            assert_eq!(
                serde_json::to_value(&legacy.update).unwrap(),
                serde_json::to_value(&current.update).unwrap(),
                "status and the exact durable operation, including its signed manifest identity, survive the old decoder"
            );
            let receipt = legacy.update.operation.as_ref().unwrap();
            assert_eq!(receipt.operation_id, "11111111-1111-4111-8111-111111111111");
            assert_eq!(receipt.state, released_v6_1::OperationState::Succeeded);
            let mut wrong_operation = legacy;
            wrong_operation
                .update
                .operation
                .as_mut()
                .unwrap()
                .operation_id = "invalid".into();
            assert!(
                !wrong_operation.valid(),
                "the old receipt validator still runs"
            );
        }

        // An unknown folder capability cannot substitute for install authority.
        current.protocol.capabilities = vec![PROJECT_FOLDERS_CAPABILITY.into()];
        let legacy: released_v6_1::PeerInfo =
            serde_json::from_value(serde_json::to_value(&current).unwrap()).unwrap();
        assert!(legacy.valid());
        assert!(!legacy.supports_remote_updates());
    }

    #[test]
    fn recent_projects_require_their_own_capability_and_current_major() {
        let mut info = current_peer_for_compatibility();
        assert!(info.supports_recent_projects());
        info.protocol
            .capabilities
            .retain(|value| value != RECENT_PROJECTS_CAPABILITY);
        assert!(!info.supports_recent_projects());
        info.protocol
            .capabilities
            .push(RECENT_PROJECTS_CAPABILITY.into());
        info.protocol.version = "6.1.0".into();
        assert!(!info.supports_recent_projects());
    }

    #[test]
    fn project_folder_support_requires_its_capability_and_current_major() {
        let mut info = current_peer_for_compatibility();
        assert!(info.supports_project_folders());
        for version in ["7.0.0", "7.1.0", "7.2.0"] {
            info.protocol.version = version.into();
            assert!(
                info.supports_project_folders(),
                "explicit capability in {version}"
            );
        }
        for version in ["6.2.0", "8.0.0", "invalid"] {
            info.protocol.version = version.into();
            assert!(!info.supports_project_folders());
        }
        info.protocol.version = "7.0.0".into();
        info.protocol.capabilities = vec!["peer_info_v1".into(), "remote_update_install_v1".into()];
        assert!(
            info.supports_remote_updates(),
            "explicit current-major update support remains"
        );
        assert!(
            !info.supports_project_folders(),
            "folder support still requires its capability"
        );
        info.protocol.version = "7.1.0".into();
        assert!(
            !info.supports_project_folders(),
            "a minor version alone is not a capability"
        );
    }

    #[test]
    fn input_only_tool_summaries_need_the_capability_and_current_major() {
        // Agent 0.0.9 (management 7.1.0) answers peer info without the
        // capability; a viewer keeps the output-based summaries with it.
        let fixtures: serde_json::Value =
            serde_json::from_str(include_str!("tool_summary_compat.json")).unwrap();
        let without: PeerInfo =
            serde_json::from_value(fixtures["peer_info_without_tool_summary_start"].clone())
                .unwrap();
        without.validate().unwrap();
        assert!(without.supports_remote_updates());
        assert!(!without.supports_tool_summary_start());
        let mut info = PeerInfo {
            protocol: ProtocolInfo::current(),
            ..without
        };
        for version in ["7.0.0", "7.1.0", "7.2.0"] {
            info.protocol.version = version.into();
            assert!(info.supports_tool_summary_start(), "{version}");
        }
        for version in ["6.2.0", "8.0.0", "invalid"] {
            info.protocol.version = version.into();
            assert!(!info.supports_tool_summary_start(), "{version}");
        }
    }

    #[test]
    fn setting_permission_modes_needs_the_capability_and_current_major() {
        // Agent 0.0.19 shipped the modes with exactly these capabilities
        // and refuses the setter; a controller must not send it there.
        let released: PeerInfo = serde_json::from_value(serde_json::json!({
            "protocol": {
                "version": "7.1.0",
                "capabilities": [
                    "peer_info_v1",
                    "remote_update_install_v1",
                    "remote_update_refresh_v1",
                    "project_folders_v1",
                    "tool_summary_start_v1",
                    "remote_update_download_v1"
                ]
            },
            "running": {"version": "0.0.19", "source_sha": "07131886", "platform": "darwin-aarch64"},
            "update": {}
        }))
        .unwrap();
        released.validate().unwrap();
        assert!(released.supports_tool_summary_start());
        assert!(!released.supports_permission_modes());
        let mut info = PeerInfo {
            protocol: ProtocolInfo::current(),
            ..released
        };
        for version in ["7.0.0", "7.1.0", "7.2.0"] {
            info.protocol.version = version.into();
            assert!(info.supports_permission_modes(), "{version}");
        }
        for version in ["6.2.0", "8.0.0", "invalid"] {
            info.protocol.version = version.into();
            assert!(!info.supports_permission_modes(), "{version}");
        }
    }

    #[test]
    fn listing_and_switching_tools_needs_the_capability_and_current_major() {
        // Agent 0.0.21 shipped exactly these capabilities and no Tools page;
        // it cannot decode either call, so a controller must not send them.
        let released: PeerInfo = serde_json::from_value(serde_json::json!({
            "protocol": {
                "version": "7.1.0",
                "capabilities": [
                    "peer_info_v1",
                    "remote_update_install_v1",
                    "remote_update_refresh_v1",
                    "project_folders_v1",
                    "tool_summary_start_v1",
                    "remote_update_download_v1",
                    "permission_modes_v1"
                ]
            },
            "running": {"version": "0.0.21", "source_sha": "73fc61e6", "platform": "darwin-aarch64"},
            "update": {}
        }))
        .unwrap();
        released.validate().unwrap();
        assert!(released.supports_permission_modes());
        assert!(!released.supports_tool_switches());
        let mut info = PeerInfo {
            protocol: ProtocolInfo::current(),
            ..released
        };
        for version in ["7.0.0", "7.1.0", "7.2.0"] {
            info.protocol.version = version.into();
            assert!(info.supports_tool_switches(), "{version}");
        }
        for version in ["6.2.0", "8.0.0", "invalid"] {
            info.protocol.version = version.into();
            assert!(!info.supports_tool_switches(), "{version}");
        }
    }

    #[test]
    fn running_release_matching_honors_source_and_known_build() {
        let release = target();
        let mut running = RunningApplication {
            version: release.version.clone(),
            source_sha: release.source_sha.clone(),
            build: None,
            platform: "darwin-aarch64".into(),
        };
        assert!(running.matches_release(&release));
        running.build = Some("552".into());
        assert!(!running.matches_release(&release));
    }

    #[test]
    fn task_settings_require_the_capability_and_current_major() {
        let mut info = current_peer_for_compatibility();
        assert_eq!(info.protocol.version, "7.2.0");
        assert!(info.supports_task_settings());
        info.protocol
            .capabilities
            .retain(|value| value != TASK_SETTINGS_CAPABILITY);
        assert!(!info.supports_task_settings());
        info.protocol
            .capabilities
            .push(TASK_SETTINGS_CAPABILITY.into());
        for version in ["7.0.0", "7.1.0", "7.2.0"] {
            info.protocol.version = version.into();
            assert!(info.supports_task_settings(), "{version}");
        }
        for version in ["6.2.0", "8.0.0", "invalid"] {
            info.protocol.version = version.into();
            assert!(!info.supports_task_settings(), "{version}");
        }
    }

    #[test]
    fn running_metadata_does_not_invent_a_packaging_build() {
        let running = running_application();
        assert_eq!(running.version, env!("CARGO_PKG_VERSION"));
        assert_eq!(running.source_sha, env!("MAPLE_GIT_SOURCE_SHA"));
        assert!(running.build.is_none());
    }
}
