//! Logic shared by every Arcadia Nexus crate. No I/O here: everything is
//! plain data and pure functions so it can be unit tested anywhere.

pub mod config;
pub mod device;
pub mod files;
pub mod identity;
pub mod invite;
pub mod permissions;
pub mod proto;
pub mod screen;
pub mod vip;

/// Workspace version, shared by every crate.
pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}
