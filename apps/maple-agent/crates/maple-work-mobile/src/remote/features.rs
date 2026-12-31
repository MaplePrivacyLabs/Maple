//! Settings for one computer. Never request a provider's raw configuration
//! or initiate setup. An account switch is separate from task selection.
use super::{ControllerStore, Issue, Link, Problem, Update};
use maple_work_remote::tasks::management::{self, Availability, Integration, Tool};
use std::collections::HashSet;

#[derive(Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum SwitchKind {
    Integration,
    Tool,
}

#[derive(Clone, Copy, PartialEq, Eq, uniffi::Enum)]
pub enum SwitchAvailability {
    Ready,
    Setup,
    Missing,
    Unavailable,
}

#[derive(Clone, uniffi::Record)]
pub struct ComputerSwitch {
    pub id: String,
    pub kind: SwitchKind,
    pub name: String,
    pub enabled: bool,
    pub availability: SwitchAvailability,
    pub by_default: Option<bool>,
}

#[derive(Clone, uniffi::Record)]
pub struct ComputerFeatures {
    pub integrations: Option<Vec<ComputerSwitch>>,
    pub tools: Option<Vec<ComputerSwitch>>,
}

#[derive(uniffi::Enum)]
pub enum FeatureAction {
    Read,
    Toggle {
        kind: SwitchKind,
        id: String,
        enabled: bool,
    },
}

impl ComputerFeatures {
    pub fn permits(&self, action: &FeatureAction) -> bool {
        let FeatureAction::Toggle { kind, id, enabled } = action else {
            return true;
        };
        let rows = match kind {
            SwitchKind::Integration => &self.integrations,
            SwitchKind::Tool => &self.tools,
        };
        rows.as_ref().is_some_and(|rows| {
            rows.iter().any(|row| {
                row.id == *id
                    && row.enabled != *enabled
                    && (!enabled || row.availability == SwitchAvailability::Ready)
            })
        })
    }
}

impl From<Integration> for ComputerSwitch {
    fn from(i: Integration) -> Self {
        Self {
            kind: SwitchKind::Integration,
            id: i.id,
            name: i.name,
            enabled: i.enabled_for_new_tasks,
            availability: match i.availability {
                Availability::Available => SwitchAvailability::Ready,
                Availability::NotDetected => SwitchAvailability::Missing,
                Availability::SetupRequired => SwitchAvailability::Setup,
                Availability::Unknown => SwitchAvailability::Unavailable,
            },
            by_default: None,
        }
    }
}
impl From<Tool> for ComputerSwitch {
    fn from(t: Tool) -> Self {
        Self {
            kind: SwitchKind::Tool,
            id: t.id.clone(),
            name: t.id,
            enabled: t.enabled,
            availability: if t.available {
                SwitchAvailability::Ready
            } else {
                SwitchAvailability::Unavailable
            },
            by_default: Some(t.enabled_by_default),
        }
    }
}

fn validate(rows: &[ComputerSwitch]) -> Result<(), Issue> {
    let mut ids = HashSet::new();
    if rows.len() > 256
        || rows.iter().any(|row| {
            row.id.is_empty()
                || row.id.len() > 128
                || row.name.is_empty()
                || row.name.len() > 256
                || row.name.chars().any(char::is_control)
                || row.id.chars().any(char::is_control)
                || !ids.insert(&row.id)
        })
    {
        return Err(Problem::Invalid.into());
    }
    Ok(())
}

fn display(
    integrations: Option<Vec<Integration>>,
    tools: Option<Vec<Tool>>,
) -> Result<ComputerFeatures, Issue> {
    let features = ComputerFeatures {
        integrations: integrations.map(|v| v.into_iter().map(Into::into).collect()),
        tools: tools.map(|v| v.into_iter().map(Into::into).collect()),
    };
    for rows in [&features.integrations, &features.tools]
        .into_iter()
        .flatten()
    {
        validate(rows)?
    }
    Ok(features)
}

impl Link {
    pub(super) async fn features(
        &self,
        store: &ControllerStore,
        action: FeatureAction,
    ) -> Result<Update, Issue> {
        let user = &self.account;
        let integrations = self.optional(management::integrations(user));
        let tools = async {
            match self.peer.as_ref().and_then(|p| management::tools(user, p)) {
                Some(call) => self.optional(call).await,
                None => Ok(None),
            }
        };
        let (mut integrations, mut tools) = tokio::try_join!(integrations, tools)?;
        if let FeatureAction::Toggle { kind, id, enabled } = &action {
            // Re-read the live gate before committing. A setup or availability
            // change on another device must not trigger setup on this one.
            if !display(integrations.clone(), tools.clone())?.permits(&action) {
                return Err(Problem::Changed.into());
            }
            self.check(store)?;
            match kind {
                SwitchKind::Integration => {
                    let call = integrations
                        .as_ref()
                        .and_then(|v| v.iter().find(|i| i.id == *id))
                        .and_then(|i| management::set_integration(user, i, *enabled))
                        .ok_or(Problem::Changed)?;
                    integrations = Some(self.client.request(call).await?);
                }
                SwitchKind::Tool => {
                    let peer = self.peer()?;
                    let call = tools
                        .as_ref()
                        .and_then(|v| v.iter().find(|i| i.id == *id))
                        .and_then(|i| management::set_tool(user, peer, i, *enabled))
                        .ok_or(Problem::Changed)?;
                    tools = Some(self.client.request(call).await?);
                }
            }
        }
        Ok(Update::Features(display(integrations, tools)?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn displayed_switches_are_scoped_and_host_setup_is_not_a_phone_action() {
        let mut row = Integration {
            id: "maple".into(),
            name: "Maple".into(),
            enabled_for_new_tasks: false,
            availability: Availability::SetupRequired,
        };
        let action = FeatureAction::Toggle {
            id: "maple".into(),
            kind: SwitchKind::Integration,
            enabled: true,
        };
        let shown = |row: Integration| display(Some(vec![row]), None).unwrap();
        assert!(!shown(row.clone()).permits(&action));
        row.availability = Availability::Available;
        let list = shown(row.clone());
        assert!(list.permits(&action));
        assert!(!list.permits(&FeatureAction::Toggle {
            id: "maple".into(),
            kind: SwitchKind::Tool,
            enabled: true
        }));
        assert!(display(Some(vec![row.clone(), row]), None).is_err());
    }
}
