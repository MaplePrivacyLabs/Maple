use super::*;

#[test]
fn generated_titles_are_cleaned_and_bounded() {
    assert_eq!(
        normalize_generated_title("<think>which words?</think>\n\n  \"Fix   the login bug\"\nmore"),
        Some("Fix the login bug".to_string())
    );
    assert_eq!(
        normalize_generated_title("'Rust port plan'"),
        Some("Rust port plan".to_string())
    );
    assert_eq!(normalize_generated_title("<think>never closed"), None);
    assert_eq!(normalize_generated_title(" \n\t\n"), None);
    let long = normalize_generated_title(&"word ".repeat(40)).unwrap();
    assert_eq!(long.chars().count(), 80);
    assert!(long.ends_with('…'));
}

#[test]
fn summaries_are_one_short_line() {
    assert_eq!(
        normalize_summary("<analysis>x</analysis>\"Listed the files\"\nsecond line"),
        Some("Listed the files".to_string())
    );
    assert_eq!(
        normalize_summary(&"a".repeat(300)).unwrap().chars().count(),
        SUMMARY_MAX_CHARS
    );
    assert_eq!(normalize_summary("\u{7}"), None);
}

#[test]
fn thinking_input_is_bounded_in_unicode_characters() {
    assert_eq!(thinking_summary_input("short thought"), "short thought");

    let input = "思考".repeat(THINKING_SUMMARY_MAX_INPUT_CHARS + 50);
    let bounded = thinking_summary_input(&input);
    assert_eq!(bounded.chars().count(), THINKING_SUMMARY_MAX_INPUT_CHARS);
    assert_eq!(bounded, "思考".repeat(THINKING_SUMMARY_MAX_INPUT_CHARS / 2));
}

#[test]
fn side_questions_keep_the_tools_but_cannot_call_them() {
    assert_eq!(
        without_tool_calls(json!({"model": "m", "tools": []}))["tool_choice"],
        "none"
    );
    assert!(
        without_tool_calls(json!({"model": "m"}))
            .get("tool_choice")
            .is_none()
    );
}

#[test]
fn only_the_first_side_question_is_framed() {
    let model = maple_model("glm-5-3", None, None);
    let prior = [SideQuestionTurn {
        question: "What file?".to_string(),
        answer: "main.rs".to_string(),
    }];
    let messages = side_question_messages(&model, &prior, "Why?");
    let shown: Vec<(&str, String)> = messages
        .iter()
        .map(|message| match message {
            Message::User(user) => ("user", pi_ai::content_text(&user.content)),
            Message::Assistant(assistant) => ("assistant", assistant.text()),
            _ => ("other", String::new()),
        })
        .collect();
    assert_eq!(
        shown,
        [
            ("user", format!("{SIDE_QUESTION_PREFIX}\n\nWhat file?")),
            ("assistant", "main.rs".to_string()),
            ("user", "Why?".to_string()),
        ]
    );
}

/// A stream that blocks until its own cancellation token fires, recording the
/// token it received so tests can assert whether timeouts isolate the caller.
struct HangingStream {
    received_cancel: std::sync::Mutex<Option<CancellationToken>>,
    started: tokio::sync::Notify,
}

impl HangingStream {
    fn new() -> Self {
        Self {
            received_cancel: std::sync::Mutex::new(None),
            started: tokio::sync::Notify::new(),
        }
    }

    fn received_cancel(&self) -> CancellationToken {
        self.received_cancel
            .lock()
            .unwrap()
            .clone()
            .expect("stream should have started")
    }
}

impl pi_ai::StreamFn for HangingStream {
    fn stream(
        &self,
        model: &Model,
        _context: Context,
        options: StreamOptions,
    ) -> pi_ai::AssistantMessageStream {
        *self.received_cancel.lock().unwrap() = Some(options.cancel.clone());
        self.started.notify_one();
        let (sender, stream) = pi_ai::AssistantMessageStream::channel();
        let model = model.clone();
        tokio::spawn(async move {
            options.cancel.cancelled().await;
            pi_ai::AssistantMessageBuilder::new(sender, &model)
                .fail(StopReason::Aborted, "Request cancelled");
        });
        stream
    }
}

#[tokio::test]
async fn ask_side_model_timeout_cancels_only_its_child_token() {
    let stream = Arc::new(HangingStream::new());
    let models = ModelRegistry::new(Arc::new(crate::agent::provider::NoKeys));
    models.register_api(crate::agent::provider::MAPLE_API, Arc::clone(&stream) as _);

    let parent_cancel = CancellationToken::new();
    let result = ask_side_model(
        &models,
        SideRequest {
            model: IMAGE_DESCRIPTION_MODEL,
            system_prompt: "Describe.",
            text: "Image".to_string(),
            image: None,
            temperature: 0.0,
            max_tokens: 64,
            timeout: Duration::from_millis(20),
        },
        parent_cancel.clone(),
    )
    .await;

    assert_eq!(result.unwrap_err(), "timed out");
    assert!(stream.received_cancel().is_cancelled());
    assert!(
        !parent_cancel.is_cancelled(),
        "side-model timeout must not cancel the caller's token"
    );
}

#[tokio::test]
async fn ask_side_model_propagates_parent_cancellation() {
    let stream = Arc::new(HangingStream::new());
    let models = ModelRegistry::new(Arc::new(crate::agent::provider::NoKeys));
    models.register_api(crate::agent::provider::MAPLE_API, Arc::clone(&stream) as _);

    let parent_cancel = CancellationToken::new();
    let started = Arc::clone(&stream);
    let cancel_parent = parent_cancel.clone();
    tokio::spawn(async move {
        started.started.notified().await;
        cancel_parent.cancel();
    });

    let result = ask_side_model(
        &models,
        SideRequest {
            model: IMAGE_DESCRIPTION_MODEL,
            system_prompt: "Describe.",
            text: "Image".to_string(),
            image: None,
            temperature: 0.0,
            max_tokens: 64,
            timeout: Duration::from_secs(60),
        },
        parent_cancel.clone(),
    )
    .await;

    assert_eq!(result.unwrap_err(), "Request cancelled");
    assert!(stream.received_cancel().is_cancelled());
    assert!(parent_cancel.is_cancelled());
}

#[tokio::test]
async fn stream_side_question_timeout_cancels_only_its_child_token() {
    let stream = Arc::new(HangingStream::new());
    let emitted = Arc::new(std::sync::Mutex::new(Vec::new()));
    struct Capture(Arc<std::sync::Mutex<Vec<AgentServiceEvent>>>);
    impl crate::agent::AgentEventSink for Capture {
        fn emit(&self, event: &AgentServiceEvent) {
            self.0.lock().unwrap().push(event.clone());
        }
    }
    let events = AgentEventDispatcher::new(Arc::new(Capture(Arc::clone(&emitted))));
    let parent_cancel = CancellationToken::new();
    let model = maple_model("glm-5-3", None, None);

    stream_side_question(
        Arc::clone(&stream) as _,
        SideQuestionRequest {
            model,
            context: Context::new(
                "System",
                Vec::new(),
                vec![Message::User(UserMessage::text("Hi"))],
            ),
            session_id: "session-1".to_string(),
            request_id: "req-1".to_string(),
            timeout: Duration::from_millis(20),
        },
        events,
        parent_cancel.clone(),
    )
    .await;

    assert!(stream.received_cancel().is_cancelled());
    assert!(
        !parent_cancel.is_cancelled(),
        "side-question timeout must not cancel the caller's token"
    );
    let events = emitted.lock().unwrap();
    assert!(events.iter().any(|event| matches!(
        event,
        AgentServiceEvent::SideQuestion {
            event: SideQuestionEvent::Error(message),
            ..
        } if message == "Side question timed out"
    )));
}
