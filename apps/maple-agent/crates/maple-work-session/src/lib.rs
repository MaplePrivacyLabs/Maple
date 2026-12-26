//! Work's shared agent implementation. Desktops and devices supply a store,
//! registered tools, permission UI and an authenticated transport.
pub mod driver;
pub mod output;
pub mod permissions;
pub mod provider;
pub mod switch_compaction;
pub mod timeline;
mod types;
pub mod web;
pub use types::*;
