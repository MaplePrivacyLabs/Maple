//! Shared Maple Work protocol. No desktop IPC, local task store or agent runtime.
//! Desktop and phone callers own user session, grant persistence and revocation.
pub mod client;
pub mod controller;
#[cfg(any(target_os = "ios", test))]
mod dns;
pub mod framing;
pub mod network;
pub mod pairing;
pub mod streams;
pub mod tasks;
pub mod update;
pub mod uploads;
pub mod wire;
