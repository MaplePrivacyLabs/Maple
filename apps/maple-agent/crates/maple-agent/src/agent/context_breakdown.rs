//! What fills a task's model context, by category, for the composer's
//! context card. The parts are estimates: Pi's request estimator sizes
//! each as a request sends it, and the card scales them to the meter.
//!
//! A request is not the transcript. Maple's provider bounds the tool
//! images and resolves attachments, then pi-ai's Chat Completions
//! serializer pairs tool results with calls, sends their images in a
//! message of their own, replays reasoning only to the model that wrote
//! it, and rewrites what a server would reject. The rules
//! followed here cite where they come from, so a change there has a place
//! to land here.

use pi_ai::transcript::current_system_message;
use pi_ai::{
    AssistantContent, AssistantMessage, Content, Message, Model, UserMessage,
    estimate_message_tokens, estimate_text_tokens,
};
use pi_coding_agent::SessionMessage;
use pi_coding_agent::compaction::CompactionSettings;
use pi_coding_agent::messages::CustomMessage;

use super::AgentContextBreakdown;
use super::provider::{MAX_RETAINED_TOOL_RESULT_IMAGES, SUPERSEDED_IMAGE_MARKER};
use crate::store::{UNAVAILABLE_IMAGE_SOURCE, UNAVAILABLE_IMAGE_TEXT};

// What pi-ai's serializer (crates/pi-ai/src/openai.rs) sends in place of
// what it rewrites; `the_rewrites_counted_are_what_pi_ai_sends` checks
// each against a request it builds.
/// The fields a model's reasoning goes back to it in (pi-ai's `REASONING_FIELDS`).
const REASONING_FIELDS: [&str; 3] = ["reasoning_content", "reasoning", "reasoning_text"];
/// The result of a call the transcript holds none for (`repair_transcript`).
const NO_RESULT: &str = "No result provided";
/// Tool output that is only whitespace, without and with images (`convert_messages`).
const NO_TOOL_OUTPUT: &str = "(no tool output)";
const SEE_ATTACHED_IMAGE: &str = "(see attached image)";
/// The text of the user message tool results' images follow in (`images_message`).
const ATTACHED_TOOL_IMAGES: &str = "Attached image(s) from tool result:";
/// A run of images, for a model without image input (`downgrade_images`).
const USER_IMAGE_PLACEHOLDER: &str = "(image omitted: model does not support images)";
const TOOL_IMAGE_PLACEHOLDER: &str = "(tool image omitted: model does not support images)";

impl AgentContextBreakdown {
    /// Whether no category holds anything; `compact_at` and `window` are
    /// not categories.
    fn is_empty(&self) -> bool {
        [
            self.instructions,
            self.summary,
            self.messages,
            self.tool_results,
            self.images,
        ]
        .iter()
        .all(|part| *part == 0)
    }

    /// The breakdown of a loaded task: `messages`, its model context, on
    /// `model` with `compaction`, the session's compaction settings.
    /// `None` when the context holds nothing the model reads.
    pub(super) fn of_session(
        messages: &[SessionMessage],
        model: Option<&Model>,
        compaction: &CompactionSettings,
    ) -> Option<Self> {
        // A model without image input is sent a short note in place of images.
        let blind = model.is_some_and(|model| !model.supports_images());
        let image = if blind { 0 } else { image_tokens() };
        // Each request sends only the newest tool images; older ones go as a marker.
        let mut superseded = messages
            .iter()
            .map(|message| match message {
                SessionMessage::Llm(Message::ToolResult(result)) => image_count(&result.content),
                _ => 0,
            })
            .sum::<u64>()
            .saturating_sub(MAX_RETAINED_TOOL_RESULT_IMAGES as u64);
        // The transcript's system messages declare the prompt and the
        // tools, and later ones change them. A request sends what they add
        // up to, each tool once, so they count once, as that.
        let instructions = current_system_message(messages.iter().filter_map(model_message))
            .map_or(0, |system| {
                estimate_message_tokens(&Message::System(system))
            });
        let mut breakdown = Self {
            instructions,
            compact_at: compact_at(model, compaction),
            window: model.map_or(0, |model| model.context_window),
            ..Self::default()
        };
        let mut exchange = Exchange::default();
        for message in messages {
            match message {
                SessionMessage::Llm(Message::System(_)) => {}
                // Every request leaves out a failed or aborted reply, and
                // the calls it made.
                SessionMessage::Llm(Message::Assistant(reply)) if reply.is_failure() => {}
                SessionMessage::Llm(Message::Assistant(reply)) => {
                    breakdown.tool_results += exchange.close();
                    exchange
                        .owed
                        .extend(reply.tool_calls().map(|call| call.id.as_str()));
                    breakdown.messages += reply_tokens(reply, model);
                }
                SessionMessage::Llm(Message::ToolResult(result)) => {
                    // Maple bounds the images before pi-ai pairs results
                    // with calls, so a result pi-ai drops still holds its
                    // images' places among the newest.
                    let sent = Sent::of(
                        &result.content,
                        &mut superseded,
                        blind.then_some(TOOL_IMAGE_PLACEHOLDER),
                    );
                    if exchange.answers(&result.tool_call_id, &sent) {
                        breakdown.tool_results += sent.tool_text_tokens();
                        breakdown.images += sent.images * image;
                    }
                }
                // An extension's message is sent as the user's.
                SessionMessage::Llm(Message::User(UserMessage { content, .. }))
                | SessionMessage::Custom(CustomMessage { content, .. }) => {
                    breakdown.tool_results += exchange.close();
                    // Only tool images are ever superseded.
                    let sent = Sent::of(content, &mut 0, blind.then_some(USER_IMAGE_PLACEHOLDER));
                    breakdown.messages += sent.text_tokens();
                    breakdown.images += sent.images * image;
                }
                // A `!!` command never reaches the model.
                SessionMessage::BashExecution(_) if message.excluded_from_context() => {}
                SessionMessage::BashExecution(_) => {
                    breakdown.tool_results += exchange.close();
                    breakdown.tool_results += estimate_message_tokens(&message.to_llm());
                }
                SessionMessage::CompactionSummary(_) | SessionMessage::BranchSummary(_) => {
                    breakdown.tool_results += exchange.close();
                    breakdown.summary += estimate_message_tokens(&message.to_llm());
                }
            }
        }
        breakdown.tool_results += exchange.close();
        (!breakdown.is_empty()).then_some(breakdown)
    }
}

/// Where the session compacts itself, as Pi's threshold check decides it
/// for `model`: past its window less the reserve, while compaction is on.
fn compact_at(model: Option<&Model>, compaction: &CompactionSettings) -> Option<u64> {
    let model = model?;
    let settings = compaction.for_model(Some(model));
    (settings.enabled && model.context_window > 0)
        .then(|| model.context_window.saturating_sub(settings.reserve_tokens))
}

fn model_message(message: &SessionMessage) -> Option<&Message> {
    match message {
        SessionMessage::Llm(message) => Some(message),
        _ => None,
    }
}

/// A reply's calls and their results, as pi-ai repairs the transcript
/// (`repair_transcript`): the next reply or prompt answers the calls still
/// owed a result, and a result for a call not owed one is dropped.
#[derive(Default)]
struct Exchange<'a> {
    owed: Vec<&'a str>,
    /// Whether a result sent carries images, which tool messages cannot.
    images: bool,
}

impl Exchange<'_> {
    /// Whether the result `sent` for the call `id` is sent: only while the
    /// call is owed one, which it then is no longer.
    fn answers(&mut self, id: &str, sent: &Sent) -> bool {
        let Some(position) = self.owed.iter().position(|owed| *owed == id) else {
            return false;
        };
        self.owed.remove(position);
        self.images |= sent.images > 0;
        true
    }

    /// What a request sends as the exchange ends: a result for each call
    /// still owed one, which pi-ai answers for it, and, after the results
    /// that carry images, the user message the images follow in
    /// (`convert_messages`, `images_message`).
    fn close(&mut self) -> u64 {
        let calls = self.owed.len() as u64;
        self.owed.clear();
        let introduced = if std::mem::take(&mut self.images) {
            estimate_text_tokens(ATTACHED_TOOL_IMAGES)
        } else {
            0
        };
        calls * estimate_text_tokens(NO_RESULT) + introduced
    }
}

/// Pi's estimate of `reply` as a request to `model` sends it
/// (`convert_messages`): its text that is more than whitespace, its calls,
/// and its reasoning only to the model that wrote it, in a field the
/// serializer knows. A reply left with no text and no calls is not sent.
fn reply_tokens(reply: &AssistantMessage, model: Option<&Model>) -> u64 {
    let same_model = model.is_some_and(|model| {
        reply.provider == model.provider && reply.api == model.api && reply.model == model.id
    });
    let (mut text, mut calls, mut reasoning) = (0, 0, 0);
    let mut called = false;
    let mut field = None;
    for block in &reply.content {
        match block {
            AssistantContent::Text(part) if !part.text.trim().is_empty() => {
                text += part.text.chars().count();
            }
            AssistantContent::Thinking(thinking)
                if same_model && !thinking.redacted && !thinking.thinking.trim().is_empty() =>
            {
                reasoning += thinking.thinking.chars().count();
                field = field.or(thinking.thinking_signature.as_deref());
            }
            // As Pi's estimate counts a call (`estimate_message_tokens`).
            AssistantContent::ToolCall(call) => {
                called = true;
                calls += call.name.chars().count()
                    + serde_json::to_string(&call.arguments)
                        .unwrap_or_default()
                        .chars()
                        .count();
            }
            _ => {}
        }
    }
    if text == 0 && !called {
        return 0;
    }
    if !field.is_some_and(|field| REASONING_FIELDS.contains(&field)) {
        reasoning = 0;
    }
    tokens_for_chars(text + calls + reasoning)
}

/// A message's content as a request sends it: its text, in characters,
/// whether any of that is more than whitespace, and the images the model
/// reads.
#[derive(Default)]
struct Sent {
    chars: usize,
    printed: bool,
    images: u64,
}

impl Sent {
    /// `content`, the first `superseded` images of which go as Maple's
    /// marker, for a model that reads images unless a `placeholder`
    /// stands in for them.
    fn of(content: &[Content], superseded: &mut u64, placeholder: Option<&str>) -> Self {
        let mut sent = Self::default();
        // A run of images goes as one placeholder (`downgrade_images`).
        let mut after_placeholder = false;
        for block in content {
            let text = match block {
                Content::Text(text) => text.text.as_str(),
                // Maple's provider bounds the tool images first
                // (`bound_tool_result_images`), then sends a retired image
                // as a note (`Store::materialize_images`).
                Content::Image(_) if *superseded > 0 => {
                    *superseded -= 1;
                    SUPERSEDED_IMAGE_MARKER
                }
                Content::Image(image) if image.data == UNAVAILABLE_IMAGE_SOURCE => {
                    UNAVAILABLE_IMAGE_TEXT
                }
                Content::Image(_) => {
                    match placeholder {
                        None => sent.images += 1,
                        Some(placeholder) if !after_placeholder => sent.add(placeholder),
                        Some(_) => {}
                    }
                    after_placeholder = true;
                    continue;
                }
            };
            after_placeholder = placeholder == Some(text);
            sent.add(text);
        }
        sent
    }

    fn add(&mut self, text: &str) {
        self.chars += text.chars().count();
        self.printed |= !text.trim().is_empty();
    }

    fn text_tokens(&self) -> u64 {
        tokens_for_chars(self.chars)
    }

    /// The text of a tool result: output that is only whitespace goes as
    /// a note (`convert_messages`).
    fn tool_text_tokens(&self) -> u64 {
        match (self.printed, self.images > 0) {
            (true, _) => self.text_tokens(),
            (false, true) => estimate_text_tokens(SEE_ATTACHED_IMAGE),
            (false, false) => estimate_text_tokens(NO_TOOL_OUTPUT),
        }
    }
}

/// Pi's estimate of a message's `chars` characters: 3.5 a token, rounded
/// up once for the message (`tokens_for_chars` in `estimate_message_tokens`).
fn tokens_for_chars(chars: usize) -> u64 {
    (chars as u64 * 2).div_ceil(7)
}

/// What Pi's estimator charges for an image, whatever its size.
fn image_tokens() -> u64 {
    estimate_message_tokens(&Message::User(UserMessage {
        content: vec![Content::image(String::new(), String::new())],
        timestamp: 0,
    }))
}

fn image_count(content: &[Content]) -> u64 {
    content
        .iter()
        .filter(|block| matches!(block, Content::Image(_)))
        .count() as u64
}

#[cfg(test)]
mod tests {
    use pi_ai::openai::build_request_body;
    use pi_ai::{
        AssistantContent, AssistantMessage, Content, Context, InputModality, Message, Model,
        StopReason, StreamOptions, ThinkingContent, Tool, ToolResultMessage, UserMessage,
        estimate_message_tokens, estimate_text_tokens, estimate_tool_tokens,
    };
    use pi_coding_agent::SessionMessage;
    use pi_coding_agent::compaction::{
        CompactionModelOverride, CompactionSettings, should_compact,
    };
    use pi_coding_agent::messages::{
        BashExecutionMessage, BranchSummaryMessage, CompactionSummaryMessage, CustomMessage,
    };
    use serde_json::{Value, json};

    use super::{
        ATTACHED_TOOL_IMAGES, AgentContextBreakdown, NO_RESULT, NO_TOOL_OUTPUT, REASONING_FIELDS,
        SEE_ATTACHED_IMAGE, TOOL_IMAGE_PLACEHOLDER, USER_IMAGE_PLACEHOLDER,
    };
    use crate::agent::provider::{MAX_RETAINED_TOOL_RESULT_IMAGES, SUPERSEDED_IMAGE_MARKER};
    use crate::store::{UNAVAILABLE_IMAGE_SOURCE, UNAVAILABLE_IMAGE_TEXT};

    /// What Pi's request estimator charges for an image, whatever its size.
    const IMAGE: u64 = 1_372;

    /// A model that reads images.
    fn model(context_window: u64) -> Model {
        serde_json::from_value(json!({
            "id": "glm-5-3", "name": "GLM 5.3", "api": "openai-completions",
            "provider": "maple", "contextWindow": context_window, "maxTokens": 8_000,
            "input": ["text", "image"],
        }))
        .unwrap()
    }

    fn blind() -> Model {
        Model {
            input: vec![InputModality::Text],
            ..model(200_000)
        }
    }

    fn screenshot() -> Content {
        Content::image("iVBORw0KGgo=", "image/png")
    }

    fn text(text: &str) -> Content {
        Content::text(text)
    }

    /// A reply `model` wrote.
    fn written_by(model: &Model, content: Vec<AssistantContent>) -> AssistantMessage {
        let stop_reason = if content
            .iter()
            .any(|block| matches!(block, AssistantContent::ToolCall(_)))
        {
            StopReason::ToolUse
        } else {
            StopReason::Stop
        };
        AssistantMessage {
            content,
            stop_reason,
            ..AssistantMessage::empty(model)
        }
    }

    fn assistant(reply: AssistantMessage) -> SessionMessage {
        SessionMessage::Llm(Message::Assistant(reply))
    }

    fn reply(text: &str, stop_reason: StopReason) -> SessionMessage {
        assistant(AssistantMessage {
            stop_reason,
            ..written_by(&model(200_000), vec![AssistantContent::text(text)])
        })
    }

    /// Reasoning as a server streamed it, in `field`.
    fn reasoning(thinking: &str, field: Option<&str>) -> AssistantContent {
        AssistantContent::Thinking(ThinkingContent {
            thinking: thinking.into(),
            thinking_signature: field.map(Into::into),
            redacted: false,
        })
    }

    fn call(id: &str) -> AssistantContent {
        AssistantContent::tool_call(id, "read", json!({"path": "notes.txt"}))
    }

    /// The model's call `id`, which a result answers.
    fn calls(id: &str) -> SessionMessage {
        assistant(written_by(&model(200_000), vec![call(id)]))
    }

    fn system(message: serde_json::Value) -> SessionMessage {
        SessionMessage::Llm(Message::System(serde_json::from_value(message).unwrap()))
    }

    fn user(content: Vec<Content>) -> SessionMessage {
        SessionMessage::Llm(Message::User(UserMessage {
            content,
            timestamp: 3,
        }))
    }

    /// The result of the call `id`.
    fn tool_result(id: &str, content: Vec<Content>) -> SessionMessage {
        SessionMessage::Llm(Message::ToolResult(ToolResultMessage {
            tool_call_id: id.into(),
            tool_name: "read".into(),
            content,
            details: None,
            usage: None,
            is_error: false,
            timestamp: 5,
        }))
    }

    /// The user's `!ls`, or `!!ls`, which stays out of the model's context.
    fn shell(exclude_from_context: bool) -> SessionMessage {
        SessionMessage::BashExecution(BashExecutionMessage {
            command: "ls".into(),
            output: "main.rs".into(),
            exit_code: Some(0),
            cancelled: false,
            truncated: false,
            full_output_path: None,
            timestamp: 7,
            exclude_from_context,
        })
    }

    /// Pi's estimate of a message as the model reads it.
    fn estimate(message: &SessionMessage) -> u64 {
        estimate_message_tokens(&message.to_llm())
    }

    /// Pi's estimate of one message's text, `parts` together.
    fn text_estimate(parts: &[&str]) -> u64 {
        estimate_text_tokens(&parts.concat())
    }

    /// The breakdown of `messages` on `model`.
    fn parts(messages: &[SessionMessage], model: &Model) -> AgentContextBreakdown {
        AgentContextBreakdown::of_session(messages, Some(model), &CompactionSettings::default())
            .expect("the context holds something")
    }

    /// Pi's estimate of the line an exchange's tool images are sent under.
    fn introduced() -> u64 {
        estimate_text_tokens(ATTACHED_TOOL_IMAGES)
    }

    fn read_tool() -> Tool {
        Tool::new(
            "read",
            "Read a file",
            json!({"type": "object", "properties": {"path": {"type": "string"}}}),
        )
    }

    #[test]
    fn each_part_of_a_compacted_task_lands_in_its_category() {
        let glm = model(200_000);
        // A compaction projects the prompt it kept, then its summary.
        let prompt = system(json!({"content": "You are Maple.", "toolsAdded": [read_tool()]}));
        let summary = SessionMessage::CompactionSummary(CompactionSummaryMessage {
            summary: "Read main.rs and found the bug.".into(),
            tokens_before: 90_000,
            timestamp: 2,
        });
        let screenshot = user(vec![
            text("What does this show?"),
            Content::image("iVBORw0KGgo=", "image/png"),
        ]);
        let reply = assistant(written_by(
            &glm,
            vec![
                reasoning("Look at the file first.", Some("reasoning_content")),
                AssistantContent::text("Reading them."),
                call("shot"),
                call("main"),
            ],
        ));
        let image_result = tool_result(
            "shot",
            vec![
                text("Read image file [image/png]"),
                Content::image("iVBORw0KGgo=", "image/png"),
            ],
        );
        let text_result = tool_result("main", vec![text("fn main() {}")]);
        let notice = SessionMessage::Custom(CustomMessage {
            custom_type: "maple.notice".into(),
            content: vec![text("Switched to GLM 5.3.")],
            display: true,
            details: None,
            timestamp: 8,
        });
        let messages = [
            prompt.clone(),
            summary.clone(),
            screenshot,
            reply.clone(),
            image_result,
            text_result.clone(),
            shell(false),
            shell(true),
            notice,
        ];

        let breakdown = parts(&messages, &glm);
        assert_eq!(
            breakdown,
            AgentContextBreakdown {
                instructions: estimate(&prompt),
                // With the framing the model reads it in.
                summary: estimate(&summary),
                messages: estimate_text_tokens("What does this show?")
                    + estimate(&reply)
                    + estimate_text_tokens("Switched to GLM 5.3."),
                tool_results: estimate_text_tokens("Read image file [image/png]")
                    + estimate(&text_result)
                    + introduced()
                    + estimate(&shell(false)),
                images: 2 * IMAGE,
                compact_at: Some(200_000 - CompactionSettings::default().reserve_tokens),
                window: 200_000,
            }
        );
        assert!(breakdown.summary > estimate_text_tokens("Read main.rs and found the bug."));

        // A branch summary is a summary too.
        let branch = SessionMessage::BranchSummary(BranchSummaryMessage {
            summary: "Tried another fix.".into(),
            from_id: "entry".into(),
            timestamp: 9,
        });
        let branched = AgentContextBreakdown::of_session(
            std::slice::from_ref(&branch),
            None,
            &CompactionSettings::default(),
        )
        .unwrap();
        assert_eq!(
            branched,
            AgentContextBreakdown {
                summary: estimate(&branch),
                ..AgentContextBreakdown::default()
            }
        );
    }

    #[test]
    fn the_prompt_and_tools_count_once_as_the_transcript_replays_them() {
        let bash = Tool::new("bash", "Run a command", json!({"type": "object"}));
        let grep = Tool::new("grep", "Search files", json!({"type": "object"}));
        let messages = [
            system(json!({
                "content": "You are Maple.",
                "sections": {"rules": "Use read."},
                "toolsAdded": [read_tool(), bash],
            })),
            user(vec![text("Find the bug.")]),
            // A later declaration patches a section and swaps a tool.
            system(json!({
                "sections": {"rules": "Use grep."},
                "toolsAdded": [grep.clone()],
                "toolsRemoved": [{"name": "bash"}],
            })),
        ];
        let breakdown =
            AgentContextBreakdown::of_session(&messages, None, &CompactionSettings::default())
                .unwrap();
        assert_eq!(
            breakdown.instructions,
            estimate_text_tokens("You are Maple.\n\nUse grep.")
                + estimate_tool_tokens(&[read_tool(), grep])
        );
        assert_eq!(breakdown.messages, estimate_text_tokens("Find the bug."));
        assert_eq!(
            breakdown.compact_at, None,
            "without a model there is no window"
        );
        assert_eq!(breakdown.window, 0);
    }

    #[test]
    fn compaction_starts_past_the_window_less_the_sessions_reserve() {
        let messages = [user(vec![text("Hello")])];
        let at = |model: Option<&Model>, settings: &CompactionSettings| {
            AgentContextBreakdown::of_session(&messages, model, settings)
                .unwrap()
                .compact_at
        };
        let defaults = CompactionSettings::default();
        assert_eq!(
            at(Some(&model(200_000)), &defaults),
            Some(200_000 - defaults.reserve_tokens)
        );
        // A model's own reserve wins, as Pi resolves the session's settings.
        let mut tuned = defaults.clone();
        tuned.model_overrides.insert(
            "maple/glm-5-3".into(),
            CompactionModelOverride {
                reserve_tokens: Some(50_000),
                keep_recent_tokens: None,
            },
        );
        assert_eq!(at(Some(&model(200_000)), &tuned), Some(150_000));
        // Exactly where Pi's own check starts compacting.
        let resolved = tuned.for_model(Some(&model(200_000)));
        assert!(!should_compact(150_000, 200_000, &resolved));
        assert!(should_compact(150_001, 200_000, &resolved));
        // A window within the reserve compacts at any size, as Pi's check does.
        assert_eq!(at(Some(&model(10_000)), &defaults), Some(0));
        // Off, or with the window unknown, the task never compacts itself.
        let off = CompactionSettings {
            enabled: false,
            ..defaults.clone()
        };
        assert_eq!(at(Some(&model(200_000)), &off), None);
        assert_eq!(at(Some(&model(0)), &defaults), None);
        assert_eq!(at(None, &defaults), None);
    }

    #[test]
    fn a_context_with_nothing_the_model_reads_has_no_breakdown() {
        let settings = CompactionSettings::default();
        let model = model(200_000);
        assert_eq!(
            AgentContextBreakdown::of_session(&[], Some(&model), &settings),
            None
        );
        assert_eq!(
            AgentContextBreakdown::of_session(&[shell(true)], Some(&model), &settings),
            None
        );
    }

    #[test]
    fn only_the_newest_tool_images_are_sent_as_images() {
        let glm = model(200_000);
        let kept = MAX_RETAINED_TOOL_RESULT_IMAGES as u64;
        let shot = || vec![text("Took a screenshot"), screenshot()];
        // Two more than are kept: the oldest and the first of the pair go as markers.
        let mut messages = vec![
            user(vec![text("Like this"), screenshot()]),
            calls("first"),
            tool_result("first", shot()),
            calls("pair"),
            tool_result(
                "pair",
                vec![text("Took two screenshots"), screenshot(), screenshot()],
            ),
        ];
        for later in 1..kept {
            let id = format!("later-{later}");
            messages.extend([calls(&id), tool_result(&id, shot())]);
        }
        let calling = (kept + 1) * estimate(&calls("first"));
        let breakdown = parts(&messages, &glm);
        // The user's image is never superseded.
        assert_eq!(breakdown.images, (1 + kept) * IMAGE);
        // Each exchange that still sends an image sends it after its results.
        assert_eq!(
            breakdown.tool_results,
            text_estimate(&["Took a screenshot", SUPERSEDED_IMAGE_MARKER])
                + text_estimate(&["Took two screenshots", SUPERSEDED_IMAGE_MARKER])
                + (kept - 1) * estimate_text_tokens("Took a screenshot")
                + kept * introduced()
        );
        assert_eq!(
            breakdown.messages,
            estimate_text_tokens("Like this") + calling
        );

        // Maple bounds the images before pi-ai drops a result no call is
        // owed, so a newest one that is dropped still keeps its place: the
        // request carries one tool image fewer, and supersedes the pair.
        messages.push(tool_result("never-called", shot()));
        let dropped = parts(&messages, &glm);
        assert_eq!(dropped.images, kept * IMAGE);
        assert_eq!(
            dropped.tool_results,
            text_estimate(&["Took a screenshot", SUPERSEDED_IMAGE_MARKER])
                + text_estimate(&[
                    "Took two screenshots",
                    SUPERSEDED_IMAGE_MARKER,
                    SUPERSEDED_IMAGE_MARKER,
                ])
                + (kept - 1) * estimate_text_tokens("Took a screenshot")
                + (kept - 1) * introduced()
        );
    }

    #[test]
    fn a_model_without_image_input_is_sent_a_note_for_each_run_of_images() {
        let messages = [
            user(vec![text("What is this?"), screenshot(), screenshot()]),
            calls("shot"),
            tool_result(
                "shot",
                vec![
                    text("Read image file [image/png]"),
                    screenshot(),
                    text("and another"),
                    screenshot(),
                ],
            ),
        ];
        let breakdown = parts(&messages, &blind());
        assert_eq!(breakdown.images, 0);
        assert_eq!(
            breakdown.messages,
            text_estimate(&["What is this?", USER_IMAGE_PLACEHOLDER]) + estimate(&messages[1])
        );
        assert_eq!(
            breakdown.tool_results,
            text_estimate(&[
                "Read image file [image/png]",
                TOOL_IMAGE_PLACEHOLDER,
                "and another",
                TOOL_IMAGE_PLACEHOLDER,
            ])
        );
    }

    #[test]
    fn a_failed_or_aborted_reply_is_left_out_as_requests_leave_it_out() {
        let messages = [
            user(vec![text("Explain the bug.")]),
            reply("The bug is in", StopReason::Aborted),
            user(vec![text("Go on.")]),
            reply("It looks like the parser", StopReason::Error),
            reply("The parser drops the last line.", StopReason::Stop),
        ];
        let breakdown = parts(&messages, &model(200_000));
        assert_eq!(
            breakdown.messages,
            estimate(&messages[0]) + estimate(&messages[2]) + estimate(&messages[4])
        );
    }

    #[test]
    fn reasoning_counts_only_for_the_model_that_wrote_it() {
        let glm = model(200_000);
        let kimi = Model {
            id: "kimi-k3".into(),
            ..model(200_000)
        };
        let answer = "The parser drops the last line.";
        let asked = user(vec![text("Why?")]);
        let reasoned = |thinking: AssistantContent| {
            assistant(written_by(
                &glm,
                vec![thinking, AssistantContent::text(answer)],
            ))
        };
        let messages_on = |reply: &SessionMessage, model: &Model| {
            parts(&[asked.clone(), reply.clone()], model).messages
        };
        let own = reasoned(reasoning(
            "Check the parser first.",
            Some("reasoning_content"),
        ));
        let without = estimate(&asked) + estimate_text_tokens(answer);
        // The model that wrote it gets it back, so it counts.
        assert_eq!(messages_on(&own, &glm), estimate(&asked) + estimate(&own));
        assert!(messages_on(&own, &glm) > without);
        // After a switch the request leaves it out.
        assert_eq!(messages_on(&own, &kimi), without);
        // So does one in a field pi-ai does not replay, or one withheld.
        let unknown = reasoned(reasoning("Check the parser first.", Some("thought")));
        assert_eq!(messages_on(&unknown, &glm), without);
        let withheld = reasoned(AssistantContent::Thinking(ThinkingContent {
            thinking: "Check the parser first.".into(),
            thinking_signature: Some("reasoning_content".into()),
            redacted: true,
        }));
        assert_eq!(messages_on(&withheld, &glm), without);
        // A reply of reasoning alone is not sent at all.
        let thought = assistant(written_by(
            &glm,
            vec![reasoning("Nothing to add.", Some("reasoning_content"))],
        ));
        assert_eq!(messages_on(&thought, &glm), estimate(&asked));
    }

    #[test]
    fn tool_results_count_as_a_request_pairs_them_with_calls() {
        let glm = model(200_000);
        let asked = assistant(written_by(&glm, vec![call("a"), call("b")]));
        let read = tool_result("a", vec![text("first file")]);
        let failed = assistant(AssistantMessage {
            stop_reason: StopReason::Error,
            ..written_by(&glm, vec![call("c")])
        });
        let last = calls("d");
        let messages = [
            user(vec![text("Read both.")]),
            asked.clone(),
            read.clone(),
            // A result for a call never made is dropped, and `b`, which
            // the next prompt finds unanswered, is answered for it.
            tool_result("z", vec![text("stray output")]),
            user(vec![text("Never mind.")]),
            // A failed reply is left out with its calls, so their results go too.
            failed,
            tool_result("c", vec![text("from a failed reply")]),
            // A call still running is answered for in a request sent now.
            last.clone(),
        ];
        let breakdown = parts(&messages, &glm);
        assert_eq!(
            breakdown.tool_results,
            estimate(&read) + 2 * estimate_text_tokens(NO_RESULT)
        );
        assert_eq!(
            breakdown.messages,
            estimate_text_tokens("Read both.")
                + estimate(&asked)
                + estimate_text_tokens("Never mind.")
                + estimate(&last)
        );
    }

    #[test]
    fn an_exchanges_tool_images_follow_its_results_in_one_message() {
        let glm = model(200_000);
        let shot = |id: &str| tool_result(id, vec![text("Took a screenshot"), screenshot()]);
        let messages = [
            assistant(written_by(&glm, vec![call("a"), call("b")])),
            shot("a"),
            shot("b"),
            // A dropped result sends no image, so its exchange sends none.
            calls("c"),
            tool_result("c", vec![text("fn main() {}")]),
            shot("never-called"),
            user(vec![text("Thanks.")]),
        ];
        let breakdown = parts(&messages, &glm);
        assert_eq!(breakdown.images, 2 * IMAGE);
        assert_eq!(
            breakdown.tool_results,
            2 * estimate_text_tokens("Took a screenshot")
                + estimate_text_tokens("fn main() {}")
                + introduced()
        );
        // A model without image input is sent no images to follow.
        let to_blind = parts(&messages, &blind());
        assert_eq!(to_blind.images, 0);
        assert_eq!(
            to_blind.tool_results,
            2 * text_estimate(&["Took a screenshot", TOOL_IMAGE_PLACEHOLDER])
                + estimate_text_tokens("fn main() {}")
        );
    }

    #[test]
    fn a_retired_image_counts_as_the_note_sent_for_it() {
        let glm = model(200_000);
        let retired = || Content::image(UNAVAILABLE_IMAGE_SOURCE, "image/png");
        let mut messages = vec![
            user(vec![text("Like this"), retired()]),
            calls("shot"),
            tool_result("shot", vec![text("Took a screenshot"), retired()]),
        ];
        let breakdown = parts(&messages, &glm);
        assert_eq!(breakdown.images, 0);
        assert_eq!(
            breakdown.messages,
            text_estimate(&["Like this", UNAVAILABLE_IMAGE_TEXT]) + estimate(&messages[1])
        );
        assert_eq!(
            breakdown.tool_results,
            text_estimate(&["Took a screenshot", UNAVAILABLE_IMAGE_TEXT])
        );

        // Maple bounds the tool images before it resolves them, so a
        // retired one the newest supersede goes as the marker.
        let kept = MAX_RETAINED_TOOL_RESULT_IMAGES as u64;
        for later in 0..kept {
            let id = format!("later-{later}");
            messages.extend([
                calls(&id),
                tool_result(&id, vec![text("Took a screenshot"), screenshot()]),
            ]);
        }
        let superseded = parts(&messages, &glm);
        assert_eq!(superseded.images, kept * IMAGE);
        assert_eq!(
            superseded.tool_results,
            text_estimate(&["Took a screenshot", SUPERSEDED_IMAGE_MARKER])
                + kept * (estimate_text_tokens("Took a screenshot") + introduced())
        );
    }

    #[test]
    fn tool_output_of_only_whitespace_counts_as_the_note_sent_for_it() {
        let glm = model(200_000);
        let blanks = [
            vec![text("   \n")],
            vec![text(&" ".repeat(10_000))],
            vec![],
            vec![text("\n"), screenshot()],
        ];
        let mut messages = Vec::new();
        for (id, content) in blanks.into_iter().enumerate() {
            let id = id.to_string();
            messages.extend([calls(&id), tool_result(&id, content)]);
        }
        let breakdown = parts(&messages, &glm);
        assert_eq!(
            breakdown.tool_results,
            3 * estimate_text_tokens(NO_TOOL_OUTPUT)
                + estimate_text_tokens(SEE_ATTACHED_IMAGE)
                + introduced()
        );
        assert_eq!(breakdown.images, IMAGE);
    }

    #[test]
    fn a_messages_text_rounds_once_however_it_is_split() {
        let glm = model(200_000);
        // Seven characters are two tokens, in one block or seven, beside an image or not.
        let letters = || "abcdefg".chars().map(|letter| text(&letter.to_string()));
        assert_eq!(estimate_text_tokens("abcdefg"), 2);
        let split = parts(&[user(letters().collect())], &glm);
        assert_eq!((split.messages, split.images), (2, 0));
        let pictured = parts(&[user(letters().chain([screenshot()]).collect())], &glm);
        assert_eq!((pictured.messages, pictured.images), (2, IMAGE));
        let result = parts(
            &[
                calls("shot"),
                tool_result("shot", letters().chain([screenshot()]).collect()),
            ],
            &glm,
        );
        assert_eq!(
            (result.tool_results, result.images),
            (2 + introduced(), IMAGE)
        );
    }

    /// What this module counts in place of what pi-ai rewrites is what a
    /// request pi-ai builds carries, so a change there fails here.
    #[test]
    fn the_rewrites_counted_are_what_pi_ai_sends() {
        let glm = model(200_000);
        let sent = |model: &Model, messages: &[SessionMessage]| -> Vec<Value> {
            let context = Context::from_messages(messages.iter().map(|m| m.to_llm()).collect());
            let body = build_request_body(model, &context, &StreamOptions::default()).unwrap();
            body["messages"].as_array().unwrap().clone()
        };
        let replays = |body: &Value| {
            REASONING_FIELDS
                .into_iter()
                .filter(|field| body.get(field).is_some())
                .collect::<Vec<_>>()
        };
        for field in REASONING_FIELDS
            .into_iter()
            .map(Some)
            .chain([Some("thought"), None])
        {
            let reply = assistant(written_by(
                &glm,
                vec![
                    reasoning("Look first.", field),
                    AssistantContent::text("Reading."),
                    call("a"),
                    call("b"),
                ],
            ));
            let messages = [
                user(vec![text("Go")]),
                reply,
                tool_result("a", vec![text(" \n")]),
                tool_result("z", vec![text("stray output")]),
            ];
            let body = sent(&glm, &messages);
            // The stray result is dropped and `b` answered.
            assert_eq!(body.len(), 4, "{field:?}");
            match field.filter(|field| REASONING_FIELDS.contains(field)) {
                Some(field) => assert_eq!(body[1][field], "Look first."),
                None => assert!(replays(&body[1]).is_empty(), "{field:?}"),
            }
            assert_eq!(body[2]["content"], NO_TOOL_OUTPUT);
            assert_eq!(
                (&body[3]["tool_call_id"], &body[3]["content"]),
                (&json!("b"), &json!(NO_RESULT))
            );
            // Another model is not sent it at all.
            let kimi = Model {
                id: "kimi-k3".into(),
                ..model(200_000)
            };
            assert!(replays(&sent(&kimi, &messages)[1]).is_empty());
        }
        let pictured = [
            user(vec![text("What is this?"), screenshot()]),
            calls("shot"),
            tool_result("shot", vec![text("\n"), screenshot()]),
        ];
        let to_glm = sent(&glm, &pictured);
        assert_eq!(to_glm[2]["content"], SEE_ATTACHED_IMAGE);
        assert_eq!(to_glm[3]["content"][0]["text"], ATTACHED_TOOL_IMAGES);
        let to_blind = sent(&blind(), &pictured);
        assert_eq!(to_blind[0]["content"][1]["text"], USER_IMAGE_PLACEHOLDER);
        assert_eq!(
            to_blind[2]["content"],
            format!("\n\n{TOOL_IMAGE_PLACEHOLDER}")
        );
        assert_eq!(to_blind.len(), 3, "no images follow the results");
        // One message carries each exchange's images, after its results.
        let exchanges = [
            assistant(written_by(&glm, vec![call("a"), call("b")])),
            tool_result("a", vec![screenshot()]),
            tool_result("b", vec![screenshot()]),
            calls("c"),
            tool_result("c", vec![screenshot()]),
        ];
        let body = sent(&glm, &exchanges);
        let roles = body
            .iter()
            .map(|message| match message["content"][0]["text"].as_str() {
                Some(ATTACHED_TOOL_IMAGES) => "images",
                _ => message["role"].as_str().unwrap(),
            })
            .collect::<Vec<_>>();
        assert_eq!(
            roles.join(" "),
            "assistant tool tool images assistant tool images"
        );
    }

    /// Hosts and viewers of different builds read each other's breakdown:
    /// a part one leaves out reads as zero, a part it does not know is
    /// ignored, and no threshold is no field.
    #[test]
    fn a_breakdown_reads_across_builds() {
        let breakdown = AgentContextBreakdown {
            instructions: 1,
            summary: 2,
            messages: 3,
            tool_results: 4,
            images: 5,
            compact_at: Some(6),
            window: 7,
        };
        let value = serde_json::to_value(breakdown).unwrap();
        assert_eq!(
            value,
            json!({
                "instructions": 1, "summary": 2, "messages": 3,
                "toolResults": 4, "images": 5, "compactAt": 6, "window": 7,
            })
        );
        assert_eq!(
            serde_json::from_value::<AgentContextBreakdown>(value).unwrap(),
            breakdown
        );
        let partial: AgentContextBreakdown =
            serde_json::from_value(json!({"messages": 3, "aLaterPart": 7})).unwrap();
        assert_eq!(
            partial,
            AgentContextBreakdown {
                messages: 3,
                ..AgentContextBreakdown::default()
            }
        );
        assert!(
            serde_json::to_value(partial)
                .unwrap()
                .get("compactAt")
                .is_none()
        );
    }
}
