//! Wire v7 task operations for an authenticated controller.
//!
//! Each request describes one call. The transport assigns the frame ID and checks
//! the matching reply. Only a guarded Send has a separate durable send ID.
//! Never cache a capability across connections or replay a mutation after loss.
//! Scope snapshots, queued events and operation IDs to the same account and grant.
use std::marker::PhantomData;

use serde::{Deserialize, de::DeserializeOwned};
use serde_json::{Value, json};

use crate::wire::Method;

mod actions;
mod events;
pub mod files;
mod navigation;
mod timeline;
pub mod tools;

pub use actions::*;
pub use events::*;
pub use navigation::*;
pub use timeline::*;

#[cfg(test)]
mod tests;

/// The body is serialized independently from the header. Deliberately no Debug:
/// request values may contain prompts, answers, task IDs and local paths.
#[must_use]
pub struct Request<T> {
    pub method: Method,
    pub params: Value,
    pub send_id: Option<String>,
    reply: PhantomData<fn() -> T>,
}

impl<T: DeserializeOwned> Request<T> {
    /// Decode only an already matched, successful Response.result.Ok value.
    /// A malformed mutation reply leaves its effect uncertain.
    pub fn decode(&self, value: Value) -> serde_json::Result<T> {
        serde_json::from_value(value)
    }
}

fn request<T>(method: Method, params: Value) -> Request<T> {
    Request {
        method,
        params,
        send_id: None,
        reply: PhantomData,
    }
}

pub fn peer_info() -> Request<PeerInfo> {
    request(Method::PeerInfo, json!({}))
}

/// Keep only the status needed for task operations. Installation and updater
/// records are outside this controller's scope.
#[derive(Clone, Deserialize)]
pub struct PeerInfo {
    pub protocol: ProtocolInfo,
    pub running: RunningApplication,
}

#[derive(Clone, Deserialize)]
pub struct ProtocolInfo {
    pub version: String,
    #[serde(default)]
    pub capabilities: Vec<String>,
}

#[derive(Clone, Deserialize)]
pub struct RunningApplication {
    pub version: String,
    pub build: Option<String>,
    pub source_sha: String,
    pub platform: String,
}

impl PeerInfo {
    /// Match desktop's semantic version and explicit capability checks.
    /// Failed probes should be retried; they aren't negative capability replies.
    pub fn supports_task_settings(&self) -> bool {
        self.supports("task_settings_v1")
    }

    fn supports(&self, capability: &str) -> bool {
        let valid = |s: &str| !s.is_empty() && s.len() <= 64 && !s.chars().any(char::is_control);
        let protocol = &self.protocol;
        valid(&protocol.version)
            && semver::Version::parse(&protocol.version)
                .is_ok_and(|v| v.major == u64::from(crate::wire::VERSION))
            && protocol.capabilities.len() <= 32
            && protocol.capabilities.iter().all(|s| valid(s))
            && protocol.capabilities.iter().any(|s| s == capability)
            && valid(&self.running.version)
            && valid(&self.running.source_sha)
            && valid(&self.running.platform)
            && self.running.build.as_deref().is_none_or(valid)
    }
}
