//! The worker authorizes each control against the focused link. Commands
//! resolve in the host project and then use the ordinary guarded send.
use super::{ControllerStore, Issue, Link, Problem, Update};
use crate::tasks::{
    self,
    tools::{self, IntegrationKind},
};
use maple_work_remote::client::Failure;
use std::future::pending;
use tokio::task::JoinHandle;

pub enum Control {
    StopChild {
        id: String,
        agent: String,
    },
    Integration {
        name: String,
        kind: IntegrationKind,
        enabled: bool,
        next_model: Option<String>,
    },
    Commands,
    Compact,
}

pub struct Compaction(JoinHandle<Result<(), Failure>>);
impl Drop for Compaction {
    fn drop(&mut self) {
        self.0.abort();
    }
}

pub(crate) async fn finished(job: &mut Option<Compaction>) -> bool {
    match job {
        Some(compaction) => matches!((&mut compaction.0).await, Ok(Ok(()))),
        None => pending().await,
    }
}

impl Link {
    pub(super) async fn control(
        &mut self,
        store: &ControllerStore,
        task: String,
        control: Control,
    ) -> Result<Update, Issue> {
        let chat = self.active(&task)?;
        match control {
            Control::StopChild { id, agent } => {
                // Row IDs and the executable agent IDs have different lifetimes.
                let active = self
                    .client
                    .request(tasks::session_subagents(&self.account, &task))
                    .await?;
                let child = active
                    .iter()
                    .find(|c| {
                        c.id == id && c.external.as_ref().is_some_and(|a| a.agent_id == agent)
                    })
                    .ok_or(Problem::Changed)?;
                let stop = tools::cancel_child(&self.account, &task, child)
                    .map_err(|_| Problem::Changed)?;
                self.check(store)?;
                self.client.request(stop).await?;
                Ok(Update::Viewed(
                    self.refresh(store, Some(super::Notice::Updated)).await?,
                ))
            }
            Control::Integration {
                name,
                kind,
                enabled,
                next_model,
            } => {
                let choices = self
                    .client
                    .request(tools::integrations(&self.account, &task))
                    .await?;
                let choice = choices
                    .iter()
                    .find(|i| i.name == name && i.kind == kind)
                    .ok_or(Problem::Changed)?;
                let edit = tools::set_integration(&self.account, &task, choice, enabled)
                    .map_err(|_| Problem::Changed)?;
                self.check(store)?;
                let updated = self.client.request(edit).await?;
                if !updated
                    .iter()
                    .any(|i| i.name == name && i.kind == kind && i.enabled == enabled)
                {
                    return Err(Problem::Changed.into());
                }
                self.details(task, next_model).await
            }
            Control::Commands => {
                let commands = self
                    .client
                    .request(tools::commands(&self.account, &chat.session.project_root))
                    .await?;
                Ok(Update::Commands(commands))
            }
            Control::Compact => {
                self.ensure_runtime().await?;
                let client = self.client.transport();
                let request = tools::compact(&self.account, &task);
                Ok(Update::Compacting(Compaction(tokio::spawn(async move {
                    client.request(request).await
                }))))
            }
        }
    }
    pub(super) async fn resolve_prompt(&self, root: &str, text: String) -> Result<String, Issue> {
        let Some((name, args)) = tools::slash(&text) else {
            return Ok(text);
        };
        if ["btw", "compact", "model", "help"]
            .iter()
            .any(|builtin| name.eq_ignore_ascii_case(builtin))
        {
            return Err(Problem::UnsupportedCommand.into());
        }
        let commands = self
            .client
            .request(tools::commands(&self.account, root))
            .await?;
        let selected = commands
            .iter()
            .find(|cmd| cmd.name.eq_ignore_ascii_case(name))
            .ok_or(Problem::UnsupportedCommand)?;
        let prompt = self
            .client
            .request(tools::expand(&self.account, root, &selected.name, args))
            .await?;
        prompt
            .filter(|p| !p.trim().is_empty())
            .ok_or(Problem::UnsupportedCommand.into())
    }
}

pub enum ProjectCommand {
    Browse {
        path: Option<String>,
        after: Option<String>,
        hidden: bool,
    },
    Create {
        parent: String,
        name: String,
        hidden: bool,
    },
    Inspect {
        root: String,
        selecting: bool,
    },
    Trust {
        previous: tasks::ProjectTrust,
        trusted: bool,
        selecting: bool,
    },
    Select {
        root: String,
    },
    Scratch,
}

impl Link {
    async fn browse(
        &self,
        path: Option<String>,
        after: Option<String>,
        hidden: bool,
    ) -> Result<Update, Issue> {
        let command = tools::folders(
            &self.account,
            self.peer()?,
            path.as_deref(),
            after.as_deref(),
            hidden,
        )
        .ok_or(Problem::FoldersUnsupported)?;
        let page = self.client.request(command).await?;
        if after.is_some() && (Some(&page.path) != path.as_ref() || after == page.next) {
            return Err(Problem::Changed.into());
        }
        Ok(Update::Folders {
            page,
            hidden,
            more: after.is_some(),
        })
    }

    pub(super) async fn project(
        &mut self,
        store: &ControllerStore,
        command: ProjectCommand,
    ) -> Result<Update, Issue> {
        let result = match command {
            ProjectCommand::Browse {
                path,
                after,
                hidden,
            } => return self.browse(path, after, hidden).await,
            ProjectCommand::Create {
                parent,
                name,
                hidden,
            } => {
                let command = tools::create_folder(&self.account, self.peer()?, &parent, &name)
                    .ok_or(Problem::FoldersUnsupported)?;
                let path = self.client.request(command).await?;
                return self.browse(Some(path), None, hidden).await;
            }
            ProjectCommand::Inspect { root, selecting } => {
                let status = self
                    .client
                    .request(tasks::project_trust(&self.account, &root))
                    .await?;
                if status.path.is_empty() {
                    return Err(Problem::Changed.into());
                }
                return Ok(Update::Trust { status, selecting });
            }
            ProjectCommand::Trust {
                previous,
                trusted,
                selecting,
            } => {
                let current = self
                    .client
                    .request(tasks::project_trust(&self.account, &previous.path))
                    .await?;
                if !current.available
                    || current.path != previous.path
                    || current.decision != previous.decision
                    || current.protected_features != previous.protected_features
                {
                    return Err(Problem::Changed.into());
                }
                self.check(store)?;
                let status = self
                    .client
                    .request(tools::set_trust(&self.account, &previous.path, trusted))
                    .await?;
                if status.path != previous.path || status.decision != Some(trusted) {
                    return Err(Problem::Changed.into());
                }
                return Ok(Update::Trust { status, selecting });
            }
            ProjectCommand::Select { root } => {
                let selected = self
                    .client
                    .request(tools::choose_folder(&self.account, &root))
                    .await?;
                if selected.project_root != root {
                    return Err(Problem::Changed.into());
                }
                selected
            }
            ProjectCommand::Scratch => {
                let command = tools::scratch(&self.account, self.peer()?)
                    .ok_or(Problem::FoldersUnsupported)?;
                self.client.request(command).await?
            }
        };
        self.catalog = None;
        let view = self.overview(store, None).await?;
        Ok(Update::Selected {
            view,
            root: result.project_root,
        })
    }
}
