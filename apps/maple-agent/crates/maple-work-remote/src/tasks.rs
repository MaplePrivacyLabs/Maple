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
pub mod management;
mod navigation;
mod summaries;
mod timeline;
pub mod tools;

pub use actions::*;
pub use events::*;
pub use navigation::*;
pub use summaries::*;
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
/// records are decoded separately by the management screen.
#[derive(Clone, Deserialize)]
pub struct PeerInfo {
    pub protocol: ProtocolInfo,
    pub running: RunningApplication,
}

pub use crate::update::{ProtocolInfo, RunningApplication};

impl PeerInfo {
    /// Failed probes should be retried. A failed probe is not a negative
    /// capability reply.
    pub fn supports_task_settings(&self) -> bool {
        self.supports(crate::update::TASK_SETTINGS_CAPABILITY)
    }

    pub fn supports_tool_switches(&self) -> bool {
        self.supports(crate::update::TOOL_SWITCHES_CAPABILITY)
    }

    pub fn supports_tool_summary_start(&self) -> bool {
        self.supports(crate::update::TOOL_SUMMARY_START_CAPABILITY)
    }

    fn supports(&self, capability: &str) -> bool {
        self.protocol.valid() && self.running.valid() && self.protocol.supports(capability)
    }
}
