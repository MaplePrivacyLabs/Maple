//! Navigation pages are snake_case. Task snapshots and requests are camelCase.
//! Keep them distinct: only a full task snapshot carries the store incarnation.
use std::collections::HashMap;

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Event, Method, PermissionMode, Request, TimelineItem, request};

pub fn navigation_bootstrap(account: &str) -> Request<NavigationBootstrap> {
    request(Method::NavigationBootstrap, json!([account]))
}

/// Start the runtime with the execution computer's own project and model.
pub fn task_bootstrap(account: &str) -> Request<RuntimeStatus> {
    request(Method::TaskBootstrap, json!([account, null]))
}

pub fn list_projects(account: &str, cursor: Option<&str>) -> Request<ProjectPage> {
    request(
        Method::ListProjects,
        json!([account, {"cursor": cursor, "limit": 50}]),
    )
}

pub fn list_project_groups(account: &str, cursor: Option<&str>) -> Request<GroupPage> {
    project_groups(account, cursor, 20, 20)
}

/// A sidebar can show several computers at once. Request only the leading
/// rows of each host's usual projects page, using the same ordering.
pub fn recent_project_groups(account: &str) -> Request<GroupPage> {
    project_groups(account, None, 5, 4)
}

fn project_groups(
    account: &str,
    cursor: Option<&str>,
    groups: u8,
    tasks: u8,
) -> Request<GroupPage> {
    request(
        Method::ListProjectGroups,
        json!([account, {"limitGroups": groups, "perProject": tasks, "cursor": cursor}]),
    )
}

/// Each group continuation must retain its section, canonical root and pin policy.
pub fn list_tasks(
    account: &str,
    section: Section,
    project: Option<&str>,
    cursor: Option<&str>,
) -> Request<TaskPage> {
    request(
        Method::ListTasks,
        json!([account, {
            "section": section, "project": project, "pins": "ignore", "cursor": cursor, "limit": 50
        }]),
    )
}

/// A pending question may name a task outside the loaded pages. A partial reply
/// lists unprocessed IDs separately; absent or deleted tasks have no row.
pub fn get_tasks(account: &str, tasks: &[String]) -> Request<TaskLookup> {
    request(Method::GetTasks, json!([account, {"tasks": tasks}]))
}

/// Allocate a fresh positive intent at selection time, before any await.
/// Subscribe to None while browsing to stop receiving every task's deltas.
pub fn subscribe(account: &str, intent: u64, task: Option<&str>) -> Request<()> {
    let tasks: Vec<_> = task.into_iter().collect();
    request(
        Method::Subscribe,
        json!([account, {"intent": intent, "tasks": tasks}]),
    )
}

/// Await subscribe before opening. Drop a superseded reply even when both
/// calls succeeded: the host acknowledges stale subscription intents too.
pub fn open_task(account: &str, task: &str) -> Request<TaskDetail> {
    request(
        Method::OpenTask,
        json!([account, {"task": task, "limitRows": 100, "limitBytes": 524288}]),
    )
}

pub fn project_trust(account: &str, project_root: &str) -> Request<ProjectTrust> {
    request(Method::ProjectTrust, json!([account, project_root]))
}

pub fn model_catalog_entry(account: &str, model: &str) -> Request<Option<CatalogEntry>> {
    request(Method::ModelCatalogEntry, json!([account, model]))
}

pub fn context_usage(
    account: &str,
    task: &str,
    model: Option<&str>,
) -> Request<Option<(i64, i64)>> {
    request(Method::ContextUsage, json!([account, task, model]))
}

pub fn thinking_state(account: &str, task: &str, model: &str) -> Request<super::ThinkingState> {
    request(Method::ThinkingState, json!([account, task, model]))
}

pub fn available_model_ids(account: &str) -> Request<Vec<String>> {
    request(Method::AvailableModelIds, json!([account]))
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Section {
    Active,
    Settled,
    Archived,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NavigationBootstrap {
    pub runtime_status: RuntimeStatus,
    pub project_root: Option<String>,
    pub recent_projects: Vec<ProjectSummary>,
    pub projects_next: Option<String>,
    pub default_project: Option<ProjectSummary>,
    pub pending_questions: Vec<Event>,
    #[serde(default)]
    pub persistence_status: PersistenceStatus,
    pub store_incarnation: Option<String>,
}

#[derive(Clone, Deserialize, Default)]
pub struct PersistenceStatus {
    pub store_id: Option<String>,
    pub revision: u64,
    pub failure: Option<PersistenceFailure>,
}

#[derive(Clone, Deserialize)]
pub struct PersistenceFailure {
    pub store_id: Option<String>,
    pub revision: u64,
    pub reason: String,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeStatus {
    pub running: bool,
    pub project_root: Option<String>,
    pub model: Option<String>,
    /// Task ID to current run ID. An Active task need not be running.
    pub active_runs: HashMap<String, String>,
    #[serde(default)]
    pub compacting_sessions: Vec<CompactingActivity>,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactingActivity {
    pub session_id: String,
    pub run_id: Option<String>,
}

#[derive(Clone, Deserialize)]
pub struct TaskPage {
    pub tasks: Vec<TaskSummary>,
    pub next_cursor: Option<String>,
}

#[derive(Clone, Deserialize)]
pub struct TaskLookup {
    pub tasks: Vec<TaskSummary>,
    #[serde(default)]
    pub remaining_ids: Vec<String>,
}

#[derive(Clone, Deserialize)]
pub struct TaskSummary {
    pub uuid: String,
    pub title: String,
    pub project_root: String,
    pub project_display_name: Option<String>,
    pub state: String,
    pub kind: String,
    pub pinned_ms: Option<i64>,
    pub model: Option<String>,
    pub thinking_level: Option<String>,
    pub permission_mode: Option<String>,
    pub config_revision: Option<u64>,
    pub message_count: u64,
    pub created_ms: i64,
    pub updated_ms: i64,
    pub truncated: bool,
}

#[derive(Clone, Deserialize)]
pub struct GroupPage {
    pub groups: Vec<ProjectGroup>,
    pub archived_count: u64,
    pub next_cursor: Option<String>,
}

#[derive(Clone, Deserialize)]
pub struct ProjectGroup {
    pub project: ProjectSummary,
    pub tasks: Vec<TaskSummary>,
    pub more: ProjectCursors,
}

#[derive(Clone, Deserialize)]
pub struct ProjectCursors {
    pub active: Option<String>,
    pub settled: Option<String>,
}

#[derive(Clone, Deserialize)]
pub struct ProjectPage {
    pub projects: Vec<ProjectSummary>,
    pub next_cursor: Option<String>,
}

#[derive(Clone, Deserialize)]
pub struct ProjectSummary {
    pub root: String,
    pub display_name: Option<String>,
    #[serde(default)]
    pub name_revision: u64,
    #[serde(default)]
    pub is_default_workspace: bool,
    pub position: Option<i64>,
    pub last_used_ms: i64,
    pub truncated: bool,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProjectTrust {
    pub path: String,
    pub decision: Option<bool>,
    pub available: bool,
    pub protected_features: Vec<String>,
}

#[derive(Clone, Deserialize)]
pub struct CatalogEntry {
    pub context_window: Option<u64>,
    pub vision: Option<bool>,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Session {
    pub id: String,
    pub title: String,
    pub project_root: String,
    pub created_ms: i64,
    pub updated_ms: i64,
    pub message_count: u64,
    pub model: Option<String>,
    // Desktop intentionally omits fullAccess. Never interpret omission as Auto.
    #[serde(default = "full_access")]
    pub permission_mode: PermissionMode,
    pub config_revision: Option<u64>,
    pub state: Section,
    pub acp: bool,
    pub thinking_level: Option<String>,
}

fn full_access() -> PermissionMode {
    PermissionMode::FullAccess
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskDetail {
    pub session: Session,
    pub timeline: Vec<TimelineItem>,
    pub timeline_revision: u64,
    pub before: Option<String>,
    pub rows_epoch: i64,
    pub plan: Option<TimelineItem>,
    pub summaries: HashMap<String, String>,
    pub queue: QueueSnapshot,
    pub queue_previews: Vec<String>,
    pub mcp_errors: Vec<McpError>,
    pub live_has_more: bool,
    pub store_incarnation: Option<String>,
}

#[derive(Clone, Deserialize)]
pub struct McpError {
    pub name: String,
    pub error: String,
}

#[derive(Clone, Deserialize)]
pub struct QueueSnapshot {
    pub revision: u64,
    pub items: Vec<QueuedMessage>,
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QueuedMessage {
    pub queue_id: String,
    pub message_id: String,
    pub session_id: String,
    pub text: String,
    pub created_ms: u64,
    pub attachments: Vec<Value>,
}

/// Search uses the owner's indexed catalog, including pages that have not
/// been loaded by the controller. The host binds a cursor to its query.
pub fn search_tasks(account: &str, text: &str, cursor: Option<&str>) -> Request<TaskPage> {
    request(
        Method::SearchTasks,
        json!([account,{"text":text,"cursor":cursor,"limit":50}]),
    )
}

pub fn rename_task(account: &str, task: &str, title: &str) -> Request<Session> {
    request(Method::RenameSession, json!([account, task, title]))
}

pub fn set_task_state(account: &str, task: &str, section: Section) -> Request<Session> {
    request(Method::SetSessionState, json!([account, task, section]))
}

pub fn delete_task(account: &str, task: &str) -> Request<()> {
    request(Method::DeleteSession, json!([account, task]))
}

#[derive(Deserialize)]
pub struct RenamedProject {
    pub path: String,
    pub name: String,
}

pub fn rename_project(account: &str, root: &str, name: &str) -> Request<RenamedProject> {
    request(Method::RenameProjectRoot, json!([account, root, name]))
}

/// Archive the project's conversations without removing the folder on disk.
pub fn archive_project(account: &str, root: &str, fallback: Option<&str>) -> Request<()> {
    request(Method::ArchiveProjectRoot, json!([account, root, fallback]))
}

pub fn saved_model(account: &str) -> Request<Option<String>> {
    request(Method::SavedModel, json!([account]))
}

pub fn save_default_model(account: &str, model: &str) -> Request<()> {
    request(Method::SaveDefaultModel, json!([account, model]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_uses_the_same_account_and_arguments_as_a_desktop_controller() {
        let page = search_tasks("me", "abc", Some("after"));
        assert_eq!(page.method, Method::SearchTasks);
        assert_eq!(
            page.params,
            json!(["me",{"text":"abc","limit":50,"cursor":"after"}])
        );
        assert_eq!(
            set_task_state("me", "t", Section::Settled).params,
            json!(["me", "t", "settled"])
        );
        assert_eq!(
            rename_task("me", "t", "new").params,
            json!(["me", "t", "new"])
        );
        assert_eq!(delete_task("me", "t").params, json!(["me", "t"]));
        assert_eq!(
            rename_project("me", "/work", "lab").params,
            json!(["me", "/work", "lab"])
        );
        assert_eq!(
            archive_project("me", "/work", None).params,
            json!(["me", "/work", null])
        );
        assert_eq!(
            archive_project("me", "/work", Some("/scratch")).params,
            json!(["me", "/work", "/scratch"])
        );
        assert_eq!(saved_model("me").params, json!(["me"]));
        assert_eq!(
            save_default_model("me", "custom").params,
            json!(["me", "custom"])
        );
    }
}
