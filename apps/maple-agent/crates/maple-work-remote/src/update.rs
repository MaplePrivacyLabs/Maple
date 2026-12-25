//! Versioned capabilities, signed candidate identity and remote update receipts.
//! The execution computer owns updater policy, download and installation.
use semver::Version;
use serde::{Deserialize, Deserializer, Serialize};
use uuid::Uuid;

pub const PROTOCOL_VERSION: &str = "7.2.0";
pub const PEER_INFO_CAPABILITY: &str = "peer_info_v1";
pub const INSTALL_CAPABILITY: &str = "remote_update_install_v1";
pub const REFRESH_CAPABILITY: &str = "remote_update_refresh_v1";
pub const RECENT_PROJECTS_CAPABILITY: &str = "recent_projects_v1";
pub const SCRATCH_PROJECT_CAPABILITY: &str = "scratch_project_v1";
/// The host downloads and verifies an exact Available offer before installing.
pub const DOWNLOAD_CAPABILITY: &str = "remote_update_download_v1";
pub const PROJECT_FOLDERS_CAPABILITY: &str = "project_folders_v1";
/// The host summarizes a tool call from its input as the call starts.
pub const TOOL_SUMMARY_START_CAPABILITY: &str = "tool_summary_start_v1";
/// A paired controller may set a task's permission mode. Agent 0.0.19 has
/// the modes but refuses the setter; earlier hosts have no modes at all.
pub const PERMISSION_MODES_CAPABILITY: &str = "permission_modes_v1";
/// A paired controller may list and switch the host's tools (Settings →
/// Tools). Agent 0.0.21 and earlier cannot decode either call.
pub const TOOL_SWITCHES_CAPABILITY: &str = "tool_switches_v1";
/// A paired controller may download a file a task's reply links, from
/// inside the task's folder. Agent 0.0.25 and earlier cannot decode it.
pub const TASK_FILES_CAPABILITY: &str = "task_files_v1";
/// Strict CAS `update_task_settings`, conditional retirement
/// `resolve_task_settings_change`, guarded `send_message` decisions, and
/// atomic `resolve_send` receipt sealing.
pub const TASK_SETTINGS_CAPABILITY: &str = "task_settings_v1";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProtocolInfo {
    pub version: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
}

impl ProtocolInfo {
    pub(crate) fn valid(&self) -> bool {
        text(&self.version, 64)
            && Version::parse(&self.version).is_ok()
            && self.capabilities.len() <= 32
            && self.capabilities.iter().all(|s| text(s, 64))
    }

    pub fn current() -> Self {
        Self {
            version: PROTOCOL_VERSION.into(),
            capabilities: vec![
                PEER_INFO_CAPABILITY.into(),
                INSTALL_CAPABILITY.into(),
                REFRESH_CAPABILITY.into(),
                PROJECT_FOLDERS_CAPABILITY.into(),
                SCRATCH_PROJECT_CAPABILITY.into(),
                RECENT_PROJECTS_CAPABILITY.into(),
                TOOL_SUMMARY_START_CAPABILITY.into(),
                DOWNLOAD_CAPABILITY.into(),
                PERMISSION_MODES_CAPABILITY.into(),
                TOOL_SWITCHES_CAPABILITY.into(),
                TASK_FILES_CAPABILITY.into(),
                TASK_SETTINGS_CAPABILITY.into(),
            ],
        }
    }

    pub fn supports(&self, capability: &str) -> bool {
        Version::parse(&self.version)
            .is_ok_and(|version| version.major == u64::from(super::wire::VERSION))
            && self.capabilities.iter().any(|value| value == capability)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunningApplication {
    pub version: String,
    /// Packaging assigns the numeric build after compiling the executable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub build: Option<String>,
    pub source_sha: String,
    pub platform: String,
}

impl RunningApplication {
    pub(crate) fn valid(&self) -> bool {
        text(&self.version, 64)
            && text(&self.source_sha, 64)
            && text(&self.platform, 64)
            && self.build.as_ref().is_none_or(|s| text(s, 64))
    }

    /// Recovery readiness only; the execution host verifies the full candidate.
    pub fn matches_release(&self, release: &ReleaseIdentity) -> bool {
        self.version == release.version
            && self.source_sha == release.source_sha
            && self
                .build
                .as_ref()
                .is_none_or(|build| *build == release.build)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReleaseIdentity {
    pub version: String,
    pub build: String,
    pub source_sha: String,
    /// Exact signed platform envelope; macOS and Linux documents differ.
    pub manifest_sha256: String,
}

impl ReleaseIdentity {
    pub fn validate(&self) -> Result<(), String> {
        if self.version.len() > 64 {
            return Err(invalid_install());
        }
        let version = Version::parse(&self.version).map_err(|_| invalid_install())?;
        if !version.pre.is_empty()
            || !version.build.is_empty()
            || version.to_string() != self.version
            || self
                .build
                .parse::<u64>()
                .ok()
                .filter(|build| *build > 0)
                .is_none_or(|build| build.to_string() != self.build)
            || !lower_hex(&self.source_sha, 40)
            || !lower_hex(&self.manifest_sha256, 64)
        {
            return Err(invalid_install());
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum BlockedReason {
    PasswordProtected,
    UnsupportedInstallation,
    UpdatesDisabled,
    UpdateNotReady,
    Busy,
    DesktopUnavailable,
    CoordinatorUnavailable,
    PairingConfirmationRequired,
    #[serde(other)]
    Unknown,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteUpdateOperation {
    pub operation_id: String,
    pub target: ReleaseIdentity,
    pub state: OperationState,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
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

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PeerInfo {
    pub protocol: ProtocolInfo,
    pub running: RunningApplication,
    #[serde(default)]
    pub update: RemoteUpdateStatus,
}

impl PeerInfo {
    pub fn supports_remote_updates(&self) -> bool {
        self.protocol.supports(INSTALL_CAPABILITY)
    }

    pub fn supports_remote_refresh(&self) -> bool {
        self.protocol.supports(REFRESH_CAPABILITY)
    }

    pub fn supports_remote_download(&self) -> bool {
        self.protocol.supports(DOWNLOAD_CAPABILITY)
    }

    /// Whether the reported offer may be requested at all. A Ready offer is
    /// installed as before. An Available offer is downloaded first by a host
    /// with that capability; an older host reports it as not ready and is
    /// still asked, so it refuses definitely before admitting any work.
    pub fn install_requestable(&self) -> bool {
        match self.update.state {
            UpdateState::Ready => self.update.blocked.is_none(),
            UpdateState::Available => match self.update.blocked {
                None => true,
                Some(BlockedReason::UpdateNotReady) => !self.supports_remote_download(),
                Some(_) => false,
            },
            _ => false,
        }
    }

    /// An older host refuses an Available offer it has not downloaded.
    pub fn needs_local_download(&self) -> bool {
        self.update.state == UpdateState::Available && !self.supports_remote_download()
    }

    pub fn supports_project_folders(&self) -> bool {
        self.protocol.supports(PROJECT_FOLDERS_CAPABILITY)
    }

    pub fn supports_recent_projects(&self) -> bool {
        self.protocol.supports(RECENT_PROJECTS_CAPABILITY)
    }

    pub fn supports_scratch_project(&self) -> bool {
        self.protocol.supports(SCRATCH_PROJECT_CAPABILITY)
    }

    pub fn supports_tool_summary_start(&self) -> bool {
        self.protocol.supports(TOOL_SUMMARY_START_CAPABILITY)
    }

    pub fn supports_permission_modes(&self) -> bool {
        self.protocol.supports(PERMISSION_MODES_CAPABILITY)
    }

    pub fn supports_tool_switches(&self) -> bool {
        self.protocol.supports(TOOL_SWITCHES_CAPABILITY)
    }

    pub fn supports_task_files(&self) -> bool {
        self.protocol.supports(TASK_FILES_CAPABILITY)
    }

    pub fn supports_task_settings(&self) -> bool {
        self.protocol.supports(TASK_SETTINGS_CAPABILITY)
    }

    pub fn validate(&self) -> Result<(), String> {
        if !self.protocol.valid() || !self.running.valid() {
            return Err("Invalid remote update information".into());
        }
        if let Some(offered) = &self.update.offered {
            offered.validate()?;
        }
        if let Some(operation) = &self.update.operation {
            InstallRequest {
                operation_id: operation.operation_id.clone(),
                target: operation.target.clone(),
            }
            .validate()?;
            if operation
                .message
                .as_ref()
                .is_some_and(|value| !text(value, 512))
            {
                return Err("Invalid remote update information".into());
            }
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct InstallRequest {
    pub operation_id: String,
    pub target: ReleaseIdentity,
}

// Response documents allow future optional fields. Mutation inputs deliberately
// use separate strict nested shapes instead of inheriting that tolerance.
impl<'de> Deserialize<'de> for InstallRequest {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Target {
            version: String,
            build: String,
            source_sha: String,
            manifest_sha256: String,
        }
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Request {
            operation_id: String,
            target: Target,
        }
        let value = Request::deserialize(deserializer)?;
        let request = Self {
            operation_id: value.operation_id,
            target: ReleaseIdentity {
                version: value.target.version,
                build: value.target.build,
                source_sha: value.target.source_sha,
                manifest_sha256: value.target.manifest_sha256,
            },
        };
        request.validate().map_err(serde::de::Error::custom)?;
        Ok(request)
    }
}

impl InstallRequest {
    pub fn validate(&self) -> Result<(), String> {
        self.operation_bytes()?;
        self.target.validate()
    }

    pub fn operation_bytes(&self) -> Result<[u8; 16], String> {
        let id = Uuid::parse_str(&self.operation_id).map_err(|_| invalid_install())?;
        if self.operation_id.len() != 36
            || id.hyphenated().to_string() != self.operation_id
            || id.get_version_num() != 4
            || id.get_variant() != uuid::Variant::RFC4122
        {
            return Err(invalid_install());
        }
        Ok(*id.as_bytes())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InstallAccepted {
    pub operation_id: String,
    pub target: ReleaseIdentity,
}

/// Local controller result. The remote wire receipt remains InstallAccepted;
/// definite refusal must not be presented as an unconfirmed installation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum InstallReply {
    Accepted { receipt: InstallAccepted },
    Refused { reason: InstallRefusal },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstallRefusal {
    AuthorizationChanged,
    UpdateChanged,
    NotReady,
    Unsupported,
    AccountChanged,
    Busy,
    Unavailable,
    /// An older execution host installs only an update it already downloaded.
    DownloadRequired,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstallCommand {
    pub expected_grant: [u8; 16],
    pub request: InstallRequest,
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

fn invalid_install() -> String {
    "Invalid remote update request".into()
}
