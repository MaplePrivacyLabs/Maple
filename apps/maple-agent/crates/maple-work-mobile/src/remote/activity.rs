//! One lightweight activity projection per live host. Task contents, proposed
//! actions and credentials never enter this channel. Only an explicit open
//! loads a conversation and its current approval authority.
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    time::{Duration, Instant},
};

use maple_work_remote::{
    client::{Change, Client, Failure},
    tasks::{self, Event, NavigationBootstrap, RunEvent, RunTerminal},
};
use tokio::sync::watch;

#[derive(Clone, Copy, Debug, PartialEq, Eq, uniffi::Enum)]
pub enum ActivityKind {
    Working,
    Permission,
    Question,
    Completed,
    Failed,
}

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Entry {
    pub task: String,
    pub title: String,
    pub key: String,
    pub kind: ActivityKind,
    pub when: Instant,
}

#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct Summary {
    pub store: Option<String>,
    pub entries: Vec<Entry>,
    #[cfg(any(target_os = "ios", test))]
    pub projects: Vec<WorkspaceProject>,
}

#[cfg(any(target_os = "ios", test))]
#[derive(Clone, PartialEq, Eq, uniffi::Record)]
pub struct WorkspaceProject {
    pub root: String,
    pub name: String,
    pub tasks: Vec<WorkspaceTask>,
}

#[cfg(any(target_os = "ios", test))]
#[derive(Clone, PartialEq, Eq, uniffi::Record)]
pub struct WorkspaceTask {
    pub id: String,
    pub title: String,
    pub draft: bool,
}

pub(crate) type Board = BTreeMap<String, Summary>;
pub(crate) type Inbox = watch::Receiver<Board>;

/// Completed turns are transient markers, like the desktop sidebar. Never
/// infer a completion from a missing run after a reconnect.
#[derive(Default, Clone)]
pub(super) struct Changes {
    recent: VecDeque<Entry>,
    active: HashMap<String, String>,
}

impl Changes {
    pub fn observe(&mut self, change: &Change) -> bool {
        let Change::Event(event) = change else {
            return true;
        };
        match event.as_ref() {
            #[cfg(any(target_os = "ios", test))]
            Event::ProjectsChanged { .. }
            | Event::ProjectRemoved { .. }
            | Event::SessionCreated(_) => true,
            Event::Question { .. } | Event::QuestionResolved { .. } => true,
            Event::RuntimeStatus(status) if status.active_runs != self.active => {
                self.active.clone_from(&status.active_runs);
                true
            }
            Event::Run {
                session_id,
                run_id,
                event: RunEvent::Started,
            } => {
                self.recent.retain(|v| v.task != *session_id);
                self.active.insert(session_id.clone(), run_id.clone());
                true
            }
            Event::Run {
                session_id,
                run_id,
                event: RunEvent::Finished(result),
            } => {
                if self.active.get(session_id).is_some_and(|id| id != run_id) {
                    return false;
                }
                self.active.remove(session_id);
                self.recent.retain(|v| v.task != *session_id);
                let kind = match result {
                    RunTerminal::Cancelled => return true,
                    RunTerminal::Completed => ActivityKind::Completed,
                    RunTerminal::Failed => ActivityKind::Failed,
                };
                self.recent.push_front(Entry {
                    task: session_id.clone(),
                    key: run_id.clone(),
                    title: String::new(),
                    kind,
                    when: Instant::now(),
                });
                self.recent.truncate(50);
                true
            }
            _ => false,
        }
    }
}

impl Summary {
    fn project(&mut self, nav: &NavigationBootstrap, changes: &Changes) {
        let previous = std::mem::take(&mut self.entries);
        let same_store = self.store == nav.store_incarnation;
        self.store.clone_from(&nav.store_incarnation);
        let mut entries: BTreeMap<String, Entry> = BTreeMap::new();
        for event in &nav.pending_questions {
            if let Event::Question {
                session_id,
                request_id,
                questions,
            } = event
            {
                let permission = questions
                    .iter()
                    .any(|q| q.id == "permission" || q.permission.is_some());
                entries.entry(session_id.clone()).or_insert(Entry {
                    task: session_id.clone(),
                    title: String::new(),
                    key: request_id.clone(),
                    kind: if permission {
                        ActivityKind::Permission
                    } else {
                        ActivityKind::Question
                    },
                    when: Instant::now(),
                });
            }
        }
        for (task, run) in &nav.runtime_status.active_runs {
            entries.entry(task.clone()).or_insert(Entry {
                task: task.clone(),
                title: String::new(),
                key: run.clone(),
                kind: ActivityKind::Working,
                when: Instant::now(),
            });
        }
        if same_store {
            for finished in &changes.recent {
                entries
                    .entry(finished.task.clone())
                    .or_insert_with(|| finished.clone());
            }
            for old in previous {
                if let Some(current) = entries.get_mut(&old.task) {
                    current.title = old.title;
                    if old.key == current.key && old.kind == current.kind {
                        current.when = old.when;
                    }
                }
            }
        }
        self.entries = entries.into_values().collect();
    }

    // Optional metadata only. Older computers still supply Activity even
    // when they do not implement grouped navigation. A partial root is
    // never a project destination.
    #[cfg(any(target_os = "ios", test))]
    async fn projects(&mut self, client: &Client, account: &str, nav: &NavigationBootstrap) {
        if self.store.as_deref().is_none_or(str::is_empty) {
            return;
        }
        let Ok(mut page) = client.request(tasks::recent_project_groups(account)).await else {
            return;
        };
        super::work::include_empty_projects(&mut page, nav);
        self.projects = page
            .groups
            .into_iter()
            .filter(|g| !g.project.truncated && !g.project.root.is_empty())
            .take(5)
            .map(|group| WorkspaceProject {
                name: crate::application::project_name(
                    group.project.display_name.as_deref(),
                    &group.project.root,
                ),
                tasks: group
                    .tasks
                    .into_iter()
                    .filter(|t| {
                        t.project_root == group.project.root
                            && !t.uuid.is_empty()
                            && t.state != "archived"
                    })
                    .take(4)
                    .map(|t| WorkspaceTask {
                        id: t.uuid,
                        title: t.title.chars().take(160).collect(),
                        draft: false,
                    })
                    .collect(),
                root: group.project.root,
            })
            .collect();
    }

    async fn titles(&mut self, client: &Client, account: &str) -> Result<(), Failure> {
        let ids: Vec<_> = self
            .entries
            .iter()
            .filter(|entry| entry.title.is_empty())
            .map(|entry| entry.task.clone())
            .collect();
        for batch in ids.chunks(50) {
            let mut pending = batch.to_vec();
            while !pending.is_empty() {
                let page = match client.request(tasks::get_tasks(account, &pending)).await {
                    Ok(value) => value,
                    // A title is optional, including on older hosts.
                    Err(Failure::Rejected) => return Ok(()),
                    Err(error) => return Err(error),
                };
                for row in page.tasks {
                    if pending.contains(&row.uuid)
                        && let Some(entry) = self.entries.iter_mut().find(|v| v.task == row.uuid)
                    {
                        entry.title = row.title.chars().take(160).collect();
                    }
                }
                if page.remaining_ids.len() >= pending.len()
                    || page.remaining_ids.iter().any(|id| !pending.contains(id))
                {
                    return Err(Failure::Invalid);
                }
                pending = page.remaining_ids;
            }
        }
        Ok(())
    }
}

/// The event loop keeps draining the QUIC feed while these reads are in
/// flight. Coalesce bursts, including a question and its resolution.
pub(super) async fn follow(
    client: &Client,
    account: &str,
    host: &str,
    mut changes: watch::Receiver<Changes>,
    board: &watch::Sender<Board>,
) -> Result<(), Failure> {
    let mut summary = Summary::default();
    loop {
        let latest = changes.borrow_and_update().clone();
        let nav = client.request(tasks::navigation_bootstrap(account)).await?;
        if summary.store.is_some() && summary.store != nav.store_incarnation {
            // Discard all activity and the subscription on a host store change.
            return Err(Failure::Offline);
        }
        summary.project(&nav, &latest);
        summary.titles(client, account).await?;
        let publish = |summary: &Summary| {
            board.send_if_modified(|all| {
                if all.get(host) == Some(summary) {
                    return false;
                }
                all.insert(host.to_owned(), summary.clone());
                true
            })
        };
        publish(&summary);
        #[cfg(any(target_os = "ios", test))]
        {
            // Never put a sidebar read in front of a pending approval.
            tokio::select! {
                biased;
                changed = changes.changed() => {
                    changed.map_err(|_| Failure::Offline)?;
                    tokio::time::sleep(Duration::from_millis(80)).await;
                    continue;
                }
                _ = summary.projects(client, account, &nav) => { publish(&summary); },
            }
        }
        tokio::select! {
            _ = tokio::time::sleep(Duration::from_secs(60)) => {},
            changed = changes.changed() => {
                changed.map_err(|_| Failure::Offline)?;
                tokio::time::sleep(Duration::from_millis(80)).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::remote::tests::detail;
    fn run(id: &str, event: RunEvent) -> Change {
        Change::Event(Box::new(Event::Run {
            session_id: "task".into(),
            run_id: id.into(),
            event,
        }))
    }

    #[test]
    fn only_an_explicit_terminal_on_the_current_turn_marks_completion() {
        let mut stream = Changes::default();
        assert!(stream.observe(&run("a", RunEvent::Started)));
        assert!(stream.observe(&run("b", RunEvent::Started)));
        assert!(!stream.observe(&run("a", RunEvent::Finished(RunTerminal::Completed))));
        assert!(stream.recent.is_empty());
        assert!(stream.observe(&run("b", RunEvent::Finished(RunTerminal::Failed))));
        assert_eq!(stream.recent.front().unwrap().kind, ActivityKind::Failed);
        assert!(stream.observe(&run("c", RunEvent::Started)));
        assert!(stream.observe(&run("c", RunEvent::Finished(RunTerminal::Cancelled))));
        assert!(stream.recent.is_empty());
        assert!(stream.observe(&Change::Resync));
        assert!(stream.recent.is_empty());
    }

    #[test]
    fn question_wins_over_working_and_a_resolution_comes_from_host_state() {
        let mut nav = detail().navigation;
        nav.runtime_status.active_runs = HashMap::from([("task".to_owned(), "run".to_owned())]);
        nav.pending_questions = vec![Event::Question {
            session_id: "task".into(),
            request_id: "ask".into(),
            questions: Vec::new(),
        }];
        let changes = Changes::default();
        let mut summary = Summary::default();
        summary.project(&nav, &changes);
        assert_eq!(summary.entries.len(), 1);
        assert_eq!(summary.entries[0].kind, ActivityKind::Question);
        nav.pending_questions.clear();
        summary.project(&nav, &changes);
        assert_eq!(summary.entries[0].kind, ActivityKind::Working);
        nav.runtime_status.active_runs.clear();
        summary.project(&nav, &changes);
        assert!(summary.entries.is_empty());
    }
}
