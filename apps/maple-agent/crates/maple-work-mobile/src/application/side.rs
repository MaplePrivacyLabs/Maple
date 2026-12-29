//! A /btw thread is transient, independent of the main turn, and owned by
//! one open task. A missing event cannot be repaired from task history.
use super::{Intent, Model, model::PanelState};
use crate::{
    Change, Issue, Request,
    remote::{Operation, Problem},
    tasks::{Event, SideQuestionEvent, tools::SideTurn},
};
use uuid::Uuid;
use zeroize::Zeroizing;

#[derive(Clone, uniffi::Record)]
pub struct Aside {
    pub question: String,
    pub answer: String,
    pub status: AnswerState,
}

#[derive(Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum AnswerState {
    Streaming,
    Finished,
    Failed,
    Interrupted,
}

#[derive(Default)]
pub(super) struct Thread {
    pub turns: Vec<Aside>,
    active: Option<String>,
    accepting: bool,
}

impl Thread {
    pub fn waiting(&self) -> bool {
        self.active.is_some()
    }
    pub fn accepted(&mut self) {
        self.accepting = false;
    }
    pub fn rejected(&mut self) {
        if self.accepting {
            self.finish(AnswerState::Failed);
        }
    }
    fn finish(&mut self, status: AnswerState) {
        if self.active.take().is_some()
            && let Some(turn) = self.turns.last_mut()
        {
            turn.status = status;
        }
        self.accepting = false;
    }
    pub fn apply(&mut self, task: &str, changes: &[Change]) -> bool {
        let mut changed = false;
        for change in changes {
            let Some(id) = self.active.as_deref() else {
                break;
            };
            let Change::Event(event) = change else {
                self.finish(AnswerState::Interrupted);
                return true;
            };
            let Event::SideQuestion {
                session_id,
                request_id,
                event,
            } = event.as_ref()
            else {
                continue;
            };
            if task != session_id || id != request_id {
                continue;
            }
            changed = true;
            match event {
                SideQuestionEvent::Chunk(delta) => {
                    if let Some(turn) = self.turns.last_mut() {
                        if turn.answer.len().saturating_add(delta.len()) > 1024 * 1024 {
                            self.finish(AnswerState::Interrupted);
                        } else {
                            turn.answer.push_str(delta)
                        }
                    }
                }
                SideQuestionEvent::Finished => self.finish(AnswerState::Finished),
                SideQuestionEvent::Error(_) => self.finish(AnswerState::Failed),
            }
        }
        changed
    }
    fn begin(&mut self, task: String, question: &str) -> Result<Operation, Issue> {
        let question = question.trim();
        if self.waiting() || question.is_empty() {
            return Err(Problem::Changed.into());
        }
        let prior: Vec<_> = self
            .turns
            .iter()
            .filter(|turn| turn.status == AnswerState::Finished)
            .map(|turn| SideTurn {
                question: turn.question.clone(),
                answer: turn.answer.clone(),
            })
            .collect();
        let request = Uuid::new_v4().to_string();
        self.turns.push(Aside {
            question: question.into(),
            answer: String::new(),
            status: AnswerState::Streaming,
        });
        self.accepting = true;
        self.active = Some(request.clone());
        Ok(Operation::Ask {
            task,
            request,
            prior,
            question: question.into(),
        })
    }
}

impl Model {
    pub fn aside(&mut self, question: &str) -> Result<Option<Request>, Issue> {
        let task = self
            .snapshot
            .as_ref()
            .and_then(|state| state.task())
            .ok_or(Problem::Changed)?;
        if self.history.is_some() {
            return Err(Problem::Changed.into());
        }
        let request = if question.trim().is_empty() {
            None
        } else {
            let operation = self.side.begin(task.into(), question)?;
            self.on_link(operation)
        };
        self.panel = Some(PanelState::Side);
        Ok(request)
    }

    /// Route typed commands before considering Send, Queue or Steer.
    /// In particular the main agent must never receive a side question.
    pub fn builtin(&mut self, intent: &Intent) -> Option<Result<Option<Request>, Issue>> {
        let Intent::Submit { text, .. } = intent else {
            return None;
        };
        let (name, args) = crate::tasks::tools::slash(text)?;
        if !matches!(name, "btw" | "compact" | "help" | "model") {
            return None;
        }
        if !self.files.active.is_empty()
            || self.history.is_some()
            || self.stage != super::Stage::Conversation
        {
            return Some(Err(Problem::CommandFiles.into()));
        }
        let result = match name {
            "btw" => self.aside(args),
            "compact" if args.is_empty() => self.command(Intent::Compact),
            "model" if args.is_empty() => self.command(Intent::ChooseModel { project: None }),
            "help" => self.command(Intent::Commands),
            _ => Err(Problem::UnsupportedCommand.into()),
        };
        if result.is_ok() {
            self.text = Zeroizing::default();
            self.editor += 1;
        }
        Some(result)
    }
}
