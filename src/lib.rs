//! Installation and update of systemd applications distributed as wheels.

/// UMA version with the UTC build time as SemVer metadata.
pub const VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), "+", env!("UMA_BUILD_TIME"));

pub mod manifest;
pub mod network;
pub mod source;
pub mod state;
mod reason;
pub use reason::Reason;
mod files;
mod platform;
mod resources;
mod tls;
mod restore;
mod uv;
pub mod system;
pub mod services;
pub mod deploy;
pub mod configure;
pub mod api;
pub mod maintenance;
