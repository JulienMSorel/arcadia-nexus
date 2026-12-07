//! `nexus-ports`: sharing local ports such as a Minecraft server.
//!
//! So far: Minecraft Java Edition server status through the "Server List
//! Ping" protocol (P2-03). [`ping`] is a blocking call meant for a
//! background thread; the wire format ([`codec`]) and the JSON mapping
//! ([`status`]) are pure and unit-tested. See docs/ONBOARDING.md.
//!
//! ```no_run
//! use nexus_ports::{ping, PingOptions, ServerAddress};
//!
//! let address = ServerAddress::parse("100.64.0.1:25565").unwrap();
//! match ping(&address, &PingOptions::default()) {
//!     Ok(reply) => println!("{} ({} ms)", reply.status.motd, reply.latency_ms),
//!     Err(e) => println!("offline ({:?}): {e}", e.reason()),
//! }
//! ```

pub mod address;
pub mod client;
pub mod codec;
pub mod status;

pub use address::{AddressError, ServerAddress, DEFAULT_PORT};
pub use client::{ping, OfflineReason, PingError, PingOptions, PingReply};
pub use codec::DecodeError;
pub use status::{ModLoader, Players, ServerStatus, Version};

/// Crate version, for the build summary and the About page.
pub fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[cfg(test)]
mod tests {
    #[test]
    fn version_is_set() {
        assert!(!super::version().is_empty());
    }
}
