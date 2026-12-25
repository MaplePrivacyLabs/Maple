//! Browse the owner's actual task catalog. Cursors never cross into native
//! state. Pins and manual ranks are personal, never the host's desktop pins.
use super::{ControllerStore, Issue, Link, Notice, Problem, Update};
use crate::tasks::{self, Section};
use std::{collections::HashSet, sync::Arc};

#[derive(Clone, Default, PartialEq, Eq, uniffi::Enum)]
pub enum Shelf {
    #[default]
    Projects,
    Active,
    Settled,
    Archived,
    Pinned,
    Search {
        text: String,
    },
}

impl Shelf {
    pub(crate) fn request(
        &self,
        account: &str,
        cursor: Option<&str>,
    ) -> Result<tasks::Request<tasks::TaskPage>, Issue> {
        let section = match self {
            Self::Search { text } if valid_text(text) => {
                return Ok(tasks::search_tasks(account, text, cursor));
            }
            Self::Active => Section::Active,
            Self::Settled => Section::Settled,
            Self::Archived => Section::Archived,
            _ => return Err(Problem::Changed.into()),
        };
        Ok(tasks::list_tasks(account, section, None, cursor))
    }
}

pub(crate) fn valid_text(value: &str) -> bool {
    !value.trim().is_empty() && value.len() <= 4096 && !value.chars().any(char::is_control)
}

#[derive(Clone)]
pub struct Catalog {
    pub shelf: Shelf,
    pub tasks: Vec<tasks::TaskSummary>,
    pub next: Option<String>,
    pins: Vec<String>,
    pages: usize,
}

impl Catalog {
    pub(crate) fn new(shelf: Shelf, pins: Vec<String>) -> Self {
        Self {
            shelf,
            tasks: Vec::new(),
            next: None,
            pins,
            pages: 0,
        }
    }
}

pub enum Change {
    Rename { task: String, title: String },
    State { task: String, state: Section },
    Delete { task: String },
    RenameProject { root: String, name: String },
    ArchiveProject { root: String },
    ReopenProject { root: String },
}

impl Link {
    async fn pins(&self, ids: &[String]) -> Result<Vec<tasks::TaskSummary>, Issue> {
        let mut rows = Vec::new();
        let mut ids = ids;
        while !ids.is_empty() {
            let batch = &ids[..ids.len().min(100)];
            let page = self
                .client
                .request(tasks::get_tasks(&self.account, batch))
                .await?;
            if !batch.ends_with(&page.remaining_ids)
                || batch.len() <= page.remaining_ids.len()
                || page.tasks.iter().any(|t| !batch.contains(&t.uuid))
            {
                return Err(Problem::Invalid.into());
            }
            rows.extend(
                page.tasks
                    .into_iter()
                    .filter(|t| t.state != "archived" && t.message_count > 0),
            );
            ids = &ids[batch.len() - page.remaining_ids.len()..];
        }
        Ok(rows)
    }

    async fn load_catalog(
        &self,
        shelf: Shelf,
        pins: Vec<String>,
        more: bool,
    ) -> Result<Option<Arc<Catalog>>, Issue> {
        if shelf == Shelf::Projects {
            return Ok(None);
        }
        let mut result = if more {
            self.catalog
                .as_deref()
                .filter(|c| c.shelf == shelf && c.next.is_some())
                .ok_or(Problem::Changed)?
                .clone()
        } else {
            Catalog::new(shelf, pins)
        };
        if result.shelf == Shelf::Pinned {
            result.tasks = self.pins(&result.pins).await?;
        } else {
            let query = result
                .shelf
                .request(&self.account, result.next.as_deref())?;
            let page = self.client.request(query).await?;
            if result.next.is_some() && page.next_cursor == result.next {
                return Err(Problem::Invalid.into());
            }
            let mut seen = result
                .tasks
                .iter()
                .map(|t| t.uuid.clone())
                .collect::<HashSet<_>>();
            result.tasks.extend(
                page.tasks
                    .into_iter()
                    .filter(|t| seen.insert(t.uuid.clone())),
            );
            result.next = page.next_cursor;
            result.pages += 1;
        }
        Ok(Some(Arc::new(result)))
    }

    pub(super) async fn browse_tasks(
        &mut self,
        store: &ControllerStore,
        shelf: Shelf,
        pins: Vec<String>,
        more: bool,
    ) -> Result<Update, Issue> {
        if self.groups.is_none() {
            return Err(Problem::Changed.into());
        }
        self.catalog = self.load_catalog(shelf, pins, more).await?;
        Ok(Update::Viewed(self.show(store, None).await?))
    }

    pub(super) async fn refresh_catalog(&mut self) -> Result<(), Issue> {
        if let Some(previous) = &self.catalog {
            // Refresh the pages already requested. A live event or the
            // minute heartbeat should not drop the user back on page one.
            let shelf = previous.shelf.clone();
            let pages = previous.pages;
            self.catalog = self
                .load_catalog(shelf.clone(), previous.pins.clone(), false)
                .await?;
            for _ in 1..pages {
                if !self.catalog.as_ref().is_some_and(|c| c.next.is_some()) {
                    break;
                }
                self.catalog = self.load_catalog(shelf.clone(), Vec::new(), true).await?;
            }
        }
        Ok(())
    }

    pub(super) async fn organize(
        &mut self,
        store: &ControllerStore,
        incarnation: String,
        change: Change,
    ) -> Result<Update, Issue> {
        self.ensure_runtime().await?;
        let current = self
            .client
            .request(tasks::navigation_bootstrap(&self.account))
            .await?;
        if incarnation.is_empty() || current.store_incarnation.as_deref() != Some(&incarnation) {
            return Err(Problem::Changed.into());
        }
        self.check(store)?;
        let user = &self.account;
        match &change {
            Change::Rename { task, title } => {
                let row = self
                    .client
                    .request(tasks::rename_task(user, task, title))
                    .await?;
                if row.id != *task {
                    return Err(Problem::Changed.into());
                }
            }
            Change::State { task, state } => {
                let row = self
                    .client
                    .request(tasks::set_task_state(user, task, *state))
                    .await?;
                if row.id != *task || row.state != *state {
                    return Err(Problem::Changed.into());
                }
                if *state == Section::Active
                    && self
                        .catalog
                        .as_ref()
                        .is_some_and(|c| c.shelf == Shelf::Archived)
                    && self.groups.as_ref().is_some_and(|g| {
                        !g.groups.iter().any(|p| p.project.root == row.project_root)
                    })
                {
                    // The host keeps a removed project out of its normal
                    // groups. Follow the task into Active so it stays visible.
                    self.catalog = Some(Arc::new(Catalog::new(Shelf::Active, Vec::new())));
                }
            }
            Change::ReopenProject { root } => {
                let selected = self
                    .client
                    .request(tasks::tools::choose_folder(user, root))
                    .await?;
                if selected.project_root != *root {
                    return Err(Problem::Changed.into());
                }
                self.catalog = None;
            }
            Change::Delete { task } => {
                self.client.request(tasks::delete_task(user, task)).await?;
            }
            Change::RenameProject { root, name } => {
                let row = self
                    .client
                    .request(tasks::rename_project(user, root, name))
                    .await?;
                if row.path != *root {
                    return Err(Problem::Changed.into());
                }
            }
            Change::ArchiveProject { root } => {
                let fallback = self
                    .groups
                    .iter()
                    .flat_map(|p| p.groups.iter().map(|g| &g.project))
                    .chain(&current.recent_projects)
                    .find(|p| !p.truncated && p.root != *root)
                    .map(|p| p.root.as_str());
                self.client
                    .request(tasks::archive_project(user, root, fallback))
                    .await?;
            }
        }
        let view = self.refresh(store, Some(Notice::Updated)).await?;
        Ok(Update::Organized { view, change })
    }
}
