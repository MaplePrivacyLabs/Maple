//! Constants used throughout the Responses API

/// The sliding window measures at most this many of a conversation's newest
/// countable uncovered history rows (non-replayed reasoning rows excluded).
pub const ACTIVE_WINDOW_ROWS: usize = 5_000;
/// Advisory row-count compaction trigger below `ACTIVE_WINDOW_ROWS` (80%) so
/// tiny-message conversations compact cleanly before sliding-window eviction.
pub const ACTIVE_WINDOW_TRIGGER_ROWS: usize = 4_000;
/// Upper bound on countable rows retained verbatim when compacting, ensuring
/// row-triggered compaction on tiny-message conversations still frees headroom.
pub const ACTIVE_WINDOW_KEEP_RECENT_ROWS: usize = 500;
/// Quantization step for fallback row trimming past `ACTIVE_WINDOW_ROWS`, so
/// fallback truncation preserves a stable KV prompt prefix across turns instead
/// of evicting one exchange per turn.
pub const ACTIVE_WINDOW_STEP_ROWS: usize = 500;

const _: () = {
    assert!(ACTIVE_WINDOW_TRIGGER_ROWS < ACTIVE_WINDOW_ROWS);
    assert!(ACTIVE_WINDOW_KEEP_RECENT_ROWS < ACTIVE_WINDOW_TRIGGER_ROWS);
    assert!(ACTIVE_WINDOW_STEP_ROWS > 0);
    assert!(ACTIVE_WINDOW_ROWS - ACTIVE_WINDOW_STEP_ROWS >= ACTIVE_WINDOW_TRIGGER_ROWS);
};
/// Stands in for source that left the sliding window.
pub const TRUNCATION_MARKER: &str = "[Previous messages truncated due to context limits]";

/// Channel buffer sizes
pub const STORAGE_CHANNEL_BUFFER: usize = 1024;
pub const CLIENT_CHANNEL_BUFFER: usize = 1024;

/// Response object types
pub const OBJECT_TYPE_RESPONSE: &str = "response";
pub const OBJECT_TYPE_RESPONSE_DELETED: &str = "response.deleted";
pub const OBJECT_TYPE_CONVERSATION: &str = "conversation";
pub const OBJECT_TYPE_CONVERSATION_DELETED: &str = "conversation.deleted";
pub const OBJECT_TYPE_CONVERSATION_PROJECT: &str = "conversation.project";
pub const OBJECT_TYPE_CONVERSATION_PROJECT_DELETED: &str = "conversation.project.deleted";
pub const OBJECT_TYPE_LIST: &str = "list";
pub const OBJECT_TYPE_LIST_DELETED: &str = "list.deleted";

/// Event types for SSE streaming
pub const EVENT_RESPONSE_CREATED: &str = "response.created";
pub const EVENT_RESPONSE_IN_PROGRESS: &str = "response.in_progress";
pub const EVENT_RESPONSE_OUTPUT_ITEM_ADDED: &str = "response.output_item.added";
pub const EVENT_RESPONSE_CONTENT_PART_ADDED: &str = "response.content_part.added";
pub const EVENT_RESPONSE_OUTPUT_TEXT_DELTA: &str = "response.output_text.delta";
pub const EVENT_RESPONSE_OUTPUT_TEXT_DONE: &str = "response.output_text.done";
pub const EVENT_RESPONSE_REASONING_TEXT_DELTA: &str = "response.reasoning_text.delta";
pub const EVENT_RESPONSE_REASONING_TEXT_DONE: &str = "response.reasoning_text.done";
pub const EVENT_RESPONSE_CONTENT_PART_DONE: &str = "response.content_part.done";
pub const EVENT_RESPONSE_OUTPUT_ITEM_DONE: &str = "response.output_item.done";
pub const EVENT_RESPONSE_COMPLETED: &str = "response.completed";
pub const EVENT_RESPONSE_CANCELLED: &str = "response.cancelled";
pub const EVENT_RESPONSE_FAILED: &str = "response.failed";

/// Error event data
pub const ERROR_DATA_ENCRYPTION_FAILED: &str = "encryption_failed";
pub const ERROR_DATA_SERIALIZATION_FAILED: &str = "serialization_failed";

/// Message statuses
pub const STATUS_IN_PROGRESS: &str = "in_progress";
pub const STATUS_COMPLETED: &str = "completed";
pub const STATUS_FAILED: &str = "failed";
pub const STATUS_INCOMPLETE: &str = "incomplete";
pub const STATUS_CANCELLED: &str = "cancelled";

/// Finish reasons
pub const FINISH_REASON_CANCELLED: &str = "cancelled";

/// Text format types
pub const TEXT_FORMAT_TYPE: &str = "text";

/// Truncation strategies
pub const TRUNCATION_DISABLED: &str = "disabled";

/// Tool choice strategies
pub const TOOL_CHOICE_AUTO: &str = "auto";

/// Output item types
pub const OUTPUT_TYPE_MESSAGE: &str = "message";

/// Content part types
pub const CONTENT_PART_TYPE_OUTPUT_TEXT: &str = "output_text";

/// Message roles
pub const ROLE_USER: &str = "user";
pub const ROLE_ASSISTANT: &str = "assistant";
pub const ROLE_SYSTEM: &str = "system";

/// Default pagination values
pub const DEFAULT_PAGINATION_LIMIT: i64 = 20;
pub const MAX_PAGINATION_LIMIT: i64 = 100;
pub const DEFAULT_PAGINATION_ORDER: &str = "desc";

/// Storage & request input bounds (H-15 / M-13)
pub const MAX_METADATA_BYTES: usize = 16 * 1024;
pub const MAX_METADATA_KEYS: usize = 32;
pub const MAX_INSTRUCTION_NAME_BYTES: usize = 512;
pub const MAX_PROJECT_NAME_BYTES: usize = 512;
pub const MAX_INSTRUCTION_PROMPT_BYTES: usize = 128 * 1024;
pub const MAX_RESPONSES_TOOLS_COUNT: usize = 32;
pub const MAX_RESPONSES_TOOLS_BYTES: usize = 256 * 1024;
pub const MAX_RESPONSES_INPUT_MESSAGES: usize = 64;
/// Maximum encrypted bytes materialized in one list page, enforced in SQL
/// before loading full ciphertext payloads (row 0 is always returned so cursor
/// pagination never stalls on an oversized legacy row).
pub const MAX_LIST_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
/// Instructions allow up to 100 personal rows of 128 KiB each (~13 MiB with
/// encryption overhead); keeping this budget at 16 MiB ensures compliant users
/// fetching a single `limit=100` page never receive a truncated page.
pub const MAX_INSTRUCTIONS_LIST_BYTES: usize = 16 * 1024 * 1024;
pub const MAX_CONVERSATION_ITEMS_LIST_BYTES: usize = 16 * 1024 * 1024;

/// Tool call defaults
pub const DEFAULT_TOOL_FUNCTION_NAME: &str = "function";

/// Tool-related event types
pub const EVENT_TOOL_CALL_CREATED: &str = "tool_call.created";
pub const EVENT_TOOL_OUTPUT_CREATED: &str = "tool_output.created";

/// Newly sampled summary progress; never includes summary content.
pub const EVENT_RESPONSE_COMPACTION_COMPACTING: &str = "response.compaction.compacting";
