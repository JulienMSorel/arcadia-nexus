//! Shared folders over the private network (phase 3).
//!
//! - [`server`]: the file service on TCP 41642 on this device's virtual
//!   IP, owner devices only (see `nexus_core::files` for the protocol).
//! - [`fsops`]: file operations confined to one share (links and
//!   junctions refused, trash outside the shared folder).
//! - [`shares_file`]: reading and writing `shares.toml`.
//! - [`limits`]: connection, transfer and request-rate limits.
//! - [`wire`]: frames over a byte stream (server and clients).
//! - [`client`]: blocking calls to another device's file service.
//! - [`transfer`]: the queue of downloads and uploads behind the window.

pub mod client;
pub mod fsops;
pub mod limits;
pub mod server;
pub mod shares_file;
pub mod transfer;
pub mod wire;

pub use client::{
    CancelToken, ClientError, ClientOptions, FileClient, LocalError, NetworkError, ProtocolError,
};
pub use limits::Limits;
pub use server::{
    start, AllowedCallers, FileServer, Notify, RefuseReason, ServerEvent, ServerOptions,
    SharedShares,
};

pub use transfer::TransferManager;

/// Crate version, for the build summary and the About page.
pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[cfg(test)]
mod tests {
    #[test]
    fn version_matches_workspace() {
        assert_eq!(super::version(), nexus_core::version());
    }
}
