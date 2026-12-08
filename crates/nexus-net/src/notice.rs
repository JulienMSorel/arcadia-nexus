//! What a running tunnel tells its user. The tunnel example prints these
//! in English ([`fmt::Display`]); the app turns them into its own texts in
//! English or Spanish.

use std::fmt;
use std::net::Ipv4Addr;
use std::sync::Arc;

use crate::adapter::{ADAPTER_NAME, PREFIX_LEN};
use crate::agent::AgentEvent;
use crate::engine::{DropCounts, Event, PeerStatus};
use crate::relay_client::RelayEvent;

/// Something the tunnel or the agent loop has to say.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Notice {
    /// The virtual adapter is up with this address.
    AdapterUp { address: Ipv4Addr },
    /// The WireGuard UDP socket is open.
    Listening { port: u16 },
    /// The MTU could not be set (the tunnel still works, maybe slower).
    MtuNotSet(String),
    /// From the WireGuard engine.
    Engine(Event),
    /// Periodic status of every peer.
    Status {
        peers: Vec<PeerStatus>,
        drops: DropCounts,
    },
    /// A send, adapter write or adapter read failed (technical detail).
    Warning(String),
    /// From the agent loop.
    Agent(AgentEvent),
    /// From the relay connection.
    Relay(RelayEvent),
}

/// Where notices go. Called from several threads.
pub type Notify = Arc<dyn Fn(Notice) + Send + Sync>;

impl fmt::Display for Notice {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Notice::AdapterUp { address } => {
                write!(
                    f,
                    "adapter {ADAPTER_NAME} is up with {address}/{PREFIX_LEN}"
                )
            }
            Notice::Listening { port } => write!(f, "listening on UDP port {port}"),
            Notice::MtuNotSet(e) => write!(f, "warning: could not set the MTU: {e}"),
            Notice::Engine(event) => write!(f, "{event}"),
            Notice::Status { peers, drops } => {
                let mut lines: Vec<String> = peers.iter().map(PeerStatus::line).collect();
                if *drops != DropCounts::default() {
                    lines.push(format!(
                        "dropped: {} without route, {} unknown datagrams, {} not allowed, \
                         {} without endpoint, {} by the port filter",
                        drops.no_route,
                        drops.unknown_datagram,
                        drops.not_allowed,
                        drops.no_endpoint,
                        drops.filtered
                    ));
                }
                write!(f, "{}", lines.join("\n"))
            }
            Notice::Warning(e) => write!(f, "{e}"),
            Notice::Agent(event) => write!(f, "{event:?}"),
            Notice::Relay(RelayEvent::Connected) => write!(f, "connected to the relay"),
            Notice::Relay(RelayEvent::Disconnected { error, retry_in }) => write!(
                f,
                "relay connection down: {error}; next try in {} s",
                retry_in.as_secs()
            ),
            Notice::Relay(RelayEvent::Refused { to, reason }) => {
                write!(
                    f,
                    "the relay refused to forward to device #{to}: {reason:?}"
                )
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notices_read_well_in_english() {
        assert_eq!(
            Notice::AdapterUp {
                address: Ipv4Addr::new(100, 64, 0, 2)
            }
            .to_string(),
            "adapter ArcadiaNexus is up with 100.64.0.2/16"
        );
        assert_eq!(
            Notice::Listening { port: 41641 }.to_string(),
            "listening on UDP port 41641"
        );
        let quiet = Notice::Status {
            peers: vec![],
            drops: DropCounts::default(),
        };
        assert_eq!(quiet.to_string(), "");
        let noisy = Notice::Status {
            peers: vec![],
            drops: DropCounts {
                no_route: 1,
                ..DropCounts::default()
            },
        };
        assert!(noisy.to_string().starts_with("dropped: 1 without route"));
    }
}
