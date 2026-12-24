use super::*;
use maple_work_mobile::tasks::{MessageAction, PermissionDecision, Section};

#[derive(Clone)]
pub(super) enum Press {
    Pair,
    Computers,
    Retry,
    Forget,
    ConfirmForget,
    Back,
    Refresh,
    Projects,
    Models(String),
    Create(String, String),
    Next,
    More(String, Section),
    Open(String),
    Older,
    Newer,
    Send,
    Steer(String),
    Queue,
    Details,
    SelectModel,
    PickModel(String, String),
    Effort(String, String),
    SteerQueued {
        id: String,
        run: String,
        revision: u64,
    },
    RemoveQueued {
        id: String,
        revision: u64,
    },
    Resolve,
    Stop(String),
    Modes,
    Choose(PermissionMode),
    Review(String),
    Decide(String, PermissionDecision),
    Option(usize),
    Previous,
    Answer,
}
impl Work {
    pub(super) fn press(&mut self, press: Press, window: &mut Window, cx: &mut Context<Self>) {
        let Some(remote) = &mut self.remote else {
            return;
        };
        if matches!(press, Press::Computers) {
            return self.computers(window, cx);
        }
        if remote.busy != Wait::Idle {
            return;
        }
        remote.issue = None;
        let mut op = None;
        match press {
            Press::Computers => return,
            Press::Pair => {
                if !matches!(remote.pane, Pane::Pair) {
                    return;
                }
                let Some(field) = remote.field.as_ref() else {
                    return;
                };
                let code = Zeroizing::new(field.take());
                return self.join(Some(code), window, cx);
            }
            Press::Retry => {
                if remote.peer.state == PairState::New {
                    return self.computers(window, cx);
                }
                return self.join(None, window, cx);
            }
            Press::Forget => {
                remote.reconnect = None;
                remote.set_pane(Pane::Forget, window)
            }
            Press::ConfirmForget if matches!(remote.pane, Pane::Forget) => {
                let host = remote.peer.endpoint().to_owned();
                remote.reset_link();
                remote.busy = Wait::Command;
                remote.pane = Pane::Opening;
                return self.send(Request::Remote(Action::Forget { host }), window, cx);
            }
            Press::ConfirmForget => return,
            Press::Back => {
                if remote.link.is_none() {
                    return self.computers(window, cx);
                }
                remote.set_pane(Pane::Work, window);
            }
            Press::Refresh => op = Some(Operation::Refresh),
            Press::Projects => op = Some(Operation::Projects),
            Press::Models(root) => {
                remote.set_pane(
                    Pane::Models {
                        target: ModelTarget::Project(root),
                        models: Vec::new(),
                    },
                    window,
                );
                op = Some(Operation::Models)
            }
            Press::Create(root, model) => op = Some(Operation::NewTask { root, model }),
            Press::Open(task) => op = Some(Operation::Open(task)),
            Press::More(root, section) => op = Some(Operation::MoreTasks(root, section)),
            Press::Next => op = Some(Operation::NextProjects),
            Press::Resolve => op = Some(Operation::Resolve),
            Press::Older | Press::Newer => {
                let request = match (&remote.pane, press) {
                    (Pane::Work, Press::Older) => {
                        remote.snapshot.as_ref().and_then(HistoryRequest::first)
                    }
                    (Pane::History { page, .. }, Press::Older) => page.older(),
                    (Pane::History { page, .. }, Press::Newer) => page.newer(),
                    _ => None,
                };
                op = request.map(Operation::History);
            }
            command => {
                let Some(state) = &remote.snapshot else {
                    return;
                };
                let Some(task) = state.task().map(str::to_owned) else {
                    return;
                };
                match command {
                    Press::Details => {
                        remote.set_pane(Pane::Details(None), window);
                        op = Some(Operation::Details {
                            task,
                            next_model: remote.next_model.clone(),
                        })
                    }
                    Press::SelectModel
                        if state.run().is_none() && state.can_send && !state.unresolved =>
                    {
                        remote.set_pane(
                            Pane::Models {
                                target: ModelTarget::NextTurn(task),
                                models: Vec::new(),
                            },
                            window,
                        );
                        op = Some(Operation::Models);
                    }
                    Press::PickModel(original, choice)
                        if original == task
                            && state.can_send
                            && !state.unresolved
                            && state.run().is_none()
                            && matches!(&remote.pane, Pane::Models{target:ModelTarget::NextTurn(id),models} if id==&task && models.contains(&choice)) =>
                    {
                        remote.next_model = (state.chat().and_then(|c| c.session.model.as_ref())
                            != Some(&choice))
                        .then_some(choice);
                        remote.set_pane(Pane::Work, window);
                    }
                    Press::Effort(model, level)
                        if matches!(&remote.pane,Pane::Details(Some(info))
                        if info.task==task && info.model.as_ref()==Some(&model)
                        && info.thinking.as_ref().is_some_and(|state|state.levels.contains(&level))) =>
                    {
                        op = Some(Operation::Effort { task, model, level });
                    }
                    Press::Queue => remote.set_pane(Pane::Queue, window),
                    Press::RemoveQueued { ref id, revision }
                    | Press::SteerQueued {
                        ref id, revision, ..
                    } if matches!(remote.pane, Pane::Queue)
                        && state.can_send
                        && !state.unresolved =>
                    {
                        let Some(chat) = state.chat() else { return };
                        if chat.queue.revision != revision
                            || !chat
                                .queue
                                .items
                                .iter()
                                .any(|m| m.session_id == task && &m.queue_id == id)
                        {
                            remote.issue = Some(Problem::Changed.into());
                            cx.notify();
                            return;
                        }
                        if let Press::SteerQueued { run, .. } = command {
                            if state.run() != Some(&run) || state.question().is_some() {
                                return;
                            }
                            op = Some(Operation::Send {
                                task,
                                text: String::new(),
                                next_model: None,
                                action: MessageAction::SteerQueued {
                                    run_id: run,
                                    queue_id: id.clone(),
                                },
                            });
                        } else {
                            op = Some(Operation::RemoveQueued {
                                task,
                                id: id.clone(),
                            });
                        }
                    }
                    Press::Send | Press::Steer(_)
                        if matches!(remote.pane, Pane::Work)
                            && state.question().is_none()
                            && !state.unresolved =>
                    {
                        let action = match command {
                            Press::Steer(run) if state.run() == Some(&run) => {
                                MessageAction::Steer { run_id: run }
                            }
                            Press::Steer(_) => return,
                            _ if state.run().is_some() => MessageAction::Enqueue,
                            _ => MessageAction::Send,
                        };
                        let Some(field) = remote.field.as_ref() else {
                            return;
                        };
                        let text = field.take();
                        if text.trim().is_empty() {
                            return;
                        }
                        op = Some(Operation::Send {
                            task,
                            text,
                            action,
                            next_model: remote.next_model.clone(),
                        })
                    }
                    Press::Stop(run) if state.run() == Some(&run) => {
                        op = Some(Operation::Cancel { task, run })
                    }
                    Press::Modes => remote.set_pane(Pane::Modes, window),
                    Press::Choose(mode) => {
                        if mode == PermissionMode::FullAccess
                            && !matches!(remote.pane, Pane::ConfirmFull)
                        {
                            remote.set_pane(Pane::ConfirmFull, window);
                        } else {
                            op = Some(Operation::Mode { task, mode });
                        }
                    }
                    command => {
                        let Some(Event::Question {
                            request_id,
                            questions,
                            ..
                        }) = state.question()
                        else {
                            return;
                        };
                        match command {
                            Press::Review(request)
                                if &request == request_id && !questions.is_empty() =>
                            {
                                let review = Review {
                                    request,
                                    step: 0,
                                    selections: vec![Vec::new(); questions.len()],
                                };
                                remote.set_pane(Pane::Review(review), window);
                            }
                            Press::Decide(request, decision)
                                if &request == request_id
                                    && matches!(&remote.pane,Pane::Review(review) if review.request==request) =>
                            {
                                op = Some(Operation::Permission {
                                    task,
                                    request,
                                    decision,
                                })
                            }
                            _ => {
                                let Pane::Review(review) = &mut remote.pane else {
                                    return;
                                };
                                if &review.request != request_id
                                    || review.selections.len() != questions.len()
                                {
                                    return;
                                }
                                let q = &questions[review.step];
                                if q.permission.is_some() || q.id == "permission" {
                                    return;
                                }
                                let picks = &mut review.selections[review.step];
                                match command {
                                    Press::Option(n) => {
                                        let Some(choice) = q.options.get(n) else {
                                            return;
                                        };
                                        if let Some(pos) =
                                            picks.iter().position(|p| p == &choice.label)
                                        {
                                            picks.remove(pos);
                                        } else {
                                            if !q.multi_select {
                                                picks.clear();
                                            }
                                            picks.push(choice.label.clone());
                                        }
                                    }
                                    Press::Previous if review.step > 0 => review.step -= 1,
                                    Press::Answer => {
                                        if let Some(field) = &remote.field {
                                            let custom = field.take();
                                            if !custom.trim().is_empty() {
                                                if !q.multi_select {
                                                    picks.clear();
                                                }
                                                picks.push(custom);
                                            }
                                        }
                                        if picks.is_empty() {
                                            return;
                                        }
                                        if review.step + 1 < questions.len() {
                                            review.step += 1;
                                        } else {
                                            op = Some(Operation::Answer {
                                                task,
                                                request: review.request.clone(),
                                                answers: review.selections.clone(),
                                            });
                                        }
                                    }
                                    _ => return,
                                }
                            }
                        }
                    }
                }
            }
        }
        if let Some(op) = op {
            self.perform(op, window, cx);
        }
        cx.notify();
    }
}
