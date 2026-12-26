use pi_ai::ThinkingLevel;
use serde::{Deserialize, Serialize};
use serde_json::Value;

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
    pub fn description(self) -> &'static str {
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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum AgentRunTerminal {
    Completed,
    Cancelled,
    Failed,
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

/// Total usage of all replies in a Work run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentRunUsage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub total_tokens: u64,
    pub cached_read_tokens: u64,
    pub cached_write_tokens: u64,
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

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentLiveRowIdentity {
    pub run_id: String,
    pub occurrence: u64,
}
