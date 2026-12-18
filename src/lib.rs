//! Installation and update of systemd applications distributed as wheels.

/// UMA version with the UTC build time as SemVer metadata.
pub const VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), "+", env!("UMA_BUILD_TIME"));

pub mod manifest;
pub mod source;
pub mod state;
mod reason;
pub use reason::Reason;
mod files;
mod resources;
mod restore;
mod uv;
pub mod system;
pub mod deploy;
pub mod api;
pub mod maintenance;
