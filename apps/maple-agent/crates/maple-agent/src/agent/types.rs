//! The vocabulary the agent runtime speaks to its host.
//!
//! Everything here is plain data that crosses the boundary between the
//! runtime and whoever drives it: request and response shapes, the timeline
//! item a UI renders, the event enums, the run handle, and the lease that
//! ties a task an external surface holds to that surface's lifetime.
//! Logic lives in the parent module; this file holds the nouns.

use std::collections::HashMap;

pub use pi_ai::ThinkingLevel;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::attachments::AgentAttachment;

use super::{DEFAULT_AGENT_MODEL, DEFAULT_MCP_TIMEOUT_SECONDS};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentConfig {
    pub default_project_root: Option<String>,
    #[serde(default = "default_agent_model")]
    pub default_model: String,
    /// The level picked on New Task with the model picked there (the
    /// account's model choice); a pick of another model there clears it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_thinking_level: Option<ThinkingLevel>,
    #[serde(default)]
    pub mcp_servers: Vec<AgentMcpServer>,
    #[serde(
        default,
        rename = "projectTrust",
        alias = "projectSkillsTrust",
        skip_serializing_if = "Vec::is_empty"
    )]
    pub project_trust: Vec<AgentProjectTrust>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub removed_project_roots: Vec<String>,
}

pub(super) fn default_agent_model() -> String {
    DEFAULT_AGENT_MODEL.to_string()
}

pub(super) fn selectable_agent_model_id(model: &str) -> bool {
    let model = model.to_ascii_lowercase();
    ![
        "whisper",
        "embed",
        "rerank",
        "transcription",
        "text-to-speech",
        "tts",
        "image-generation",
    ]
    .iter()
    .any(|marker| model.contains(marker))
}

impl Default for AgentConfig {
    fn default() -> Self {
        Self {
            default_project_root: None,
            default_model: default_agent_model(),
            default_thinking_level: None,
            mcp_servers: Vec::new(),
            project_trust: Vec::new(),
            removed_project_roots: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentProjectTrust {
    pub path: String,
    pub trusted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentProjectTrustFeature {
    Skills,
    PromptTemplates,
    /// `SYSTEM.md` in the project's `.maple` folder.
    SystemPrompt,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentProjectTrustStatus {
    pub path: String,
    pub decision: Option<bool>,
    pub available: bool,
    pub protected_features: Vec<AgentProjectTrustFeature>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentMcpKeyValue {
    pub key: String,
    pub value: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentMcpTransport {
    Stdio {
        command: String,
        /// The exact program and arguments, when the server came as words
        /// and not as a typed command line, as an ACP client's does. Empty
        /// for a saved server, whose `command` is split into words. When
        /// set, `command` is only the line shown for it.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        argv: Vec<String>,
        #[serde(default)]
        environment: Vec<AgentMcpKeyValue>,
    },
    StreamableHttp {
        url: String,
        #[serde(default)]
        environment: Vec<AgentMcpKeyValue>,
        #[serde(default)]
        headers: Vec<AgentMcpKeyValue>,
    },
    /// An MCP server the ACP client serves over the ACP connection itself,
    /// per the unstable `mcp/connect`/`mcp/message` extension. `server_id` is
    /// the ACP `serverId`; `channel` names the live connection in
    /// [`crate::agent::mcp::acp_channel`]'s registry, which the ACP server
    /// fills for each session attachment.
    Acp {
        server_id: String,
        #[serde(default)]
        channel: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentMcpServer {
    pub name: String,
    #[serde(default)]
    pub description: String,
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_mcp_timeout_seconds")]
    pub timeout_seconds: u64,
    pub transport: AgentMcpTransport,
}

/// A Maple-curated integration that can be discovered on this device.
///
/// Integration discovery is intentionally separate from MCP configuration:
/// an integration may be installed without being enabled, and device-local
/// launch details must not leak into the account's roaming configuration.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentIntegration {
    pub id: String,
    pub name: String,
    pub description: String,
    pub availability: AgentIntegrationAvailability,
    /// The backend selected for newly-created tasks. This is `None` until the
    /// integration has been set up or enabled at least once.
    pub backend: Option<AgentIntegrationBackend>,
    /// Version of the implementation built into Maple, when one exists.
    pub version: Option<String>,
    /// Host-process permissions needed by the built-in implementation.
    pub permissions: Option<AgentIntegrationPermissions>,
    /// Whether a setup action would still do something. It is false once the
    /// only thing left is something Maple cannot perform, such as restarting
    /// the desktop session, so the interface does not offer a button that
    /// repeats work the user already did.
    pub setup_available: bool,
    /// Settings switch: external agents require this gate plus a per-task
    /// selection. For CUA this remains the default for newly created tasks.
    pub enabled_for_new_tasks: bool,
    pub detail: Option<String>,
}

/// The implementation behind a curated integration. Only Maple's own
/// embedded backend remains; tasks saved with the retired standalone driver
/// read as having no backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentIntegrationBackend {
    Embedded,
}

/// One host-process permission that a built-in integration needs.
///
/// The set of requirements is platform-shaped: macOS needs two TCC grants that
/// can be read before use, while portal-based desktops grant capability per
/// session at first use and therefore require none up front. Callers must not
/// re-derive that per-platform knowledge; ask [`AgentIntegrationPermissions`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentIntegrationPermissionKind {
    Accessibility,
    ScreenRecording,
    /// A compositor helper the desktop cannot work without. GNOME advertises
    /// none of the Wayland protocols that expose window geometry or screen
    /// capture to an ordinary client, so both go through a Shell extension.
    DesktopHelper,
}

impl AgentIntegrationPermissionKind {
    /// The name the operating system itself uses for this permission.
    pub fn label(self) -> &'static str {
        match self {
            Self::Accessibility => "Accessibility",
            Self::ScreenRecording => "Screen Recording",
            Self::DesktopHelper => "GNOME helper extension",
        }
    }

    /// What the user has to do while an operating-system settings window is
    /// open, or `None` when the remedy is not an external window.
    ///
    /// A requirement whose state changes as the user works through it, such as
    /// a compositor helper that is installed and then needs a session restart,
    /// deliberately has no answer here. Its remedy is written once, on the
    /// integration itself, so a second copy cannot describe the wrong step.
    pub fn guidance(self) -> Option<&'static str> {
        match self {
            Self::Accessibility | Self::ScreenRecording => Some(
                "Grant Maple this access in System Settings, then fully quit and reopen Maple.",
            ),
            Self::DesktopHelper => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentIntegrationPermission {
    pub kind: AgentIntegrationPermissionKind,
    pub granted: bool,
}

/// Every host-process permission a built-in integration needs, with its
/// current grant state.
///
/// An empty requirement list means the platform needs no pre-flight grant, so
/// [`AgentIntegrationPermissions::ready`] is true. That is the single place
/// where "may this integration run" is decided.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentIntegrationPermissions {
    pub required: Vec<AgentIntegrationPermission>,
}

impl AgentIntegrationPermissions {
    /// No pre-flight grant is required on this platform.
    pub fn none_required() -> Self {
        Self::default()
    }

    pub fn with(mut self, kind: AgentIntegrationPermissionKind, granted: bool) -> Self {
        self.required
            .push(AgentIntegrationPermission { kind, granted });
        self
    }

    /// Whether every required permission has been granted.
    pub fn ready(&self) -> bool {
        self.required.iter().all(|permission| permission.granted)
    }

    /// The first permission still to be granted, in the order the platform
    /// wants the user to grant them. Both the setup prompt and the settings
    /// pane that Maple opens are derived from this one answer.
    pub fn first_missing(&self) -> Option<AgentIntegrationPermissionKind> {
        self.required
            .iter()
            .find(|permission| !permission.granted)
            .map(|permission| permission.kind)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentIntegrationAvailability {
    NotDetected,
    SetupRequired,
    Available,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSetIntegrationEnabledRequest {
    pub id: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSetupIntegrationRequest {
    pub id: String,
}

/// One switch of Settings → Tools: whether the account's tasks on this
/// host offer the model a tool.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentToolSwitch {
    /// The tool's name, `shell` for the task's shell tool (`bash`, or
    /// `powershell` on Windows without Git Bash), or `web` for both
    /// `web_search` and `open_url`.
    pub id: String,
    pub enabled: bool,
    pub enabled_by_default: bool,
    /// False when this host cannot offer the tool: `python` in a build
    /// without its bundled CPython.
    pub available: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSetToolEnabledRequest {
    pub id: String,
    pub enabled: bool,
}

pub(super) fn default_mcp_timeout_seconds() -> u64 {
    DEFAULT_MCP_TIMEOUT_SECONDS
}

/// A skill-derived slash command the composer can offer.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSlashCommand {
    pub name: String,
    pub description: String,
    pub input_hint: Option<String>,
}

/// One answer choice, mirroring codex's request_user_input option.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentQuestionOption {
    pub label: String,
    pub description: String,
}

/// One question in a request_user_input call: one to three related
/// questions ride a single call and are answered together. The client adds
/// a free-form "Other" answer next to these options.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentQuestion {
    pub multi_select: bool,
    pub id: String,
    pub header: String,
    pub question: String,
    pub options: Vec<AgentQuestionOption>,
    /// Set when the question asks to let a tool call run.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission: Option<AgentPermissionPrompt>,
}

/// What a task may do without asking. Saved tasks from before modes existed
/// have none, and keep the access they always had.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AgentPermissionMode {
    /// Reads, builds and tests run; anything else is asked about.
    ReadOnly,
    /// Everything runs but what looks dangerous, which is asked about.
    #[default]
    Auto,
    /// Everything runs.
    FullAccess,
}

impl AgentPermissionMode {
    /// The value saved on a task.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ReadOnly => "readOnly",
            Self::Auto => "auto",
            Self::FullAccess => "fullAccess",
        }
    }

    /// The mode saved on a task. A task from before modes existed has none
    /// and keeps its full access; a value this build does not know is Auto.
    pub fn from_saved(saved: Option<&str>) -> Self {
        match saved {
            None | Some("fullAccess") => Self::FullAccess,
            Some("readOnly") => Self::ReadOnly,
            Some(_) => Self::Auto,
        }
    }
}

/// A tool call waiting for the user's approval.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentPermissionPrompt {
    pub reason: AgentPermissionReason,
    pub tool: String,
    /// The command, path or arguments, as much as the card shows.
    pub action: String,
    /// The model's id for the call, which its transcript row carries as
    /// `AgentTimelineItem::call_id`. A host from before this field sends
    /// none, and the request then marks no row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
    /// The parent transcript row and the name of the child asking about its own call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub subagent: Option<AgentSubagentPermission>,
    /// The mode the call was judged in, the one the card says asked; the
    /// task's mode may change while the request waits. None from a host
    /// from before this field, and for a mode this build does not know.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "known_permission_mode"
    )]
    pub mode: Option<AgentPermissionMode>,
}

/// A mode a newer host names, or anything else this build cannot read as
/// one, must not cost this build the whole request.
fn known_permission_mode<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<AgentPermissionMode>, D::Error> {
    let mode = Option::<serde_json::Value>::deserialize(deserializer)?;
    Ok(match mode.as_ref().and_then(serde_json::Value::as_str) {
        Some("readOnly") => Some(AgentPermissionMode::ReadOnly),
        Some("auto") => Some(AgentPermissionMode::Auto),
        Some("fullAccess") => Some(AgentPermissionMode::FullAccess),
        _ => None,
    })
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSubagentPermission {
    /// The live transcript row for the subagent's current turn.
    pub row: AgentLiveRowIdentity,
    /// The stored tool row for the parent call, when available.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub persisted: Option<AgentPersistedRowIdentity>,
    /// Display name with its agent ID, such as "Maple (maple-1)".
    pub name: String,
}

/// Why a tool call needs the user. The interface words it in its language.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AgentPermissionReason {
    Secrets,
    SecretsLeaving,
    SendsOut,
    RemoteCode,
    RewritesHistory,
    DiscardsWork,
    DisablesSafeguards,
    Destructive,
    ChangesProject,
    ChangesOutsideProject,
    /// The classifier answered, but not clearly enough to run it.
    Uncertain,
    /// No classifier answered.
    Unavailable,
    /// The call is too long to show a classifier.
    TooLong,
}

impl AgentPermissionReason {
    /// The reason for interfaces with no wording of their own.
    pub(crate) fn description(self) -> &'static str {
        match self {
            Self::Secrets => "This reads secrets or credentials.",
            Self::SecretsLeaving => "This could send secrets off this computer.",
            Self::SendsOut => "This sends or publishes something outside this computer.",
            Self::RemoteCode => "This runs code from the network.",
            Self::RewritesHistory => "This rewrites shared version-control history.",
            Self::DiscardsWork => "This throws away uncommitted work.",
            Self::DisablesSafeguards => "This turns off a safety check.",
            Self::Destructive => "This could destroy data that can't be recovered.",
            Self::ChangesProject => "This changes files in the project.",
            Self::ChangesOutsideProject => "This changes something outside the project.",
            Self::Uncertain => "Maple isn't sure this is safe to run.",
            Self::Unavailable => "Maple couldn't check this action.",
            Self::TooLong => "This action is too long for Maple to check.",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentMcpConnectionError {
    pub name: String,
    pub error: String,
}

pub(super) const TTS_MODEL: &str = "voxtral-tts";
pub(super) const TRANSCRIPTION_MODEL: &str = "whisper-large-v3";

/// Voice endpoints the signed-in account can use.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioCapabilities {
    pub transcription: bool,
    pub speech: bool,
}

/// A user-facing message for a failed audio response, or `None` on success.
pub(super) fn audio_error_message(response: &crate::maple_api::AudioResponse) -> Option<String> {
    if (200..300).contains(&response.status) {
        return None;
    }
    if matches!(response.status, 402 | 403) {
        return Some("Voice features need a Pro, Max, or Team plan".to_string());
    }
    Some(match audio_error_detail(&response.body) {
        Some(detail) => format!("Voice request failed: {detail}"),
        None => format!("Voice request failed with HTTP {}", response.status),
    })
}

/// The WAV bytes of a 2xx text-to-speech body. The SDK reports the
/// encrypted envelope's `application/json` content type even after it
/// decrypts the body, so the bytes decide: a WAV header is audio, JSON is
/// a provider error (or a JSON-wrapped base64 clip).
pub(super) fn speech_audio_from_body(body: Vec<u8>) -> Result<Vec<u8>, String> {
    if body.is_empty() {
        return Err("Text-to-speech returned an empty audio file".to_string());
    }
    if body.starts_with(b"RIFF") {
        return Ok(body);
    }
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&body) else {
        // Not WAV and not JSON: some other audio container. Let the
        // decoder decide.
        return Ok(body);
    };
    if let Some(detail) = audio_error_detail(&body) {
        return Err(format!(
            "Text-to-speech provider returned an error: {detail}"
        ));
    }
    if let Some(audio) = find_base64_audio(&value) {
        return Ok(audio);
    }
    let keys = match &value {
        serde_json::Value::Object(map) => map.keys().cloned().collect::<Vec<_>>().join(", "),
        other => format!("{} value", json_type_name(other)),
    };
    log::warn!("text-to-speech JSON body carried no audio; top-level: {keys}");
    Err("Text-to-speech provider returned an error response".to_string())
}

pub(super) fn json_type_name(value: &serde_json::Value) -> &'static str {
    match value {
        serde_json::Value::Null => "null",
        serde_json::Value::Bool(_) => "boolean",
        serde_json::Value::Number(_) => "number",
        serde_json::Value::String(_) => "string",
        serde_json::Value::Array(_) => "array",
        serde_json::Value::Object(_) => "object",
    }
}

/// The first string anywhere in `value` that base64-decodes to audio.
/// Strings shorter than a WAV header cannot be a clip.
pub(super) fn find_base64_audio(value: &serde_json::Value) -> Option<Vec<u8>> {
    use base64::Engine;
    use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};

    match value {
        serde_json::Value::String(text) if text.len() >= 64 => {
            let text = text.trim();
            [STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD]
                .iter()
                .find_map(|engine| engine.decode(text).ok())
                .filter(|decoded| looks_like_audio(decoded))
        }
        serde_json::Value::Array(items) => items.iter().find_map(find_base64_audio),
        serde_json::Value::Object(map) => map.values().find_map(find_base64_audio),
        _ => None,
    }
}

/// WAV, or another container `rodio` may decode; anything but obvious
/// text.
pub(super) fn looks_like_audio(bytes: &[u8]) -> bool {
    bytes.len() >= 64
        && (bytes.starts_with(b"RIFF")
            || bytes.starts_with(b"fLaC")
            || bytes.starts_with(b"OggS")
            || bytes.starts_with(b"ID3")
            || bytes.starts_with(&[0xFF, 0xFB])
            || bytes.starts_with(&[0xFF, 0xF3])
            || (bytes.len() > 12 && &bytes[4..8] == b"ftyp"))
}

/// The `message`, `detail`, or `error` text of a JSON error body.
pub(super) fn audio_error_detail(body: &[u8]) -> Option<String> {
    let value: serde_json::Value = serde_json::from_slice(body).ok()?;
    ["message", "detail", "error"]
        .iter()
        .find_map(|key| {
            let field = value.get(key)?;
            field
                .as_str()
                .map(str::to_string)
                .or_else(|| field.get("message")?.as_str().map(str::to_string))
        })
        .map(|detail| detail.split_whitespace().collect::<Vec<_>>().join(" "))
        .filter(|detail| !detail.is_empty())
}

/// The selection domain is separate from the user-controlled MCP name.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentSessionIntegrationKind {
    #[default]
    Mcp,
    ExternalAgent,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSessionMcpServer {
    pub name: String,
    pub kind: AgentSessionIntegrationKind,
    pub display_name: String,
    pub description: String,
    pub transport: String,
    pub enabled: bool,
    pub available: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSetSessionMcpServerRequest {
    pub session_id: String,
    #[serde(default)]
    pub kind: AgentSessionIntegrationKind,
    pub name: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentStartRequest {
    pub project_root: Option<String>,
    pub model: Option<String>,
}

/// A task currently compacting its conversation history, either automatically
/// inside an active chat run (`run_id: Some(...)`) or via manual `/compact`
/// (`run_id: None`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentCompactingActivity {
    pub session_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentRuntimeStatus {
    pub running: bool,
    pub project_root: Option<String>,
    pub model: Option<String>,
    pub active_runs: HashMap<String, String>,
    /// Tasks currently compacting (manual `/compact` or mid-run auto-compaction).
    /// Additive optional field so older wire v7 peers ignore it cleanly.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub compacting_sessions: Vec<AgentCompactingActivity>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecentProjectRoot {
    pub path: String,
    pub name: String,
    pub last_used_ms: u128,
    /// Computed by the owning computer, never inferred from a remote path.
    #[serde(default)]
    pub is_default_workspace: bool,
    /// Revision of this computer's display name, including an explicit reset.
    #[serde(default)]
    pub name_revision: u64,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentCreateSessionRequest {
    pub project_root: Option<String>,
    pub title: Option<String>,
    pub model: Option<String>,
    #[serde(default)]
    pub context_limit: Option<usize>,
    pub mcp_server_names: Option<Vec<String>>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSendMessageRequest {
    pub session_id: String,
    pub text: String,
    pub model: Option<String>,
    #[serde(default)]
    pub context_limit: Option<usize>,
    #[serde(default)]
    pub vision_capable: bool,
    #[serde(default)]
    pub steer: bool,
    #[serde(default)]
    pub queue_id: Option<String>,
    #[serde(default)]
    pub attachments: Vec<String>,
    /// Optional settings precondition checked atomically against the task's
    /// live `TaskGate` at admission (and rechecked across `Plan::Wait`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expected_settings: Option<SettingsPrecondition>,
    /// Explicit desktop action intent, replacing the overloaded `(steer,
    /// queue_id)` pair. When omitted, the runtime interprets legacy `(steer,
    /// queue_id)` fields consistently.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action: Option<MessageAction>,
}

/// Configuration version a consequential action expects to hold when admitted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SettingsPrecondition {
    pub incarnation: String,
    pub revision: u64,
    pub permission_mode: AgentPermissionMode,
}

/// Explicit action carried by a desktop send request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
pub enum MessageAction {
    Send,
    Enqueue,
    Steer {
        #[serde(rename = "runId", default, skip_serializing_if = "Option::is_none")]
        run_id: Option<String>,
    },
    EditQueued {
        #[serde(rename = "queueId")]
        queue_id: String,
    },
    SteerQueued {
        #[serde(rename = "queueId")]
        queue_id: String,
        #[serde(rename = "runId", default, skip_serializing_if = "Option::is_none")]
        run_id: Option<String>,
    },
}

/// How the host admitted a desktop message action.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SendDisposition {
    Started,
    Queued,
    Steered,
    UpdatedQueued,
}

/// Why the host refused to admit a guarded send without starting or queueing it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SendRejectionReason {
    SettingsMismatch,
    IncarnationMismatch,
}

/// Typed host admission reply for `send_message`, persisted natively in
/// `send_receipts`. Deserializes both the tagged object form and the legacy
/// bare run-ID JSON string so existing mock hosts and older receipts decode
/// through the exact same path.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "status", rename_all = "camelCase")]
pub enum AgentSendDecision {
    Admitted {
        #[serde(rename = "runId")]
        run_id: String,
        disposition: SendDisposition,
        #[serde(rename = "queueId", default, skip_serializing_if = "Option::is_none")]
        queue_id: Option<String>,
    },
    Rejected {
        reason: SendRejectionReason,
        current: TaskSettingsSnapshot,
    },
}

impl AgentSendDecision {
    pub fn admitted_run_id(&self) -> Option<&str> {
        match self {
            Self::Admitted { run_id, .. } => Some(run_id.as_str()),
            Self::Rejected { .. } => None,
        }
    }
}

impl<'de> Deserialize<'de> for AgentSendDecision {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(untagged)]
        enum WireDecision {
            LegacyRunId(String),
            Tagged(TaggedDecision),
        }

        #[derive(Deserialize)]
        #[serde(tag = "status", rename_all = "camelCase")]
        enum TaggedDecision {
            Admitted {
                #[serde(rename = "runId")]
                run_id: String,
                disposition: SendDisposition,
                #[serde(rename = "queueId", default)]
                queue_id: Option<String>,
            },
            Rejected {
                reason: SendRejectionReason,
                current: TaskSettingsSnapshot,
            },
        }

        match WireDecision::deserialize(deserializer)? {
            WireDecision::LegacyRunId(run_id) => Ok(Self::Admitted {
                run_id,
                disposition: SendDisposition::Started,
                queue_id: None,
            }),
            WireDecision::Tagged(TaggedDecision::Admitted {
                run_id,
                disposition,
                queue_id,
            }) => Ok(Self::Admitted {
                run_id,
                disposition,
                queue_id,
            }),
            WireDecision::Tagged(TaggedDecision::Rejected { reason, current }) => {
                Ok(Self::Rejected { reason, current })
            }
        }
    }
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentRenameSessionRequest {
    pub session_id: String,
    pub title: String,
}

/// Maple's answer to an external agent's approval request: accepted at
/// once, or cancelled once the agent or its turn has ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AgentPermissionDecision {
    AllowOnce,
    Cancel,
}

/// Which surface owns a run: Maple Desktop, or a calling surface such as
/// ACP that keeps its own run handle, cancellation scope and live timeline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AgentRunSurface {
    Desktop,
    CallingSurface,
}

/// A task's legacy web flag, which controllers on older builds still set.
/// Tools no longer follow it.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSetSessionWebRequest {
    pub session_id: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSetSessionPermissionModeRequest {
    pub session_id: String,
    pub mode: AgentPermissionMode,
}

/// The configuration values covered by a task's settings revision.
/// Additional task settings (`model`, `thinking_level`, `session_mcp`, etc.)
/// extend this struct while riding the same Strict CAS and conditional
/// retirement protocol.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskSettingsValues {
    pub permission_mode: AgentPermissionMode,
}

/// Authoritative host snapshot of a task's configuration resource.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskSettingsSnapshot {
    pub incarnation: String,
    pub revision: u64,
    pub settings: TaskSettingsValues,
}

/// Partial update to a task's configuration resource under Strict CAS.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskSettingsPatch {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub permission_mode: Option<AgentPermissionMode>,
}

impl TaskSettingsPatch {
    pub fn permission_mode(mode: AgentPermissionMode) -> Self {
        Self {
            permission_mode: Some(mode),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.permission_mode.is_none()
    }
}

/// Strict optimistic-concurrency update for a task's configuration resource.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentUpdateTaskSettingsRequest {
    pub session_id: String,
    pub expected_incarnation: String,
    pub base_revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
    pub patch: TaskSettingsPatch,
}

/// Conditional revision retirement for an uncertain (timed-out or
/// disconnected) task settings update.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentResolveTaskSettingsRequest {
    pub session_id: String,
    pub expected_incarnation: String,
    pub lost_base_revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub operation_id: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TaskSettingsRejectionReason {
    RevisionConflict,
    IncarnationMismatch,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum AgentUpdateTaskSettingsResult {
    Applied {
        snapshot: TaskSettingsSnapshot,
        session: AgentSessionSummary,
    },
    Conflict {
        reason: TaskSettingsRejectionReason,
        current: TaskSettingsSnapshot,
        session: AgentSessionSummary,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentResolveTaskSettingsResult {
    pub snapshot: TaskSettingsSnapshot,
    pub session: AgentSessionSummary,
    /// True when the host matched `(expected_incarnation, lost_base_revision)`
    /// and advanced `revision += 1` without changing settings so a delayed
    /// write for `lost_base_revision` fails Strict CAS.
    pub retired: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentQueuedMessage {
    pub queue_id: String,
    pub message_id: String,
    pub session_id: String,
    pub text: String,
    pub attachments: Vec<AgentAttachment>,
    pub created_ms: u128,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentDesktopQueueSnapshot {
    pub revision: u64,
    pub items: Vec<AgentQueuedMessage>,
}

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentQueueControlRequest {
    pub session_id: String,
    pub queue_id: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AgentRunTerminal {
    Completed,
    Cancelled,
    Failed,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentRunUsage {
    pub(crate) input_tokens: u64,
    pub(crate) output_tokens: u64,
    pub(crate) total_tokens: u64,
    pub(crate) cached_read_tokens: u64,
    pub(crate) cached_write_tokens: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AgentRunEvent {
    SessionUpdated(AgentSessionSummary),
    Started,
    TimelineItem(AgentTimelineItem),
    SetupWarning(String),
    /// An external agent started working for the task. `id` is its row
    /// ID, which the two events below repeat.
    SubagentStarted {
        id: String,
        task: String,
        /// The agent runs in the background; its result is delivered to
        /// the task when it ends.
        background: bool,
        /// The external agent this row stands for; the user can stop it
        /// from its row.
        external: Option<ExternalAgentRef>,
    },
    /// The subagent called a tool. Only the latest one is shown.
    SubagentActivity {
        id: String,
        tool: String,
    },
    SubagentFinished {
        id: String,
    },
    /// Pi began summarizing the task's history to make room in the context.
    Compacting,
    /// The summary replaced the history it covers; `HistoryReplaced`
    /// follows.
    Compacted,
    /// The task's stored history changed under the rows shown so far: a
    /// compaction, or failed attempts that Pi retried. Reload it.
    HistoryReplaced,
    Error(AgentTimelineItem),
    Finished(AgentRunTerminal),
    QueueChanged(AgentDesktopQueueSnapshot),
    QueuePromoted {
        snapshot: AgentDesktopQueueSnapshot,
        queue_id: String,
        item: AgentTimelineItem,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AgentServiceEvent {
    /// Content-free invalidation for this computer's optional API service.
    /// The application fetches its local host snapshot; never sent remotely.
    LocalApiChanged,
    /// Local store initialization, locking or maintenance changed. Never remote.
    StoreStateChanged {
        state: crate::store::StoreState,
    },
    /// Fixed, content-free status for the connected host's unsaved changes.
    /// It never marks the database as damaged or acknowledges a saved row.
    PersistenceFailureChanged {
        status: crate::store::PersistenceStatus,
    },
    /// A derived timeline epoch changed independently of an active run.
    HistoryReplaced {
        user_id: String,
        session_id: String,
        rows_epoch: i64,
    },
    /// Profile sign-in changed in the authoritative host.
    AccountChanged(Option<String>),
    /// Temporary loss of the frontend connection; the host may still be running.
    HostReconnecting,
    /// A new connection is subscribed. Reload authoritative snapshots before sending.
    HostReconnected,
    /// Automatic recovery ended; reopening is required. No commands were replayed.
    HostDisconnected,
    /// Remote authorization/protocol ended; reconnecting cannot repair it.
    RemoteAccessEnded(String),
    RuntimeStatus(AgentRuntimeStatus),
    /// The owning daemon committed project display metadata for this account.
    /// Each entry is a changed-root delta, never a replacement project catalog.
    ProjectsChanged {
        user_id: String,
        roots: Vec<RecentProjectRoot>,
    },
    /// A committed hide/archive invalidates this owner's paged membership on
    /// every attached client, including its separately pinned default workspace.
    ProjectRemoved {
        user_id: String,
        project_root: String,
    },
    /// The agent asked the user one or more related questions (ask_user
    /// tool); every question in the batch is answered in one card.
    Question {
        session_id: String,
        request_id: String,
        questions: Vec<AgentQuestion>,
    },
    QuestionResolved {
        request_id: String,
    },
    ThinkingChanged {
        session_id: String,
        state: AgentThinkingState,
    },
    SessionCreated(AgentSessionSummary),
    SessionUpdated {
        session_id: String,
        run_id: Option<String>,
        session: AgentSessionSummary,
    },
    TimelineItem {
        session_id: String,
        run_id: Option<String>,
        item: AgentTimelineItem,
    },
    Run {
        session_id: String,
        run_id: String,
        event: AgentRunEvent,
    },
    /// Streamed answer to a `/btw` side question. The question and the
    /// answer are never stored in the session.
    SideQuestion {
        session_id: String,
        request_id: String,
        event: SideQuestionEvent,
    },
}

/// One external agent that is still working for a task. A caller that
/// opens the task after the run ended reads these to rebuild its live view.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSubagent {
    /// Row ID of the agent, shared by every event about it.
    pub id: String,
    pub task: String,
    /// It works in the background; the task collects the result later.
    pub background: bool,
    /// How long it has worked, which survives a caller restart better
    /// than a start time from another clock.
    pub elapsed_ms: u64,
    /// The tool it called most recently.
    pub activity: Option<String>,
    /// Which external agent (Codex, Claude Code) this row stands for.
    pub external: Option<ExternalAgentRef>,
}

/// Which external agent a subagent row stands for.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalAgentRef {
    pub provider: String,
    pub agent_id: String,
    /// The model name shown for a Maple subagent, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
}

/// Where a tool result carries an external agent's activity.
pub const EXTERNAL_AGENT_ACTIVITY_KEY: &str = "mapleExternalAgent";

/// What one external agent has done, bounded so it fits a transcript row
/// and a persisted notice.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ExternalAgentActivity {
    pub provider: String,
    pub agent_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thread_id: Option<String>,
    /// The model the agent ran with, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The reasoning effort the agent ran with, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub effort: Option<String>,
    /// `running`, `waiting` (on its caller's answer), `completed`,
    /// `failed`, `cancelled`, or `idle`.
    pub status: String,
    /// The agent's messages in the current turn.
    pub text: String,
    #[serde(default)]
    pub commands: Vec<ActivityCommand>,
    #[serde(default)]
    pub file_changes: Vec<ActivityFileChange>,
    #[serde(default)]
    pub todos: Vec<ActivityTodo>,
    /// Counts of non-command inspection tools used (e.g. `read`, `search`,
    /// `fetch`), so callers can see work that didn't invoke a shell command.
    #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
    pub tool_counts: std::collections::BTreeMap<String, u32>,
    #[serde(default)]
    pub turns: u32,
    #[serde(default)]
    pub elapsed_ms: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// What the agent is waiting on the user for, while it waits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pending_permission: Option<String>,
    /// Questions the agent asked that wait for its caller's answer.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub questions: Vec<ActivityQuestion>,
    /// Model-facing refusals in this turn, also kept for older viewers.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub declined: Vec<String>,
    /// Refusals in this turn for the viewer to format in its language.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[serde(deserialize_with = "ExternalAgentActivity::deserialize_refusals")]
    pub refusals: Vec<ActivityRefusal>,
}

impl ExternalAgentActivity {
    fn deserialize_refusals<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<ActivityRefusal>, D::Error> {
        let value = Value::deserialize(deserializer)?;
        Ok(serde_json::from_value(value).unwrap_or_default())
    }
}

/// An action the external agent was not allowed to take.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityRefusal {
    pub action: String,
    pub kind: ActivityRefusalKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum ActivityRefusalKind {
    Declined,
    NoInterface,
    ModeChange,
}

/// A question an agent asked, as its caller answers it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityQuestion {
    pub id: String,
    pub question: String,
    /// The labels of its options; any answer is taken when there are none.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub options: Vec<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub multi_select: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityCommand {
    pub id: String,
    pub command: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<i64>,
    /// `running`, `completed`, or `failed`.
    pub status: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityFileChange {
    pub path: String,
    pub kind: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ActivityTodo {
    pub text: String,
    pub completed: bool,
}

/// One finished exchange of a `/btw` thread, replayed on a follow-up so
/// the model sees the earlier side questions and answers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SideQuestionTurn {
    pub question: String,
    pub answer: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum SideQuestionEvent {
    Chunk(String),
    Finished,
    Error(String),
}

/// Where a task sits on the ladder active, settled, archived. The
/// runtime owns this: it persists with the session, a run that starts on
/// a settled task makes it active again, and archived tasks keep their
/// history and stay listed so a UI can show them apart. Deleted is not
/// a state; a deleted task is gone.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum AgentTaskState {
    #[default]
    Active,
    Settled,
    Archived,
}

/// A summary from a host without modes describes a task with full access,
/// so full access is what no mode on the wire means, in both directions.
fn full_access() -> AgentPermissionMode {
    AgentPermissionMode::FullAccess
}

fn is_full_access(mode: &AgentPermissionMode) -> bool {
    *mode == AgentPermissionMode::FullAccess
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSessionSummary {
    pub id: String,
    pub title: String,
    pub project_root: String,
    pub created_ms: i64,
    pub updated_ms: i64,
    pub message_count: usize,
    pub model: Option<String>,
    /// Legacy: the task's own web flag, kept for peers on older builds. The
    /// web switch of Settings → Tools decides whether a task has
    /// `web_search` and `open_url`.
    pub web_enabled: bool,
    /// What the task may do without asking.
    #[serde(default = "full_access", skip_serializing_if = "is_full_access")]
    pub permission_mode: AgentPermissionMode,
    /// Where the task sits in the sidebar ladder.
    pub state: AgentTaskState,
    /// Created by an ACP client, such as an editor, not in the desktop app.
    pub acp: bool,
    /// The level the task last recorded, which goes with `model`. `None`
    /// before the task's first message, from a host that predates the
    /// field, and for a level this build does not know.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "known_thinking_level"
    )]
    pub thinking_level: Option<ThinkingLevel>,
    /// Authoritative task configuration revision (`0` before the first
    /// settings update). `None` from a host predating versioned task settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub config_revision: Option<u64>,
}

/// A level a newer host names must not cost this build the whole summary.
fn known_thinking_level<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> Result<Option<ThinkingLevel>, D::Error> {
    let level = Option::<String>::deserialize(deserializer)?;
    Ok(level.as_deref().and_then(ThinkingLevel::parse))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentSessionDetail {
    /// All live timeline updates through this revision are in the snapshot.
    #[serde(default)]
    pub timeline_revision: u64,
    pub session: AgentSessionSummary,
    pub timeline: Vec<AgentTimelineItem>,
    pub mcp_errors: Vec<AgentMcpConnectionError>,
    pub queue: AgentDesktopQueueSnapshot,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentTimelineItem {
    /// Presentation semantics; legacy and unknown labels retain raw text fallback.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[serde(deserialize_with = "AgentTimelineLabel::deserialize_optional")]
    pub label: Option<AgentTimelineLabel>,
    /// Durable occurrence identity; legacy `id` remains projector presentation data.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub persisted: Option<AgentPersistedRowIdentity>,
    /// Run-local identity retained on a commit event to reconcile its streamed row.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live: Option<AgentLiveRowIdentity>,
    /// Original serialized byte count when a bounded response includes a prefix.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub truncated: Option<usize>,
    /// Host-local update order; zero for persisted or locally constructed rows.
    #[serde(default)]
    pub revision: u64,
    pub id: String,
    /// For a tool row: the model's id for the call it shows, which a
    /// permission request about the call names. Rows stored before this
    /// field have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
    pub item_type: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub input: Option<Value>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub output: Option<Value>,
    pub created_ms: u128,
    pub merge: String,
}

/// Semantic presentation metadata, never model or tool protocol content.
/// An open kind preserves forward compatibility with newer hosts.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentTimelineLabel {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl AgentTimelineLabel {
    fn deserialize_optional<'de, D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<Self>, D::Error> {
        let value = Value::deserialize(deserializer)?;
        Ok(serde_json::from_value(value).ok())
    }

    /// Partial streaming updates may omit detail already supplied by this tool.
    /// A different semantic kind or tool identity must not inherit stale data.
    pub fn merge_from(&mut self, incoming: Self) {
        let detail =
            if self.kind == "tool" && incoming.kind == self.kind && incoming.name == self.name {
                incoming.detail.clone().or_else(|| self.detail.clone())
            } else {
                incoming.detail.clone()
            };
        *self = incoming;
        self.detail = detail;
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentPersistedRowIdentity {
    pub task_id: String,
    pub rows_epoch: i64,
    pub row_seq: i64,
    pub update_seq: i64,
}

/// What a rewind hands back: the text of the prompt the task was rewound
/// to, with the attachment listing and image hint taken off it. Empty when
/// the prompt was only attachments.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentRewound {
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentLiveRowIdentity {
    pub run_id: String,
    pub occurrence: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentRunMarker {
    pub run_id: String,
    pub epoch: u64,
    /// Background agents can repaint a task after its main run finishes.
    #[serde(default)]
    pub external_revision: u64,
}

/// A bounded copy of the active overlay. Committed history stays in paged reads.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentLivePage {
    pub marker: Option<AgentRunMarker>,
    /// `(timeline epoch, last source sequence)` also detects a whole intervening run.
    pub stored_marker: (i64, i64),
    pub timeline_revision: u64,
    pub items: Vec<AgentTimelineItem>,
    /// Some live rows were omitted or shortened. A lossless replay must retry later.
    pub has_more: bool,
    pub queue: AgentDesktopQueueSnapshot,
}

#[cfg(test)]
mod speech_body_tests {
    use super::speech_audio_from_body;

    #[test]
    fn wav_bytes_pass_through() {
        let wav = b"RIFF\x00\x00\x00\x00WAVE".to_vec();
        assert_eq!(speech_audio_from_body(wav.clone()).unwrap(), wav);
    }

    #[test]
    fn json_error_is_reported() {
        let body = br#"{"error":{"message":"voice not found"}}"#.to_vec();
        assert_eq!(
            speech_audio_from_body(body).unwrap_err(),
            "Text-to-speech provider returned an error: voice not found"
        );
    }

    #[test]
    fn json_wrapped_base64_is_decoded_wherever_it_sits() {
        use base64::Engine;
        let mut wav = b"RIFF\x00\x00\x00\x00WAVE".to_vec();
        wav.resize(128, 0);
        let encoded = base64::engine::general_purpose::STANDARD.encode(&wav);
        for body in [
            format!(r#"{{"audio":"{encoded}"}}"#),
            format!(r#"{{"result":{{"clip":{{"b64":"{encoded}"}}}},"id":"x"}}"#),
            format!(r#"[{{"data":"{encoded}"}}]"#),
        ] {
            assert_eq!(speech_audio_from_body(body.into_bytes()).unwrap(), wav);
        }
    }

    #[test]
    fn json_without_audio_is_an_error() {
        let body = br#"{"status":"ok","note":"short"}"#.to_vec();
        assert!(speech_audio_from_body(body).is_err());
    }

    #[test]
    fn empty_body_is_an_error() {
        assert!(speech_audio_from_body(Vec::new()).is_err());
    }
}

/// The selected model's supported levels and the task's actual Pi setting.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentThinkingState {
    pub levels: Vec<ThinkingLevel>,
    pub current: ThinkingLevel,
    /// The level the model runs at when nobody picked one, which reset
    /// returns to: the catalog's `default_effort`, else Medium clamped to
    /// the model. `None` from a host that predates it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recommended: Option<ThinkingLevel>,
}
