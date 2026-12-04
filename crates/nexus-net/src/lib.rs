//! Arcadia Nexus networking: WireGuard tunnels (boringtun) over a wintun
//! virtual adapter, with peers from the coordinator (agent loop, P1-04) or
//! from a static test config (P1-03). See docs/ONBOARDING.md.
//!
//! Pure modules (tested everywhere): [`test_config`], [`routing`],
//! [`engine`], [`peer_sync`], [`adapter`], [`notice`], and the decisions in
//! [`agent`] and [`coord_client`]. I/O: [`coord_client::CoordClient`]
//! (HTTPS to the coordinator), [`agent::Agent`] (the sync loop),
//! [`run_tunnel`] and [`run_agent`] (Windows adapter and UDP socket).
//! Keys are `nexus_core::identity` keys.

pub mod adapter;
pub mod agent;
pub mod coord_client;
pub mod engine;
pub mod notice;
pub mod peer_sync;
pub mod routing;
pub mod test_config;

#[cfg(windows)]
mod windows_tunnel;

use std::sync::{Arc, Mutex};
use std::time::Duration;

pub use adapter::TunnelError;
pub use agent::{Agent, AgentEvent, AgentSettings, Identity, KnownPeer};
pub use coord_client::{CoordClient, CoordError, Secret};
pub use engine::Engine;
pub use notice::{Notice, Notify};
pub use test_config::TestConfig;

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
