//! Project resources and in-flight child controls. Decisions are pinned to
//! host-issued records rather than accepting arbitrary paths or agent IDs.
use super::{Intent, Model, Stage, TranscriptRow, model::PanelState};
use crate::{
    Issue, Request,
    remote::{
        Operation, Problem,
        controls::{Control, ProjectCommand as Project},
    },
    tasks::{
        self,
        tools::{self, IntegrationKind},
    },
};
use zeroize::Zeroizing;

#[derive(Clone, uniffi::Record)]
pub struct TaskSwitch {
    pub name: String,
    pub display_name: String,
    pub description: String,
    pub enabled: bool,
    pub available: bool,
    pub agent: bool,
}
impl From<&tools::Integration> for TaskSwitch {
    fn from(v: &tools::Integration) -> Self {
        Self {
            name: v.name.clone(),
            display_name: v.display_name.clone(),
            description: v.description.clone(),
            enabled: v.enabled,
            available: v.available,
            agent: v.kind == IntegrationKind::ExternalAgent,
        }
    }
}

#[derive(Clone, uniffi::Record)]
pub struct CommandChoice {
    pub name: String,
    pub description: String,
    pub hint: Option<String>,
}
impl From<&tools::Command> for CommandChoice {
    fn from(v: &tools::Command) -> Self {
        Self {
            name: v.name.clone(),
            description: v.description.clone(),
            hint: v.input_hint.clone(),
        }
    }
}

#[derive(Clone, uniffi::Record)]
pub struct ActiveAgent {
    pub id: String,
    pub task: String,
    pub activity: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub background: bool,
    pub elapsed_ms: u64,
    pub can_stop: bool,
}
impl From<&tasks::Subagent> for ActiveAgent {
    fn from(child: &tasks::Subagent) -> Self {
        let external = child.external.as_ref();
        Self {
            id: child.id.clone(),
            task: child.task.clone(),
            activity: child.activity.clone(),
            provider: external.map(|e| e.provider.clone()),
            model: external.and_then(|e| e.model.clone()),
            background: child.background,
            elapsed_ms: child.elapsed_ms,
            can_stop: external.is_some_and(|e| !e.agent_id.is_empty()),
        }
    }
}

#[derive(uniffi::Enum)]
pub enum FolderAction {
    Home,
    Parent,
    Enter { path: String },
    More,
    Hidden { value: bool },
    Create { name: String },
    Review,
    Choose,
    NewProject,
}

#[derive(Clone, uniffi::Record)]
pub struct DirectoryEntry {
    pub path: String,
    pub name: String,
}

#[derive(Clone, uniffi::Record)]
pub struct DirectoryPage {
    pub path: String,
    pub has_parent: bool,
    pub contents: Vec<DirectoryEntry>,
    pub more: bool,
    pub hidden: bool,
}

impl DirectoryPage {
    pub(super) fn new(page: &tools::Folders, hidden: bool) -> Self {
        Self {
            path: page.path.clone(),
            has_parent: page.parent_path.is_some(),
            contents: page
                .entries
                .iter()
                .map(|e| DirectoryEntry {
                    path: e.path.clone(),
                    name: e.name.clone(),
                })
                .collect(),
            more: page.next.is_some(),
            hidden,
        }
    }
}

#[derive(Clone, uniffi::Record)]
pub struct TrustInfo {
    pub path: String,
    pub selecting: bool,
    pub trusted: Option<bool>,
    pub available: bool,
    pub features: Vec<String>,
}
impl TrustInfo {
    pub(super) fn new(status: &tasks::ProjectTrust, selecting: bool) -> Self {
        Self {
            path: status.path.clone(),
            selecting,
            trusted: status.decision,
            available: status.available,
            features: status.protected_features.clone(),
        }
    }
}

impl Model {
    pub(super) fn row(&self, id: &str) -> Option<&tasks::TimelineItem> {
        self.rows()
            .iter()
            .enumerate()
            .find(|(i, item)| TranscriptRow::key(*i, item) == id)
            .map(|(_, row)| row)
    }

    pub(super) fn folders(&self, action: FolderAction) -> Result<Project, Issue> {
        if self.stage != Stage::Projects {
            return Err(Problem::Changed.into());
        }
        match action {
            FolderAction::Home => {
                return Ok(Project::Browse {
                    path: None,
                    after: None,
                    hidden: false,
                });
            }
            FolderAction::NewProject => return Ok(Project::Scratch),
            FolderAction::Choose => {
                let Some(PanelState::Trust {
                    status,
                    selecting: true,
                }) = &self.panel
                else {
                    return Err(Problem::Changed.into());
                };
                return Ok(Project::Select {
                    root: status.path.clone(),
                });
            }
            _ => {}
        }
        let Some(PanelState::Folders { page, hidden }) = &self.panel else {
            return Err(Problem::Changed.into());
        };
        let browse = |path: &str, hidden, after| Project::Browse {
            path: Some(path.to_owned()),
            hidden,
            after,
        };
        Ok(match action {
            FolderAction::Parent => browse(
                page.parent_path.as_deref().ok_or(Problem::Changed)?,
                *hidden,
                None,
            ),
            FolderAction::Enter { path } if page.entries.iter().any(|e| e.path == path) => {
                browse(&path, *hidden, None)
            }
            FolderAction::Hidden { value } => browse(&page.path, value, None),
            FolderAction::More => browse(
                &page.path,
                *hidden,
                Some(page.next.clone().ok_or(Problem::Changed)?),
            ),
            FolderAction::Create { name } if !name.trim().is_empty() => Project::Create {
                parent: page.path.clone(),
                name,
                hidden: *hidden,
            },
            FolderAction::Review => Project::Inspect {
                root: page.path.clone(),
                selecting: true,
            },
            _ => return Err(Problem::Changed.into()),
        })
    }

    pub(super) fn tools(&mut self, intent: Intent) -> Result<Option<Request>, Issue> {
        let changed = Issue::Remote(Problem::Changed);
        let command = match intent {
            Intent::Folder { action } => Operation::Project(self.folders(action)?),
            Intent::SetTrust { trusted, path } => {
                let Some(PanelState::Trust { status, selecting }) = &self.panel else {
                    return Err(changed);
                };
                if !status.available || status.path != path || status.decision == Some(trusted) {
                    return Err(changed);
                }
                Operation::Project(Project::Trust {
                    previous: status.clone(),
                    trusted,
                    selecting: *selecting,
                })
            }
            Intent::ToolDetail { row } => {
                if self.row(&row).is_none_or(|v| {
                    !matches!(
                        v.item_type.as_str(),
                        "tool" | "toolCall" | "thinking" | "reasoning"
                    )
                }) {
                    return Err(changed);
                }
                self.panel = Some(PanelState::Tool(row));
                return Ok(None);
            }
            _ => {
                let state = self.snapshot.as_ref().ok_or(changed)?;
                let chat = state.chat().ok_or(changed)?;
                if self.history.is_some() {
                    return Err(changed);
                }
                let task = chat.session.id.clone();
                let control = match intent {
                    Intent::Agents => {
                        self.panel = Some(PanelState::Agents);
                        return Ok(None);
                    }
                    Intent::StopChild { id } => {
                        let child = state
                            .children
                            .as_ref()
                            .and_then(|items| items.iter().find(|c| c.id == id))
                            .ok_or(changed)?;
                        let agent = child.external.as_ref().ok_or(changed)?.agent_id.clone();
                        Control::StopChild { id, agent }
                    }
                    Intent::ToggleIntegration {
                        name,
                        agent,
                        enabled,
                    } => {
                        let Some(PanelState::Details(details)) = &self.panel else {
                            return Err(changed);
                        };
                        let kind = if agent {
                            IntegrationKind::ExternalAgent
                        } else {
                            IntegrationKind::Mcp
                        };
                        if !details.integrations.as_ref().is_some_and(|rows| {
                            rows.iter().any(|s| {
                                s.kind == kind
                                    && s.name == name
                                    && s.enabled != enabled
                                    && (!enabled || s.available)
                            })
                        }) {
                            return Err(changed);
                        }
                        Control::Integration {
                            name,
                            kind,
                            enabled,
                            next_model: self.next_model.clone(),
                        }
                    }
                    Intent::Ask { question } => return self.aside(&question),
                    Intent::ClearAside => {
                        if !matches!(self.panel, Some(PanelState::Side)) {
                            return Err(changed);
                        }
                        self.side = Default::default();
                        self.panel = None;
                        return Ok(None);
                    }
                    Intent::Compact
                        if !self.compacting()
                            && state.run().is_none()
                            && state.question().is_none()
                            && !state.unresolved =>
                    {
                        self.panel = None;
                        Control::Compact
                    }
                    Intent::Commands => Control::Commands,
                    Intent::InsertCommand { name } => {
                        let Some(PanelState::Commands(choices)) = &self.panel else {
                            return Err(changed);
                        };
                        if !choices.iter().any(|item| item.name == name) {
                            return Err(changed);
                        }
                        if !self.files.active.is_empty() {
                            return Err(Problem::CommandFiles.into());
                        }
                        self.editor += 1;
                        self.text = Zeroizing::new(format!("/{name} {}", self.text.as_str()));
                        self.panel = None;
                        return Ok(None);
                    }
                    Intent::ProjectTrust => {
                        return self
                            .on_link(Operation::Project(Project::Inspect {
                                root: chat.session.project_root.clone(),
                                selecting: false,
                            }))
                            .map(Some)
                            .ok_or(changed);
                    }
                    _ => return Err(changed),
                };
                Operation::Control { task, control }
            }
        };
        self.on_link(command).map(Some).ok_or(changed)
    }

    pub(super) fn compacting(&self) -> bool {
        self.compaction.is_some()
            || self.snapshot.as_ref().is_some_and(|s| {
                s.navigation
                    .runtime_status
                    .compacting_sessions
                    .iter()
                    .any(|v| Some(v.session_id.as_str()) == s.task())
            })
    }
}
