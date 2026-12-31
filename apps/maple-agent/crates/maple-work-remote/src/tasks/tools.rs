//! Host-owned task resources. A task switch here never edits an integration
//! definition, grants desktop permissions or signs in to an agent provider.
use super::{Method, PeerInfo, Request, Subagent, TaskError, request};
use serde::{Deserialize, Serialize};
use serde_json::json;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum IntegrationKind {
    Mcp,
    ExternalAgent,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Integration {
    pub name: String,
    pub kind: IntegrationKind,
    pub display_name: String,
    pub description: String,
    pub transport: String,
    pub enabled: bool,
    pub available: bool,
}

pub fn integrations(account: &str, task: &str) -> Request<Vec<Integration>> {
    request(Method::ListSessionMcpServers, json!([account, task]))
}

pub fn set_integration(
    account: &str,
    task: &str,
    integration: &Integration,
    enabled: bool,
) -> Result<Request<Vec<Integration>>, TaskError> {
    if integration.enabled == enabled || (!integration.available && enabled) {
        return Err(TaskError::InvalidTarget);
    }
    Ok(request(
        Method::SetSessionMcpServerEnabled,
        json!([account, task, integration.name, integration.kind, enabled]),
    ))
}

pub fn cancel_child(account: &str, task: &str, child: &Subagent) -> Result<Request<()>, TaskError> {
    let external = child
        .external
        .as_ref()
        .filter(|v| !v.agent_id.is_empty())
        .ok_or(TaskError::InvalidTarget)?;
    Ok(request(
        Method::CancelExternalAgent,
        json!([account, task, external.agent_id]),
    ))
}

#[derive(Clone, Serialize)]
pub struct SideTurn {
    pub question: String,
    pub answer: String,
}

pub fn ask(account: &str, task: &str, id: &str, prior: &[SideTurn], question: &str) -> Request<()> {
    request(
        Method::AskSideQuestion,
        json!([account, task, id, prior, question]),
    )
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Command {
    pub name: String,
    pub description: String,
    pub input_hint: Option<String>,
}

pub fn commands(account: &str, root: &str) -> Request<Vec<Command>> {
    request(Method::ListSlashCommands, json!([account, root]))
}

pub fn expand(account: &str, root: &str, command: &str, args: &str) -> Request<Option<String>> {
    request(
        Method::ResolveSlashCommand,
        json!([account, root, command, args]),
    )
}

pub fn compact(account: &str, task: &str) -> Request<()> {
    request(Method::CompactSession, json!([account, task]))
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Folder {
    pub name: String,
    pub path: String,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Folders {
    pub path: String,
    pub parent_path: Option<String>,
    pub entries: Vec<Folder>,
    pub next: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Selected {
    pub project_root: String,
}

pub fn folders(
    account: &str,
    peer: &PeerInfo,
    path: Option<&str>,
    after: Option<&str>,
    hidden: bool,
) -> Option<Request<Folders>> {
    peer.supports("project_folders_v1").then(|| {
        request(
            Method::BrowseProjectFolders,
            json!([account,{"path":path,"after":after,"limit":80,"showHidden":hidden}]),
        )
    })
}

pub fn create_folder(
    account: &str,
    peer: &PeerInfo,
    parent: &str,
    name: &str,
) -> Option<Request<String>> {
    peer.supports("project_folders_v1")
        .then(|| request(Method::CreateProjectFolder, json!([account, parent, name])))
}

pub fn choose_folder(account: &str, path: &str) -> Request<Selected> {
    request(Method::SelectProjectRoot, json!([account, path]))
}

pub fn scratch(account: &str, peer: &PeerInfo) -> Option<Request<Selected>> {
    peer.supports("scratch_project_v1")
        .then(|| request(Method::CreateScratchProject, json!([account])))
}

pub fn set_trust(account: &str, path: &str, trusted: bool) -> Request<super::ProjectTrust> {
    request(Method::SetProjectTrust, json!([account, path, trusted]))
}

pub fn slash(text: &str) -> Option<(&str, &str)> {
    let body = text.trim_start().strip_prefix('/')?;
    let (name, args) = body.split_once(char::is_whitespace).unwrap_or((body, ""));
    (!name.is_empty() && !name.contains('/')).then_some((name, args.trim()))
}
