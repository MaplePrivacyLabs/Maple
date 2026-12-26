//! Host-scoped management for an already authenticated controller. No
//! registration, provider credentials, sign-in URLs or installer paths.
use super::{Method, Request, request};
use crate::update::{InstallAccepted, InstallCommand, InstallRequest, PeerInfo};
use serde::Deserialize;
use serde_json::json;

pub fn status() -> Request<PeerInfo> {
    request(Method::PeerInfo, json!({}))
}

pub fn check(peer: &PeerInfo) -> Option<Request<PeerInfo>> {
    (peer.validate().is_ok() && peer.supports_remote_refresh())
        .then(|| request(Method::RemoteUpdateRefresh, json!({})))
}

/// A UI confirmation is good for one exact host offer. Read status again
/// on the current grant before handing it to this constructor.
pub fn install(
    peer: &PeerInfo,
    grant: [u8; 16],
    confirmed: &InstallRequest,
) -> Option<Request<InstallAccepted>> {
    if peer.validate().is_err()
        || confirmed.validate().is_err()
        || !peer.supports_remote_updates()
        || !peer.install_requestable()
        || peer.update.offered.as_ref() != Some(&confirmed.target)
    {
        return None;
    }
    let params = serde_json::to_value(InstallCommand {
        expected_grant: grant,
        request: confirmed.clone(),
    })
    .ok()?;
    Some(request(Method::RemoteUpdateInstall, params))
}

#[derive(Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Availability {
    Available,
    NotDetected,
    SetupRequired,
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Integration {
    pub id: String,
    pub name: String,
    pub availability: Availability,
    pub enabled_for_new_tasks: bool,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Tool {
    pub id: String,
    pub enabled: bool,
    pub enabled_by_default: bool,
    pub available: bool,
}

pub fn integrations(account: &str) -> Request<Vec<Integration>> {
    request(Method::ListIntegrations, json!([account]))
}

pub fn set_integration(
    account: &str,
    current: &Integration,
    enabled: bool,
) -> Option<Request<Vec<Integration>>> {
    (current.enabled_for_new_tasks != enabled
        && (!enabled || current.availability == Availability::Available))
        .then(|| {
            request(
                Method::SetIntegrationEnabled,
                json!([account, current.id, enabled]),
            )
        })
}

pub fn tools(account: &str, peer: &super::PeerInfo) -> Option<Request<Vec<Tool>>> {
    peer.supports_tool_switches()
        .then(|| request(Method::ListTools, json!([account])))
}

pub fn set_tool(
    account: &str,
    peer: &super::PeerInfo,
    current: &Tool,
    enabled: bool,
) -> Option<Request<Vec<Tool>>> {
    (peer.supports_tool_switches() && current.enabled != enabled && (!enabled || current.available))
        .then(|| {
            request(
                Method::SetToolEnabled,
                json!([account, current.id, enabled]),
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update::{
        ProtocolInfo, ReleaseIdentity, RemoteUpdateStatus, RunningApplication, UpdateState,
    };

    #[test]
    fn only_the_same_signed_candidate_can_be_requested_on_the_admitted_protocol() {
        let confirmed = InstallRequest {
            operation_id: uuid::Uuid::new_v4().to_string(),
            target: ReleaseIdentity {
                version: "1.2.3".into(),
                build: "9".into(),
                source_sha: "a".repeat(40),
                manifest_sha256: "b".repeat(64),
            },
        };
        let mut host = PeerInfo {
            protocol: ProtocolInfo::current(),
            running: RunningApplication {
                version: "1.2.2".into(),
                build: None,
                platform: "darwin-aarch64".into(),
                source_sha: "c".repeat(40),
            },
            update: RemoteUpdateStatus {
                state: UpdateState::Available,
                offered: Some(confirmed.target.clone()),
                ..Default::default()
            },
        };
        assert_eq!(status().method, Method::PeerInfo);
        assert_eq!(check(&host).unwrap().params, json!({}));
        let call = install(&host, [7; 16], &confirmed).unwrap();
        assert_eq!(call.method, Method::RemoteUpdateInstall);
        assert_eq!(
            call.params,
            json!({"expected_grant": vec![7_u8;16], "request":confirmed})
        );
        host.update.offered.as_mut().unwrap().manifest_sha256 = "d".repeat(64);
        assert!(install(&host, [7; 16], &confirmed).is_none());
        host.update.offered = Some(confirmed.target.clone());
        host.update.state = UpdateState::Installing;
        assert!(install(&host, [7; 16], &confirmed).is_none());
        host.update.state = UpdateState::Ready;
        host.protocol.version = "6.2.0".into();
        assert!(check(&host).is_none());
        assert!(install(&host, [7; 16], &confirmed).is_none());
    }

    #[test]
    fn integration_switch_does_not_run_setup_and_tool_switches_use_capability() {
        let mut row:Integration=serde_json::from_value(json!({"id":"maple","name":"Maple","availability":"setup_required","enabledForNewTasks":false})).unwrap();
        assert!(set_integration("account", &row, true).is_none());
        row.availability = Availability::Available;
        assert_eq!(
            set_integration("account", &row, true).unwrap().params,
            json!(["account", "maple", true])
        );
        let mut peer = super::super::PeerInfo {
            protocol: ProtocolInfo::current(),
            running: RunningApplication {
                version: "1.2.2".into(),
                build: None,
                platform: "linux-x86_64".into(),
                source_sha: "c".repeat(40),
            },
        };
        let mut tool = Tool {
            id: "read".into(),
            available: true,
            enabled: true,
            enabled_by_default: true,
        };
        assert_eq!(
            set_tool("account", &peer, &tool, false).unwrap().params,
            json!(["account", "read", false])
        );
        tool.enabled = false;
        tool.available = false;
        assert!(set_tool("account", &peer, &tool, true).is_none());
        peer.protocol.capabilities.clear();
        assert!(tools("account", &peer).is_none());
        tool.available = true;
        assert!(set_tool("account", &peer, &tool, true).is_none());
    }
}
