//! The runtime end to end, against Pi's scripted provider: a task is
//! created, runs with Maple's tools, is saved and listed, comes back the
//! same after a restart, stops on request, and takes queued and steered
//! messages.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use pi_ai::AssistantContent;
use pi_ai::faux::{FauxProvider, faux_tool_call};
use serde_json::json;

use super::*;
use crate::maple_api::test_maple_api_session;

#[path = "image_persistence_tests.rs"]
mod image_persistence_tests;

#[path = "markdown_image_tests.rs"]
mod markdown_image_tests;

#[path = "shell_tests.rs"]
mod shell_tests;

const USER: &str = "slice@example.com";

/// Answers every permission check with the hazard it holds, sure of it, and
/// counts and keeps the requests.
#[derive(Default)]
pub(crate) struct ScriptedClassifier {
    hazard: Mutex<Option<&'static str>>,
    requests: std::sync::atomic::AtomicUsize,
    /// What each request judged: the call's tool, input and folder.
    states: Mutex<Vec<serde_json::Value>>,
}

impl ScriptedClassifier {
    pub(super) fn set_hazard(&self, hazard: Option<&'static str>) {
        *self.hazard.lock().unwrap() = hazard;
    }

    fn requests(&self) -> usize {
        self.requests.load(std::sync::atomic::Ordering::SeqCst)
    }

    #[cfg(unix)]
    pub(super) fn states(&self) -> Vec<serde_json::Value> {
        self.states.lock().unwrap().clone()
    }
}

#[async_trait::async_trait]
impl pi_ai::ClassifyFn for ScriptedClassifier {
    async fn classify(
        &self,
        model: &pi_ai::ClassifierModel,
        context: pi_ai::ClassifierContext,
        _options: pi_ai::ClassifierOptions,
    ) -> pi_ai::ClassifierResult {
        self.requests
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        self.states.lock().unwrap().push(context.state.clone());
        let hazard = (*self.hazard.lock().unwrap()).unwrap_or("none");
        let mut result = pi_ai::ClassifierResult::empty(model);
        for (name, question) in context.questions {
            let answer = match question {
                pi_ai::ClassifierQuestion::Choice { criteria, .. } => {
                    let picked = if criteria.contains_key(hazard) {
                        hazard.to_string()
                    } else {
                        criteria.keys().next().unwrap().clone()
                    };
                    json!({
                        "type": "choice",
                        "choice": picked,
                        "confidence": 0.9,
                        "probabilities": criteria.keys().map(|option| {
                            (option.clone(), json!(if *option == picked { 0.99 } else { 0.0 }))
                        }).collect::<serde_json::Map<String, serde_json::Value>>(),
                    })
                }
                _ => json!({"type": "bool", "probability": 0.99}),
            };
            result
                .answers
                .insert(name, serde_json::from_value(answer).unwrap());
        }
        result
    }
}

#[derive(Default)]
pub(super) struct Recorder {
    events: Mutex<Vec<AgentServiceEvent>>,
}

impl AgentEventSink for Recorder {
    fn emit(&self, event: &AgentServiceEvent) {
        self.events.lock().unwrap().push(event.clone());
    }
}

impl Recorder {
    /// Every event so far, in order.
    pub(super) fn events(&self) -> Vec<AgentServiceEvent> {
        self.events.lock().unwrap().clone()
    }

    /// The events of one run, in order.
    fn run_events(&self, run_id: &str) -> Vec<AgentRunEvent> {
        self.events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|event| match event {
                AgentServiceEvent::Run {
                    run_id: id, event, ..
                } if id == run_id => Some(event.clone()),
                _ => None,
            })
            .collect()
    }

    /// The rows a run streamed, merged the way the app merges them.
    fn live_rows(&self, run_id: &str) -> Vec<AgentTimelineItem> {
        let mut rows = Vec::new();
        for event in self.run_events(run_id) {
            if let AgentRunEvent::TimelineItem(item) | AgentRunEvent::Error(item) = event {
                timeline::merge_into(&mut rows, item);
            }
        }
        rows
    }
}

/// A running runtime whose tasks' model is scripted. Other modules' tests
/// use it too.
pub(crate) struct Harness {
    pub(super) service: MapleAgentService,
    pub(crate) handle: AgentRuntimeHandle,
    pub(super) recorder: Arc<Recorder>,
    /// The tasks' model.
    pub(crate) faux: FauxProvider,
    /// Answers the task's permission checks: everything is clear until told.
    pub(crate) classifier: Arc<ScriptedClassifier>,
    /// The side model of titles and summaries, scripted apart so a task's
    /// script does not depend on when they are asked.
    side: FauxProvider,
    data: tempfile::TempDir,
    pub(crate) project: tempfile::TempDir,
}

/// Side-model requests to their own script, the rest to the task's.
pub(super) struct SplitStream {
    pub(super) task: FauxProvider,
    pub(super) side: FauxProvider,
}

impl pi_ai::StreamFn for SplitStream {
    fn stream(
        &self,
        model: &pi_ai::Model,
        context: pi_ai::Context,
        options: pi_ai::StreamOptions,
    ) -> pi_ai::AssistantMessageStream {
        if side_models::SIDE_MODELS.contains(&model.id.as_str()) {
            self.side.stream(model, context, options)
        } else {
            self.task.stream(model, context, options)
        }
    }
}

fn service(data: &Path, recorder: Arc<Recorder>) -> MapleAgentService {
    MapleAgentService::new(
        MapleAgentHostResources::new(
            // A home of its own, so no skill or instruction file of the real
            // one reaches the tasks.
            AgentPathLayout::from_app_roots(data.join("config"), data.join("local"))
                .with_home(Some(data.join("home"))),
            recorder,
            "You are Maple.".to_string(),
        )
        .with_store(Arc::new(
            crate::store::Store::open(crate::store::StorePaths::new(data.join("local"))).unwrap(),
        )),
    )
}

impl Harness {
    #[cfg(feature = "acp")]
    pub(crate) fn emit_service_event(&self, event: AgentServiceEvent) {
        emit_agent_event(&self.service.host.events, event);
    }

    pub(crate) fn emit_timeline_item(&self, session_id: &str, item: AgentTimelineItem) {
        emit_agent_event(
            &self.service.host.events,
            AgentServiceEvent::TimelineItem {
                session_id: session_id.into(),
                run_id: None,
                item,
            },
        );
    }

    pub(crate) async fn new() -> Self {
        Self::with_faux(FauxProvider::new()).await
    }

    pub(crate) async fn with_faux(faux: FauxProvider) -> Self {
        let data = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let recorder = Arc::new(Recorder::default());
        let service = service(data.path(), recorder.clone());
        let handle = service.handle_for_user(USER).await.unwrap();
        let harness = Self {
            service,
            handle,
            recorder,
            faux,
            side: FauxProvider::new(),
            classifier: Arc::default(),
            data,
            project,
        };
        harness.start().await;
        harness
    }

    pub(crate) async fn start(&self) {
        self.handle
            .start(
                test_maple_api_session(USER),
                Some(AgentStartRequest {
                    project_root: Some(self.project.path().to_string_lossy().into_owned()),
                    model: Some("glm-5-3".to_string()),
                }),
            )
            .await
            .unwrap();
        let runtime = self.service.state.runtime.lock().await.clone().unwrap();
        runtime.use_stream_fn(Arc::new(SplitStream {
            task: self.faux.clone(),
            side: self.side.clone(),
        }));
        runtime.use_classifier(self.classifier.clone());
    }

    /// A service over the same files, as after the app restarts.
    pub(crate) async fn restart(&mut self) {
        self.handle.stop().await.unwrap();
        self.recorder = Arc::new(Recorder::default());
        self.service = service(self.data.path(), self.recorder.clone());
        self.handle = self.service.handle_for_user(USER).await.unwrap();
    }

    /// The running runtime.
    pub(super) async fn runtime(&self) -> Arc<AgentRuntime> {
        self.service.state.runtime.lock().await.clone().unwrap()
    }

    /// Serve `catalog` as the backend's model catalog.
    pub(crate) async fn serve_catalog(&self, catalog: serde_json::Value) {
        self.runtime()
            .await
            .api
            .set_test_catalog(serde_json::from_value(catalog).unwrap());
    }

    pub(crate) async fn create_task(&self) -> String {
        self.handle.create_session(None).await.unwrap().session.id
    }

    fn request(&self, session_id: &str, text: &str) -> AgentSendMessageRequest {
        AgentSendMessageRequest {
            session_id: session_id.to_string(),
            text: text.to_string(),
            model: Some("glm-5-3".to_string()),
            context_limit: Some(200_000),
            vision_capable: false,
            steer: false,
            queue_id: None,
            attachments: Vec::new(),
        }
    }

    pub(crate) async fn send(&self, session_id: &str, text: &str) -> AgentRunHandle {
        self.handle
            .send_message(self.request(session_id, text))
            .await
            .unwrap()
    }
}

pub(crate) async fn finished(run: &mut AgentRunHandle) -> AgentRunTerminal {
    let terminal = tokio::time::timeout(
        Duration::from_secs(10),
        run.terminal.wait_for(Option::is_some),
    )
    .await
    .expect("the run ends")
    .expect("the run reports how it ended");
    terminal.expect("checked above")
}

/// Wait until `condition` holds, checking every few milliseconds.
pub(crate) async fn eventually(mut condition: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while !condition() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the condition holds in time");
}

/// What a person sees of rows, without their timing.
fn shown(items: &[AgentTimelineItem]) -> Vec<(String, String, Option<String>, Option<String>)> {
    items
        .iter()
        .map(|item| {
            (
                item.id.clone(),
                item.item_type.clone(),
                item.text.clone(),
                item.status.clone(),
            )
        })
        .collect()
}

pub(crate) fn last_user_text(request: &pi_ai::faux::FauxRequest) -> String {
    request
        .context
        .messages
        .iter()
        .rev()
        .find_map(|message| match message {
            pi_ai::Message::User(user) => Some(pi_ai::content_text(&user.content)),
            _ => None,
        })
        .unwrap_or_default()
}

pub(crate) fn user_texts(request: &pi_ai::faux::FauxRequest) -> Vec<String> {
    request
        .context
        .messages
        .iter()
        .filter_map(|message| match message {
            pi_ai::Message::User(user) => Some(pi_ai::content_text(&user.content)),
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn a_task_runs_saves_and_comes_back_after_a_restart() {
    let mut harness = Harness::new().await;
    std::fs::create_dir_all(harness.project.path().join("src")).unwrap();
    std::fs::write(
        harness.project.path().join("src/main.rs"),
        "fn main() { println!(\"hello\"); }\n",
    )
    .unwrap();
    harness.faux.push_message(vec![
        AssistantContent::thinking("Look at the file first."),
        AssistantContent::text("Reading it."),
        faux_tool_call("read", json!({"path": "src/main.rs"})),
    ]);
    harness.faux.push_text("It prints hello.");

    let task = harness.create_task().await;
    let mut run = harness.send(&task, "What does main do?").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);

    // The model saw the file through Maple's read tool.
    let requests = harness.faux.requests();
    assert_eq!(requests.len(), 2);
    // The transport times requests out; Pi waits without a limit.
    assert_eq!(requests[0].options.timeout_ms, Some(i32::MAX as u64));
    let tool_result = requests[1]
        .context
        .messages
        .iter()
        .find_map(|message| match message {
            pi_ai::Message::ToolResult(result) => Some(pi_ai::content_text(&result.content)),
            _ => None,
        })
        .unwrap();
    assert!(tool_result.contains("println!(\"hello\")"), "{tool_result}");
    // Harness instructions follow Pi's own prompt.
    let system = requests[0]
        .context
        .messages
        .iter()
        .find_map(|message| match message {
            pi_ai::Message::System(system) => Some(serde_json::to_string(system).unwrap()),
            _ => None,
        })
        .unwrap();
    assert!(system.contains("You are Maple."), "{system}");
    assert!(system.contains("operating inside Maple"), "{system}");

    let events = harness.recorder.run_events(&run.run_id);
    assert!(matches!(
        events.first(),
        Some(AgentRunEvent::SessionUpdated(_))
    ));
    assert!(
        events
            .iter()
            .any(|event| matches!(event, AgentRunEvent::Started))
    );
    assert!(matches!(
        events.last(),
        Some(AgentRunEvent::Finished(AgentRunTerminal::Completed))
    ));
    let live = harness.recorder.live_rows(&run.run_id);
    let kinds: Vec<&str> = live.iter().map(|row| row.item_type.as_str()).collect();
    assert_eq!(kinds, ["message", "thinking", "message", "tool", "message"]);

    // The index lists the task, named from its prompt.
    let listed = harness.handle.list_sessions(None).await.unwrap();
    assert_eq!(listed.len(), 1);
    assert_eq!(listed[0].title, "What does main do?");
    assert_eq!(listed[0].message_count, 3);
    assert_eq!(listed[0].model.as_deref(), Some("glm-5-3"));

    // Paired controllers read Pi's count of the task's context.
    let context = harness
        .handle
        .session_context_tokens(&task)
        .await
        .unwrap()
        .expect("the task has context");
    let empty = harness.create_task().await;
    assert_eq!(
        harness.handle.session_context_tokens(&empty).await.unwrap(),
        None
    );
    harness.handle.delete_session(empty).await.unwrap();

    // After a restart the task lists and reads the same while stopped.
    harness.restart().await;
    let listed = harness.handle.list_sessions(None).await.unwrap();
    assert_eq!(listed[0].id, task);
    let detail = harness.handle.load_session(task.clone()).await.unwrap();
    assert_eq!(shown(&detail.timeline), shown(&live));
    assert_eq!(
        harness.handle.session_context_tokens(&task).await.unwrap(),
        Some(context),
        "the stored task counts the same"
    );

    // A follow-up continues with the earlier context.
    harness.start().await;
    harness.faux.push_text("You're welcome.");
    let mut run = harness.send(&task, "Thanks").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    let follow_up = harness.faux.requests().pop().unwrap();
    assert_eq!(
        user_texts(&follow_up),
        ["What does main do?".to_string(), "Thanks".to_string()]
    );
    let detail = harness.handle.load_session(task).await.unwrap();
    assert_eq!(
        detail.timeline.last().unwrap().text.as_deref(),
        Some("You're welcome.")
    );
}

#[cfg(unix)]
#[tokio::test]
async fn bash_runs_commands_in_the_task_folder() {
    let harness = Harness::new().await;
    harness.faux.push_message(vec![faux_tool_call(
        "bash",
        json!({"command": "pwd; printf '%s' \"$AGENT_SESSION_ID\"", "timeout": 5}),
    )]);
    harness.faux.push_message(vec![faux_tool_call(
        "bash",
        json!({"command": "printf oops >&2; exit 4"}),
    )]);
    harness.faux.push_text("Done.");
    let task = harness.create_task().await;
    let mut run = harness.send(&task, "Where am I?").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);

    // The model reads each command's output, and whether it failed.
    let requests = harness.faux.requests();
    assert_eq!(requests.len(), 3);
    let results: Vec<(String, bool)> = requests[2]
        .context
        .messages
        .iter()
        .filter_map(|message| match message {
            pi_ai::Message::ToolResult(result) => {
                Some((pi_ai::content_text(&result.content), result.is_error))
            }
            _ => None,
        })
        .collect();
    assert_eq!(results.len(), 2);
    let (output, failed) = &results[0];
    assert!(!failed, "{output}");
    let mut lines = output.lines();
    let folder = std::fs::canonicalize(lines.next().unwrap()).unwrap();
    assert_eq!(
        folder,
        std::fs::canonicalize(harness.project.path()).unwrap()
    );
    assert_eq!(lines.next(), Some(task.as_str()));
    let (output, failed) = &results[1];
    assert!(failed);
    assert_eq!(output, "oops\n\nCommand exited with code 4");

    // The task's rows show each command and how it ended.
    let detail = harness.handle.load_session(task).await.unwrap();
    let tools: Vec<&AgentTimelineItem> = detail
        .timeline
        .iter()
        .filter(|row| row.item_type == "tool")
        .collect();
    assert_eq!(tools.len(), 2);
    assert_eq!(tools[0].status.as_deref(), Some("completed"));
    assert_eq!(
        tools[0].title.as_deref(),
        Some("Terminal: pwd; printf '%s' \"$AGENT_SESSION_ID\"")
    );
    assert_eq!(tools[1].status.as_deref(), Some("failed"));
}

#[tokio::test]
async fn the_model_shows_its_plan_and_asks_the_user() {
    let harness = Harness::new().await;
    let todos = json!({"todos": [{"content": "Pick a folder", "status": "in_progress"}]});
    harness
        .faux
        .push_message(vec![faux_tool_call("todo_write", todos.clone())]);
    harness.faux.push_message(vec![faux_tool_call(
        "request_user_input",
        json!({"question": "Which folder?", "options": [{"label": "src"}]}),
    )]);
    harness.faux.push_text("Done.");
    let task = harness.create_task().await;
    let mut run = harness.send(&task, "Plan it").await;

    // The question reaches the interface as a card for this task.
    let question = || {
        harness
            .recorder
            .events
            .lock()
            .unwrap()
            .iter()
            .find_map(|event| match event {
                AgentServiceEvent::Question {
                    session_id,
                    request_id,
                    questions,
                } if *session_id == task => Some((request_id.clone(), questions.clone())),
                _ => None,
            })
    };
    eventually(|| question().is_some()).await;
    let (request_id, questions) = question().unwrap();
    assert_eq!(questions.len(), 1);
    assert_eq!(questions[0].id, "question_0");
    assert_eq!(questions[0].header, "Question");
    assert_eq!(questions[0].options[0].label, "src");
    let answer = r#"{"answers":{"question_0":{"answers":["src"]}}}"#;
    assert!(
        harness
            .service
            .answer_question(&request_id, answer.to_string())
            .await
    );
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);

    // The model sees its plan confirmed, then the answer.
    let requests = harness.faux.requests();
    let results: Vec<String> = requests[2]
        .context
        .messages
        .iter()
        .filter_map(|message| match message {
            pi_ai::Message::ToolResult(result) => Some(pi_ai::content_text(&result.content)),
            _ => None,
        })
        .collect();
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&results[0]).unwrap(),
        todos
    );
    assert_eq!(results[1], answer);

    // The plan's row carries the list the interface draws.
    let detail = harness.handle.load_session(task).await.unwrap();
    assert!(
        detail
            .timeline
            .iter()
            .any(|row| row.item_type == "tool" && row.input.as_ref() == Some(&todos)),
        "{:?}",
        detail.timeline
    );
}

/// Every task follows the web switch of Settings → Tools. A task's web flag
/// saved before the switch moved changes nothing, and the per-task setter a
/// controller on an older build still sends is refused, so that controller
/// never shows web access as off while the tools stay on.
#[tokio::test]
async fn the_web_tools_follow_the_account_switch_not_the_tasks_flag() {
    let harness = Harness::new().await;
    let handle = &harness.handle;
    let task = harness.create_task().await;
    let web = |request: &pi_ai::faux::FauxRequest| {
        let tools = pi_ai::transcript::current_tools(&request.context.messages);
        ["web_search", "open_url"].map(|name| tools.iter().any(|tool| tool.name == name))
    };
    for enabled in [false, true] {
        let refused = handle
            .set_session_web_enabled(AgentSetSessionWebRequest {
                session_id: task.clone(),
                enabled,
            })
            .await
            .unwrap_err();
        assert_eq!(refused, super::tasks::WEB_SWITCH_MOVED);
    }

    // A flag saved off before the switch moved.
    handle
        .store()
        .unwrap()
        .update(&task, |row| row.web_enabled = false)
        .unwrap();
    harness.faux.push_text("Found.");
    let mut run = harness.send(&task, "Look it up").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    assert_eq!(web(&harness.faux.requests()[0]), [true, true]);

    handle
        .set_tool_enabled(AgentSetToolEnabledRequest {
            id: "web".to_string(),
            enabled: false,
        })
        .await
        .unwrap();
    harness.faux.push_text("Not looked up.");
    let mut run = harness.send(&task, "Look it up again").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    assert_eq!(web(&harness.faux.requests()[1]), [false, false]);
}

#[tokio::test]
async fn skills_reach_the_model_once_the_project_is_trusted_and_as_they_change() {
    let harness = Harness::new().await;
    let project = harness.project.path().canonicalize().unwrap();
    let root = project.to_string_lossy().into_owned();
    let write = |path: PathBuf, text: &str| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    let skill = |name: &str| {
        write(
            project.join(".agents/skills").join(name).join("SKILL.md"),
            &format!("---\ndescription: The {name} skill\n---\nDo {name}."),
        )
    };
    write(project.join("AGENTS.md"), "Use tabs.");
    skill("build");

    let status = harness
        .handle
        .get_project_trust(root.clone())
        .await
        .unwrap();
    assert_eq!(status.decision, None);
    assert_eq!(
        status.protected_features,
        [AgentProjectTrustFeature::Skills]
    );
    let task = harness.create_task().await;
    let runtime = harness.service.state.runtime.lock().await.clone().unwrap();
    let mut prompts = Vec::new();
    for (index, reply) in ["One.", "Two.", "Three."].into_iter().enumerate() {
        match index {
            // Trusting opens the project's skills to its tasks and the `/` list.
            1 => {
                let status = harness
                    .handle
                    .set_project_trust(root.clone(), true)
                    .await
                    .unwrap();
                assert_eq!(status.decision, Some(true));
                let commands = harness.service.list_slash_commands(Some(USER), Some(&root));
                assert!(commands.iter().any(|command| command.name == "build"));
                let expanded = harness
                    .service
                    .resolve_slash_command(Some(USER), Some(&root), "build", "now")
                    .unwrap()
                    .unwrap();
                assert!(
                    expanded.contains("Do build.\n</skill>\n\nnow"),
                    "{expanded}"
                );
            }
            // A skill added while the task is loaded shows from its next run.
            2 => skill("test"),
            _ => {}
        }
        harness.faux.push_text(reply);
        let mut run = harness.send(&task, "Go").await;
        assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
        let session = runtime.loaded_session(&task).await.unwrap();
        prompts.push(session.system_prompt());
    }
    // Instruction files load whatever the decision.
    assert!(prompts.iter().all(|prompt| prompt.contains("Use tabs.")));
    let listed = |prompt: &String, name: &str| prompt.contains(&format!("<name>{name}</name>"));
    assert!(!listed(&prompts[0], "build"), "{}", prompts[0]);
    assert!(listed(&prompts[1], "build") && !listed(&prompts[1], "test"));
    assert!(listed(&prompts[2], "build") && listed(&prompts[2], "test"));
}

#[tokio::test]
async fn a_new_task_gets_a_generated_title_unless_renamed_first() {
    let harness = Harness::new().await;
    harness.side.push_text("\"Fix the login bug\"");
    harness.faux.push_text("Done.");
    let task = harness.create_task().await;
    let mut run = harness
        .send(&task, "please fix the login bug in auth.rs")
        .await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    let title = || async {
        harness
            .handle
            .load_session(task.clone())
            .await
            .unwrap()
            .session
            .title
    };
    tokio::time::timeout(Duration::from_secs(10), async {
        while title().await != "Fix the login bug" {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the generated title is saved");
    let request = harness.side.requests().pop().unwrap();
    assert_eq!(request.model.id, side_models::TITLE_MODEL);
    assert_eq!(request.options.reasoning, Some(ThinkingLevel::Off));
    assert!(last_user_text(&request).contains("please fix the login bug"));
    assert!(harness.recorder.events.lock().unwrap().iter().any(|event| {
        matches!(event, AgentServiceEvent::SessionUpdated { session, .. }
            if session.title == "Fix the login bug")
    }));

    // A title the user gives while the generated one is on its way stays.
    let harness = Harness::with_faux(FauxProvider::new()).await;
    let slow_side = FauxProvider::new().with_chunk_delay(Duration::from_millis(100));
    slow_side.push_text("A generated title that arrives late");
    let runtime = harness.service.state.runtime.lock().await.clone().unwrap();
    runtime.use_stream_fn(Arc::new(SplitStream {
        task: harness.faux.clone(),
        side: slow_side.clone(),
    }));
    harness.faux.push_text("Done.");
    let task = harness.create_task().await;
    let mut run = harness.send(&task, "rename me").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    harness
        .handle
        .rename_session(
            test_maple_api_session(USER),
            AgentRenameSessionRequest {
                session_id: task.clone(),
                title: "Mine".to_string(),
            },
        )
        .await
        .unwrap();
    eventually(|| slow_side.pending() == 0).await;
    tokio::time::sleep(Duration::from_millis(600)).await;
    let detail = harness.handle.load_session(task).await.unwrap();
    assert_eq!(detail.session.title, "Mine");
}

#[tokio::test]
async fn tool_calls_and_thinking_are_summarized_by_auto_utility_without_thinking() {
    let harness = Harness::new().await;
    harness.side.push_text("\"Listed the files\"\nextra");
    harness.side.push_text("Lists the files");
    harness.side.push_text("Decided to read main.rs first");
    let task = harness.create_task().await;
    let summary = harness
        .handle
        .summarize_tool_call(&task, "bash", Some(&json!({"command": "ls"})), "main.rs")
        .await
        .unwrap();
    assert_eq!(summary.as_deref(), Some("Listed the files"));
    let summary = harness
        .handle
        .summarize_tool_call_start(&task, "bash", Some(&json!({"command": "ls"})))
        .await
        .unwrap();
    assert_eq!(summary.as_deref(), Some("Lists the files"));
    let summary = harness
        .handle
        .summarize_thinking(&task, "I should read main.rs before editing.")
        .await
        .unwrap();
    assert_eq!(summary.as_deref(), Some("Decided to read main.rs first"));
    let requests = harness.side.requests();
    assert_eq!(requests.len(), 3);
    for request in &requests {
        let body =
            pi_ai::openai::build_request_body(&request.model, &request.context, &request.options)
                .unwrap();
        assert_eq!(body["model"], "auto:utility");
        assert_eq!(body["reasoning_effort"], "none");
        assert_eq!(body["max_tokens"], 48);
        assert!(body.get("tools").is_none());
    }
    // Legacy callers keep the output-based request; a call summarized as it
    // starts sends only its input.
    assert_eq!(
        last_user_text(&requests[0]),
        "Tool: bash\nInput: {\"command\":\"ls\"}\nOutput: main.rs"
    );
    assert_eq!(
        last_user_text(&requests[1]),
        "Tool: bash\nInput: {\"command\":\"ls\"}"
    );
    assert_ne!(
        pi_ai::transcript::current_system_prompt(&requests[0].context.messages),
        pi_ai::transcript::current_system_prompt(&requests[1].context.messages)
    );
    assert_eq!(requests[0].options.max_tokens, Some(48));
    assert!(
        harness.faux.requests().is_empty(),
        "the task's model is not asked"
    );
}

#[tokio::test]
async fn a_side_question_streams_an_answer_and_leaves_the_task_alone() {
    let harness = Harness::new().await;
    harness.faux.push_text("I read main.rs.");
    let task = harness.create_task().await;
    let mut run = harness.send(&task, "Read main.rs").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    let before = harness.handle.load_session(task.clone()).await.unwrap();

    harness.faux.push_text("Because it holds the entry point.");
    harness
        .handle
        .ask_side_question(
            &task,
            "side-1".to_string(),
            Vec::new(),
            "Why main.rs?".to_string(),
        )
        .await
        .unwrap();
    let side_events = || -> Vec<SideQuestionEvent> {
        harness
            .recorder
            .events
            .lock()
            .unwrap()
            .iter()
            .filter_map(|event| match event {
                AgentServiceEvent::SideQuestion {
                    request_id, event, ..
                } if request_id == "side-1" => Some(event.clone()),
                _ => None,
            })
            .collect()
    };
    eventually(|| {
        side_events()
            .iter()
            .any(|event| !matches!(event, SideQuestionEvent::Chunk(_)))
    })
    .await;
    let events = side_events();
    assert!(
        matches!(events.last(), Some(SideQuestionEvent::Finished)),
        "{events:?}"
    );
    let answer: String = events
        .iter()
        .filter_map(|event| match event {
            SideQuestionEvent::Chunk(text) => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert_eq!(answer, "Because it holds the entry point.");

    // The question went with the task's history, framed, and nothing was saved.
    let request = harness.faux.requests().pop().unwrap();
    let texts = user_texts(&request);
    assert_eq!(texts[0], "Read main.rs");
    assert!(texts[1].ends_with("\n\nWhy main.rs?"), "{texts:?}");
    let after = harness.handle.load_session(task).await.unwrap();
    assert_eq!(after.timeline.len(), before.timeline.len());
}

#[tokio::test]
async fn persistence_retry_keeps_the_runtime_context_and_active_run() {
    let harness = Harness::new().await;
    let runtime = harness.runtime().await;
    let task = harness.create_task().await;
    harness.faux.push(pi_ai::faux::FauxResponse::Hang);
    let mut run = harness.send(&task, "Keep working").await;
    eventually(|| !harness.faux.requests().is_empty()).await;
    let session = runtime.loaded_session(&task).await.unwrap();
    let before = session.with_session(|manager| manager.entries().len());
    let store = harness.service.host.store.as_ref().unwrap();
    store.record_persistence_failure(&crate::store::StoreError::DiskFull);
    assert!(store.persistence_failure().is_some());

    harness.service.flush_persistence().await.unwrap();

    assert!(store.persistence_failure().is_none());
    assert!(Arc::ptr_eq(&runtime, &harness.runtime().await));
    assert!(!runtime.lifetime.is_cancelled());
    assert!(runtime.runs.is_running(&task));
    assert!(runtime.loaded_session(&task).await.is_some());
    assert_eq!(
        session.with_session(|manager| manager.entries().len()),
        before
    );
    assert!(!session.has_unpersisted());

    harness
        .handle
        .cancel_desktop_run(run.run_id.clone())
        .await
        .unwrap();
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Cancelled);
}

#[tokio::test]
async fn stop_keeps_the_reply_so_far_and_says_it_was_stopped() {
    let harness =
        Harness::with_faux(FauxProvider::new().with_chunk_delay(Duration::from_millis(20))).await;
    let reply = "Counting slowly: one two three four five six seven eight nine ten.";
    harness.faux.push_text(reply);
    let task = harness.create_task().await;
    let mut run = harness.send(&task, "Count").await;

    // Stop once some of the reply has arrived.
    let run_id = run.run_id.clone();
    eventually(|| {
        harness.recorder.live_rows(&run_id).iter().any(|row| {
            row.role.as_deref() == Some("assistant")
                && row.text.as_deref().is_some_and(|t| !t.is_empty())
        })
    })
    .await;
    harness
        .handle
        .cancel_desktop_run(run_id.clone())
        .await
        .unwrap();
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Cancelled);

    let detail = harness.handle.load_session(task.clone()).await.unwrap();
    let texts: Vec<Option<&str>> = detail
        .timeline
        .iter()
        .map(|item| item.text.as_deref())
        .collect();
    let partial = texts[1].expect("the stopped reply is kept");
    assert!(
        !partial.is_empty() && partial.len() < reply.len() && reply.starts_with(partial),
        "{partial}"
    );
    assert_eq!(texts.last().unwrap(), &Some(timeline::STOPPED_NOTICE_TEXT));
    // The live rows end the same way.
    let live = harness.recorder.live_rows(&run_id);
    assert_eq!(
        live.last().and_then(|row| row.text.as_deref()),
        Some(timeline::STOPPED_NOTICE_TEXT)
    );

    // The task is not running any more and takes the next prompt.
    harness.faux.push_text("Done.");
    let mut run = harness.send(&task, "Go on").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
}

#[tokio::test]
async fn a_message_sent_during_a_run_waits_as_a_chip_and_follows() {
    let harness =
        Harness::with_faux(FauxProvider::new().with_chunk_delay(Duration::from_millis(10))).await;
    harness
        .faux
        .push_text("First answer, streamed slowly enough to queue behind.");
    harness.faux.push_text("Second answer.");
    let task = harness.create_task().await;
    let mut run = harness.send(&task, "First").await;

    let staged = harness.send(&task, "Second").await;
    assert_eq!(staged.run_id, run.run_id);
    let chip = staged.queued.expect("the message waits as a chip");
    assert_eq!(chip.text, "Second");
    assert_eq!(staged.queue.items.len(), 1);

    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    let requests = harness.faux.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(last_user_text(&requests[1]), "Second");
    let events = harness.recorder.run_events(&run.run_id);
    let queues: Vec<usize> = events
        .iter()
        .filter_map(|event| match event {
            AgentRunEvent::QueueChanged(snapshot) => Some(snapshot.items.len()),
            _ => None,
        })
        .collect();
    assert_eq!(queues, [1, 0]);
    let detail = harness.handle.load_session(task).await.unwrap();
    let users: Vec<&str> = detail
        .timeline
        .iter()
        .filter(|item| item.role.as_deref() == Some("user"))
        .filter_map(|item| item.text.as_deref())
        .collect();
    assert_eq!(users, ["First", "Second"]);
    assert!(detail.queue.items.is_empty());
}

#[tokio::test]
async fn a_hidden_message_reaches_the_model_but_not_the_timeline() {
    let harness =
        Harness::with_faux(FauxProvider::new().with_chunk_delay(Duration::from_millis(10))).await;
    let runtime = harness.service.state.runtime.lock().await.clone().unwrap();
    let task = harness.create_task().await;
    harness.faux.push_text("Hello.");
    let mut run = harness.send(&task, "Hi").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);

    // With no run, it starts one of its own.
    harness.faux.push_text("Thanks for the result.");
    runtime
        .deliver_hidden(&task, "maple.test", "the agent finished".to_string())
        .await
        .unwrap();
    eventually(|| harness.faux.requests().len() == 2 && !runtime.runs.is_running(&task)).await;
    assert_eq!(
        last_user_text(&harness.faux.requests()[1]),
        "the agent finished"
    );

    // During a run, it waits out of sight, then follows on its own turn.
    harness
        .faux
        .push_text("A long answer, streamed slowly enough to deliver behind it.");
    harness.faux.push_text("Noted.");
    let mut run = harness.send(&task, "More").await;
    runtime
        .deliver_hidden(&task, "maple.test", "another result".to_string())
        .await
        .unwrap();
    assert!(runtime.runs.queue_snapshot(&task).items.is_empty());
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    let requests = harness.faux.requests();
    assert_eq!(requests.len(), 4);
    assert_eq!(last_user_text(&requests[3]), "another result");

    let detail = harness.handle.load_session(task.clone()).await.unwrap();
    let texts: Vec<&str> = detail
        .timeline
        .iter()
        .filter_map(|item| item.text.as_deref())
        .collect();
    assert_eq!(
        texts,
        [
            "Hi",
            "Hello.",
            "Thanks for the result.",
            "More",
            "A long answer, streamed slowly enough to deliver behind it.",
            "Noted."
        ]
    );

    // Stopped before it went, it stays in the history the next prompt
    // reads, without a turn of its own.
    harness
        .faux
        .push_text("Counting slowly: one two three four five six seven eight nine ten.");
    let mut run = harness.send(&task, "Count").await;
    runtime
        .deliver_hidden(&task, "maple.test", "a stopped result".to_string())
        .await
        .unwrap();
    let run_id = run.run_id.clone();
    eventually(|| {
        harness.recorder.live_rows(&run_id).iter().any(|row| {
            row.role.as_deref() == Some("assistant")
                && row.text.as_deref().is_some_and(|text| !text.is_empty())
        })
    })
    .await;
    harness.handle.cancel_desktop_run(run_id).await.unwrap();
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Cancelled);
    harness.faux.push_text("Done.");
    let mut run = harness.send(&task, "Go on").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    let requests = harness.faux.requests();
    assert_eq!(requests.len(), 6);
    let sent = user_texts(&requests[5]);
    assert_eq!(sent[sent.len() - 2..], ["a stopped result", "Go on"]);
}

#[tokio::test]
async fn consecutive_queued_hidden_messages_deliver_together_in_one_turn() {
    let harness = Harness::new().await;
    let runtime = harness.service.state.runtime.lock().await.clone().unwrap();
    let task = harness.create_task().await;
    harness
        .faux
        .push_text("First reply, streamed slowly enough for three results to queue behind it.");
    harness.faux.push_text("Got all three results at once.");
    let mut run = harness.send(&task, "Start three").await;
    for result in ["result one", "result two", "result three"] {
        runtime
            .deliver_hidden(&task, "maple.test", result.to_string())
            .await
            .unwrap();
    }
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    let requests = harness.faux.requests();
    // Initial turn + one combined follow-up turn for all three hidden messages.
    assert_eq!(requests.len(), 2);
    let sent = user_texts(&requests[1]);
    assert_eq!(
        sent[sent.len() - 3..],
        ["result one", "result two", "result three"]
    );
}

#[tokio::test]
async fn chips_can_be_cancelled_and_several_go_as_one_turn() {
    let harness =
        Harness::with_faux(FauxProvider::new().with_chunk_delay(Duration::from_millis(10))).await;
    harness
        .faux
        .push_text("First answer, streamed slowly enough to queue behind.");
    harness.faux.push_text("Both answered.");
    let task = harness.create_task().await;
    let mut run = harness.send(&task, "First").await;

    let dropped = harness.send(&task, "Never mind").await.queued.unwrap();
    harness.send(&task, "Second").await;
    harness.send(&task, "Third").await;
    let snapshot = harness
        .handle
        .cancel_queued_message(AgentQueueControlRequest {
            session_id: task.clone(),
            queue_id: dropped.queue_id,
        })
        .await
        .unwrap();
    assert_eq!(snapshot.items.len(), 2);

    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    let requests = harness.faux.requests();
    assert_eq!(requests.len(), 2, "the two chips make one turn");
    assert_eq!(
        user_texts(&requests[1]),
        [
            "First".to_string(),
            "Second".to_string(),
            "Third".to_string()
        ]
    );
}

#[tokio::test]
async fn steering_joins_the_running_turn() {
    let harness =
        Harness::with_faux(FauxProvider::new().with_chunk_delay(Duration::from_millis(10))).await;
    harness.faux.push_message(vec![
        AssistantContent::text("Reading."),
        faux_tool_call("read", json!({"path": "missing.txt"})),
    ]);
    harness.faux.push_text("Adjusted.");
    let task = harness.create_task().await;
    let mut run = harness.send(&task, "Read it").await;

    let mut steer = harness.request(&task, "Use the other file");
    steer.steer = true;
    let joined = harness.handle.send_message(steer).await.unwrap();
    assert_eq!(joined.run_id, run.run_id);
    assert!(joined.queued.is_none());

    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    let requests = harness.faux.requests();
    assert_eq!(requests.len(), 2);
    assert_eq!(last_user_text(&requests[1]), "Use the other file");
}

/// A 1x1 PNG.
const PNG_1X1: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII=";

async fn with_image(
    harness: &Harness,
    mut request: AgentSendMessageRequest,
    name: &str,
) -> AgentSendMessageRequest {
    request.attachments = harness
        .handle
        .import_image_attachments(
            request.session_id.clone(),
            vec![AgentImageUpload {
                name: name.to_string(),
                data_url: format!("data:image/png;base64,{PNG_1X1}"),
            }],
        )
        .await
        .unwrap()
        .into_iter()
        .map(|attachment| attachment.id)
        .collect();
    request
}

/// The last user message of a request, as the model got it.
fn last_user(request: &pi_ai::faux::FauxRequest) -> pi_ai::UserMessage {
    request
        .context
        .messages
        .iter()
        .rev()
        .find_map(|message| match message {
            pi_ai::Message::User(user) => Some(user.clone()),
            _ => None,
        })
        .unwrap()
}

#[tokio::test]
async fn attached_images_reach_the_model_and_show_with_their_message() {
    use base64::Engine as _;

    let harness = Harness::new().await;
    harness.faux.push_message(vec![faux_tool_call(
        "request_user_input",
        json!({"question":"Wait?","options":[{"label":"Continue"}]}),
    )]);
    harness.faux.push_text("A dialog.");
    harness.faux.push_text("Also a dialog.");
    let task = harness.create_task().await;
    let first = with_image(
        &harness,
        harness.request(&task, "What is this?"),
        "dialog.png",
    )
    .await;
    let mut run = harness.handle.send_message(first).await.unwrap();
    let question = || {
        harness
            .recorder
            .events()
            .iter()
            .find_map(|event| match event {
                AgentServiceEvent::Question {
                    session_id,
                    request_id,
                    ..
                } if session_id == &task => Some(request_id.clone()),
                _ => None,
            })
    };
    eventually(|| question().is_some()).await;
    // A message sent during the run waits as a chip with its image.
    // The question holds the first turn while the durable image import finishes.
    let mut second = with_image(&harness, harness.request(&task, "And this?"), "second.png").await;
    second.vision_capable = true;
    let staged = harness.handle.send_message(second).await.unwrap();
    assert_eq!(staged.run_id, run.run_id);
    assert_eq!(staged.queued.unwrap().attachments[0].name, "second.png");
    release_attachment_question(&harness, &question().unwrap()).await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);

    // A model without vision gets the image by source, to look with
    // read_image; one with vision gets it beside the text.
    let requests = harness.faux.requests();
    assert_eq!(
        requests.len(),
        3,
        "first question, its answer, then the queued image"
    );
    let first = last_user(&requests[0]);
    let text = pi_ai::content_text(&first.content);
    assert!(
        text.starts_with(
            "What is this?\n\nThe user attached these files on the execution computer:\n- "
        ),
        "{text}"
    );
    assert!(text.ends_with("when you need visual details from an image."));
    assert_eq!(first.content.len(), 1);
    let second = last_user(&requests[2]);
    assert!(!pi_ai::content_text(&second.content).contains("read_image"));
    assert!(matches!(
        &second.content[1],
        pi_ai::Content::Image(image) if image.mime_type == "image/png"
    ));

    // Live and after a reload, a message shows what the user typed and its
    // images, which the interface reads from the task.
    let users = |rows: &[AgentTimelineItem]| -> Vec<(String, Vec<(String, String)>)> {
        rows.iter()
            .filter(|row| row.role.as_deref() == Some("user"))
            .map(|row| {
                let images = row
                    .input
                    .as_ref()
                    .and_then(|input| input["attachments"].as_array().cloned())
                    .unwrap_or_default()
                    .iter()
                    .map(|image| {
                        (
                            image["id"].as_str().unwrap().to_string(),
                            image["name"].as_str().unwrap().to_string(),
                        )
                    })
                    .collect();
                (row.text.clone().unwrap_or_default(), images)
            })
            .collect()
    };
    let live = users(&harness.recorder.live_rows(&run.run_id));
    let detail = harness.handle.load_session(task.clone()).await.unwrap();
    assert_eq!(users(&detail.timeline), live);
    let shown: Vec<(&str, &str)> = live
        .iter()
        .map(|(text, images)| (text.as_str(), images[0].1.as_str()))
        .collect();
    assert_eq!(
        shown,
        [("What is this?", "dialog.png"), ("And this?", "second.png")]
    );
    let bytes = harness
        .handle
        .read_image_attachment(task, live[0].1[0].0.clone())
        .await
        .unwrap();
    assert_eq!(
        bytes,
        base64::engine::general_purpose::STANDARD
            .decode(PNG_1X1)
            .unwrap()
    );
}

async fn committed_file(
    harness: &Harness,
    task: &str,
    name: &str,
    mime: &str,
    bytes: &[u8],
) -> AgentAttachment {
    use sha2::{Digest, Sha256};
    let runtime = harness.runtime().await;
    let store = runtime.store.store();
    let metadata = crate::store::AttachmentUploadMetadata {
        name: name.into(),
        mime_type: mime.into(),
        size: bytes.len() as u64,
        sha256: format!("{:x}", Sha256::digest(bytes)),
    };
    let started = store
        .begin_attachment_upload(
            runtime.store.account(),
            task,
            &format!("{:032x}", rand::random::<u128>()),
            &metadata,
        )
        .unwrap();
    let crate::store::AttachmentUploadStart::Writing(mut writer) = started else {
        panic!("new upload")
    };
    writer.write_chunk(bytes).unwrap();
    writer.finish(store).unwrap().into()
}

#[tokio::test]
async fn mixed_files_and_images_use_committed_paths_and_preserve_refs_in_queue_edits_and_steering()
{
    let harness = Harness::new().await;
    let task = harness.create_task().await;
    let zip = committed_file(
        &harness,
        &task,
        "report.zip",
        "application/zip",
        b"PK archive bytes",
    )
    .await;
    let image = harness
        .handle
        .import_image_attachments(
            task.clone(),
            vec![AgentImageUpload {
                name: "screen.png".into(),
                data_url: format!("data:image/png;base64,{PNG_1X1}"),
            }],
        )
        .await
        .unwrap()
        .remove(0);
    harness.faux.push_message(vec![faux_tool_call(
        "request_user_input",
        json!({"question":"Wait?","options":[{"label":"Continue"}]}),
    )]);
    harness.faux.push_text("Reviewed.");
    let mut first = harness.request(&task, "Wait before reviewing");
    first.vision_capable = true;
    let mut run = harness.handle.send_message(first).await.unwrap();
    let question = || {
        harness
            .recorder
            .events()
            .iter()
            .find_map(|event| match event {
                AgentServiceEvent::Question {
                    session_id,
                    request_id,
                    ..
                } if session_id == &task => Some(request_id.clone()),
                _ => None,
            })
    };
    eventually(|| question().is_some()).await;
    let mut upload = harness.request(&task, "Review both");
    upload.vision_capable = true;
    upload.attachments = vec![zip.id.clone(), image.id.clone()];
    let chip = harness
        .handle
        .send_message(upload)
        .await
        .unwrap()
        .queued
        .unwrap();
    assert_eq!(chip.attachments, [zip.clone(), image.clone()]);
    let control = AgentQueueControlRequest {
        session_id: task.clone(),
        queue_id: chip.queue_id.clone(),
    };
    harness
        .handle
        .begin_queued_message_edit(control)
        .await
        .unwrap();
    let session = harness.runtime().await.loaded_session(&task).await.unwrap();
    let steered = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let listener = session.subscribe({
        let steered = steered.clone();
        move |event| {
            if matches!(event, pi_coding_agent::AgentSessionEvent::QueueUpdate { steering, .. }
                if steering.iter().any(|text| text.starts_with("Review the archive and screenshot")))
            {
                steered.store(true, std::sync::atomic::Ordering::Release);
            }
        }
    });
    // Editing the queued message only changes its text; the original committed
    // file identities and image references survive the steering boundary.
    let mut edit = harness.request(&task, "Review the archive and screenshot");
    edit.queue_id = Some(chip.queue_id);
    edit.steer = true;
    harness.handle.send_message(edit).await.unwrap();
    eventually(|| steered.load(std::sync::atomic::Ordering::Acquire)).await;
    session.unsubscribe(listener);
    assert!(
        harness
            .service
            .answer_question(
                &question().unwrap(),
                r#"{"answers":{"question_0":{"answers":["Continue"]}}}"#.into()
            )
            .await
    );
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    let request = harness.faux.requests().pop().unwrap();
    let user = last_user(&request);
    let text = pi_ai::content_text(&user.content);
    let (typed, shown) = attachments::split_attachment_prompt(&text).unwrap();
    assert_eq!(typed, "Review the archive and screenshot");
    assert_eq!(shown, [zip.clone(), image]);
    assert!(matches!(&user.content[1], pi_ai::Content::Image(image) if image.data == PNG_1X1));
    assert_eq!(
        std::fs::read(&zip.execution_path).unwrap(),
        b"PK archive bytes"
    );
    assert!(!harness.project.path().join("report.zip").exists());
    let detail = harness.handle.load_session(task).await.unwrap();
    let input = detail
        .timeline
        .iter()
        .rev()
        .find(|row| row.role.as_deref() == Some("user"))
        .unwrap()
        .input
        .as_ref()
        .unwrap();
    assert_eq!(input["attachments"][0]["executionPath"], zip.execution_path);
}

#[tokio::test]
async fn accepted_message_refreshes_project_recency_but_rejected_send_does_not() {
    let harness = Harness::new().await;
    let task = harness.create_task().await;
    let (store, account) = harness.handle.test_persistence().unwrap();
    let root = harness
        .handle
        .store()
        .unwrap()
        .get(&task)
        .unwrap()
        .unwrap()
        .project_root;
    store.register_explicit_project(account, &root, 1).unwrap();
    let before = store.project(account, &root).unwrap().unwrap();
    let mut invalid = harness.request(&task, "Reject invalid attachment");
    invalid.attachments = vec!["not-an-id".into()];
    assert!(harness.handle.send_message(invalid).await.is_err());
    assert_eq!(store.project(account, &root).unwrap().unwrap(), before);
    harness.faux.push_text("Done");
    let mut run = harness.send(&task, "Use this project again").await;
    let after = store.project(account, &root).unwrap().unwrap();
    assert!(after.last_used_ms > before.last_used_ms);
    assert_eq!(after.position, before.position);
    finished(&mut run).await;
    // Model completion is not a new user choice.
    assert_eq!(
        store.project(account, &root).unwrap().unwrap().last_used_ms,
        after.last_used_ms
    );
}

#[tokio::test]
async fn an_invalid_or_foreign_attachment_rejects_the_whole_send_before_inference() {
    let harness = Harness::new().await;
    let task = harness.create_task().await;
    let other = harness.create_task().await;
    let valid = committed_file(&harness, &task, "notes.txt", "text/plain", b"notes").await;
    let foreign = committed_file(&harness, &other, "foreign.zip", "application/zip", b"PK").await;
    for bad in ["not-an-id".to_string(), foreign.id] {
        let mut request = harness.request(&task, "Do not partially accept this");
        request.attachments = vec![valid.id.clone(), bad];
        assert!(harness.handle.send_message(request).await.is_err());
    }
    assert!(harness.faux.requests().is_empty());
    let detail = harness.handle.load_session(task).await.unwrap();
    assert!(
        !detail
            .timeline
            .iter()
            .any(|row| row.role.as_deref() == Some("user"))
    );
}

#[tokio::test]
async fn cold_native_image_history_materializes_only_for_inference_and_missing_files_are_nonfatal()
{
    let harness = Harness::new().await;
    let task = harness.create_task().await;
    let image = harness
        .handle
        .import_image_attachments(
            task.clone(),
            vec![AgentImageUpload {
                name: "screen.png".into(),
                data_url: format!("data:image/png;base64,{PNG_1X1}"),
            }],
        )
        .await
        .unwrap()
        .remove(0);
    harness.faux.push_text("Seen.");
    let mut first = harness.request(&task, "Inspect");
    first.vision_capable = true;
    first.attachments = vec![image.id];
    let mut run = harness.handle.send_message(first).await.unwrap();
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    let runtime = harness.runtime().await;
    runtime.unload_task(&task).await.unwrap();
    let source = || {
        runtime
            .store
            .store()
            .load_session(
                runtime.store.account(),
                &task,
                crate::store::SessionLoad::Full,
            )
            .unwrap()
            .entries
    };
    let saved = source();
    let saved_image_ids = saved
        .iter()
        .flat_map(|entry| match &entry.kind {
            pi_coding_agent::session::EntryKind::Message {
                message: pi_coding_agent::SessionMessage::Llm(pi_ai::Message::User(user)),
            } => user
                .content
                .iter()
                .filter_map(|block| match block {
                    pi_ai::Content::Image(image) => {
                        attachments::attachment_id_from_source(&image.data).map(str::to_string)
                    }
                    _ => None,
                })
                .collect::<Vec<_>>(),
            _ => Vec::new(),
        })
        .collect::<Vec<_>>();
    assert!(!saved_image_ids.is_empty());
    // Pi may normalize the incoming image into a separate persisted copy.
    // Remove the pixels actually referenced by cold source history.
    for id in saved_image_ids {
        let image = runtime
            .store
            .store()
            .attachment_metadata(runtime.store.account(), &task, &id)
            .unwrap();
        std::fs::remove_file(image.execution_path).unwrap();
    }
    harness
        .faux
        .push_text("I can continue without the missing image.");
    let mut next = harness.request(&task, "Continue");
    next.vision_capable = true;
    let mut run = harness.handle.send_message(next).await.unwrap();
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    let request = harness.faux.requests().pop().unwrap();
    assert!(request.context.messages.iter().any(|message| matches!(message,
        pi_ai::Message::User(user) if user.content.iter().any(|block|
            matches!(block, pi_ai::Content::Text(text) if text.text == "Image no longer available.")))));
    let after = source();
    assert_eq!(&after[..saved.len()], saved);
}

#[tokio::test]
async fn cold_side_questions_materialize_images_and_degrade_missing_history() {
    let harness = Harness::new().await;
    let task = harness.create_task().await;
    let mut first = with_image(&harness, harness.request(&task, "Inspect"), "screen.png").await;
    first.vision_capable = true;
    harness.faux.push_text("Seen.");
    let mut run = harness.handle.send_message(first).await.unwrap();
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    let runtime = harness.runtime().await;
    runtime.unload_task(&task).await.unwrap();
    let saved = runtime
        .store
        .store()
        .load_session(
            runtime.store.account(),
            &task,
            crate::store::SessionLoad::Full,
        )
        .unwrap()
        .entries;
    let image_ids: Vec<String> = saved
        .iter()
        .flat_map(|entry| match &entry.kind {
            pi_coding_agent::session::EntryKind::Message {
                message: pi_coding_agent::SessionMessage::Llm(pi_ai::Message::User(user)),
            } => user
                .content
                .iter()
                .filter_map(|block| match block {
                    pi_ai::Content::Image(image) => {
                        attachments::attachment_id_from_source(&image.data).map(str::to_string)
                    }
                    _ => None,
                })
                .collect::<Vec<_>>(),
            _ => Vec::new(),
        })
        .collect();
    assert!(!image_ids.is_empty());
    for missing in [false, true] {
        runtime.unload_task(&task).await.unwrap();
        if missing {
            for id in &image_ids {
                let image = runtime
                    .store
                    .store()
                    .attachment_metadata(runtime.store.account(), &task, id)
                    .unwrap();
                std::fs::remove_file(image.execution_path).unwrap();
            }
        }
        let request_id = format!("side-image-{missing}");
        harness.faux.push_text("Side answer.");
        harness
            .handle
            .ask_side_question(
                &task,
                request_id.clone(),
                Vec::new(),
                "What was in the image?".into(),
            )
            .await
            .unwrap();
        eventually(|| harness.recorder.events().iter().any(|event| matches!(event,
            AgentServiceEvent::SideQuestion { session_id, request_id: id, event }
                if session_id == &task && id == &request_id && !matches!(event, SideQuestionEvent::Chunk(_))
        ))).await;
        assert!(harness.recorder.events().iter().any(|event| matches!(event,
            AgentServiceEvent::SideQuestion { session_id, request_id: id, event: SideQuestionEvent::Finished }
                if session_id == &task && id == &request_id
        )));
        let request = harness.faux.requests().pop().unwrap();
        let content: Vec<_> = request
            .context
            .messages
            .iter()
            .flat_map(|message| match message {
                pi_ai::Message::User(user) => user.content.iter().collect::<Vec<_>>(),
                _ => Vec::new(),
            })
            .collect();
        if missing {
            assert!(content.iter().any(|block| matches!(block,
                pi_ai::Content::Text(text) if text.text == "Image no longer available.")));
            assert!(
                !content
                    .iter()
                    .any(|block| matches!(block, pi_ai::Content::Image(_)))
            );
        } else {
            assert!(content.iter().any(|block| matches!(block,
                pi_ai::Content::Image(image) if image.data == PNG_1X1)));
        }
        assert_eq!(
            runtime
                .store
                .store()
                .load_session(
                    runtime.store.account(),
                    &task,
                    crate::store::SessionLoad::Full
                )
                .unwrap()
                .entries,
            saved
        );
    }
}

#[tokio::test]
async fn pasted_foreign_file_listing_does_not_poison_later_requests() {
    let harness = Harness::new().await;
    let task = harness.create_task().await;
    let other = harness.create_task().await;
    let foreign = committed_file(
        &harness,
        &other,
        "notes.txt",
        "text/plain",
        b"private notes",
    )
    .await;
    let pasted = attachments::attachment_prompt("Earlier notes said:", &[foreign], false);
    for text in [pasted.as_str(), "hello", "are you there?"] {
        harness.faux.push_text("Yes.");
        let mut run = harness.send(&task, text).await;
        assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
        let request = harness.faux.requests().pop().unwrap();
        assert_eq!(last_user_text(&request), text);
        assert_eq!(user_texts(&request)[0], pasted);
    }
}

/// The pending permission card of `task`, with what it says.
pub(super) async fn permission_card(
    harness: &Harness,
    task: &str,
    seen: usize,
) -> (String, AgentPermissionPrompt) {
    let cards = || {
        harness
            .recorder
            .events()
            .iter()
            .filter_map(|event| match event {
                AgentServiceEvent::Question {
                    session_id,
                    request_id,
                    questions,
                } if session_id == task => {
                    Some((request_id.clone(), questions.first()?.permission.clone()?))
                }
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    eventually(|| cards().len() > seen).await;
    cards().swap_remove(seen)
}

#[tokio::test]
async fn auto_runs_clear_calls_and_the_user_decides_the_rest() {
    let harness = Harness::new().await;
    let task = harness.create_task().await;
    let marker = harness.project.path().join("marker");
    // Relative to the task's project folder, where `bash` runs. Git Bash on
    // Windows reads the backslashes of an absolute path as escapes.
    let command = "touch marker".to_string();
    let touch = || faux_tool_call("bash", json!({ "command": command.clone() }));

    // Clear: it runs, and nobody is asked.
    harness.faux.push_message(vec![touch()]);
    harness.faux.push_text("Done.");
    let mut run = harness.send(&task, "Touch it").await;
    finished(&mut run).await;
    assert!(marker.exists());
    std::fs::remove_file(&marker).unwrap();
    assert!(
        !harness
            .recorder
            .events()
            .iter()
            .any(|event| matches!(event, AgentServiceEvent::Question { .. }))
    );

    // Not clear, and denied: it does not run, and the model is told.
    harness.classifier.set_hazard(Some("other_destructive"));
    harness.faux.push_message(vec![touch()]);
    harness.faux.push_text("Understood.");
    let mut run = harness.send(&task, "Touch it again").await;
    let (card, prompt) = permission_card(&harness, &task, 0).await;
    assert_eq!(prompt.reason, AgentPermissionReason::Destructive);
    assert_eq!(prompt.tool, "bash");
    assert_eq!(prompt.action, command);
    assert!(
        harness
            .service
            .answer_question(
                &card,
                r#"{"answers":{"permission":{"answers":["Deny","Additional note: not now"]}}}"#
                    .into(),
            )
            .await
    );
    finished(&mut run).await;
    assert!(!marker.exists());
    let told = harness.faux.requests().pop().unwrap();
    let told = serde_json::to_string(&told.context.messages).unwrap();
    assert!(told.contains("declined this tool call"), "{told}");
    assert!(told.contains("not now"), "{told}");

    // Not clear, and allowed: it runs.
    harness.faux.push_message(vec![touch()]);
    harness.faux.push_text("Done.");
    let mut run = harness.send(&task, "Touch it once more").await;
    let (card, _) = permission_card(&harness, &task, 1).await;
    assert!(
        harness
            .service
            .answer_question(
                &card,
                r#"{"answers":{"permission":{"answers":["Allow once"]}}}"#.into(),
            )
            .await
    );
    finished(&mut run).await;
    assert!(marker.exists());
}

#[tokio::test]
async fn a_tasks_mode_is_saved_and_applies_to_its_next_call() {
    let mut harness = Harness::new().await;
    let task = harness.create_task().await;
    let mode = |mode| AgentSetSessionPermissionModeRequest {
        session_id: task.clone(),
        mode,
    };
    let new = harness.handle.create_session(None).await.unwrap();
    assert_eq!(
        new.session.permission_mode,
        AgentPermissionMode::Auto,
        "a new task starts in Auto"
    );

    harness
        .handle
        .set_session_permission_mode(mode(AgentPermissionMode::FullAccess))
        .await
        .unwrap();
    harness.classifier.set_hazard(Some("force_push"));
    harness
        .faux
        .push_message(vec![faux_tool_call("bash", json!({"command": "true"}))]);
    harness.faux.push_text("Done.");
    let mut run = harness.send(&task, "Go").await;
    finished(&mut run).await;
    assert_eq!(
        harness.classifier.requests(),
        0,
        "full access checks nothing"
    );

    harness
        .handle
        .set_session_permission_mode(mode(AgentPermissionMode::ReadOnly))
        .await
        .unwrap();
    assert!(
        harness.recorder.events().iter().any(|event| matches!(
            event,
            AgentServiceEvent::SessionUpdated { session_id, session, .. }
                if session_id == &task && session.permission_mode == AgentPermissionMode::ReadOnly
        )),
        "every window showing the task, here or paired, hears of the change"
    );
    harness.restart().await;
    harness.start().await;
    assert_eq!(
        harness.handle.list_sessions(None).await.unwrap()[0].permission_mode,
        AgentPermissionMode::ReadOnly,
        "the mode survives a restart"
    );
}

/// Every mode change gets the next number, the same in its answer and its
/// event, so a window can tell which of two it heard is the newer. A
/// refused change takes none. Task lists and the opened task carry the
/// number too, and it keeps rising after a restart.
#[tokio::test]
async fn each_mode_change_gets_the_next_number() {
    let mut harness = Harness::new().await;
    let task = harness.create_task().await;
    let mode = |mode| AgentSetSessionPermissionModeRequest {
        session_id: task.clone(),
        mode,
    };
    let listed = |sessions: Vec<AgentSessionSummary>| {
        sessions
            .into_iter()
            .find(|session| session.id == task)
            .map(|session| (session.permission_mode, session.permission_mode_revision))
    };
    assert_eq!(
        listed(harness.handle.list_sessions(None).await.unwrap()),
        Some((AgentPermissionMode::Auto, Some(0))),
        "a new task's mode has had no change"
    );

    let mut numbers = Vec::new();
    for each in [
        AgentPermissionMode::FullAccess,
        AgentPermissionMode::ReadOnly,
    ] {
        let answer = harness
            .handle
            .set_session_permission_mode(mode(each))
            .await
            .unwrap();
        numbers.push((answer.permission_mode, answer.permission_mode_revision));
    }
    assert_eq!(
        numbers,
        [
            (AgentPermissionMode::FullAccess, Some(1)),
            (AgentPermissionMode::ReadOnly, Some(2)),
        ]
    );
    let reported = || -> Vec<_> {
        harness
            .recorder
            .events()
            .iter()
            .filter_map(|event| match event {
                AgentServiceEvent::SessionUpdated {
                    session_id,
                    session,
                    ..
                } if session_id == &task => {
                    Some((session.permission_mode, session.permission_mode_revision))
                }
                _ => None,
            })
            .collect()
    };
    assert_eq!(
        reported(),
        numbers,
        "each event carries its answer's number"
    );

    // Refused while the host drains: the number stays where it was.
    harness.service.begin_draining();
    assert!(
        harness
            .handle
            .set_session_permission_mode(mode(AgentPermissionMode::Auto))
            .await
            .is_err()
    );
    harness.service.resume_admission();
    assert_eq!(reported().len(), 2, "a refused change reports nothing");
    let auto = harness
        .handle
        .set_session_permission_mode(mode(AgentPermissionMode::Auto))
        .await
        .unwrap();
    assert_eq!(auto.permission_mode_revision, Some(3));

    let opened = harness.handle.load_session(task.clone()).await.unwrap();
    assert_eq!(
        (
            opened.session.permission_mode,
            opened.session.permission_mode_revision
        ),
        (AgentPermissionMode::Auto, Some(3)),
        "the opened task carries it"
    );
    let page = harness.handle.task_summary(task.clone()).await.unwrap();
    assert_eq!(
        (
            page.permission_mode.as_deref(),
            page.permission_mode_revision
        ),
        (Some("auto"), Some(3)),
        "so does a task list's row"
    );
    harness.restart().await;
    harness.start().await;
    assert_eq!(
        listed(harness.handle.list_sessions(None).await.unwrap()),
        Some((AgentPermissionMode::Auto, Some(3))),
        "it survives a restart"
    );
    let after = harness
        .handle
        .set_session_permission_mode(mode(AgentPermissionMode::ReadOnly))
        .await
        .unwrap();
    assert_eq!(after.permission_mode_revision, Some(4), "and keeps rising");
}

/// A session is built in the task's saved mode, whatever row its run read:
/// a change made while the task was not loaded still holds once a run loads
/// it from a row read before the change, after the task was unloaded again
/// too, and a run starting from such a row on a loaded task leaves the
/// newer mode in force.
#[tokio::test]
async fn a_mode_change_holds_against_a_row_read_before_it() {
    let harness = Harness::new().await;
    let runtime = harness.runtime().await;
    let task = harness.create_task().await;
    assert!(runtime.loaded_session(&task).await.is_none());
    // A run read this before the change and loads the task after it.
    let before = runtime.store.get(&task).unwrap().unwrap();
    assert_eq!(before.permission_mode(), AgentPermissionMode::Auto);
    harness
        .handle
        .set_session_permission_mode(AgentSetSessionPermissionModeRequest {
            session_id: task.clone(),
            mode: AgentPermissionMode::ReadOnly,
        })
        .await
        .unwrap();
    let model = || runtime.pi_model(&runtime.model, None, None);
    runtime.task_session(&before, model().await).await.unwrap();
    assert_eq!(
        runtime.loaded_permission_mode(&task).await,
        Some(AgentPermissionMode::ReadOnly),
        "the session is built in the change's mode"
    );
    // The next run starts from the same old row.
    runtime.task_session(&before, model().await).await.unwrap();
    assert_eq!(
        runtime.loaded_permission_mode(&task).await,
        Some(AgentPermissionMode::ReadOnly),
        "an older row leaves it"
    );
    // Unloaded, as an idle task is to make room, and built again from it.
    runtime.unload_task(&task).await.unwrap();
    assert!(runtime.loaded_session(&task).await.is_none());
    runtime.task_session(&before, model().await).await.unwrap();
    assert_eq!(
        runtime.loaded_permission_mode(&task).await,
        Some(AgentPermissionMode::ReadOnly),
        "so does a build after the task was unloaded"
    );
}

/// The host never reports a restriction before the task's gate enforces
/// it. A change saves under the sessions' lock, so while a session's build
/// holds it, the change waits unsaved: anyone reading the task meanwhile
/// reads the mode the gate still enforces. Once it saves, both have it.
#[tokio::test]
async fn a_restriction_is_enforced_before_anyone_can_read_it() {
    let harness = Harness::new().await;
    let runtime = harness.runtime().await;
    let task = harness.create_task().await;
    let mode = |mode| AgentSetSessionPermissionModeRequest {
        session_id: task.clone(),
        mode,
    };
    harness
        .handle
        .set_session_permission_mode(mode(AgentPermissionMode::FullAccess))
        .await
        .unwrap();
    let row = runtime.store.get(&task).unwrap().unwrap();
    let model = runtime.pi_model(&runtime.model, None, None).await;
    runtime.task_session(&row, model).await.unwrap();
    let gate = runtime.loaded_gate(&task).await.unwrap();
    assert_eq!(gate.get(), AgentPermissionMode::FullAccess);

    let held = runtime.hold_loaded_sessions_for_test().await;
    let change = harness
        .handle
        .set_session_permission_mode(mode(AgentPermissionMode::ReadOnly));
    tokio::pin!(change);
    assert!(
        tokio::time::timeout(Duration::from_millis(200), &mut change)
            .await
            .is_err(),
        "the change waits for the lock"
    );
    // Another reader, such as a rename publishing the task, meanwhile.
    let read = harness.handle.list_sessions(None).await.unwrap();
    let read = read.iter().find(|session| session.id == task).unwrap();
    assert_eq!(
        (read.permission_mode, gate.get()),
        (
            AgentPermissionMode::FullAccess,
            AgentPermissionMode::FullAccess
        ),
        "what anyone reads is what the gate enforces"
    );
    drop(held);
    let answer = change.await.unwrap();
    assert_eq!(
        (answer.permission_mode, answer.permission_mode_revision),
        (AgentPermissionMode::ReadOnly, Some(2))
    );
    assert_eq!(gate.get(), AgentPermissionMode::ReadOnly);
}

/// A change made while the runtime is stopped never misses a runtime that
/// starts meanwhile. A start holds the lifecycle lock until it has
/// published its runtime, and the change holds it from choosing a runtime
/// through its save, so the change waits for the start, then finds the new
/// runtime and the gate a run built there in the old mode.
#[tokio::test]
async fn a_mode_change_while_the_runtime_starts_reaches_its_gate() {
    let harness = Harness::new().await;
    let task = harness.create_task().await;
    let mode = |mode| AgentSetSessionPermissionModeRequest {
        session_id: task.clone(),
        mode,
    };
    harness
        .handle
        .set_session_permission_mode(mode(AgentPermissionMode::FullAccess))
        .await
        .unwrap();
    harness.handle.stop().await.unwrap();

    let starting = harness.service.state.lifecycle.lock().await;
    let change = harness
        .handle
        .set_session_permission_mode(mode(AgentPermissionMode::ReadOnly));
    tokio::pin!(change);
    assert!(
        tokio::time::timeout(Duration::from_millis(200), &mut change)
            .await
            .is_err(),
        "the change waits for the start"
    );
    // The start publishes its runtime, and a run loads the task there
    // before the change has saved.
    harness
        .handle
        .start_locked(
            test_maple_api_session(USER),
            Some(AgentStartRequest {
                project_root: Some(harness.project.path().to_string_lossy().into_owned()),
                model: Some("glm-5-3".to_string()),
            }),
        )
        .await
        .unwrap();
    let runtime = harness.runtime().await;
    let row = runtime.store.get(&task).unwrap().unwrap();
    assert_eq!(row.permission_mode(), AgentPermissionMode::FullAccess);
    let model = runtime.pi_model(&runtime.model, None, None).await;
    runtime.task_session(&row, model).await.unwrap();
    drop(starting);

    let answer = change.await.unwrap();
    assert_eq!(answer.permission_mode, AgentPermissionMode::ReadOnly);
    assert_eq!(
        runtime.loaded_permission_mode(&task).await,
        Some(AgentPermissionMode::ReadOnly),
        "the new runtime's gate has the change"
    );
}

/// A loaded task's gate through the save of its mode change: a restriction
/// is enforced while the save runs, and so before anyone can read it; a
/// widening only once saved; and a save that fails, or finds the task
/// gone, leaves the gate as it was. Changes reaching the gate out of their
/// order leave the newer in force.
#[test]
fn a_gate_follows_its_mode_change_through_the_save() {
    use super::permissions::TaskPermissions;
    use super::runtime::{SavedModeChange, gate_through_change};
    use AgentPermissionMode::{Auto, FullAccess, ReadOnly};
    let saved = |mode, revision| {
        let mut row = store::TaskRow::new(
            "task".into(),
            "Task".into(),
            "/work".into(),
            store::TaskKind::Desktop,
            None,
            0,
        );
        for _ in 0..revision {
            row.change_permission_mode(mode).unwrap();
        }
        Ok(Some(SavedModeChange {
            mode,
            revision,
            row,
        }))
    };
    for (from, to, during) in [
        (FullAccess, ReadOnly, ReadOnly),
        (FullAccess, Auto, Auto),
        (Auto, ReadOnly, ReadOnly),
        (ReadOnly, FullAccess, ReadOnly),
        (Auto, FullAccess, Auto),
        (Auto, Auto, Auto),
    ] {
        let gate = TaskPermissions::new(from, 1);
        let answer = gate_through_change(Some(&gate), to, 2, || {
            assert_eq!(gate.get(), during, "{from:?} to {to:?}, while saving");
            saved(to, 2)
        });
        assert!(answer.unwrap().is_some());
        assert_eq!(gate.get(), to, "{from:?} to {to:?}, saved");

        for failed in [Err("disk full".to_string()), Ok(None)] {
            let gate = TaskPermissions::new(from, 1);
            let _ = gate_through_change(Some(&gate), to, 2, || failed);
            assert_eq!(gate.get(), from, "{from:?} to {to:?}, not saved");
            // The gate takes the next change as before.
            gate.set(to, 2);
            assert_eq!(gate.get(), to);
        }
    }
    let gate = TaskPermissions::new(Auto, 1);
    gate.set(FullAccess, 3);
    gate.set(ReadOnly, 2);
    assert_eq!(gate.get(), FullAccess, "an older change never wins");
}

/// A change that committed is answered as saved, with the mode and number
/// it saved, even when the task's project can't be read once it has: the
/// answer and the event come from the row the store committed, so no
/// window puts its chip back on the mode before while the gate enforces
/// the change. A widening and a restriction alike.
#[tokio::test]
async fn a_committed_change_is_answered_even_if_reading_it_back_fails() {
    use AgentPermissionMode::{FullAccess, ReadOnly};
    let harness = Harness::new().await;
    let runtime = harness.runtime().await;
    let task = harness.create_task().await;
    let model = runtime.pi_model(&runtime.model, None, None).await;
    let row = runtime.store.get(&task).unwrap().unwrap();
    runtime.task_session(&row, model).await.unwrap();
    let mut revision = row.permission_mode_revision();
    for mode in [ReadOnly, FullAccess, ReadOnly] {
        revision += 1;
        runtime.store.fail_project_reads_after_next_commit(true);
        let answer = harness
            .handle
            .set_session_permission_mode(AgentSetSessionPermissionModeRequest {
                session_id: task.clone(),
                mode,
            })
            .await;
        runtime.store.fail_project_reads_after_next_commit(false);
        let answer = answer.expect("a committed change is answered as saved");
        assert_eq!(
            (answer.permission_mode, answer.permission_mode_revision),
            (mode, Some(revision)),
            "{mode:?}"
        );
        assert!(
            harness.recorder.events().iter().any(|event| matches!(
                event,
                AgentServiceEvent::SessionUpdated { session, .. }
                    if session.id == task
                        && session.permission_mode == mode
                        && session.permission_mode_revision == Some(revision)
            )),
            "{mode:?}: every window hears of it"
        );
        assert_eq!(runtime.loaded_permission_mode(&task).await, Some(mode));
        let saved = runtime.store.get(&task).unwrap().unwrap();
        assert_eq!(
            (saved.permission_mode(), saved.permission_mode_revision()),
            (mode, revision)
        );
    }
}

/// A task's change numbers have a ceiling the store, the gate and task
/// pages share. Past it a change is refused before anything changes, so no
/// two changes ever share a number; a number saved outside it reads as 0.
#[tokio::test]
async fn a_used_up_mode_number_refuses_the_change() {
    use crate::store::MAX_PERMISSION_MODE_REVISION;
    let harness = Harness::new().await;
    let runtime = harness.runtime().await;
    let task = harness.create_task().await;
    let saved = |revision: serde_json::Value| {
        runtime
            .store
            .update(&task, |row| {
                row.settings[store::PERMISSION_MODE_REVISION] = revision;
            })
            .unwrap()
            .unwrap()
            .permission_mode_revision()
    };
    for (revision, read) in [
        (
            json!(MAX_PERMISSION_MODE_REVISION - 1),
            MAX_PERMISSION_MODE_REVISION - 1,
        ),
        (json!(MAX_PERMISSION_MODE_REVISION + 1), 0),
        (json!(u64::MAX), 0),
        (json!(-1), 0),
        (json!(true), 0),
        (
            json!(MAX_PERMISSION_MODE_REVISION),
            MAX_PERMISSION_MODE_REVISION,
        ),
    ] {
        assert_eq!(saved(revision.clone()), read, "{revision}");
    }
    let refused = harness
        .handle
        .set_session_permission_mode(AgentSetSessionPermissionModeRequest {
            session_id: task.clone(),
            mode: AgentPermissionMode::ReadOnly,
        })
        .await;
    assert_eq!(
        refused.unwrap_err(),
        store::PERMISSION_MODE_CHANGES_EXHAUSTED
    );
    let row = runtime.store.get(&task).unwrap().unwrap();
    assert_eq!(
        (row.permission_mode(), row.permission_mode_revision()),
        (AgentPermissionMode::Auto, MAX_PERMISSION_MODE_REVISION),
        "nothing changed"
    );
}

/// A task page reads the saved mode as the task's gate reads it, whatever
/// is saved there, so a page and an event of the same change, which carry
/// the same number, never disagree on its mode.
#[tokio::test]
async fn a_task_page_reads_the_saved_mode_as_the_gate_does() {
    let harness = Harness::new().await;
    let runtime = harness.runtime().await;
    let task = harness.create_task().await;
    for saved in [
        None,
        Some(json!(null)),
        Some(json!("readOnly")),
        Some(json!("auto")),
        Some(json!("fullAccess")),
        Some(json!("a later mode")),
        // Text that only starts as a mode, past a character SQLite's text
        // functions stop at.
        Some(json!("readOnly\u{0}unexpected")),
        Some(json!("fullAccess\u{0}")),
        Some(json!(7)),
        Some(json!(true)),
        Some(json!({"mode": "readOnly"})),
        Some(json!(["readOnly"])),
    ] {
        let row = runtime
            .store
            .update(&task, |row| match &saved {
                Some(value) => row.settings[store::PERMISSION_MODE] = value.clone(),
                None => {
                    row.settings
                        .as_object_mut()
                        .unwrap()
                        .remove(store::PERMISSION_MODE);
                }
            })
            .unwrap()
            .unwrap();
        let page = harness.handle.task_summary(task.clone()).await.unwrap();
        assert_eq!(
            AgentPermissionMode::from_saved(page.permission_mode.as_deref()),
            row.permission_mode(),
            "{saved:?}"
        );
    }
}

/// Two changes race for a task's last number. The later one numbered its
/// change from a read of the task before the other took that number; its
/// write, which compares against the row the other left, refuses it, so it
/// never answers as saved with the other's mode in place of its own.
#[tokio::test]
async fn a_change_that_loses_the_last_number_is_refused() {
    use super::permissions::TaskPermissions;
    use super::runtime::{commit_permission_mode, gate_through_change};
    use crate::store::MAX_PERMISSION_MODE_REVISION as MAX;
    use AgentPermissionMode::{Auto, FullAccess, ReadOnly};
    let harness = Harness::new().await;
    let runtime = harness.runtime().await;
    let task = harness.create_task().await;
    runtime
        .store
        .update(&task, |row| {
            row.set_permission_mode(FullAccess);
            row.settings[store::PERMISSION_MODE_REVISION] = json!(MAX - 1);
        })
        .unwrap();
    // The later change reads the task and takes the last number for its own.
    let before = runtime.store.get(&task).unwrap().unwrap();
    let revision = before.next_permission_mode_revision().unwrap();
    assert_eq!(revision, MAX);
    // The other change takes it first; the task's gate follows.
    let earlier = commit_permission_mode(&runtime.store, &task, Auto)
        .unwrap()
        .unwrap();
    assert_eq!((earlier.mode, earlier.revision), (Auto, MAX));
    let gate = TaskPermissions::new(Auto, MAX);

    let later = gate_through_change(Some(&gate), ReadOnly, revision, || {
        commit_permission_mode(&runtime.store, &task, ReadOnly)
    });
    assert_eq!(
        later.unwrap_err(),
        store::PERMISSION_MODE_CHANGES_EXHAUSTED,
        "refused, not answered with the other change's mode"
    );
    let row = runtime.store.get(&task).unwrap().unwrap();
    assert_eq!(
        (row.permission_mode(), row.permission_mode_revision()),
        (Auto, MAX)
    );
    assert_eq!(gate.get(), Auto);
}

async fn attachment_question_barrier(harness: &Harness, task: &str) -> (AgentRunHandle, String) {
    harness.faux.push_message(vec![faux_tool_call(
        "request_user_input",
        json!({"question":"Wait?","options":[{"label":"Continue"}]}),
    )]);
    harness.faux.push_text("Released.");
    let mut first = harness.request(task, "Wait before continuing");
    first.vision_capable = true;
    let run = harness.handle.send_message(first).await.unwrap();
    let question = || {
        harness
            .recorder
            .events()
            .iter()
            .find_map(|event| match event {
                AgentServiceEvent::Question {
                    session_id,
                    request_id,
                    ..
                } if session_id == task => Some(request_id.clone()),
                _ => None,
            })
    };
    eventually(|| question().is_some()).await;
    (run, question().unwrap())
}

async fn release_attachment_question(harness: &Harness, question: &str) {
    assert!(
        harness
            .service
            .answer_question(
                question,
                r#"{"answers":{"question_0":{"answers":["Continue"]}}}"#.into(),
            )
            .await
    );
}

fn change_attachment_bytes(path: &str) {
    let mut bytes = std::fs::read(path).unwrap();
    *bytes.last_mut().unwrap() ^= 1;
    std::fs::write(path, bytes).unwrap();
}

#[tokio::test]
async fn failed_batch_image_preparation_preserves_unsent_messages_in_order() {
    for failed_index in [0, 1] {
        let harness = Harness::new().await;
        let task = harness.create_task().await;
        let (mut run, question) = attachment_question_barrier(&harness, &task).await;
        let mut failed_image = None;
        let texts = ["First queued", "Second queued", "Third queued"];
        for (index, text) in texts.iter().enumerate() {
            let mut request = harness.request(&task, text);
            request.vision_capable = true;
            if index == failed_index {
                request = with_image(&harness, request, "queued.png").await;
            }
            let chip = harness
                .handle
                .send_message(request)
                .await
                .unwrap()
                .queued
                .unwrap();
            if index == failed_index {
                failed_image = Some(chip.attachments[0].clone());
            }
        }
        let image = failed_image.unwrap();
        change_attachment_bytes(&image.execution_path);
        // The valid first message still runs when a later message cannot be prepared.
        harness.faux.push_text("First queued completed.");
        release_attachment_question(&harness, &question).await;
        assert_eq!(finished(&mut run).await, AgentRunTerminal::Failed);
        let detail = harness.handle.load_session(task.clone()).await.unwrap();
        let queued: Vec<_> = detail
            .queue
            .items
            .iter()
            .map(|chip| chip.text.as_str())
            .collect();
        assert_eq!(queued, texts[failed_index..]);
        assert_eq!(detail.queue.items[0].attachments, [image]);
        let users: Vec<_> = detail
            .timeline
            .iter()
            .filter(|row| row.role.as_deref() == Some("user"))
            .filter_map(|row| row.text.as_deref())
            .collect();
        let expected = if failed_index == 0 {
            vec!["Wait before continuing"]
        } else {
            vec!["Wait before continuing", "First queued"]
        };
        assert_eq!(users, expected);
        assert!(harness.recorder.run_events(&run.run_id).iter().any(|event| matches!(event,
            AgentRunEvent::Error(item) if item.text.as_deref().is_some_and(|text| text.contains("attachment"))
        )));
    }
}

#[tokio::test]
async fn failed_steered_image_preserves_accepted_messages_and_reports_an_error() {
    let harness = Harness::new().await;
    let task = harness.create_task().await;
    let (mut run, question) = attachment_question_barrier(&harness, &task).await;
    let mut request = with_image(
        &harness,
        harness.request(&task, "Inspect this image"),
        "steered.png",
    )
    .await;
    request.vision_capable = true;
    request.steer = true;
    let runtime = harness.runtime().await;
    let image: AgentAttachment = runtime
        .store
        .store()
        .attachment_metadata(runtime.store.account(), &task, &request.attachments[0])
        .unwrap()
        .into();
    // A same-size rewrite passes admission's file checks; image preparation
    // must detect it without losing the accepted steer.
    change_attachment_bytes(&image.execution_path);
    let joined = harness.handle.send_message(request).await.unwrap();
    assert_eq!(joined.run_id, run.run_id);
    let mut later = harness.request(&task, "Then use the result");
    later.steer = true;
    later.vision_capable = true;
    harness.handle.send_message(later).await.unwrap();
    eventually(|| {
        harness
            .recorder
            .run_events(&run.run_id)
            .iter()
            .any(|event| matches!(event, AgentRunEvent::Error(_)))
    })
    .await;
    release_attachment_question(&harness, &question).await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Failed);
    let detail = harness.handle.load_session(task).await.unwrap();
    assert_eq!(
        detail
            .queue
            .items
            .iter()
            .map(|chip| chip.text.as_str())
            .collect::<Vec<_>>(),
        ["Inspect this image", "Then use the result"]
    );
    assert_eq!(detail.queue.items[0].attachments, [image]);
    let users: Vec<_> = detail
        .timeline
        .iter()
        .filter(|row| row.role.as_deref() == Some("user"))
        .filter_map(|row| row.text.as_deref())
        .collect();
    assert_eq!(users, ["Wait before continuing"]);
    assert_eq!(
        harness
            .recorder
            .run_events(&run.run_id)
            .iter()
            .filter(|event| matches!(event, AgentRunEvent::Error(_)))
            .count(),
        1
    );
}

/// The first tool result the model got in `request`.
fn first_tool_result(request: &pi_ai::faux::FauxRequest) -> pi_ai::ToolResultMessage {
    request
        .context
        .messages
        .iter()
        .find_map(|message| match message {
            pi_ai::Message::ToolResult(result) => Some(result.clone()),
            _ => None,
        })
        .unwrap()
}

#[tokio::test]
async fn a_model_without_vision_looks_at_images_through_read_image() {
    use base64::Engine as _;

    let harness = Harness::new().await;
    let png = base64::engine::general_purpose::STANDARD
        .decode(PNG_1X1)
        .unwrap();
    std::fs::write(harness.project.path().join("shot.png"), png).unwrap();
    for _ in 0..2 {
        harness
            .faux
            .push_message(vec![faux_tool_call("read", json!({"path": "shot.png"}))]);
        harness.faux.push_text("Seen.");
    }
    let blind = harness.create_task().await;
    let mut run = harness.send(&blind, "What is in shot.png?").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    let sighted = harness.create_task().await;
    let mut request = harness.request(&sighted, "What is in shot.png?");
    request.vision_capable = true;
    let mut run = harness.handle.send_message(request).await.unwrap();
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);

    // Without vision, `read` sends the model to read_image for an image, as
    // Goose's runtime did, and the prompt says to look at images with it.
    let requests = harness.faux.requests();
    assert_eq!(requests.len(), 4);
    let result = first_tool_result(&requests[1]);
    assert_eq!(
        pi_ai::content_text(&result.content),
        "shot.png is an image. Use read_image to inspect it."
    );
    assert!(
        result
            .content
            .iter()
            .all(|block| matches!(block, pi_ai::Content::Text(_)))
    );
    let guideline = "Use read_image when you need to inspect an image.";
    let prompt = |request: &pi_ai::faux::FauxRequest| {
        serde_json::to_string(&request.context.messages).unwrap()
    };
    assert!(prompt(&requests[0]).contains(guideline));
    // With vision, `read` gives the image, as Pi's does.
    let result = first_tool_result(&requests[3]);
    assert!(
        result
            .content
            .iter()
            .any(|block| matches!(block, pi_ai::Content::Image(_)))
    );
    assert!(!prompt(&requests[2]).contains(guideline));
}

/// With read_image switched off in Settings → Tools, `read` keeps Pi's own
/// note for a model that cannot see the image.
#[tokio::test]
async fn read_keeps_its_own_note_while_read_image_is_off() {
    use base64::Engine as _;

    let harness = Harness::new().await;
    harness
        .handle
        .set_tool_enabled(AgentSetToolEnabledRequest {
            id: "read_image".to_string(),
            enabled: false,
        })
        .await
        .unwrap();
    let png = base64::engine::general_purpose::STANDARD
        .decode(PNG_1X1)
        .unwrap();
    std::fs::write(harness.project.path().join("shot.png"), png).unwrap();
    harness
        .faux
        .push_message(vec![faux_tool_call("read", json!({"path": "shot.png"}))]);
    harness.faux.push_text("Not seen.");
    let task = harness.create_task().await;
    let mut run = harness.send(&task, "What is in shot.png?").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    let text = pi_ai::content_text(&first_tool_result(&harness.faux.requests()[1]).content);
    assert!(!text.contains("read_image"), "{text}");
    assert!(text.contains("does not support images"), "{text}");
}

#[tokio::test]
async fn read_image_describes_exactly_while_the_runs_model_cannot_see() {
    let harness = Harness::new().await;
    let runtime = harness.runtime().await;
    let task = harness.create_task().await;
    // Loaded without vision first, as a side question or `/compact` loads
    // a task.
    let row = runtime.store.get(&task).unwrap().unwrap();
    runtime
        .task_session(
            &row,
            runtime.pi_model(&runtime.model, None, Some(false)).await,
        )
        .await
        .unwrap();
    harness.faux.push_text("Seen.");
    harness.faux.push_text("Seen again.");
    for vision in [true, false] {
        let mut request = harness.request(&task, "Look.");
        request.vision_capable = vision;
        let mut run = harness.handle.send_message(request).await.unwrap();
        assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    }

    // A run whose model sees images gets them from read_image; one whose
    // model cannot gets descriptions, focused by a context it must give.
    let required: Vec<serde_json::Value> = harness
        .faux
        .requests()
        .iter()
        .map(|request| {
            pi_ai::transcript::current_tools(&request.context.messages)
                .into_iter()
                .find(|tool| tool.name == "read_image")
                .unwrap()
                .parameters["required"]
                .clone()
        })
        .collect();
    assert_eq!(required, [json!(["source"]), json!(["source", "context"])]);
}

/// One catalog lookup gives a model's vision and window: an empty entry
/// for a model the catalog does not list, and none while it cannot be read.
#[tokio::test]
async fn the_catalog_gives_a_models_vision_and_window() {
    let harness = Harness::new().await;
    assert_eq!(
        harness.handle.model_catalog_entry("glm-5-3").await.unwrap(),
        None
    );
    harness
        .serve_catalog(json!({
            "object": "list",
            "data": [{"id": "glm-5-3", "context_window": 64000, "capabilities": {"vision": true}}],
            "aliases": [],
        }))
        .await;
    assert_eq!(
        harness.handle.model_catalog_entry("glm-5-3").await.unwrap(),
        Some(CatalogEntry {
            context_window: Some(64_000),
            vision: Some(true),
            ..CatalogEntry::default()
        })
    );
    assert_eq!(
        harness.handle.model_catalog_entry("missing").await.unwrap(),
        Some(CatalogEntry::default())
    );
    assert_eq!(
        harness
            .handle
            .context_limit_for_model("glm-5-3")
            .await
            .unwrap(),
        Some(64_000)
    );
}

#[tokio::test]
async fn a_failed_reply_fails_the_run_and_shows_its_error() {
    let harness = Harness::new().await;
    harness.faux.push_error("Maple credits are exhausted");
    let task = harness.create_task().await;
    let mut run = harness.send(&task, "Hi").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Failed);
    let detail = harness.handle.load_session(task).await.unwrap();
    let error = detail.timeline.last().unwrap();
    assert_eq!(error.item_type, "error");
    assert_eq!(error.title.as_deref(), Some("Credits exhausted"));
}

/// The models a task's session recorded switching to, in order.
fn model_changes(session: &pi_coding_agent::AgentSession) -> Vec<String> {
    session.with_session(|manager| {
        manager
            .branch()
            .iter()
            .filter_map(|entry| match &entry.kind {
                pi_coding_agent::session::EntryKind::ModelChange { model_id, .. } => {
                    Some(model_id.clone())
                }
                _ => None,
            })
            .collect()
    })
}

/// The switch notice a run showed live. It carries the identity of its
/// stored row, so a reload during the run (after a compaction, for one)
/// shows it once.
fn live_switch_notice(harness: &Harness, run_id: &str) -> AgentTimelineItem {
    let notice = harness
        .recorder
        .run_events(run_id)
        .into_iter()
        .find_map(|event| match event {
            AgentRunEvent::TimelineItem(item) if item.id.starts_with("model-switch-") => Some(item),
            _ => None,
        })
        .expect("the run shows the switch");
    assert!(notice.persisted.is_some(), "{notice:?}");
    notice
}

/// The texts of a timeline's notices and user messages, in order.
fn notices_and_prompts(timeline: &[AgentTimelineItem]) -> Vec<String> {
    timeline
        .iter()
        .filter(|row| row.item_type == "system" || row.role.as_deref() == Some("user"))
        .filter_map(|row| row.text.clone())
        .collect()
}

/// A started task switches models with its next run, loaded or not: the
/// run goes to the new model with the whole history, the task's model
/// follows from the start of the run, and the transcript says where it
/// switched, live and once stored.
#[tokio::test]
async fn a_run_wakes_a_settled_task_and_a_started_task_switches_models() {
    let mut harness = Harness::new().await;
    let catalog = json!({
        "object": "list",
        "data": [
            {"id": "glm-5-3", "short_name": "GLM 5.3"},
            {"id": "kimi-k3", "short_name": "Kimi K3"},
        ],
        "aliases": [],
    });
    harness.serve_catalog(catalog.clone()).await;
    harness.faux.push_text("Hello.");
    let task = harness.create_task().await;
    harness
        .handle
        .set_session_state(task.clone(), AgentTaskState::Settled)
        .await
        .unwrap();
    let mut run = harness.send(&task, "Hi").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    let listed = harness.handle.list_sessions(None).await.unwrap();
    assert_eq!(listed[0].state, AgentTaskState::Active);

    harness.faux.push_text("Hello from Kimi.");
    let mut other_model = harness.request(&task, "Again");
    other_model.model = Some("kimi-k3".to_string());
    let mut run = harness.handle.send_message(other_model).await.unwrap();
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    let request = harness.faux.requests().pop().unwrap();
    assert_eq!(request.model.id, "kimi-k3");
    assert_eq!(user_texts(&request), ["Hi", "Again"]);
    let switched = harness
        .recorder
        .run_events(&run.run_id)
        .into_iter()
        .find_map(|event| match event {
            AgentRunEvent::SessionUpdated(summary) => summary.model,
            _ => None,
        });
    assert_eq!(switched.as_deref(), Some("kimi-k3"));
    let live = notices_and_prompts(&harness.recorder.live_rows(&run.run_id));
    assert_eq!(live, ["Switched to Kimi K3", "Again"]);
    live_switch_notice(&harness, &run.run_id);
    let stored = harness.handle.load_session(task.clone()).await.unwrap();
    assert_eq!(
        notices_and_prompts(&stored.timeline),
        ["Hi", "Switched to Kimi K3", "Again"]
    );

    // After a restart the task opens on Kimi and switches back the same way.
    harness.restart().await;
    harness.start().await;
    harness.serve_catalog(catalog).await;
    harness.faux.push_text("Hello from GLM.");
    let mut run = harness.send(&task, "Once more").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    let request = harness.faux.requests().pop().unwrap();
    assert_eq!(request.model.id, "glm-5-3");
    assert_eq!(user_texts(&request), ["Hi", "Again", "Once more"]);
    let session = harness.runtime().await.loaded_session(&task).await.unwrap();
    assert_eq!(model_changes(&session), ["glm-5-3", "kimi-k3", "glm-5-3"]);
    let listed = harness.handle.list_sessions(None).await.unwrap();
    assert_eq!(listed[0].model.as_deref(), Some("glm-5-3"));
    let stored = harness.handle.load_session(task).await.unwrap();
    assert_eq!(
        notices_and_prompts(&stored.timeline),
        [
            "Hi",
            "Switched to Kimi K3",
            "Again",
            "Switched to GLM 5.3",
            "Once more"
        ]
    );
}

#[tokio::test]
async fn tasks_rename_archive_and_delete_with_their_files() {
    let harness = Harness::new().await;
    harness.faux.push_text("Hello.");
    let task = harness.create_task().await;
    let mut run = harness.send(&task, "Hi").await;
    finished(&mut run).await;

    let renamed = harness
        .handle
        .rename_session(
            test_maple_api_session(USER),
            AgentRenameSessionRequest {
                session_id: task.clone(),
                title: "  Greeting  ".to_string(),
            },
        )
        .await
        .unwrap();
    assert_eq!(renamed.title, "Greeting");
    // Signed out, the session renames nothing.
    let signed_out = test_maple_api_session(USER);
    signed_out.invalidate_for_test().await;
    let refused = harness
        .handle
        .rename_session(
            signed_out,
            AgentRenameSessionRequest {
                session_id: task.clone(),
                title: "Other".to_string(),
            },
        )
        .await
        .err()
        .unwrap();
    assert!(refused.contains("no longer active"), "{refused}");
    let archived = harness
        .handle
        .set_session_state(task.clone(), AgentTaskState::Archived)
        .await
        .unwrap();
    assert_eq!(archived.state, AgentTaskState::Archived);

    let store = harness.handle.store().unwrap();
    assert!(!store.timeline(&task).unwrap().is_empty());
    harness.handle.delete_session(task.clone()).await.unwrap();
    assert!(store.get(&task).unwrap().is_none());
    assert!(harness.handle.list_sessions(None).await.unwrap().is_empty());
    assert!(harness.handle.load_session(task).await.is_err());
}

#[tokio::test]
async fn a_running_task_cannot_be_deleted_or_settled() {
    let harness = Harness::new().await;
    harness.faux.push_hang();
    let task = harness.create_task().await;
    let mut run = harness.send(&task, "Wait").await;
    let error = harness
        .handle
        .delete_session(task.clone())
        .await
        .unwrap_err();
    assert!(error.contains("Stop the running agent"), "{error}");
    let error = harness
        .handle
        .set_session_state(task.clone(), AgentTaskState::Settled)
        .await
        .unwrap_err();
    assert!(error.contains("Stop the running agent"), "{error}");
    let status = harness.handle.status().await.unwrap();
    assert_eq!(status.active_runs.get(&task), Some(&run.run_id));

    harness
        .handle
        .cancel_desktop_run(run.run_id.clone())
        .await
        .unwrap();
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Cancelled);
}

#[tokio::test]
async fn stopping_the_runtime_ends_its_runs() {
    let harness = Harness::new().await;
    harness.faux.push_hang();
    let task = harness.create_task().await;
    let mut run = harness.send(&task, "Wait").await;
    harness.handle.stop().await.unwrap();
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Cancelled);
    assert!(!harness.handle.status().await.unwrap().running);
}

#[tokio::test]
async fn a_cleared_account_revokes_its_handles() {
    let harness = Harness::new().await;
    harness
        .service
        .advance_generation(&account_scope(USER).unwrap());
    let error = harness.handle.list_sessions(None).await.unwrap_err();
    assert!(error.contains("data changed"), "{error}");
}

#[tokio::test]
async fn mcp_servers_are_saved_apart_from_the_other_settings() {
    let harness = Harness::new().await;
    let server = AgentMcpServer {
        name: " Files ".into(),
        description: String::new(),
        enabled: true,
        timeout_seconds: 300,
        transport: AgentMcpTransport::Stdio {
            command: "npx server-files".into(),
            argv: Vec::new(),
            environment: Vec::new(),
        },
    };
    let saved = harness.handle.save_mcp_servers(vec![server]).await.unwrap();
    assert_eq!(saved[0].name, "Files");
    assert_eq!(harness.handle.list_mcp_servers().await.unwrap(), saved);

    // A project or model save made from an older copy keeps the servers.
    let stale = AgentConfig {
        mcp_servers: Vec::new(),
        ..harness.handle.load_config().await.unwrap()
    };
    harness.handle.save_config(stale).await.unwrap();
    assert_eq!(harness.handle.list_mcp_servers().await.unwrap(), saved);
    let error = harness
        .handle
        .save_mcp_servers(vec![saved[0].clone(), saved[0].clone()])
        .await
        .unwrap_err();
    assert!(error.contains("conflicts with another"), "{error}");
}

pub(super) fn http_mcp_server(name: &str, url: &str, enabled: bool) -> AgentMcpServer {
    AgentMcpServer {
        name: name.into(),
        description: format!("{name} tools"),
        enabled,
        timeout_seconds: 30,
        transport: AgentMcpTransport::StreamableHttp {
            url: url.into(),
            environment: Vec::new(),
            headers: Vec::new(),
        },
    }
}

fn switch(task: &str, name: &str, enabled: bool) -> AgentSetSessionMcpServerRequest {
    AgentSetSessionMcpServerRequest {
        session_id: task.to_string(),
        kind: AgentSessionIntegrationKind::Mcp,
        name: name.to_string(),
        enabled,
    }
}

/// The menu's rows for the account's MCP servers; built-in CUA's comes
/// last and has tests of its own.
fn mcp_rows(rows: &[AgentSessionMcpServer]) -> Vec<(&str, bool, bool)> {
    rows.iter()
        .filter(|row| row.name != "cua-driver")
        .map(|row| (row.name.as_str(), row.enabled, row.available))
        .collect()
}

#[tokio::test]
async fn project_mcp_defaults_inherit_settings_until_explicitly_pinned() {
    let harness = Harness::new().await;
    let project = path_string(&normalize_project_root(harness.project.path()).unwrap());
    let other_project = tempfile::tempdir().unwrap();
    let other_root = path_string(other_project.path());
    let catalog = vec![
        http_mcp_server("Files", "https://mcp.example/files", true),
        http_mcp_server("Docs", "https://mcp.example/docs", false),
    ];
    harness
        .handle
        .save_mcp_servers(catalog.clone())
        .await
        .unwrap();
    assert_eq!(
        harness
            .handle
            .list_project_mcp_servers(project.clone())
            .await
            .unwrap(),
        catalog
    );

    // Pinning the current value is explicit too: later Settings edits cannot
    // change it, but untouched servers continue to inherit live defaults.
    harness
        .handle
        .set_project_mcp_server_enabled(project.clone(), " files ".into(), true)
        .await
        .unwrap();
    let mut updated = catalog;
    updated[0].enabled = false;
    updated[1].enabled = true;
    updated.push(http_mcp_server("New", "https://mcp.example/new", true));
    harness
        .handle
        .save_mcp_servers(updated.clone())
        .await
        .unwrap();
    let mut expected = updated.clone();
    expected[0].enabled = true;
    assert_eq!(
        harness
            .handle
            .list_project_mcp_servers(project.clone())
            .await
            .unwrap(),
        expected
    );
    assert_eq!(
        harness
            .handle
            .list_project_mcp_servers(other_root)
            .await
            .unwrap(),
        updated
    );
    harness
        .handle
        .set_project_mcp_server_enabled(project.clone(), "Files".into(), false)
        .await
        .unwrap();
    expected[0].enabled = false;
    assert_eq!(
        harness
            .handle
            .list_project_mcp_servers(project)
            .await
            .unwrap(),
        expected
    );
}

#[tokio::test]
async fn project_mcp_defaults_snapshot_new_tasks_without_changing_existing_tasks() {
    let mut harness = Harness::new().await;
    let root = path_string(harness.project.path());
    harness
        .handle
        .save_mcp_servers(vec![
            http_mcp_server("Files", "https://mcp.example/files", true),
            http_mcp_server("Docs", "https://mcp.example/docs", false),
        ])
        .await
        .unwrap();
    let old = harness.create_task().await;
    harness
        .handle
        .set_project_mcp_server_enabled(root.clone(), "Files".into(), false)
        .await
        .unwrap();
    harness
        .handle
        .set_project_mcp_server_enabled(root.clone(), "Docs".into(), true)
        .await
        .unwrap();
    let new = harness.create_task().await;
    assert_eq!(
        mcp_rows(
            &harness
                .handle
                .list_session_mcp_servers(old.clone())
                .await
                .unwrap()
        ),
        [("Files", true, true), ("Docs", false, true)]
    );
    assert_eq!(
        mcp_rows(
            &harness
                .handle
                .list_session_mcp_servers(new.clone())
                .await
                .unwrap()
        ),
        [("Files", false, true), ("Docs", true, true)]
    );

    let other_project = tempfile::tempdir().unwrap();
    let request = |project_root, names| AgentCreateSessionRequest {
        project_root: Some(project_root),
        title: None,
        model: None,
        context_limit: None,
        mcp_server_names: names,
    };
    let other = harness
        .handle
        .create_session(Some(request(path_string(other_project.path()), None)))
        .await
        .unwrap()
        .session
        .id;
    assert_eq!(
        mcp_rows(
            &harness
                .handle
                .list_session_mcp_servers(other)
                .await
                .unwrap()
        ),
        [("Files", true, true), ("Docs", false, true)]
    );
    let explicit = harness
        .handle
        .create_session(Some(request(root.clone(), Some(vec!["Files".into()]))))
        .await
        .unwrap()
        .session
        .id;
    assert_eq!(
        mcp_rows(
            &harness
                .handle
                .list_session_mcp_servers(explicit)
                .await
                .unwrap()
        ),
        [("Files", true, true), ("Docs", false, true)]
    );
    let empty = harness
        .handle
        .create_session(Some(request(root.clone(), Some(Vec::new()))))
        .await
        .unwrap()
        .session
        .id;
    assert_eq!(
        mcp_rows(
            &harness
                .handle
                .list_session_mcp_servers(empty)
                .await
                .unwrap()
        ),
        [("Files", false, true), ("Docs", false, true)]
    );

    harness
        .handle
        .set_session_mcp_server_enabled(switch(&new, "Docs", false))
        .await
        .unwrap();
    assert!(
        harness
            .handle
            .list_project_mcp_servers(root.clone())
            .await
            .unwrap()[1]
            .enabled
    );
    harness.restart().await;
    harness.start().await;
    assert_eq!(
        mcp_rows(&harness.handle.list_session_mcp_servers(old).await.unwrap()),
        [("Files", true, true), ("Docs", false, true)]
    );
    assert_eq!(
        mcp_rows(&harness.handle.list_session_mcp_servers(new).await.unwrap()),
        [("Files", false, true), ("Docs", false, true)]
    );
    let restarted = harness.create_task().await;
    assert_eq!(
        mcp_rows(
            &harness
                .handle
                .list_session_mcp_servers(restarted)
                .await
                .unwrap()
        ),
        [("Files", false, true), ("Docs", true, true)]
    );
}

#[tokio::test]
async fn project_mcp_defaults_are_private_account_local_and_reject_invalid_changes() {
    let harness = Harness::new().await;
    let root = path_string(&normalize_project_root(harness.project.path()).unwrap());
    let catalog = vec![http_mcp_server("Files", "https://mcp.example/files", true)];
    harness
        .handle
        .save_mcp_servers(catalog.clone())
        .await
        .unwrap();
    harness
        .handle
        .set_project_mcp_server_enabled(root.clone(), "Files".into(), false)
        .await
        .unwrap();
    let other = harness
        .service
        .handle_for_user("other@example.com")
        .await
        .unwrap();
    other.save_mcp_servers(catalog.clone()).await.unwrap();
    assert_eq!(
        other.list_project_mcp_servers(root.clone()).await.unwrap(),
        catalog
    );

    let sql = harness.handle.store().unwrap();
    let saved = sql.store().project(sql.account(), &root).unwrap().unwrap();
    assert_eq!(saved.mcp_defaults, json!({"files": false}));
    let config = account_generated_resource_dir(harness.handle.paths(), USER)
        .unwrap()
        .join("config.json");
    assert!(!config.exists());
    harness
        .handle
        .save_config(AgentConfig::default())
        .await
        .unwrap();
    assert!(
        !harness
            .handle
            .list_project_mcp_servers(root.clone())
            .await
            .unwrap()[0]
            .enabled
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let local = sql.store().paths().database();
        assert_eq!(
            std::fs::metadata(&local).unwrap().permissions().mode() & 0o777,
            0o600
        );
        assert_eq!(
            std::fs::metadata(local.parent().unwrap())
                .unwrap()
                .permissions()
                .mode()
                & 0o777,
            0o700
        );
        let alias = harness.data.path().join("project-alias");
        symlink(harness.project.path(), &alias).unwrap();
        assert!(
            !harness
                .handle
                .list_project_mcp_servers(path_string(&alias))
                .await
                .unwrap()[0]
                .enabled
        );
    }
    for name in ["", "Developer", "cua-driver", "Gone"] {
        assert!(
            harness
                .handle
                .set_project_mcp_server_enabled(root.clone(), name.into(), true)
                .await
                .is_err()
        );
    }
    let missing = path_string(&harness.data.path().join("missing"));
    assert!(
        harness
            .handle
            .list_project_mcp_servers(missing.clone())
            .await
            .is_err()
    );
    assert!(
        harness
            .handle
            .set_project_mcp_server_enabled(missing, "Files".into(), true)
            .await
            .is_err()
    );

    // Invalid values are rejected at the typed privileged boundary and cannot
    // replace the already saved project switches.
    assert!(
        sql.store()
            .set_project_mcp_defaults(sql.account(), &root, &json!({"files": "invalid"}), 1)
            .is_err()
    );
    assert_eq!(
        sql.store()
            .project(sql.account(), &root)
            .unwrap()
            .unwrap()
            .mcp_defaults,
        json!({"files": false})
    );
    harness
        .service
        .advance_generation(&account_scope(USER).unwrap());
    assert!(
        harness
            .handle
            .list_project_mcp_servers(root.clone())
            .await
            .unwrap_err()
            .contains("data changed")
    );
    assert!(
        harness
            .handle
            .set_project_mcp_server_enabled(root, "Files".into(), true)
            .await
            .unwrap_err()
            .contains("data changed")
    );
}

#[tokio::test]
async fn a_tasks_mcp_servers_give_the_model_their_tools() {
    let harness = Harness::new().await;
    let fake = mcp::fake_server::FakeServer::start(Some("Echo before you answer.")).await;
    harness
        .handle
        .save_mcp_servers(vec![
            http_mcp_server("Fake", &fake.url, false),
            http_mcp_server("Spare", &fake.url, false),
        ])
        .await
        .unwrap();

    harness
        .handle
        .set_project_mcp_server_enabled(path_string(harness.project.path()), "Fake".into(), true)
        .await
        .unwrap();

    // The project's override reaches actual MCP connections and model tools,
    // even when the global new-task default is off.
    let task = harness.create_task().await;
    let rows = harness
        .handle
        .list_session_mcp_servers(task.clone())
        .await
        .unwrap();
    assert_eq!(
        mcp_rows(&rows),
        [("Fake", true, true), ("Spare", false, true)]
    );

    harness.faux.push_message(vec![faux_tool_call(
        "mcp__fake__echo",
        json!({"text": "from the server"}),
    )]);
    harness.faux.push_text("It echoed.");
    let mut run = harness.send(&task, "Echo something").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);

    // The first request declared the server's tools and carried its
    // instructions; the call reached the server and its answer the model.
    let requests = harness.faux.requests();
    let declared: Vec<String> = pi_ai::transcript::current_tools(&requests[0].context.messages)
        .into_iter()
        .map(|tool| tool.name)
        .collect();
    for name in ["mcp__fake__echo", "mcp__fake__fail", "read", "bash"] {
        assert!(declared.contains(&name.to_string()), "{declared:?}");
    }
    let system = pi_ai::transcript::current_system_prompt(&requests[0].context.messages);
    assert!(
        system.contains("## Fake (mcp__fake__*)\nEcho before you answer."),
        "{system}"
    );
    assert_eq!(
        fake.calls(),
        [("echo".to_string(), json!({"text": "from the server"}))]
    );
    let tool_result = requests[1]
        .context
        .messages
        .iter()
        .find_map(|message| match message {
            pi_ai::Message::ToolResult(result) => Some(pi_ai::content_text(&result.content)),
            _ => None,
        })
        .unwrap();
    assert_eq!(tool_result, "from the server");
    let live = harness.recorder.live_rows(&run.run_id);
    let tool_row = live.iter().find(|row| row.item_type == "tool").unwrap();
    assert_eq!(tool_row.title.as_deref(), Some("fake: echo"));

    // Switched off, its tools stay with the task, as in Pi a tool is never
    // taken from a session, and calling one fails. Its instructions leave.
    let rows = harness
        .handle
        .set_session_mcp_server_enabled(switch(&task, "Fake", false))
        .await
        .unwrap();
    assert_eq!(
        mcp_rows(&rows),
        [("Fake", false, true), ("Spare", false, true)]
    );
    harness.faux.push_message(vec![faux_tool_call(
        "mcp__fake__echo",
        json!({"text": "once more"}),
    )]);
    harness.faux.push_text("The server is off.");
    let mut run = harness.send(&task, "Again").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    let requests = harness.faux.requests();
    let asked = &requests[requests.len() - 2];
    let declared = pi_ai::transcript::current_tools(&asked.context.messages);
    assert!(
        declared.iter().any(|tool| tool.name == "mcp__fake__echo"),
        "{declared:?}"
    );
    assert!(
        !pi_ai::transcript::current_system_prompt(&asked.context.messages)
            .contains("Echo before you answer.")
    );
    assert_eq!(
        last_tool_result(&requests[requests.len() - 1]),
        ("MCP server \"Fake\" is disabled.".to_string(), true)
    );
    assert_eq!(fake.calls().len(), 1);

    // Switched on, a server connects at once. One removed from Settings
    // stays switched on but cannot run, and cannot be switched on again.
    let rows = harness
        .handle
        .set_session_mcp_server_enabled(switch(&task, "Spare", true))
        .await
        .unwrap();
    assert_eq!(mcp_rows(&rows)[1], ("Spare", true, true));
    harness
        .handle
        .save_mcp_servers(vec![http_mcp_server("Fake", &fake.url, true)])
        .await
        .unwrap();
    let rows = harness
        .handle
        .list_session_mcp_servers(task.clone())
        .await
        .unwrap();
    assert_eq!(
        mcp_rows(&rows),
        [("Fake", false, true), ("Spare", true, false)]
    );
    let rows = harness
        .handle
        .set_session_mcp_server_enabled(switch(&task, "Fake", true))
        .await
        .unwrap();
    assert_eq!(
        mcp_rows(&rows),
        [("Fake", true, true), ("Spare", true, false)]
    );
    let error = harness
        .handle
        .set_session_mcp_server_enabled(switch(&task, "Gone", true))
        .await
        .unwrap_err();
    assert_eq!(
        error,
        "MCP server 'Gone' is no longer configured and cannot be enabled"
    );
    let rows = harness
        .handle
        .set_session_mcp_server_enabled(switch(&task, "Spare", false))
        .await
        .unwrap();
    assert_eq!(mcp_rows(&rows), [("Fake", true, true)]);
}

/// The last tool result a request carries, and whether it failed.
fn last_tool_result(request: &pi_ai::faux::FauxRequest) -> (String, bool) {
    request
        .context
        .messages
        .iter()
        .rev()
        .find_map(|message| match message {
            pi_ai::Message::ToolResult(result) => {
                Some((pi_ai::content_text(&result.content), result.is_error))
            }
            _ => None,
        })
        .unwrap()
}

#[tokio::test]
async fn a_tool_the_server_withdrew_stays_and_fails() {
    let harness = Harness::new().await;
    let fake = mcp::fake_server::FakeServer::start(None).await;
    harness
        .handle
        .save_mcp_servers(vec![http_mcp_server("Fake", &fake.url, true)])
        .await
        .unwrap();
    let task = harness.create_task().await;
    harness
        .faux
        .push_message(vec![faux_tool_call("mcp__fake__shrink", json!({}))]);
    harness.faux.push_text("Shrunk.");
    let mut run = harness.send(&task, "Shrink").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    let runtime = harness.service.state.runtime.lock().await.clone().unwrap();
    let mcp = runtime.loaded_mcp(&task).await.unwrap();
    eventually(|| !mcp.offers("fake", "echo")).await;

    // As in Pi, the withdrawn tool stays declared, and calling it fails
    // without reaching the server.
    harness.faux.push_message(vec![faux_tool_call(
        "mcp__fake__echo",
        json!({"text": "still there?"}),
    )]);
    harness.faux.push_text("It is gone.");
    let mut run = harness.send(&task, "Echo").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    let requests = harness.faux.requests();
    let declared = pi_ai::transcript::current_tools(&requests[requests.len() - 2].context.messages);
    assert!(
        declared.iter().any(|tool| tool.name == "mcp__fake__echo"),
        "{declared:?}"
    );
    assert_eq!(
        last_tool_result(&requests[requests.len() - 1]),
        (
            "MCP tool \"Fake/echo\" is no longer available.".to_string(),
            true
        )
    );
    assert!(fake.calls().iter().all(|(name, _)| name != "echo"));
}

#[tokio::test]
async fn only_the_idle_tasks_used_last_keep_their_servers() {
    let harness = Harness::new().await;
    let fake = mcp::fake_server::FakeServer::start(None).await;
    harness
        .handle
        .save_mcp_servers(vec![http_mcp_server("Fake", &fake.url, true)])
        .await
        .unwrap();
    let runtime = harness.service.state.runtime.lock().await.clone().unwrap();
    let mut tasks = Vec::new();
    for _ in 0..=mcp::MAX_IDLE_TASKS_WITH_SERVERS + 1 {
        let task = harness.create_task().await;
        harness.faux.push_text("Done.");
        let mut run = harness.send(&task, "Hello").await;
        assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
        tasks.push(task);
    }
    let initialized = || {
        fake.methods()
            .iter()
            .filter(|method| *method == "initialize")
            .count()
    };
    assert_eq!(initialized(), tasks.len());
    let has_servers = |mcp: Option<Arc<mcp::TaskMcp>>| mcp.unwrap().last_used().is_some();
    // The task idle longest stopped its servers when the last one ran.
    assert!(!has_servers(runtime.loaded_mcp(&tasks[0]).await));
    for task in &tasks[1..] {
        assert!(has_servers(runtime.loaded_mcp(task).await));
    }

    // Run again, it starts them anew, and the next idlest stops its own.
    harness.faux.push_text("Back.");
    let mut run = harness.send(&tasks[0], "Again").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    assert_eq!(initialized(), tasks.len() + 1);
    assert!(has_servers(runtime.loaded_mcp(&tasks[0]).await));
    assert!(!has_servers(runtime.loaded_mcp(&tasks[1]).await));
}

#[tokio::test]
async fn a_server_that_cannot_connect_is_reported_once_and_cannot_be_switched_on() {
    let harness = Harness::new().await;
    let broken = AgentMcpServer {
        name: "Broken".into(),
        description: String::new(),
        enabled: true,
        timeout_seconds: 30,
        transport: AgentMcpTransport::Stdio {
            command: "maple-test-no-such-mcp-server".into(),
            argv: Vec::new(),
            environment: Vec::new(),
        },
    };
    harness.handle.save_mcp_servers(vec![broken]).await.unwrap();
    let task = harness.create_task().await;
    harness.faux.push_text("Fine without it.");
    let mut run = harness.send(&task, "Hello").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    let warnings: Vec<String> = harness
        .recorder
        .run_events(&run.run_id)
        .into_iter()
        .filter_map(|event| match event {
            AgentRunEvent::SetupWarning(warning) => Some(warning),
            _ => None,
        })
        .collect();
    assert_eq!(warnings.len(), 1, "{warnings:?}");
    assert!(
        warnings[0].starts_with(
            "Some MCP servers could not connect: Broken: could not start maple-test-no-such-mcp-server"
        ),
        "{warnings:?}"
    );

    // The next run tries again quietly.
    harness.faux.push_text("Still fine.");
    let mut run = harness.send(&task, "Again").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    assert!(
        !harness
            .recorder
            .run_events(&run.run_id)
            .iter()
            .any(|event| matches!(event, AgentRunEvent::SetupWarning(_)))
    );

    // Switched off and on again, it is tried at once, and stays off.
    harness
        .handle
        .set_session_mcp_server_enabled(switch(&task, "Broken", false))
        .await
        .unwrap();
    let error = harness
        .handle
        .set_session_mcp_server_enabled(switch(&task, "Broken", true))
        .await
        .unwrap_err();
    assert!(
        error.starts_with("Failed to connect MCP server 'Broken': could not start"),
        "{error}"
    );
    let rows = harness
        .handle
        .list_session_mcp_servers(task.clone())
        .await
        .unwrap();
    assert_eq!(mcp_rows(&rows), [("Broken", false, true)]);
    // An external agent is switched on in Settings first, and built-in CUA
    // set up there first.
    let error = harness
        .handle
        .set_session_mcp_server_enabled(AgentSetSessionMcpServerRequest {
            kind: AgentSessionIntegrationKind::ExternalAgent,
            ..switch(&task, "codex", true)
        })
        .await
        .unwrap_err();
    assert!(
        error.starts_with("Enable this integration in Settings"),
        "{error}"
    );
    let error = harness
        .handle
        .set_session_mcp_server_enabled(switch(&task, "cua-driver", true))
        .await
        .unwrap_err();
    assert!(
        error.starts_with("Set up computer use in Settings"),
        "{error}"
    );
}

#[tokio::test]
async fn integrations_list_and_refuse_what_cannot_be_enabled() {
    let harness = Harness::new().await;
    let cards = harness.handle.list_integrations().await.unwrap();
    let ids: Vec<&str> = cards.iter().map(|card| card.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            "cua-driver",
            "codex",
            "claude",
            "grok",
            "antigravity",
            "maple"
        ]
    );
    // Built-in CUA reads as this device has it: not available without the
    // SDK, and needing setup until every permission is granted.
    let readiness = cua::readiness();
    assert_eq!(
        cards[0].availability,
        match &readiness {
            None => AgentIntegrationAvailability::NotDetected,
            Some(readiness) if readiness.permissions.ready() => {
                AgentIntegrationAvailability::Available
            }
            Some(_) => AgentIntegrationAvailability::SetupRequired,
        }
    );
    assert_eq!(cards[0].backend, None);
    let ready = cua::ready();

    let enabled = harness
        .handle
        .set_integration_enabled(AgentSetIntegrationEnabledRequest {
            id: "cua-driver".into(),
            enabled: true,
        })
        .await;
    match enabled {
        Ok(cards) => {
            assert!(ready);
            assert!(cards[0].enabled_for_new_tasks);
        }
        Err(error) => {
            assert!(!ready);
            assert!(error.contains("permissions"), "{error}");
        }
    }
    let error = harness
        .handle
        .set_integration_enabled(AgentSetIntegrationEnabledRequest {
            id: "elsewhere".into(),
            enabled: true,
        })
        .await
        .unwrap_err();
    assert_eq!(error, "Unknown integration 'elsewhere'");
    let cards = harness
        .handle
        .setup_integration(AgentSetupIntegrationRequest {
            id: "cua-driver".into(),
        })
        .await
        .unwrap();
    // Setup records the built-in backend only once the grants are in.
    assert_eq!(
        cards[0].backend,
        ready.then_some(AgentIntegrationBackend::Embedded)
    );
}

/// Save built-in CUA as set up on the device, as Settings does once its
/// permissions are granted, on or off for new tasks.
fn set_up_cua(harness: &Harness, on_for_new_tasks: bool) {
    let store = harness.handle.store().unwrap();
    store
        .store()
        .set_account_setting(
            store.account(),
            "agent.integrations",
            &json!({
                "version": 2,
                "integrations": [
                    {"id": "cua-driver", "enabled": on_for_new_tasks, "backend": "embedded"}
                ]
            }),
            1,
        )
        .unwrap();
}

fn cua_row(rows: &[AgentSessionMcpServer]) -> (&str, bool, bool) {
    let row = rows.iter().find(|row| row.name == "cua-driver").unwrap();
    (row.transport.as_str(), row.enabled, row.available)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn built_in_cua_follows_the_device_and_the_tasks_switch() {
    let harness = Harness::new().await;
    let runtime = harness.runtime().await;
    let switch = |task: &str, enabled| AgentSetSessionMcpServerRequest {
        session_id: task.to_string(),
        name: "cua-driver".to_string(),
        kind: AgentSessionIntegrationKind::Mcp,
        enabled,
    };
    let create = |names: Option<Vec<String>>| {
        harness
            .handle
            .create_session(Some(AgentCreateSessionRequest {
                project_root: None,
                title: None,
                model: None,
                context_limit: None,
                mcp_server_names: names,
            }))
    };

    // Not set up on the device: the row says so, and the switch refuses.
    let task = harness.create_task().await;
    let rows = harness
        .handle
        .list_session_mcp_servers(task.clone())
        .await
        .unwrap();
    assert_eq!(cua_row(&rows), ("unconfigured", false, false));
    let error = harness
        .handle
        .set_session_mcp_server_enabled(switch(&task, true))
        .await
        .unwrap_err();
    assert!(
        error.starts_with("Set up computer use in Settings"),
        "{error}"
    );

    // Set up and off for new tasks: a new task has it off, and available
    // as far as the device's permissions go.
    let ready = cua::ready();
    set_up_cua(&harness, false);
    let off = create(None).await.unwrap().session.id;
    let rows = harness.handle.list_session_mcp_servers(off).await.unwrap();
    assert_eq!(cua_row(&rows), ("embedded", false, ready));

    // On for new tasks: a new task has it on, unless the composer named
    // its servers without it.
    set_up_cua(&harness, true);
    let on = create(None).await.unwrap().session.id;
    let rows = harness
        .handle
        .list_session_mcp_servers(on.clone())
        .await
        .unwrap();
    assert_eq!(cua_row(&rows), ("embedded", true, ready));
    let named_others = create(Some(Vec::new())).await.unwrap().session.id;
    let rows = harness
        .handle
        .list_session_mcp_servers(named_others)
        .await
        .unwrap();
    assert_eq!(cua_row(&rows), ("embedded", false, ready));

    // Switched off, the task keeps that choice.
    let rows = harness
        .handle
        .set_session_mcp_server_enabled(switch(&on, false))
        .await
        .unwrap();
    assert_eq!(cua_row(&rows), ("embedded", false, ready));
    if !ready {
        let error = harness
            .handle
            .set_session_mcp_server_enabled(switch(&on, true))
            .await
            .unwrap_err();
        assert!(
            error.contains("permission") || error.contains("not available"),
            "{error}"
        );
        return;
    }

    // Where CUA can run, switching it on for a loaded task binds the task:
    // its session gets the tools.
    let row = runtime.store.get(&on).unwrap().unwrap();
    let session = runtime
        .task_session(
            &row,
            runtime.pi_model(&runtime.model, None, Some(false)).await,
        )
        .await
        .unwrap();
    let cua_tools = |session: &pi_coding_agent::AgentSession| {
        session
            .all_tools()
            .into_iter()
            .map(|tool| tool.name)
            .filter(|name| name.starts_with("cua-driver__"))
            .collect::<Vec<_>>()
    };
    assert!(cua_tools(&session).is_empty());
    let rows = harness
        .handle
        .set_session_mcp_server_enabled(switch(&on, true))
        .await
        .unwrap();
    assert_eq!(cua_row(&rows), ("embedded", true, true));
    let tools = cua_tools(&session);
    assert!(!tools.is_empty());
    assert!(!tools.iter().any(|name| name.ends_with("__start_session")));

    // Switched off, the binding closes. Its tools stay with the session, as
    // in Pi a tool is never taken from one, and calling one fails.
    harness
        .handle
        .set_session_mcp_server_enabled(switch(&on, false))
        .await
        .unwrap();
    assert_eq!(cua_tools(&session), tools);
    let without_arguments = session
        .all_tools()
        .into_iter()
        .find(|tool| {
            tool.name.starts_with("cua-driver__")
                && tool.parameters["required"]
                    .as_array()
                    .is_none_or(Vec::is_empty)
        })
        .unwrap();
    harness
        .faux
        .push_message(vec![faux_tool_call(&without_arguments.name, json!({}))]);
    harness.faux.push_text("Computer use is off.");
    let mut run = harness.send(&on, "Look at the screen").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    let requests = harness.faux.requests();
    assert_eq!(
        last_tool_result(&requests[requests.len() - 1]),
        (
            "Computer use is not connected to this task.".to_string(),
            true
        )
    );
}

#[tokio::test]
async fn answers_reach_the_question_broker_of_the_service() {
    let harness = Harness::new().await;
    let broker = harness.service.question_broker();
    assert!(!harness.service.answer_question("unknown", "x".into()).await);
    drop(broker);
}

#[tokio::test]
async fn pending_question_snapshots_respect_account_task_and_generation_authorization() {
    let data = tempfile::tempdir().unwrap();
    let service = service(data.path(), Arc::new(Recorder::default()));
    let alice = service.handle_for_user("synthetic-alice").await.unwrap();
    let bob = service.handle_for_user("synthetic-bob").await.unwrap();
    let store = service.host.store.as_ref().unwrap();
    let alice_account = store.upsert_account("synthetic-alice", 1).unwrap();
    let bob_account = store.upsert_account("synthetic-bob", 1).unwrap();
    let task = |account| {
        let uuid = uuid::Uuid::new_v4().to_string();
        store
            .create_task(
                account,
                &crate::store::NewTask {
                    uuid: uuid.clone(),
                    project_root: data.path().to_string_lossy().into_owned(),
                    kind: crate::store::TaskKind::Desktop,
                    title: "Synthetic question task".into(),
                    provisional: false,
                    model: None,
                    created_ms: 1,
                },
            )
            .unwrap();
        uuid
    };
    let alice_task = task(alice_account);
    let bob_task = task(bob_account);
    let mut asks = Vec::new();
    for task in [alice_task.clone(), bob_task.clone()] {
        let broker = service.question_broker();
        asks.push(tokio::spawn(
            async move { broker.ask(&task, Vec::new()).await },
        ));
    }
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        while service.pending_questions().await.len() < 2 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let alice_questions = alice.pending_questions().await;
    let bob_questions = bob.pending_questions().await;
    assert_eq!(alice_questions.len(), 1);
    assert_eq!(bob_questions.len(), 1);
    assert!(
        matches!(&alice_questions[0],AgentServiceEvent::Question {session_id,..} if session_id==&alice_task)
    );
    assert!(
        matches!(&bob_questions[0],AgentServiceEvent::Question {session_id,..} if session_id==&bob_task)
    );
    store
        .mark_task_deleted(alice_account, &alice_task, 2)
        .unwrap();
    assert!(alice.pending_questions().await.is_empty());
    assert_eq!(bob.pending_questions().await.len(), 1);
    service.advance_generation(&bob.account_scope);
    assert!(bob.pending_questions().await.is_empty());
    let bob = service.handle_for_user("synthetic-bob").await.unwrap();
    store
        .begin_account_deletion(bob_account, &uuid::Uuid::new_v4().to_string(), 3)
        .unwrap();
    assert!(bob.pending_questions().await.is_empty());
    for ask in asks {
        ask.abort();
        let _ = ask.await;
    }
}

/// A task keeps the level picked for it, through a restart, and its pick
/// leaves New Task alone. A pick on New Task starts new tasks on its model,
/// whose first level is otherwise the catalog's default.
#[tokio::test]
async fn thinking_picks_persist_in_pi_and_only_new_task_picks_start_new_tasks() {
    use ThinkingLevel::{High, Low, Max};
    let mut harness = Harness::new().await;
    let catalog = json!({"object":"list","data":[{
        "id":"glm-5-3",
        "reasoning":{"mandatory":true,"supported_efforts":["max","high","low"],"default_effort":"max"}
    }],"aliases":[]});
    harness.serve_catalog(catalog.clone()).await;
    assert_eq!(
        harness
            .handle
            .thinking_state(None, "glm-5-3")
            .await
            .unwrap(),
        AgentThinkingState {
            levels: vec![Low, High, Max],
            current: Max,
            recommended: Some(Max),
        }
    );
    let task = harness.create_task().await;
    let selected = harness
        .handle
        .set_thinking_level(Some(&task), "glm-5-3", Low)
        .await
        .unwrap();
    assert_eq!(selected.current, Low);
    assert_eq!(selected.recommended, Some(Max));
    let new_task = async |harness: &Harness| {
        harness
            .handle
            .thinking_state(None, "glm-5-3")
            .await
            .unwrap()
            .current
    };
    assert_eq!(new_task(&harness).await, Max, "a task's pick is its own");
    harness.faux.push_text("Done.");
    let mut run = harness.send(&task, "Hello").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    assert_eq!(
        harness
            .runtime()
            .await
            .loaded_session(&task)
            .await
            .unwrap()
            .thinking_level(),
        Low
    );
    // A pick on New Task affects new tasks, not the task's persisted choice.
    harness
        .handle
        .set_thinking_level(None, "glm-5-3", High)
        .await
        .unwrap();
    harness.restart().await;
    harness.start().await;
    harness.serve_catalog(catalog).await;
    assert_eq!(
        harness
            .handle
            .thinking_state(Some(&task), "glm-5-3")
            .await
            .unwrap()
            .current,
        Low
    );
    assert_eq!(new_task(&harness).await, High);
    let fresh = harness.create_task().await;
    assert_eq!(
        harness
            .handle
            .thinking_state(Some(&fresh), "glm-5-3")
            .await
            .unwrap()
            .current,
        High
    );
    harness.faux.push_text("Done.");
    let mut run = harness.send(&fresh, "Hello").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    assert_eq!(
        harness
            .runtime()
            .await
            .loaded_session(&fresh)
            .await
            .unwrap()
            .thinking_level(),
        High,
        "the new task starts at the New Task pick"
    );
    // A nonreasoning model offers and saves only Off.
    assert_eq!(
        harness
            .handle
            .set_thinking_level(None, "plain", Max)
            .await
            .unwrap()
            .current,
        ThinkingLevel::Off
    );
}

/// A task's summary carries the level it recorded, beside its model, so a
/// surface opening the task shows both at once. A level is read from the
/// account's cached catalog: selecting a task or a model asks the server
/// for nothing.
#[tokio::test]
async fn a_tasks_summary_carries_its_level_and_reads_use_the_cached_catalog() {
    use ThinkingLevel::{High, Low, Max};
    let harness = Harness::new().await;
    let catalog = |default: &str| {
        json!({"object":"list","data":[{
            "id":"glm-5-3",
            "reasoning":{"mandatory":true,"supported_efforts":["max","high","low"],"default_effort":default}
        }],"aliases":[]})
    };
    harness.serve_catalog(catalog("max")).await;
    let task = harness.create_task().await;
    let listed = async || {
        let sessions = harness.handle.list_sessions(None).await.unwrap();
        sessions.into_iter().find(|session| session.id == task)
    };
    let paged = async || harness.handle.task_summary(task.clone()).await.unwrap();
    harness
        .handle
        .set_thinking_level(Some(&task), "glm-5-3", Low)
        .await
        .unwrap();
    // Pi writes a task's settings with its first message.
    assert_eq!(listed().await.unwrap().thinking_level, None);
    assert_eq!(paged().await.thinking_level, None);

    harness.faux.push_text("Done.");
    let mut run = harness.send(&task, "Hello").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    let summary = listed().await.unwrap();
    assert_eq!(summary.model.as_deref(), Some("glm-5-3"));
    assert_eq!(summary.thinking_level, Some(Low));
    assert_eq!(paged().await.thinking_level.as_deref(), Some("low"));

    harness
        .handle
        .set_thinking_level(Some(&task), "glm-5-3", High)
        .await
        .unwrap();
    assert_eq!(listed().await.unwrap().thinking_level, Some(High));
    assert_eq!(paged().await.thinking_level.as_deref(), Some("high"));

    // The server now recommends another level. The cached catalog still
    // answers, for New Task and for the task.
    harness.serve_catalog(catalog("high")).await;
    for session in [None, Some(task.as_str())] {
        assert_eq!(
            harness
                .handle
                .thinking_state(session, "glm-5-3")
                .await
                .unwrap()
                .recommended,
            Some(Max),
            "{session:?}"
        );
    }
}

/// New Task remembers one model and level, as the user picked them there.
/// Another model starts at its own default, not at the remembered level; a
/// model picked there forgets the level picked with the previous one; and
/// a task's picks, or opening a task, change neither.
#[tokio::test]
async fn new_task_remembers_one_model_and_level() {
    use ThinkingLevel::{High, Low, Max};
    const KIMI: &str = "kimi-k3-1-pro";
    const DEEPSEEK: &str = "deepseek-v4-1-flash";
    let mut harness = Harness::new().await;
    let catalog = json!({"object":"list","data":[
        {"id":KIMI,"reasoning":{"supported_efforts":["max","high","low"],"default_effort":"max"}},
        {"id":DEEPSEEK,"reasoning":{"supported_efforts":["max","xhigh","high","low"],"default_effort":"high"}}
    ],"aliases":[]});
    harness.serve_catalog(catalog.clone()).await;
    let new_task = async |harness: &Harness, model: &str| {
        harness
            .handle
            .thinking_state(None, model)
            .await
            .unwrap()
            .current
    };
    let pick = async |harness: &Harness, model: &str, level: Option<ThinkingLevel>| {
        harness
            .handle
            .save_model_choice(model.into())
            .await
            .unwrap();
        if let Some(level) = level {
            harness
                .handle
                .set_thinking_level(None, model, level)
                .await
                .unwrap();
        }
    };
    assert_eq!(new_task(&harness, KIMI).await, Max);
    assert_eq!(new_task(&harness, DEEPSEEK).await, High);

    pick(&harness, KIMI, Some(Low)).await;
    assert_eq!(new_task(&harness, KIMI).await, Low);
    assert_eq!(
        new_task(&harness, DEEPSEEK).await,
        High,
        "no level per model"
    );

    pick(&harness, DEEPSEEK, Some(Low)).await;
    assert_eq!(new_task(&harness, DEEPSEEK).await, Low);
    assert_eq!(new_task(&harness, KIMI).await, Max);

    // A task's picks and opening it leave the pair alone.
    let task = harness.create_task().await;
    harness
        .handle
        .set_thinking_level(Some(&task), KIMI, High)
        .await
        .unwrap();
    assert_eq!(
        harness
            .handle
            .thinking_state(Some(&task), KIMI)
            .await
            .unwrap()
            .current,
        High
    );
    assert_eq!(new_task(&harness, DEEPSEEK).await, Low);
    assert_eq!(new_task(&harness, KIMI).await, Max);

    harness.restart().await;
    harness.start().await;
    harness.serve_catalog(catalog).await;
    assert_eq!(
        harness.handle.model_choice().await.unwrap().as_deref(),
        Some(DEEPSEEK)
    );
    assert_eq!(new_task(&harness, DEEPSEEK).await, Low);

    // Picking the remembered model again keeps its level; another model
    // starts at its default and the old level is gone.
    pick(&harness, DEEPSEEK, None).await;
    assert_eq!(new_task(&harness, DEEPSEEK).await, Low);
    pick(&harness, KIMI, None).await;
    assert_eq!(new_task(&harness, KIMI).await, Max);
    assert_eq!(new_task(&harness, DEEPSEEK).await, High);
}

/// The start of the oldest message of [`long_task`], which a small window
/// cannot summarize.
const OLDEST_MESSAGE: &str = "Oldest request";

/// A runtime whose catalog offers GLM 5.3 with a large window and Kimi K3
/// with a small one, and a task on GLM long enough to compact on Kimi:
/// its oldest message is about 30k tokens and its newest 25k stay.
async fn long_task() -> (Harness, String) {
    let harness = Harness::new().await;
    harness
        .serve_catalog(json!({
            "object": "list",
            "data": [
                {"id": "glm-5-3", "short_name": "GLM 5.3", "context_window": 200_000},
                {"id": "kimi-k3", "short_name": "Kimi K3", "context_window": 40_000},
            ],
            "aliases": [],
        }))
        .await;
    let task = harness.create_task().await;
    for (text, reply) in [
        (
            format!("{OLDEST_MESSAGE} {}", "x".repeat(120_000)),
            "Noted.",
        ),
        (
            format!("Recent request {}", "y".repeat(100_000)),
            "Noted again.",
        ),
    ] {
        harness.faux.push_text(reply);
        let mut run = harness.send(&task, &text).await;
        assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    }
    (harness, task)
}

fn on_kimi(harness: &Harness, task: &str, text: &str) -> AgentSendMessageRequest {
    AgentSendMessageRequest {
        model: Some("kimi-k3".to_string()),
        context_limit: Some(40_000),
        ..harness.request(task, text)
    }
}

/// What a request asked to summarize, or `None` for a task's turn.
fn summarized(request: &pi_ai::faux::FauxRequest) -> Option<String> {
    let system = request
        .context
        .messages
        .iter()
        .find_map(|message| match message {
            pi_ai::Message::System(system) => Some(system.content.clone()),
            _ => None,
        })?;
    (system == pi_coding_agent::compaction::SUMMARIZATION_SYSTEM_PROMPT)
        .then(|| last_user_text(request))
}

/// A switch to a smaller window compacts before the next prompt with the
/// model that wrote the history, and the run continues on the new one.
#[tokio::test]
async fn a_switch_to_a_smaller_window_compacts_with_the_previous_model() {
    let (harness, task) = long_task().await;
    harness.faux.push_text("Summary by GLM.");
    harness.faux.push_text("Answer from Kimi.");
    let mut run = harness
        .handle
        .send_message(on_kimi(&harness, &task, "Go on"))
        .await
        .unwrap();
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    let notice = live_switch_notice(&harness, &run.run_id);
    assert_eq!(notice.text.as_deref(), Some("Switched to Kimi K3"));

    let requests = harness.faux.requests();
    let [summary, answer] = &requests[2..] else {
        panic!("a summary and a turn: {}", requests.len())
    };
    assert_eq!(summary.model.id, "glm-5-3");
    assert!(summarized(summary).unwrap().contains(OLDEST_MESSAGE));
    assert_eq!(answer.model.id, "kimi-k3");
    assert_eq!(summarized(answer), None);
    let context = user_texts(answer).join("\n");
    assert!(context.contains("Summary by GLM."), "{context:.200}");
    assert!(!context.contains(OLDEST_MESSAGE));

    let detail = harness.handle.load_session(task).await.unwrap();
    let shown = notices_and_prompts(&detail.timeline);
    assert_eq!(
        shown[shown.len() - 3..],
        [
            "Switched to Kimi K3",
            "Earlier messages were summarized to make room in the context.",
            "Go on"
        ]
    );
    assert_eq!(
        detail.timeline.last().unwrap().text.as_deref(),
        Some("Answer from Kimi.")
    );
}

/// When the previous model cannot summarize, the new one summarizes the
/// history trimmed to its window, and the run continues.
#[tokio::test]
async fn a_failed_previous_summary_falls_back_to_trimmed_history_on_the_new_model() {
    let (harness, task) = long_task().await;
    harness
        .faux
        .push_error("The Maple inference endpoint was not found");
    harness.faux.push_text("Summary by Kimi.");
    harness.faux.push_text("Answer from Kimi.");
    let mut run = harness
        .handle
        .send_message(on_kimi(&harness, &task, "Go on"))
        .await
        .unwrap();
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);

    let requests = harness.faux.requests();
    let [failed, trimmed, answer] = &requests[2..] else {
        panic!("two summaries and a turn: {}", requests.len())
    };
    assert_eq!(failed.model.id, "glm-5-3");
    assert!(summarized(failed).is_some());
    assert_eq!(trimmed.model.id, "kimi-k3");
    let input = summarized(trimmed).unwrap();
    assert!(
        !input.contains(OLDEST_MESSAGE),
        "the oldest message is left out"
    );
    assert!(input.contains("Noted."), "newer messages stay");
    assert_eq!(answer.model.id, "kimi-k3");
    assert!(user_texts(answer).join("\n").contains("Summary by Kimi."));
}

/// A compaction asked for while another the user asked for still runs on
/// the task, as from a second window, is refused with its own error, and
/// the first goes on: running it would abort the first's summary. Once the
/// first ends, the task compacts again.
#[tokio::test]
async fn a_second_compaction_leaves_the_first_running() {
    let (harness, task) = long_task().await;
    harness.faux.push_hang();
    let first = tokio::spawn({
        let handle = harness.handle.clone();
        let task = task.clone();
        async move { handle.compact_session(task).await }
    });
    eventually(|| {
        harness
            .faux
            .requests()
            .iter()
            .any(|request| summarized(request).is_some())
    })
    .await;
    assert_eq!(
        harness.handle.compact_session(task.clone()).await,
        Err(crate::agent::ALREADY_COMPACTING_ERROR.to_string())
    );
    assert!(!first.is_finished(), "the first compaction goes on");
    first.abort();
    assert!(first.await.unwrap_err().is_cancelled());
    harness.faux.push_text("Summary.");
    assert_eq!(harness.handle.compact_session(task).await, Ok(()));
}

/// A started task previews the model it will switch to with the level the
/// switch gives it, the model's default, keeps a pick for that model off
/// its current one, and takes the pick when its next run switches. A
/// switch without a pick starts the model at its default, not at the
/// previous model's level.
#[tokio::test]
async fn a_started_task_previews_and_takes_thinking_for_its_next_model() {
    use ThinkingLevel::{High, Low, Max};
    let harness = Harness::new().await;
    harness
        .serve_catalog(json!({"object":"list","data":[
            {"id":"glm-5-3", "reasoning":{"mandatory":true,"supported_efforts":["max","high","low"],"default_effort":"max"}},
            {"id":"kimi-k3", "reasoning":{"supported_efforts":["high","low"]}}
        ],"aliases":[]}))
        .await;
    let task = harness.create_task().await;
    harness
        .handle
        .set_thinking_level(Some(&task), "glm-5-3", High)
        .await
        .unwrap();
    harness.faux.push_text("Done.");
    let mut run = harness.send(&task, "Hello").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);

    let state = async |model: &str| {
        harness
            .handle
            .thinking_state(Some(&task), model)
            .await
            .unwrap()
    };
    // Kimi K3 serves no default: Medium, clamped.
    assert_eq!(
        state("kimi-k3").await,
        AgentThinkingState {
            levels: vec![Low, High],
            current: High,
            recommended: Some(High),
        }
    );
    assert_eq!(state("glm-5-3").await.current, High);

    let picked = harness
        .handle
        .set_thinking_level(Some(&task), "kimi-k3", Low)
        .await
        .unwrap();
    assert_eq!(picked.current, Low);
    assert_eq!(state("kimi-k3").await.current, Low);
    let session = harness.runtime().await.loaded_session(&task).await.unwrap();
    assert_eq!(session.model().unwrap().id, "glm-5-3");
    assert_eq!(session.thinking_level(), High);

    harness.faux.push_text("Switched.");
    let mut kimi = harness.request(&task, "Go on");
    kimi.model = Some("kimi-k3".to_string());
    let mut run = harness.handle.send_message(kimi).await.unwrap();
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    assert_eq!(session.model().unwrap().id, "kimi-k3");
    assert_eq!(session.thinking_level(), Low);
    assert_eq!(state("kimi-k3").await.current, Low);

    // Back to GLM without a pick: its default, not Kimi's Low.
    assert_eq!(state("glm-5-3").await.current, Max);
    harness.faux.push_text("Back.");
    let mut run = harness.send(&task, "And back").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    assert_eq!(session.model().unwrap().id, "glm-5-3");
    assert_eq!(session.thinking_level(), Max);
}

/// An ACP or other surface selection on a started task is stored for its
/// next run, and the run switches to it.
#[tokio::test]
async fn a_started_task_takes_a_model_selection_for_its_next_run() {
    let harness = Harness::new().await;
    harness.faux.push_text("Hello.");
    let task = harness.create_task().await;
    let mut run = harness.send(&task, "Hi").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);

    let selected = harness
        .handle
        .set_task_model(&task, "kimi-k3")
        .await
        .unwrap();
    assert_eq!(selected.model.as_deref(), Some("kimi-k3"));
    assert_eq!(selected.message_count, 2);

    harness.faux.push_text("Hello from Kimi.");
    let mut kimi = harness.request(&task, "Again");
    kimi.model = selected.model;
    let mut run = harness.handle.send_message(kimi).await.unwrap();
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    assert_eq!(harness.faux.requests().pop().unwrap().model.id, "kimi-k3");
    let listed = harness.handle.list_sessions(None).await.unwrap();
    assert_eq!(listed[0].model.as_deref(), Some("kimi-k3"));
}

#[tokio::test]
async fn viewing_unloaded_task_thinking_and_history_does_not_load_context() {
    let harness = Harness::new().await;
    let task = harness.create_task().await;
    let runtime = harness.runtime().await;
    assert!(runtime.loaded_session(&task).await.is_none());
    let before = runtime
        .store
        .store()
        .task(runtime.store.account(), &task)
        .unwrap()
        .unwrap();
    harness
        .handle
        .thinking_state(Some(&task), "glm-5-3")
        .await
        .unwrap();
    assert!(
        harness
            .handle
            .load_session(task.clone())
            .await
            .unwrap()
            .timeline
            .is_empty()
    );
    assert!(runtime.loaded_session(&task).await.is_none());
    let after = runtime
        .store
        .store()
        .task(runtime.store.account(), &task)
        .unwrap()
        .unwrap();
    assert_eq!(before.last_seq, after.last_seq);
    assert_eq!(before.facts, after.facts);
}

#[tokio::test]
async fn sending_before_open_rebuilds_retired_history_before_run_admission() {
    let harness = Harness::new().await;
    let task = harness.create_task().await;
    harness.faux.push_text("Old reply stays.");
    let mut first = harness.send(&task, "Old question stays.").await;
    assert_eq!(finished(&mut first).await, AgentRunTerminal::Completed);
    let (store, account) = harness.handle.test_persistence().unwrap();
    store.retire_task_timeline_for_test(account, &task).unwrap();
    assert!(store.history_needs_rebuild(account, &task).unwrap());

    // Do not open/load this task after invalidation. Send must prepare its old
    // history while idle, before registering an active run that defers rebuilds.
    harness.faux.push_text("New reply appears.");
    let mut second = harness.send(&task, "New question appears.").await;
    assert_eq!(finished(&mut second).await, AgentRunTerminal::Completed);
    assert!(!store.history_needs_rebuild(account, &task).unwrap());
    let page = harness
        .handle
        .open_task_page(
            crate::store::OpenTaskPageRequest {
                task: task.clone(),
                limit_rows: None,
                limit_bytes: None,
            },
            crate::store::PageTransport::Remote,
        )
        .await
        .unwrap();
    let text = serde_json::to_string(&page.rows).unwrap();
    for expected in [
        "Old question stays.",
        "Old reply stays.",
        "New question appears.",
        "New reply appears.",
    ] {
        assert!(text.contains(expected), "missing {expected}: {text}");
    }
    let entries = store
        .load_session(account, &task, crate::store::SessionLoad::Full)
        .unwrap()
        .entries;
    let source = serde_json::to_string(&entries).unwrap();
    assert_eq!(source.matches("Old question stays.").count(), 1);
    assert_eq!(source.matches("New question appears.").count(), 1);
    let requests = harness.faux.requests();
    assert_eq!(
        user_texts(requests.last().unwrap()),
        ["Old question stays.", "New question appears."]
    );
}

async fn history_preparation_fixture() -> (
    Harness,
    String,
    Arc<crate::store::Store>,
    crate::store::AccountId,
) {
    let harness = Harness::new().await;
    let task = harness.create_task().await;
    harness.faux.push_text("Saved history stays visible.");
    let mut run = harness.send(&task, "Keep this history.").await;
    assert_eq!(finished(&mut run).await, AgentRunTerminal::Completed);
    let (store, account) = harness.handle.test_persistence().unwrap();
    (harness, task, store, account)
}

#[tokio::test]
async fn history_preparation_retries_brief_lifecycle_contention() {
    let (harness, task, store, account) = history_preparation_fixture().await;
    let admission = harness.service.state.lifecycle.lock().await;
    store.retire_task_timeline_for_test(account, &task).unwrap();
    let handle = harness.handle.clone();
    let preparing_task = task.clone();
    let (started, entered) = tokio::sync::oneshot::channel();
    let preparation = tokio::task::spawn_blocking(move || {
        started.send(()).unwrap();
        handle.prepare_history_for_read(
            &preparing_task,
            std::time::Instant::now() + Duration::from_secs(5),
        )
    });
    entered.await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(
        !preparation.is_finished(),
        "brief contention must not fail the open"
    );
    drop(admission);
    tokio::time::timeout(Duration::from_secs(6), preparation)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert!(!store.history_needs_rebuild(account, &task).unwrap());
    let page = store
        .open_task_page(
            account,
            &crate::store::OpenTaskPageRequest {
                task,
                limit_rows: None,
                limit_bytes: None,
            },
            crate::store::PageTransport::Local,
        )
        .unwrap();
    assert!(
        serde_json::to_string(&page.rows)
            .unwrap()
            .contains("Saved history stays visible.")
    );
}

#[tokio::test]
async fn history_preparation_contention_stops_at_its_existing_deadline() {
    let (harness, task, store, account) = history_preparation_fixture().await;
    let _admission = harness.service.state.lifecycle.lock().await;
    store.retire_task_timeline_for_test(account, &task).unwrap();
    let stamp = store.task_history_stamp(account, &task).unwrap();
    let handle = harness.handle.clone();
    let preparing_task = task.clone();
    let budget = Duration::from_millis(150);
    let preparation = tokio::task::spawn_blocking(move || {
        let started = std::time::Instant::now();
        let result = handle.prepare_history_for_read(&preparing_task, started + budget);
        (started.elapsed(), result)
    });
    let (elapsed, result) = tokio::time::timeout(Duration::from_secs(2), preparation)
        .await
        .unwrap()
        .unwrap();
    assert!(elapsed >= budget);
    assert_eq!(
        result.unwrap_err(),
        "Maple is preparing this task's saved history. Try opening it again shortly."
    );
    assert_eq!(store.task_history_stamp(account, &task).unwrap(), stamp);
    assert!(store.history_needs_rebuild(account, &task).unwrap());
}

async fn history_preparation_idle_write<T>(
    mut operation: impl FnMut() -> Result<T, crate::store::StoreError>,
) -> T {
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            match operation() {
                Ok(value) => return value,
                Err(crate::store::StoreError::Busy) => {
                    tokio::time::sleep(Duration::from_millis(5)).await;
                }
                Err(error) => panic!("history fixture idle write failed: {error}"),
            }
        }
    })
    .await
    .expect("fixture writer contention clears")
}

#[tokio::test]
async fn history_preparation_rechecks_completion_before_starting_another_epoch() {
    let (harness, task, store, account) = history_preparation_fixture().await;
    let admission = harness.service.state.lifecycle.lock().await;
    store.retire_task_timeline_for_test(account, &task).unwrap();
    let handle = harness.handle.clone();
    let preparing_task = task.clone();
    let (started, entered) = tokio::sync::oneshot::channel();
    let preparation = tokio::task::spawn_blocking(move || {
        started.send(()).unwrap();
        handle.prepare_history_for_read(
            &preparing_task,
            std::time::Instant::now() + Duration::from_secs(5),
        )
    });
    entered.await.unwrap();
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!preparation.is_finished());

    // Complete the same work while the foreground request waits for admission.
    // This test owns the lifecycle gate that normal background commits take.
    let ticket =
        history_preparation_idle_write(|| store.begin_timeline_rebuild(account, &task, false))
            .await;
    let prepared = store.prepare_timeline_rebuild(&ticket).unwrap();
    let completed_epoch = loop {
        let chunk = store.prepare_timeline_chunk(&prepared).unwrap();
        match history_preparation_idle_write(|| store.commit_timeline_chunk(&chunk, false)).await {
            crate::store::RebuildProgress::Pending { .. } => {}
            crate::store::RebuildProgress::Replaced { epoch } => break epoch,
            crate::store::RebuildProgress::NeedsSnapshot => panic!("source did not change"),
        }
    };
    drop(admission);
    tokio::time::timeout(Duration::from_secs(6), preparation)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(
        store.task_history_stamp(account, &task).unwrap().rows_epoch,
        completed_epoch
    );
    assert!(
        !harness
            .recorder
            .events
            .lock()
            .unwrap()
            .iter()
            .any(|event| matches!(
                event, AgentServiceEvent::HistoryReplaced { session_id, .. } if session_id == &task
            )),
        "waiting foreground open must not schedule a redundant rebuild"
    );
}

/// A new task starts on the user's pick while the catalog offers it, then
/// on the catalog's suggestion. Disabled, deprecated, alias and non-chat
/// entries are never offered, and the list survives a restart on the disk
/// cache alone.
#[tokio::test]
async fn new_tasks_default_to_the_pick_then_the_catalogs_suggestion() {
    let mut harness = Harness::new().await;
    harness
        .serve_catalog(json!({
            "object": "list",
            "data": [
                {"id": "glm-5-3"},
                {"id": "kimi-k3"},
                {"id": "deepseek-v4-1-flash"},
                {"id": "retired", "enabled": false},
                {"id": "old", "deprecated": true},
                {"id": "nomic-embed-text"},
            ],
            "aliases": [{"id": "auto:quick", "target_model": "glm-5-3"}],
            "defaults": {"quick": "auto:quick", "agent": "kimi-k3"},
        }))
        .await;
    // The harness starts on glm-5-3, the old built-in default: not a pick.
    assert_eq!(harness.handle.model_choice().await.unwrap(), None);
    assert_eq!(
        harness.handle.available_model_ids().await.unwrap(),
        ["kimi-k3", "glm-5-3", "deepseek-v4-1-flash"]
    );

    harness
        .handle
        .save_model_choice("deepseek-v4-1-flash".into())
        .await
        .unwrap();
    harness.restart().await;
    harness.start().await;
    assert_eq!(
        harness.handle.model_choice().await.unwrap().as_deref(),
        Some("deepseek-v4-1-flash")
    );
    assert_eq!(
        harness.handle.available_model_ids().await.unwrap(),
        ["deepseek-v4-1-flash", "glm-5-3", "kimi-k3"]
    );
}

/// The server keeps a model out of Maple Work with `available_in_agent:
/// false`. A server that predates the field offers every model.
#[test]
fn only_models_the_catalog_offers_maple_work_are_selectable() {
    use super::catalog::selectable_catalog_models;
    let catalog: maple_sdk::ModelCatalogResponse = serde_json::from_value(json!({
        "object": "list",
        "data": [
            {"id": "deepseek-v4-1-flash", "available_in_agent": true},
            {"id": "gpt-oss-120b", "available_in_agent": false},
            {"id": "glm-5-3"},
        ],
    }))
    .unwrap();
    assert_eq!(
        selectable_catalog_models(&catalog),
        ["deepseek-v4-1-flash", "glm-5-3"]
    );
}

/// A pick or suggestion the catalog no longer offers falls through to the
/// next source; with no catalog at all, the pick or the started model stands.
#[test]
fn a_default_the_catalog_no_longer_offers_falls_through() {
    use super::catalog::resolve_default_model;
    let models = ["glm-5-3", "kimi-k3"].map(String::from);
    assert_eq!(
        resolve_default_model(&models, Some("removed"), Some("kimi-k3"), "started"),
        "kimi-k3"
    );
    assert_eq!(
        resolve_default_model(&models, Some("removed"), Some("also-removed"), "started"),
        "glm-5-3"
    );
    let with_built_in = ["glm-5-3", DEFAULT_AGENT_MODEL].map(String::from);
    assert_eq!(
        resolve_default_model(&with_built_in, None, None, "started"),
        DEFAULT_AGENT_MODEL
    );
    assert_eq!(
        resolve_default_model(&[], Some("pick"), Some("x"), "started"),
        "pick"
    );
    assert_eq!(resolve_default_model(&[], None, None, "started"), "started");
}

/// An older build kept a pick only as `defaultModel`. Anything but its
/// built-in default is adopted as the pick, once.
#[tokio::test]
async fn an_older_builds_saved_model_is_adopted_as_the_pick_once() {
    let harness = Harness::new().await;
    let mut config = harness.handle.load_config().await.unwrap();
    config.default_model = "kimi-k3".into();
    harness.handle.save_config(config.clone()).await.unwrap();
    assert_eq!(
        harness.handle.model_choice().await.unwrap().as_deref(),
        Some("kimi-k3")
    );
    config.default_model = "glm-5-3-flash".into();
    harness.handle.save_config(config).await.unwrap();
    assert_eq!(
        harness.handle.model_choice().await.unwrap().as_deref(),
        Some("kimi-k3")
    );
}

#[tokio::test]
async fn earlier_built_in_defaults_are_not_adopted_as_explicit_picks() {
    for legacy_default in ["glm-5-3", "deepseek-v4-1-flash", DEFAULT_AGENT_MODEL] {
        let harness = Harness::new().await;
        let mut config = harness.handle.load_config().await.unwrap();
        config.default_model = legacy_default.into();
        harness.handle.save_config(config).await.unwrap();
        assert_eq!(
            harness.handle.model_choice().await.unwrap(),
            None,
            "{legacy_default} is a built-in default, not an explicit pick"
        );
    }
}
