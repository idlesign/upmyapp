//! Installation and update of systemd applications distributed as wheels.

/// UMA version with the UTC build time as SemVer metadata.
pub const VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), "+", env!("UMA_BUILD_TIME"));

pub mod api;
pub mod deploy;
pub mod maintenance;
pub mod manifest;
pub mod network;
mod reason;
pub mod source;
pub mod state;
pub mod system;

pub use deploy::configure;
pub use reason::Reason;
pub use system::services;
