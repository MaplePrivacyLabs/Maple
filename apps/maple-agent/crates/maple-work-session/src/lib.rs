//! Work's shared agent implementation. Desktops and devices supply a store,
//! registered tools, permission UI and an authenticated transport.
pub mod driver;
pub mod output;
pub mod permissions;
pub mod provider;
#[cfg(feature = "test-support")]
pub mod session_fixture;
pub mod side_models;
pub mod switch_compaction;
pub mod timeline;
mod types;
pub mod web;
pub use types::*;
