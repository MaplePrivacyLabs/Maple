//! Controller-scoped cloud sandbox provider abstractions and adapters.
//!
//! All provider credentials live exclusively in host-owned SQLite
//! (`sandbox_provider_credentials`) and never cross host → GUI IPC.

pub mod bootstrap;
pub mod exe_dev;
pub mod oauth;
pub mod recovery;
pub mod tinfoil;

use async_trait::async_trait;
use serde::{Deserialize, Serialize};
use std::time::Duration;

pub use crate::store::records::SandboxProviderKind;

/// Honest privacy/encryption differentiator surfaced in the UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PrivacyTier {
    /// Standard provider-hosted cloud VM (provider can inspect memory/disk).
    StandardCloud,
    /// Attested, encrypted confidential TEE with owner-only workspace unlock.
    ConfidentialTee,
}

/// Capability flags declared by each provider adapter so the UI renders only
/// supported power/lifecycle controls.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderCapabilities {
    pub supports_pause: bool,
    pub supports_stop: bool,
    pub supports_restart: bool,
    pub supports_upgrade: bool,
    pub requires_owner_unlock: bool,
    pub privacy_tier: PrivacyTier,
}

/// Provider-reported compute power state, tracked independently from Work's
/// Iroh connection state.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderPowerState {
    Provisioning,
    Running,
    Paused,
    Stopped,
    WaitingForUnlock,
    Error,
    #[default]
    Unknown,
}

/// Non-secret status of one sandbox provider connection for IPC / UI.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SandboxProviderStatus {
    pub provider_kind: SandboxProviderKind,
    pub capabilities: ProviderCapabilities,
    pub connected: bool,
    /// `"exe0_key"` | `"exe1_token"` | `"oauth"` | `None`
    pub auth_mode: Option<String>,
    /// Non-secret account/identity summary (e.g. email or key fingerprint) when verified.
    pub account_label: Option<String>,
    /// Public key string (`ssh-ed25519 ... maple-work`) for zero-Terminal `exe0.` setup.
    /// Never secret material.
    pub setup_public_key: Option<String>,
    /// Optional help/console URL for pasting the public key or generating a scoped token.
    pub setup_url: Option<String>,
    /// True when browser 1-click OAuth sign-in is configured for this provider
    /// (for Tinfoil: true once `MAPLE_TINFOIL_OAUTH_CLIENT_ID` is registered/set).
    #[serde(default)]
    pub oauth_available: bool,
}

/// Live provider metadata snapshot returned by `list_resources` / `create_resource`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderResourceSnapshot {
    pub provider_kind: SandboxProviderKind,
    /// Stable provider resource key (`"<pool_id>:<vm_name>"` on `exe.dev`).
    pub resource_key: String,
    pub vm_name: String,
    pub pool_id: Option<String>,
    pub region: Option<String>,
    pub region_display: Option<String>,
    pub power_state: ProviderPowerState,
    pub tags: Vec<String>,
}

/// Outcome of a `resume_resource` operation.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ResumeOutcome {
    /// True when the provider fell back to a cold boot instead of live RAM restore.
    pub cold_booted: bool,
}

/// Bounded output from executing one command inside a sandbox guest over the
/// provider's control channel.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GuestExecOutput {
    pub exit_code: i32,
    pub stdout: String,
    pub stderr: String,
}

/// IPC-safe summary of a managed cloud sandbox combining local SQLite metadata,
/// live provider power state, and Work pairing/authorization status.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SandboxComputerView {
    pub provider_kind: SandboxProviderKind,
    pub capabilities: ProviderCapabilities,
    pub resource_key: String,
    pub display_name: String,
    pub vm_name: String,
    pub region: Option<String>,
    pub region_display: Option<String>,
    pub power_state: ProviderPowerState,
    pub linked_endpoint_id: Option<String>,
    /// Set when the sandbox's managed-host grant was revoked or expired and the
    /// user can re-run **Authorize this computer** without deleting the VM.
    pub reauthorize_needed: bool,
    pub created_ms: i64,
    pub updated_ms: i64,
}

/// Controller-scoped sandbox provider contract.
#[async_trait]
pub trait SandboxProvider: Send + Sync {
    fn kind(&self) -> SandboxProviderKind;
    fn capabilities(&self) -> ProviderCapabilities;

    /// Validate saved credentials against the provider control plane and return
    /// a non-secret account label (e.g. email or region summary).
    async fn verify_credentials(&self) -> Result<String, String>;

    /// List Maple-Work-managed resources owned by the connected account.
    async fn list_resources(&self) -> Result<Vec<ProviderResourceSnapshot>, String>;

    /// Provision a new persistent sandbox VM/container.
    async fn create_resource(
        &self,
        requested_name: Option<&str>,
    ) -> Result<ProviderResourceSnapshot, String>;

    /// Start a stopped sandbox (for providers that support cold Start/Stop).
    async fn start_resource(&self, resource_key: &str) -> Result<(), String>;

    /// Pause a running sandbox (live RAM snapshot when supported).
    async fn pause_resource(&self, resource_key: &str) -> Result<(), String>;

    /// Resume a paused sandbox.
    async fn resume_resource(&self, resource_key: &str) -> Result<ResumeOutcome, String>;

    /// Stop a running sandbox (for providers that support cold Stop/Start).
    async fn stop_resource(&self, resource_key: &str) -> Result<(), String>;

    /// Cold-restart a sandbox.
    async fn restart_resource(&self, resource_key: &str) -> Result<(), String>;

    /// Permanently delete a sandbox and its attached workspace.
    async fn delete_resource(&self, resource_key: &str) -> Result<(), String>;

    /// Execute a bounded shell script inside the guest over the provider's
    /// control channel (never exceeding provider payload caps).
    async fn exec_guest(
        &self,
        resource_key: &str,
        script: &str,
        timeout: Duration,
    ) -> Result<GuestExecOutput, String>;
}
