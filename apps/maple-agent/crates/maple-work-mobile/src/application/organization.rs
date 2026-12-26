//! Resolve task and project actions against the currently displayed computer.
//! Only host-owned changes go over the wire. A personal pin never changes a
//! remote desktop's sidebar.
use super::{model::Model, view::*};
use crate::{
    Issue, Request,
    remote::{
        Drafts, Operation, Page, PairState, Problem, Snapshot,
        catalog::{Change, Shelf, valid_text},
    },
    storage::library::Layout,
    tasks::{self, Section},
};
use std::collections::{HashMap, HashSet};
use zeroize::Zeroizing;

#[derive(uniffi::Enum)]
pub enum TaskEdit {
    Rename { title: String },
    Activate,
    ReopenProject { root: String },
    Settle,
    Archive,
    Delete { confirmed: bool },
    Pin { pinned: bool },
}

#[derive(uniffi::Enum)]
pub enum ProjectEdit {
    Rename { name: String },
    Archive { confirmed: bool },
    Fold { collapsed: bool },
}

#[derive(uniffi::Enum)]
pub enum Organize {
    Task { id: String, action: TaskEdit },
    Project { root: String, action: ProjectEdit },
    Manual { enabled: bool },
    OrderProjects { roots: Vec<String> },
    OrderTasks { ids: Vec<String>, pinned: bool },
    Show { shelf: Shelf },
    More,
}

#[derive(Clone, Default, uniffi::Record)]
pub struct TaskList {
    pub scope: Shelf,
    pub rows: Vec<TaskSummary>,
    pub more: bool,
    pub archived: u64,
    pub manual: bool,
    pub pin_count: u64,
    pub personal: bool,
}

fn unique_order(ids: &[String], allowed: &HashSet<&str>) -> bool {
    !ids.is_empty()
        && ids.len() <= allowed.len()
        && ids.iter().all(|id| allowed.contains(id.as_str()))
        && ids.iter().collect::<HashSet<_>>().len() == ids.len()
}

fn reorder(saved: &mut Vec<String>, changed: Vec<String>) {
    // Replace just this subset. Reordering one project must not move tasks
    // in other projects, hidden groups, or later pages.
    let selected: HashSet<_> = changed.iter().map(String::as_str).collect();
    let known: HashSet<_> = saved.iter().map(String::as_str).collect();
    let mut ranked: Vec<_> = changed
        .iter()
        .filter(|id| !known.contains(id.as_str()))
        .cloned()
        .collect();
    ranked.append(saved);
    let mut updates = changed.iter();
    for id in &mut ranked {
        if selected.contains(id.as_str())
            && let Some(next) = updates.next()
        {
            id.clone_from(next);
        }
    }
    *saved = ranked;
}

fn toggle(items: &mut Vec<String>, id: String, on: bool) {
    items.retain(|t| t != &id);
    if on {
        items.insert(0, id);
    }
}

fn ranks(ids: &[String]) -> HashMap<&str, usize> {
    ids.iter()
        .enumerate()
        .map(|(i, id)| (id.as_str(), i + 1))
        .collect()
}

impl Model {
    pub(super) fn display(&self, mut peer: Peer) -> Peer {
        if let Some(name) = self.library.nickname(&peer.endpoint) {
            peer.name = name.to_owned();
        }
        peer
    }

    pub(super) fn nickname(
        &mut self,
        endpoint: String,
        value: String,
    ) -> Result<Option<Request>, Issue> {
        let value = value.trim();
        if !self
            .peers
            .iter()
            .any(|c| c.endpoint() == endpoint && c.state == PairState::Paired)
            || (!value.is_empty() && (!valid_text(value) || value.chars().count() > 80))
        {
            return Err(Problem::Changed.into());
        }
        self.library.name(&endpoint, value);
        Ok(None)
    }

    pub(super) fn retire_saved_editor(&mut self) {
        if let Some((host, view)) = self.selected.as_ref().zip(self.snapshot.as_ref())
            && let Some((endpoint, store, task)) = Drafts::key(&host.endpoint, view)
        {
            self.library.draft(&endpoint, &store, &task, "");
        }
    }
    pub(super) fn persist_editor(&mut self) {
        #[cfg(any(target_os = "ios", test))]
        if self.phone.persist(&mut self.library, &self.text) {
            return;
        }
        if let Some((host, view)) = self.selected.as_ref().zip(self.snapshot.as_ref())
            && let Some((endpoint, store, task)) = Drafts::key(&host.endpoint, view)
        {
            self.library.draft(&endpoint, &store, &task, &self.text);
        }
    }

    pub(super) fn saved_draft(&self, state: &Snapshot) -> Option<Zeroizing<String>> {
        let (endpoint, store, task) = Drafts::key(&self.selected.as_ref()?.endpoint, state)?;
        self.library
            .layout(&endpoint, &store)?
            .drafts
            .get(&task)
            .cloned()
    }

    fn layout(&self, state: &Snapshot) -> Option<&Layout> {
        self.library.layout(
            &self.selected.as_ref()?.endpoint,
            state.navigation.store_incarnation.as_deref()?,
        )
    }

    pub(super) fn list(
        &self,
        state: &Snapshot,
        groups: &tasks::GroupPage,
    ) -> (Vec<Project>, TaskList) {
        let layout = self.layout(state);
        let mut list = TaskList {
            archived: groups.archived_count,
            pin_count: layout.map_or(0, |l| l.pins.len() as u64),
            manual: layout.is_some_and(|l| l.manual),
            personal: state
                .navigation
                .store_incarnation
                .as_ref()
                .is_some_and(|v| !v.is_empty()),
            ..TaskList::default()
        };
        let pins = layout.map(|l| ranks(&l.pins)).unwrap_or_default();
        let order = layout
            .filter(|l| l.manual)
            .map(|l| ranks(&l.tasks))
            .unwrap_or_default();
        let mut projects = Vec::new();
        let arrange = |rows: &mut Vec<TaskSummary>| {
            for task in rows.iter_mut() {
                task.pinned = !task.archived && pins.contains_key(task.id.as_str());
                task.draft = layout.is_some_and(|l| l.drafts.contains_key(&task.id));
            }
            if !pins.is_empty() || !order.is_empty() {
                rows.sort_by_key(|t| {
                    let id = t.id.as_str();
                    if t.pinned {
                        (false, pins[id])
                    } else {
                        (true, order.get(id).copied().unwrap_or_default())
                    }
                });
            }
        };
        if let Some(catalog) = &state.catalog {
            list.scope = catalog.shelf.clone();
            list.more = catalog.next.is_some();
            list.rows = catalog
                .tasks
                .iter()
                .map(|task| TaskSummary::new(task, state))
                .collect();
            if list.scope == Shelf::Pinned {
                list.rows.retain(|t| pins.contains_key(t.id.as_str()));
            }
            arrange(&mut list.rows);
        } else {
            for group in &groups.groups {
                let mut project = Project::new(group, state);
                project.collapsed = layout.is_some_and(|l| l.collapsed.contains(&project.root));
                arrange(&mut project.tasks);
                projects.push(project);
            }
            if let Some(layout) = layout
                && !layout.projects.is_empty()
            {
                let by_root = ranks(&layout.projects);
                projects.sort_by_key(|p| by_root.get(p.root.as_str()).copied().unwrap_or_default());
            }
        }
        (projects, list)
    }

    pub(super) fn remember_order(&mut self, state: &Snapshot) {
        let Some((host, store)) = self
            .selected
            .as_ref()
            .zip(state.navigation.store_incarnation.as_ref())
        else {
            return;
        };
        let Some(layout) = self.layout(state).filter(|l| l.manual) else {
            return;
        };
        let known = layout.tasks.iter().collect::<HashSet<_>>();
        let ids = state
            .visible_tasks()
            .filter(|t| !known.contains(&t.uuid))
            .map(|t| t.uuid.clone())
            .collect::<Vec<_>>();
        if !ids.is_empty() {
            self.library.change(&host.endpoint, store, |l| {
                l.tasks.splice(0..0, ids);
            });
        }
    }

    pub(super) fn finished_change(&mut self, view: &Snapshot, change: &Change) {
        if let Some((host, store)) = self
            .selected
            .as_ref()
            .zip(view.navigation.store_incarnation.as_ref())
        {
            match change {
                Change::Delete { task } => {
                    self.drafts.remove(&host.endpoint, store, task);
                    self.library.change(&host.endpoint, store, |l| {
                        l.drafts.remove(task);
                        l.pins.retain(|t| t != task);
                        l.tasks.retain(|t| t != task);
                    });
                }
                Change::State {
                    task,
                    state: Section::Archived,
                } => {
                    self.library
                        .change(&host.endpoint, store, |l| l.pins.retain(|t| t != task));
                }
                Change::ArchiveProject { root } => {
                    let affected = self.snapshot.as_ref().and_then(|s| match &s.page {
                        Page::Projects(p) => p.groups.iter().find(|g| g.project.root == *root),
                        _ => None,
                    });
                    self.library.change(&host.endpoint, store, |l| {
                        l.projects.retain(|p| p != root);
                        l.collapsed.retain(|p| p != root);
                        if let Some(group) = affected {
                            l.pins.retain(|t| !group.tasks.iter().any(|r| r.uuid == *t));
                        }
                    });
                }
                _ => {}
            }
        }
    }

    pub(super) fn organize(&mut self, action: Organize) -> Result<Option<Request>, Issue> {
        let changed = Issue::Remote(Problem::Changed);
        let state = self.snapshot.as_ref().ok_or(changed)?;
        let Page::Projects(groups) = &state.page else {
            return Err(changed);
        };
        let host = &self.selected.as_ref().ok_or(changed)?.endpoint;
        let layout = self.layout(state);
        let list = |shelf, more| Operation::ListTasks {
            shelf,
            more,
            pins: layout.map(|l| l.pins.clone()).unwrap_or_default(),
        };
        if let Organize::Show { shelf } = action {
            if let Shelf::Search { text } = &shelf
                && !valid_text(text)
            {
                return Err(changed);
            }
            return self.on_link(list(shelf, false)).map(Some).ok_or(changed);
        }
        if let Organize::More = action {
            let catalog = state
                .catalog
                .as_ref()
                .filter(|c| c.next.is_some())
                .ok_or(changed)?;
            return self
                .on_link(list(catalog.shelf.clone(), true))
                .map(Some)
                .ok_or(changed);
        }
        let store = state
            .navigation
            .store_incarnation
            .as_deref()
            .filter(|s| !s.is_empty())
            .ok_or(changed)?;
        let tasks = || state.visible_tasks();
        let change = match action {
            Organize::Show { .. } | Organize::More => unreachable!(),
            Organize::Manual { enabled } => {
                self.library.change(host, store, |l| {
                    l.manual = enabled;
                    if enabled && l.tasks.is_empty() {
                        l.tasks = tasks().map(|t| t.uuid.clone()).collect();
                    }
                });
                return Ok(None);
            }
            Organize::OrderProjects { roots } => {
                let visible = groups
                    .groups
                    .iter()
                    .map(|g| g.project.root.as_str())
                    .collect();
                if state.catalog.is_some() || !unique_order(&roots, &visible) {
                    return Err(changed);
                }
                self.library
                    .change(host, store, |l| reorder(&mut l.projects, roots));
                return Ok(None);
            }
            Organize::OrderTasks { ids, pinned } => {
                let visible = tasks()
                    .filter(|t| {
                        let pin = t.state != "archived"
                            && layout.is_some_and(|l| l.pins.contains(&t.uuid));
                        pinned == pin
                    })
                    .map(|t| t.uuid.as_str())
                    .collect();
                if !unique_order(&ids, &visible) {
                    return Err(changed);
                }
                self.library.change(host, store, |l| {
                    if pinned {
                        reorder(&mut l.pins, ids)
                    } else {
                        if l.tasks.is_empty() {
                            l.tasks = tasks().map(|t| t.uuid.clone()).collect();
                        }
                        reorder(&mut l.tasks, ids);
                        l.manual = true;
                    }
                });
                return Ok(None);
            }
            Organize::Task { id, action } => {
                let row = tasks().find(|t| t.uuid == id).ok_or(changed)?;
                match action {
                    TaskEdit::Pin { pinned } if row.state != "archived" => {
                        self.library
                            .change(host, store, |l| toggle(&mut l.pins, id, pinned));
                        return Ok(None);
                    }
                    TaskEdit::Rename { title } if valid_text(&title) => Change::Rename {
                        task: id,
                        title: title.trim().to_owned(),
                    },
                    TaskEdit::ReopenProject { root } if state.reopen_root(row) == Some(&root) => {
                        Change::ReopenProject { root }
                    }
                    TaskEdit::Activate if row.state != "active" => Change::State {
                        task: id,
                        state: Section::Active,
                    },
                    TaskEdit::Settle if row.state == "active" => Change::State {
                        task: id,
                        state: Section::Settled,
                    },
                    TaskEdit::Archive if row.state != "archived" => Change::State {
                        task: id,
                        state: Section::Archived,
                    },
                    TaskEdit::Delete { confirmed: true } => Change::Delete { task: id },
                    _ => return Err(changed),
                }
            }
            Organize::Project { root, action } => {
                if state.catalog.is_some()
                    || !groups
                        .groups
                        .iter()
                        .any(|g| g.project.root == root && !g.project.truncated)
                {
                    return Err(changed);
                }
                match action {
                    ProjectEdit::Fold { collapsed } => {
                        self.library
                            .change(host, store, |l| toggle(&mut l.collapsed, root, collapsed));
                        return Ok(None);
                    }
                    ProjectEdit::Rename { name } if valid_text(&name) => Change::RenameProject {
                        root,
                        name: name.trim().to_owned(),
                    },
                    ProjectEdit::Archive { confirmed: true } => Change::ArchiveProject { root },
                    _ => return Err(changed),
                }
            }
        };
        if state.unresolved {
            return Err(Problem::PendingSend.into());
        }
        self.on_link(Operation::Organize {
            incarnation: store.to_owned(),
            change,
        })
        .map(Some)
        .ok_or(changed)
    }
}

impl Snapshot {
    // Restoring a task does not register its archived project. Selecting a
    // folder changes the host's default, so make that a separate decision.
    pub(super) fn reopen_root<'a>(&self, row: &'a tasks::TaskSummary) -> Option<&'a str> {
        let Page::Projects(groups) = &self.page else {
            return None;
        };
        (self.catalog.is_some()
            && groups.next_cursor.is_none()
            && row.state != "archived"
            && !row.truncated
            && !row.project_root.is_empty()
            && !groups
                .groups
                .iter()
                .any(|g| g.project.root == row.project_root))
        .then_some(&row.project_root)
    }

    pub(crate) fn visible_tasks(&self) -> impl Iterator<Item = &tasks::TaskSummary> {
        let groups = match &self.page {
            Page::Projects(p) => Some(p),
            _ => None,
        };
        groups
            .filter(|_| self.catalog.is_none())
            .into_iter()
            .flat_map(|p| &p.groups)
            .flat_map(|g| g.tasks.iter().filter(|t| t.project_root == g.project.root))
            .chain(self.catalog.iter().flat_map(|c| &c.tasks))
    }
}

#[test]
fn manual_order_preserves_unrelated_rows() {
    let mut order = vec!["alpha".into(), "other".into(), "beta".into()];
    reorder(
        &mut order,
        vec!["beta".into(), "new".into(), "alpha".into()],
    );
    assert_eq!(order, ["beta", "new", "other", "alpha"]);
    assert!(!unique_order(
        &["x".into(), "x".into()],
        &HashSet::from(["x", "y"])
    ));
}
