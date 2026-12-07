//! Arcadia Nexus networking: WireGuard tunnels (boringtun) over a wintun
//! virtual adapter, with peers from the coordinator (agent loop, P1-04) or
//! from a static test config (P1-03), each reached directly over UDP or
//! through the coordinator's relay (P1-05). See docs/ONBOARDING.md.
//!
//! Pure modules (tested everywhere): [`test_config`], [`routing`],
//! [`engine`], [`filter`] (guest port filter, P2-01), [`path`],
//! [`peer_sync`], [`adapter`], [`notice`], and the decisions in
//! [`agent`], [`coord_client`] and [`relay_client`]. I/O:
//! [`coord_client::CoordClient`] (HTTPS to the coordinator),
//! [`relay_client::RelayClient`] (the relay connection),
//! [`agent::Agent`] (the sync loop), [`transport::Transport`] (UDP socket
//! and relay), [`run_tunnel`] and [`run_agent`] (Windows adapter). Keys are
//! `nexus_core::identity` keys.

pub mod adapter;
pub mod agent;
pub mod coord_client;
pub mod engine;
pub mod filter;
pub mod notice;
pub mod path;
pub mod peer_sync;
pub mod relay_client;
pub mod routing;
pub mod test_config;
pub mod transport;

#[cfg(windows)]
mod windows_tunnel;

use std::sync::{Arc, Mutex};
use std::time::Duration;

pub use adapter::TunnelError;
pub use agent::{Agent, AgentEvent, AgentSettings, Identity, KnownPeer};
pub use coord_client::{CoordClient, CoordError, Secret};
pub use engine::Engine;
pub use notice::{Notice, Notify};
pub use path::PathKind;
pub use relay_client::{RelayClient, RelayEvent, RelayInbound};
pub use test_config::TestConfig;
pub use transport::Transport;

/// Status lines of the static test tunnel, every 10 s.
const TUNNEL_STATUS_EVERY: Duration = Duration::from_secs(10);
/// Status of the agent's peers, every 30 s.
const AGENT_STATUS_EVERY: Duration = Duration::from_secs(30);

/// Creates the virtual adapter and runs the tunnels of a static test
/// `config` until the process is stopped, printing what happens (English).
/// Windows only; needs admin and `wintun.dll` next to the exe. Returns
/// only on an error.
pub fn run_tunnel(config: &TestConfig) -> Result<(), TunnelError> {
    let notify: Notify = Arc::new(|notice: Notice| {
        let text = notice.to_string();
        if !text.is_empty() {
            println!("{text}");
        }
    });
    let engine = Arc::new(Mutex::new(Engine::new(config)));
    run(
        engine,
        config.listen_port,
        TUNNEL_STATUS_EVERY,
        notify,
        None,
    )
}

/// Creates the virtual adapter and runs the `agent`: tunnels to the peers
/// the coordinator lists, kept in sync every few seconds. Everything worth
/// telling goes to `notify`. Windows only; needs admin and `wintun.dll`
/// next to the exe. Returns only on an error.
pub fn run_agent(agent: Agent, notify: Notify) -> Result<(), TunnelError> {
    let engine = agent.engine();
    let port = agent.settings().wireguard_port;
    run(engine, port, AGENT_STATUS_EVERY, notify, Some(agent))
}

fn run(
    engine: Arc<Mutex<Engine>>,
    port: u16,
    status_every: Duration,
    notify: Notify,
    agent: Option<Agent>,
) -> Result<(), TunnelError> {
    #[cfg(windows)]
    {
        windows_tunnel::run(engine, port, status_every, notify, agent)
    }
    #[cfg(not(windows))]
    {
        let _ = (engine, port, status_every, notify, agent);
        Err(TunnelError::NotWindows)
    }
}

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
