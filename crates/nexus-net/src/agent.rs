//! The agent loop: keeps this device's WireGuard peers in step with the
//! coordinator. Every `sync_interval_secs` it fetches the peers it may
//! see, applies the difference to the running [`Engine`] and reports its
//! own endpoint. Every coordinator peer may also be reached through the
//! coordinator's relay ([`crate::path`] decides per peer, the
//! [`Agent::relay_client`] carries the datagrams); each sync records the
//! current path of every peer in [`KnownPeer::path`] for `status`.
//!
//! The decisions are pure functions with unit tests ([`desired_peers`],
//! [`endpoint_from_advertised`], [`endpoint_from_whoami`],
//! [`retry_delay`], [`with_paths`]); [`Agent`] is the thin I/O around
//! them. Each sync also hands the guest port filter its rules
//! ([`Policy::from_peers`]); before the first one the cached peers get
//! the rules of the last sync from their stored role and reach
//! ([`cached_policy`]), and a peer cached without them is closed.
//! When the coordinator cannot be reached, the tunnels keep running with
//! the last known peers and the agent retries with a growing delay.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, ToSocketAddrs};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use nexus_core::config::Config;
use nexus_core::device::{DeviceId, Role};
use nexus_core::identity::{PrivateKey, PublicKey};
use nexus_core::proto;
use serde::{Deserialize, Serialize};

use crate::coord_client::{split_host_port, CoordClient, CoordError, Secret};
use crate::engine::{Engine, Output, PeerSpec, PeerStatus};
use crate::filter::Policy;
use crate::path::PathKind;
use crate::peer_sync::{diff, PeerChange};
use crate::relay_client::{RelayClient, RelayInbound};

/// Keepalive for every coordinator peer: keeps NAT mappings open and
/// brings tunnels up without waiting for traffic.
pub const KEEPALIVE_SECS: u16 = 25;
/// Longest wait between two attempts while the coordinator fails.
pub const MAX_RETRY_DELAY: Duration = Duration::from_secs(300);

/// What the agent needs from the config file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AgentSettings {
    /// Coordinator `host:port`.
    pub coordinator: String,
    /// SHA-256 fingerprint of the coordinator's certificate.
    pub fingerprint: String,
    /// Local WireGuard UDP port.
    pub wireguard_port: u16,
    /// `host:port` to report instead of what the coordinator sees.
    pub advertised_endpoint: Option<String>,
    pub sync_interval: Duration,
}

impl AgentSettings {
    pub fn from_config(config: &Config) -> Self {
        let advertised = config.advertised_endpoint.trim();
        AgentSettings {
            coordinator: config.coordinator.trim().to_string(),
            fingerprint: config.coordinator_fingerprint.trim().to_string(),
            wireguard_port: config.wireguard_port,
            advertised_endpoint: (!advertised.is_empty()).then(|| advertised.to_string()),
            sync_interval: Duration::from_secs(u64::from(config.sync_interval_secs.max(1))),
        }
    }
}

/// This device as registered with the coordinator. Stays on the device;
/// `Debug` hides the private key and the secret.
#[derive(Debug, Clone)]
pub struct Identity {
    pub device_id: DeviceId,
    pub virtual_ip: Ipv4Addr,
    pub private_key: PrivateKey,
    pub secret: Secret,
}

/// A peer as last heard from the coordinator: public data only, safe to
/// cache on disk and show in `status`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KnownPeer {
    pub device_id: DeviceId,
    pub name: String,
    pub public_key: PublicKey,
    pub virtual_ip: Ipv4Addr,
    pub endpoint: Option<SocketAddr>,
    /// How the tunnel reached the peer at the last sync (direct or
    /// relay); `None` before the first one. Not from the coordinator.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<PathKind>,
    /// The peer's role as the coordinator last said (owner, or guest with
    /// its ports per owner device), so a restart can filter the cached
    /// peer before the first sync ([`cached_policy`]). `None` in
    /// `peers.json` files written before P3-05: that peer stays closed
    /// until the first sync.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<Role>,
    /// What this device may reach on the peer, as the coordinator last
    /// said. `None` like `role`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reach: Option<proto::Reach>,
}

impl KnownPeer {
    /// The peer for the engine: keepalive on, and the relay allowed.
    pub fn spec(&self) -> PeerSpec {
        PeerSpec {
            public_key: self.public_key,
            address: self.virtual_ip,
            endpoint: self.endpoint,
            persistent_keepalive: Some(KEEPALIVE_SECS),
            device_id: Some(self.device_id),
        }
    }
}

/// The coordinator's peer list, checked and ready for [`diff`].
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Desired {
    pub peers: Vec<KnownPeer>,
    /// Entries left out: bad key or address, this device itself, repeats.
    pub skipped: usize,
}

impl Desired {
    pub fn specs(&self) -> Vec<PeerSpec> {
        self.peers.iter().map(KnownPeer::spec).collect()
    }
}

/// An endpoint the WireGuard socket (IPv4) can send to: IPv4 (or
/// IPv4-mapped IPv6), not unspecified, multicast or broadcast, port not 0.
pub fn usable_endpoint(addr: SocketAddr) -> Option<SocketAddr> {
    let ip = match addr.ip() {
        IpAddr::V4(ip) => ip,
        IpAddr::V6(ip) => ip.to_ipv4_mapped()?,
    };
    let bad = ip.is_unspecified() || ip.is_multicast() || ip.is_broadcast() || addr.port() == 0;
    (!bad).then(|| SocketAddr::new(IpAddr::V4(ip), addr.port()))
}

/// Turns the coordinator's peer list into peers for the engine: keys must
/// be valid, virtual IPs in the Nexus range, this device and repeated keys
/// or addresses are left out (the first one wins); endpoints the IPv4
/// socket cannot use count as unknown.
pub fn desired_peers(own_key: &PublicKey, own_ip: Ipv4Addr, peers: &[proto::Peer]) -> Desired {
    let mut desired = Desired::default();
    let mut keys = HashSet::new();
    let mut addresses = HashSet::new();
    for entry in peers {
        let p = &entry.device;
        let ok = p.public_key != *own_key
            && p.public_key.to_bytes() != [0; 32]
            && p.virtual_ip != own_ip
            && nexus_core::vip::is_device_ip(p.virtual_ip)
            && !keys.contains(&p.public_key)
            && !addresses.contains(&p.virtual_ip);
        if !ok {
            desired.skipped += 1;
            continue;
        }
        keys.insert(p.public_key);
        addresses.insert(p.virtual_ip);
        desired.peers.push(KnownPeer {
            device_id: p.device_id,
            name: p.name.clone(),
            public_key: p.public_key,
            virtual_ip: p.virtual_ip,
            endpoint: p.endpoint.and_then(usable_endpoint),
            path: None,
            role: Some(p.role.clone()),
            reach: Some(entry.reach.clone()),
        });
    }
    desired
}

/// The guest port filter rules for the cached peers (`peers.json`), used
/// from the start until the first sync replaces them: the same rules
/// [`Policy::from_peers`] makes from a coordinator answer, from each
/// peer's stored `role` and `reach`. A peer without them (a file written
/// before P3-05) gets no rule, so it stays closed (only answers to flows
/// this device opened) until the first sync. This device's own role is
/// not stored: the coordinator tells only owner devices `all`, so a peer
/// with `all` counts as seen by an owner and any `ports` as seen by a
/// guest; a guest told `all` falls back to nothing (fail closed).
pub fn cached_policy(me: DeviceId, cached: &[KnownPeer]) -> Policy {
    let peers: Vec<proto::Peer> = cached
        .iter()
        .filter_map(|p| {
            Some(proto::Peer {
                device: proto::DeviceRecord {
                    device_id: p.device_id,
                    name: p.name.clone(),
                    public_key: p.public_key,
                    virtual_ip: p.virtual_ip,
                    role: p.role.clone()?,
                    endpoint: p.endpoint,
                    endpoint_updated: None,
                },
                reach: p.reach.clone()?,
            })
        })
        .collect();
    let seen_as_guest = peers
        .iter()
        .any(|p| matches!(p.reach, proto::Reach::Ports { .. }));
    let my_role = if seen_as_guest {
        Role::default()
    } else {
        Role::Owner
    };
    Policy::from_peers(me, &my_role, &peers)
}

/// The evidence that this device's UDP port answers from the internet, to
/// report with the endpoint: a known peer with a live direct session from
/// an outside address ([`proto::server::pick_evidence`]). The coordinator
/// keeps it only from the device on its own host.
pub fn outside_evidence(
    known: &[KnownPeer],
    status: &[PeerStatus],
) -> Option<proto::server::DirectEvidence> {
    let ids: HashMap<PublicKey, DeviceId> =
        known.iter().map(|p| (p.public_key, p.device_id)).collect();
    proto::server::pick_evidence(status.iter().filter_map(|s| {
        Some(proto::server::Candidate {
            peer: *ids.get(&s.public_key)?,
            endpoint: s.endpoint,
            direct: s.path == PathKind::Direct,
            handshake_age_secs: s.last_handshake.map(|d| d.as_secs()),
        })
    }))
}

/// Copies each peer's current path from the engine's status (by key).
pub fn with_paths(peers: &mut [KnownPeer], status: &[PeerStatus]) {
    let paths: HashMap<PublicKey, PathKind> =
        status.iter().map(|s| (s.public_key, s.path)).collect();
    for p in peers {
        p.path = paths.get(&p.public_key).copied();
    }
}

/// Why this device has no endpoint to report.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NoEndpoint {
    /// `advertised_endpoint` is not `host:port`.
    BadAdvertised(String),
    /// `advertised_endpoint` did not resolve to an IPv4 address.
    Unresolvable { advertised: String, error: String },
    /// The coordinator sees this device as a loopback address: it runs on
    /// this machine, so `advertised_endpoint` must be set.
    Loopback(IpAddr),
    /// The coordinator sees an address the IPv4 tunnel cannot use.
    NotIpv4(IpAddr),
}

impl fmt::Display for NoEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NoEndpoint::BadAdvertised(text) => {
                write!(f, "advertised_endpoint \"{text}\" is not host:port")
            }
            NoEndpoint::Unresolvable { advertised, error } => {
                write!(
                    f,
                    "cannot resolve advertised_endpoint {advertised}: {error}"
                )
            }
            NoEndpoint::Loopback(ip) => write!(
                f,
                "the coordinator sees this device as {ip}; set advertised_endpoint"
            ),
            NoEndpoint::NotIpv4(ip) => write!(f, "{ip} is not usable by the IPv4 tunnel"),
        }
    }
}

/// The endpoint to report from `advertised_endpoint` and what it resolved
/// to: the first usable IPv4 address with the advertised port. A loopback
/// address is accepted here, since someone set it on purpose.
pub fn endpoint_from_advertised(
    advertised: &str,
    resolved: &[SocketAddr],
) -> Result<SocketAddr, NoEndpoint> {
    resolved
        .iter()
        .find_map(|a| usable_endpoint(*a))
        .ok_or_else(|| NoEndpoint::Unresolvable {
            advertised: advertised.to_string(),
            error: "no IPv4 address".to_string(),
        })
}

/// The endpoint to report from the address the coordinator sees (the
/// public IP of this device's network) and the local WireGuard port. The
/// port behind a NAT may differ; the peer then learns the real one from
/// our first packets.
pub fn endpoint_from_whoami(
    seen: SocketAddr,
    wireguard_port: u16,
) -> Result<SocketAddr, NoEndpoint> {
    let ip = match seen.ip() {
        IpAddr::V4(ip) => ip,
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(ip) => ip,
            None if v6.is_loopback() => return Err(NoEndpoint::Loopback(seen.ip())),
            None => return Err(NoEndpoint::NotIpv4(seen.ip())),
        },
    };
    if ip.is_loopback() {
        return Err(NoEndpoint::Loopback(IpAddr::V4(ip)));
    }
    usable_endpoint(SocketAddr::new(IpAddr::V4(ip), wireguard_port))
        .ok_or(NoEndpoint::NotIpv4(IpAddr::V4(ip)))
}

/// Wait before the next sync after `failures` failed attempts in a row:
/// the normal interval, then doubling from it, at most
/// [`MAX_RETRY_DELAY`] (or the interval, if that is longer).
pub fn retry_delay(interval: Duration, failures: u32) -> Duration {
    if failures <= 1 {
        return interval;
    }
    let factor = 1u32 << (failures - 1).min(16);
    interval
        .checked_mul(factor)
        .unwrap_or(MAX_RETRY_DELAY)
        .min(MAX_RETRY_DELAY.max(interval))
}

/// What happened during a sync, for the console and the status file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AgentEvent {
    PeerAdded {
        name: String,
        address: Ipv4Addr,
        endpoint: Option<SocketAddr>,
    },
    PeerRemoved {
        name: String,
        address: Ipv4Addr,
    },
    PeerEndpoint {
        name: String,
        address: Ipv4Addr,
        endpoint: SocketAddr,
    },
    /// Entries of the coordinator's list that were left out.
    PeersSkipped(usize),
    /// A successful sync; the current peers (for the status file).
    PeersSynced(Vec<KnownPeer>),
    /// The endpoint reported to the coordinator (when it changes).
    EndpointReported(SocketAddr),
    /// No endpoint to report (when the reason changes).
    NoEndpoint(NoEndpoint),
    /// The coordinator failed; the tunnels keep running.
    SyncFailed {
        error: CoordError,
        retry_in: Duration,
    },
    /// The coordinator answers again after failures.
    CoordinatorBack,
    /// The coordinator host's DuckDNS name, public IP and outside port
    /// checks (owner devices, at every sync; older coordinators and
    /// guests never send it).
    Server(proto::server::ServerStatus),
}

/// The changes as events with peer names (from the new list, or the old
/// one for removed peers).
pub fn change_events(
    changes: &[PeerChange],
    old: &[KnownPeer],
    new: &[KnownPeer],
) -> Vec<AgentEvent> {
    let names: HashMap<PublicKey, &str> = old
        .iter()
        .chain(new.iter())
        .map(|p| (p.public_key, p.name.as_str()))
        .collect();
    let address_of: HashMap<PublicKey, Ipv4Addr> =
        new.iter().map(|p| (p.public_key, p.virtual_ip)).collect();
    let name = |k: &PublicKey| names.get(k).copied().unwrap_or("?").to_string();
    changes
        .iter()
        .map(|c| match c {
            PeerChange::Add(spec) => AgentEvent::PeerAdded {
                name: name(&spec.public_key),
                address: spec.address,
                endpoint: spec.endpoint,
            },
            PeerChange::Remove {
                public_key,
                address,
            } => AgentEvent::PeerRemoved {
                name: name(public_key),
                address: *address,
            },
            PeerChange::SetEndpoint {
                public_key,
                endpoint,
            } => AgentEvent::PeerEndpoint {
                name: name(public_key),
                address: address_of
                    .get(public_key)
                    .copied()
                    .unwrap_or(Ipv4Addr::UNSPECIFIED),
                endpoint: *endpoint,
            },
        })
        .collect()
}

/// Redeems an invite: registers this device's public key and name.
pub fn join(
    client: &CoordClient,
    invite: &Secret,
    public_key: &PublicKey,
    name: &str,
) -> Result<crate::coord_client::Registration, CoordError> {
    client.register(invite, public_key, name)
}

/// One device's agent: the coordinator client, the engine and the state
/// between syncs.
pub struct Agent {
    client: CoordClient,
    identity: Identity,
    settings: AgentSettings,
    engine: Arc<Mutex<Engine>>,
    known: Vec<KnownPeer>,
    last_endpoint: Option<Result<SocketAddr, NoEndpoint>>,
    failures: u32,
}

impl Agent {
    /// An agent whose engine starts with the `cached` peers (from the last
    /// run), so tunnels come up even if the coordinator is down.
    pub fn new(
        settings: AgentSettings,
        identity: Identity,
        cached: Vec<KnownPeer>,
    ) -> Result<Agent, CoordError> {
        let client = CoordClient::new(&settings.coordinator, &settings.fingerprint)?;
        let mut engine = Engine::empty(&identity.private_key, identity.virtual_ip);
        let own_key = identity.private_key.public_key();
        let cached: Vec<KnownPeer> = cached
            .into_iter()
            .filter(|p| p.public_key != own_key && p.virtual_ip != identity.virtual_ip)
            .collect();
        // Until the first sync, each cached peer gets the rules of the last
        // one (its stored role and reach); a peer cached without them may
        // only answer flows this device opened (fail closed, CLAUDE.md
        // rule 3). Set before the peers, so none runs without its rule.
        engine.set_policy(cached_policy(identity.device_id, &cached));
        let specs: Vec<PeerSpec> = cached.iter().map(KnownPeer::spec).collect();
        // No socket yet: the handshakes start with `Engine::start`.
        let _ = engine.apply_changes(&diff(&[], &specs));
        Ok(Agent {
            client,
            identity,
            settings,
            engine: Arc::new(Mutex::new(engine)),
            known: cached,
            last_endpoint: None,
            failures: 0,
        })
    }

    /// The engine, shared with the data path.
    pub fn engine(&self) -> Arc<Mutex<Engine>> {
        self.engine.clone()
    }

    pub fn settings(&self) -> &AgentSettings {
        &self.settings
    }

    /// A relay client for this device (same coordinator, pinned
    /// certificate and secret) and the receiver of what comes back
    /// through it. It connects only when the first datagram needs it.
    pub fn relay_client(&self) -> (RelayClient, std::sync::mpsc::Receiver<RelayInbound>) {
        RelayClient::new(self.client.clone(), self.identity.secret.clone())
    }

    /// The peers as last heard from the coordinator (or the cache).
    pub fn known_peers(&self) -> &[KnownPeer] {
        &self.known
    }

    /// One sync: fetch peers, apply the changes, report the endpoint.
    /// Returns what the engine wants sent (handshakes with new peers), the
    /// events, and whether the coordinator answered.
    pub fn sync_once(&mut self) -> (Output, Vec<AgentEvent>, Result<(), CoordError>) {
        let mut events = Vec::new();
        let answer = match self.client.peers(&self.identity.secret) {
            Ok(answer) => answer,
            Err(e) => return (Output::default(), events, Err(e)),
        };
        let (output, evidence) = self.apply_answer(&answer, &mut events);
        let result = self.report_endpoint(&mut events, evidence);
        if result.is_ok() {
            events.push(AgentEvent::PeersSynced(self.known.clone()));
            // The status band of an owner's window; a failure here never
            // fails the sync.
            if answer.me.role == nexus_core::device::Role::Owner {
                if let Ok(Some(server)) = self.client.server(&self.identity.secret) {
                    events.push(AgentEvent::Server(server));
                }
            }
        }
        (output, events, result)
    }

    /// Applies a peers list without asking the coordinator: the peers
    /// (difference to the running engine) and the guest port filter
    /// rules. [`Agent::sync_once`] does the same with the list it fetched;
    /// tests use this to change permissions without a coordinator call.
    pub fn apply_peers(&mut self, answer: &proto::PeersResponse) -> (Output, Vec<AgentEvent>) {
        let mut events = Vec::new();
        let (output, _) = self.apply_answer(answer, &mut events);
        (output, events)
    }

    /// The peers and filter rules of `answer`, applied to the engine
    /// under one lock, so a new peer never runs without its rule. Returns
    /// the engine's output and the outside evidence to report.
    fn apply_answer(
        &mut self,
        answer: &proto::PeersResponse,
        events: &mut Vec<AgentEvent>,
    ) -> (Output, Option<proto::server::DirectEvidence>) {
        let own_key = self.identity.private_key.public_key();
        let mut desired = desired_peers(&own_key, self.identity.virtual_ip, &answer.peers);
        let policy = Policy::from_peers(answer.me.device_id, &answer.me.role, &answer.peers);
        let (output, evidence) = {
            let mut engine = lock(&self.engine);
            engine.set_policy(policy);
            let changes = diff(&engine.announced_peers(), &desired.specs());
            events.extend(change_events(&changes, &self.known, &desired.peers));
            let output = engine.apply_changes(&changes);
            let status = engine.status();
            with_paths(&mut desired.peers, &status);
            (output, outside_evidence(&desired.peers, &status))
        };
        if desired.skipped > 0 {
            events.push(AgentEvent::PeersSkipped(desired.skipped));
        }
        self.known = desired.peers;
        (output, evidence)
    }

    /// Picks and reports this device's endpoint (with `evidence` of a
    /// direct session from outside, if any). Only coordinator errors fail
    /// the sync; a missing endpoint is an event.
    fn report_endpoint(
        &mut self,
        events: &mut Vec<AgentEvent>,
        evidence: Option<proto::server::DirectEvidence>,
    ) -> Result<(), CoordError> {
        let choice = match &self.settings.advertised_endpoint {
            Some(text) => resolve_advertised(text),
            None => {
                let seen = self.client.whoami(&self.identity.secret)?.address;
                endpoint_from_whoami(seen, self.settings.wireguard_port)
            }
        };
        if let Ok(endpoint) = &choice {
            self.client
                .set_endpoint(&self.identity.secret, *endpoint, evidence)?;
        }
        if self.last_endpoint.as_ref() != Some(&choice) {
            events.push(match &choice {
                Ok(endpoint) => AgentEvent::EndpointReported(*endpoint),
                Err(why) => AgentEvent::NoEndpoint(why.clone()),
            });
            self.last_endpoint = Some(choice);
        }
        Ok(())
    }

    /// [`Agent::sync_once`] plus the retry bookkeeping: returns the output,
    /// the events and how long to wait before the next step.
    pub fn step(&mut self) -> (Output, Vec<AgentEvent>, Duration) {
        let (output, mut events, result) = self.sync_once();
        match result {
            Ok(()) => {
                if self.failures > 0 {
                    events.insert(0, AgentEvent::CoordinatorBack);
                }
                self.failures = 0;
            }
            Err(error) => {
                self.failures = self.failures.saturating_add(1);
                events.push(AgentEvent::SyncFailed {
                    error,
                    retry_in: retry_delay(self.settings.sync_interval, self.failures),
                });
            }
        }
        let wait = retry_delay(self.settings.sync_interval, self.failures);
        (output, events, wait)
    }

    /// Runs [`Agent::step`] until `stop` is set: `transmit` sends what the
    /// engine produced, `notify` gets every event.
    pub fn run(
        mut self,
        mut transmit: impl FnMut(Output),
        mut notify: impl FnMut(AgentEvent),
        stop: &AtomicBool,
    ) {
        while !stop.load(Ordering::Relaxed) {
            let (output, events, wait) = self.step();
            transmit(output);
            for event in events {
                notify(event);
            }
            let until = Instant::now() + wait;
            while !stop.load(Ordering::Relaxed) && Instant::now() < until {
                std::thread::sleep(Duration::from_millis(100).min(wait));
            }
        }
    }
}

/// Resolves `advertised_endpoint` (DNS) to the endpoint to report.
fn resolve_advertised(text: &str) -> Result<SocketAddr, NoEndpoint> {
    let (host, port) =
        split_host_port(text).ok_or_else(|| NoEndpoint::BadAdvertised(text.to_string()))?;
    let resolved: Vec<SocketAddr> = (host.as_str(), port)
        .to_socket_addrs()
        .map_err(|e| NoEndpoint::Unresolvable {
            advertised: text.to_string(),
            error: e.to_string(),
        })?
        .collect();
    endpoint_from_advertised(text, &resolved)
}

fn lock(engine: &Mutex<Engine>) -> MutexGuard<'_, Engine> {
    engine
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::filter::{PeerRule, Ports};

    fn key(n: u8) -> PublicKey {
        PrivateKey::from_bytes([n; 32]).public_key()
    }

    fn api(n: u8, endpoint: Option<&str>) -> proto::Peer {
        proto::Peer {
            device: proto::DeviceRecord {
                device_id: DeviceId(u64::from(n)),
                name: format!("Device {n}"),
                public_key: key(n),
                virtual_ip: Ipv4Addr::new(100, 64, 0, n),
                role: nexus_core::device::Role::Owner,
                endpoint: endpoint.map(|e| e.parse().unwrap()),
                endpoint_updated: None,
            },
            reach: proto::Reach::All,
        }
    }

    const ME: Ipv4Addr = Ipv4Addr::new(100, 64, 0, 1);

    #[test]
    fn desired_peers_checks_the_coordinators_list() {
        let mut zero_key = api(5, None);
        zero_key.device.public_key = PublicKey::from_bytes([0; 32]);
        let mut outside = api(6, None);
        outside.device.virtual_ip = Ipv4Addr::new(192, 168, 1, 6);
        let mut same_ip = api(7, None);
        same_ip.device.virtual_ip = Ipv4Addr::new(100, 64, 0, 2);
        let list = vec![
            api(1, Some("203.0.113.1:41641")), // this device
            api(2, Some("203.0.113.2:41641")),
            api(2, Some("203.0.113.9:41641")), // repeated key
            same_ip,
            api(3, Some("0.0.0.0:41641")),
            api(4, Some("[2001:db8::4]:41641")),
            zero_key,
            outside,
        ];
        let d = desired_peers(&key(1), ME, &list);
        assert_eq!(d.skipped, 5);
        assert_eq!(d.peers.len(), 3);
        assert_eq!(d.peers[0].name, "Device 2");
        assert_eq!(d.peers[0].public_key, key(2));
        assert_eq!(
            d.peers[0].endpoint,
            Some("203.0.113.2:41641".parse().unwrap())
        );
        assert_eq!(d.peers[1].endpoint, None, "unusable endpoint = unknown");
        assert_eq!(d.peers[2].endpoint, None, "IPv6 endpoint = unknown");
        assert!(d
            .specs()
            .iter()
            .all(|s| s.persistent_keepalive == Some(KEEPALIVE_SECS)));
    }

    #[test]
    fn usable_endpoints_are_ipv4() {
        let ok: SocketAddr = "203.0.113.2:41641".parse().unwrap();
        assert_eq!(usable_endpoint(ok), Some(ok));
        assert_eq!(
            usable_endpoint("[::ffff:203.0.113.2]:41641".parse().unwrap()),
            Some(ok)
        );
        for bad in [
            "0.0.0.0:41641",
            "203.0.113.2:0",
            "224.0.0.1:41641",
            "255.255.255.255:41641",
            "[2001:db8::1]:41641",
        ] {
            assert_eq!(usable_endpoint(bad.parse().unwrap()), None, "{bad}");
        }
    }

    #[test]
    fn whoami_endpoint_uses_the_public_ip_and_our_port() {
        let seen: SocketAddr = "203.0.113.50:53122".parse().unwrap();
        assert_eq!(
            endpoint_from_whoami(seen, 41641),
            Ok("203.0.113.50:41641".parse().unwrap())
        );
        let mapped: SocketAddr = "[::ffff:203.0.113.50]:1".parse().unwrap();
        assert_eq!(
            endpoint_from_whoami(mapped, 41641),
            Ok("203.0.113.50:41641".parse().unwrap())
        );
        // The PC that hosts the coordinator is seen as localhost.
        assert_eq!(
            endpoint_from_whoami("127.0.0.1:5000".parse().unwrap(), 41641),
            Err(NoEndpoint::Loopback("127.0.0.1".parse().unwrap()))
        );
        assert_eq!(
            endpoint_from_whoami("[::1]:5000".parse().unwrap(), 41641),
            Err(NoEndpoint::Loopback("::1".parse().unwrap()))
        );
        assert!(matches!(
            endpoint_from_whoami("[2001:db8::5]:5000".parse().unwrap(), 41641),
            Err(NoEndpoint::NotIpv4(_))
        ));
        assert!(NoEndpoint::Loopback("127.0.0.1".parse().unwrap())
            .to_string()
            .contains("advertised_endpoint"));
    }

    #[test]
    fn advertised_endpoint_wins_and_must_resolve_to_ipv4() {
        let v6: SocketAddr = "[2001:db8::1]:41641".parse().unwrap();
        let v4: SocketAddr = "203.0.113.7:41641".parse().unwrap();
        assert_eq!(
            endpoint_from_advertised("example.duckdns.org:41641", &[v6, v4]),
            Ok(v4)
        );
        let local: SocketAddr = "127.0.0.1:41641".parse().unwrap();
        assert_eq!(
            endpoint_from_advertised("localhost:41641", &[local]),
            Ok(local)
        );
        assert!(matches!(
            endpoint_from_advertised("example.duckdns.org:41641", &[v6]),
            Err(NoEndpoint::Unresolvable { .. })
        ));
        assert_eq!(
            resolve_advertised("no-port"),
            Err(NoEndpoint::BadAdvertised("no-port".into()))
        );
        assert_eq!(resolve_advertised("127.0.0.1:41641"), Ok(local));
    }

    #[test]
    fn retry_delay_backs_off_and_is_capped() {
        let i = Duration::from_secs(15);
        assert_eq!(retry_delay(i, 0), i);
        assert_eq!(retry_delay(i, 1), i);
        assert_eq!(retry_delay(i, 2), Duration::from_secs(30));
        assert_eq!(retry_delay(i, 3), Duration::from_secs(60));
        assert_eq!(retry_delay(i, 5), Duration::from_secs(240));
        assert_eq!(retry_delay(i, 6), MAX_RETRY_DELAY);
        assert_eq!(retry_delay(i, u32::MAX), MAX_RETRY_DELAY);
        // A long interval is never shortened.
        let long = Duration::from_secs(600);
        assert_eq!(retry_delay(long, 4), long);
    }

    #[test]
    fn settings_come_from_the_config() {
        let mut config = Config {
            coordinator: " example.duckdns.org:8443 ".into(),
            coordinator_fingerprint: "AB".into(),
            sync_interval_secs: 0,
            ..Config::default()
        };
        let s = AgentSettings::from_config(&config);
        assert_eq!(s.coordinator, "example.duckdns.org:8443");
        assert_eq!(s.advertised_endpoint, None);
        assert_eq!(s.sync_interval, Duration::from_secs(1));
        assert_eq!(s.wireguard_port, 41641);
        config.advertised_endpoint = "example.duckdns.org:41641".into();
        config.sync_interval_secs = 15;
        let s = AgentSettings::from_config(&config);
        assert_eq!(
            s.advertised_endpoint.as_deref(),
            Some("example.duckdns.org:41641")
        );
        assert_eq!(s.sync_interval, Duration::from_secs(15));
    }

    #[test]
    fn change_events_carry_names() {
        let old = desired_peers(&key(1), ME, &[api(2, None)]).peers;
        let new = desired_peers(
            &key(1),
            ME,
            &[api(3, None), api(4, Some("203.0.113.4:41641"))],
        )
        .peers;
        let mut with_ep = new.clone();
        with_ep[0].endpoint = Some("203.0.113.3:41641".parse().unwrap());
        let changes = vec![
            PeerChange::Remove {
                public_key: key(2),
                address: Ipv4Addr::new(100, 64, 0, 2),
            },
            PeerChange::Add(new[1].spec()),
            PeerChange::SetEndpoint {
                public_key: key(3),
                endpoint: "203.0.113.3:41641".parse().unwrap(),
            },
        ];
        assert_eq!(
            change_events(&changes, &old, &new),
            vec![
                AgentEvent::PeerRemoved {
                    name: "Device 2".into(),
                    address: Ipv4Addr::new(100, 64, 0, 2)
                },
                AgentEvent::PeerAdded {
                    name: "Device 4".into(),
                    address: Ipv4Addr::new(100, 64, 0, 4),
                    endpoint: Some("203.0.113.4:41641".parse().unwrap())
                },
                AgentEvent::PeerEndpoint {
                    name: "Device 3".into(),
                    address: Ipv4Addr::new(100, 64, 0, 3),
                    endpoint: "203.0.113.3:41641".parse().unwrap()
                },
            ]
        );
    }

    #[test]
    fn known_peers_round_trip_through_json_without_secrets() {
        let peers = desired_peers(&key(1), ME, &[api(2, Some("203.0.113.2:41641"))]).peers;
        let json = serde_json::to_string(&peers).unwrap();
        assert!(json.contains(&key(2).to_base64()));
        let back: Vec<KnownPeer> = serde_json::from_str(&json).unwrap();
        assert_eq!(back, peers);
        // No path yet: not written, so files of older versions still match.
        assert!(!json.contains("path"));
    }

    #[test]
    fn known_peers_carry_the_engines_path() {
        let mut peers = desired_peers(
            &key(1),
            ME,
            &[api(2, Some("203.0.113.2:41641")), api(3, None)],
        )
        .peers;
        assert_eq!(peers[0].spec().device_id, Some(DeviceId(2)));
        let status = |n: u8, path| PeerStatus {
            public_key: key(n),
            address: Ipv4Addr::new(100, 64, 0, n),
            endpoint: None,
            last_handshake: None,
            tx_bytes: 0,
            rx_bytes: 0,
            path,
        };
        with_paths(&mut peers, &[status(3, PathKind::Relay)]);
        assert_eq!(peers[0].path, None, "not in the engine");
        assert_eq!(peers[1].path, Some(PathKind::Relay));
        let json = serde_json::to_value(&peers[1]).unwrap();
        assert_eq!(json["path"], "relay");
        let back: KnownPeer = serde_json::from_value(json).unwrap();
        assert_eq!(back.path, Some(PathKind::Relay));
    }

    #[test]
    fn outside_evidence_from_the_engine_status() {
        let peers = desired_peers(&key(1), ME, &[api(2, None), api(3, None), api(4, None)]).peers;
        let status = |n: u8, endpoint: &str, ago: Option<u64>, path| PeerStatus {
            public_key: key(n),
            address: Ipv4Addr::new(100, 64, 0, n),
            endpoint: Some(endpoint.parse().unwrap()),
            last_handshake: ago.map(Duration::from_secs),
            tx_bytes: 0,
            rx_bytes: 0,
            path,
        };
        // The laptop on a hotspot (direct, 20 s ago), the phone on the LAN,
        // a third device through the relay: the laptop is the evidence.
        let engine = [
            status(2, "198.51.100.9:50000", Some(20), PathKind::Direct),
            status(3, "192.168.1.30:41641", Some(5), PathKind::Direct),
            status(4, "203.0.113.4:41641", Some(5), PathKind::Relay),
        ];
        let ev = outside_evidence(&peers, &engine).unwrap();
        assert_eq!(ev.peer, DeviceId(2));
        assert_eq!(ev.address, "198.51.100.9:50000".parse().unwrap());
        assert_eq!(ev.handshake_age_secs, 20);
        // No live direct session from outside: nothing to report.
        assert_eq!(outside_evidence(&peers, &engine[1..]), None);
        let stale = [status(2, "198.51.100.9:50000", Some(600), PathKind::Direct)];
        assert_eq!(outside_evidence(&peers, &stale), None);
        // A key the coordinator does not list is ignored.
        let stranger = [status(9, "198.51.100.9:50000", Some(1), PathKind::Direct)];
        assert_eq!(outside_evidence(&peers, &stranger), None);
    }

    #[test]
    fn identity_debug_hides_secrets() {
        let private_key = PrivateKey::generate();
        let id = Identity {
            device_id: DeviceId(1),
            virtual_ip: ME,
            private_key: private_key.clone(),
            secret: Secret::new("top-secret-token"),
        };
        let shown = format!("{id:?}");
        assert!(!shown.contains("top-secret-token"));
        assert!(!shown.contains(&private_key.to_base64()));
    }

    /// An agent for device `me` (key and IP `n`) whose coordinator is
    /// unreachable (port 9 on localhost), so nothing can sync.
    fn offline_agent(n: u8, cached: Vec<KnownPeer>) -> Agent {
        let settings = AgentSettings {
            coordinator: "127.0.0.1:9".into(),
            fingerprint: "ab".repeat(32),
            wireguard_port: 41641,
            advertised_endpoint: None,
            sync_interval: Duration::from_secs(15),
        };
        let identity = Identity {
            device_id: DeviceId(u64::from(n)),
            virtual_ip: Ipv4Addr::new(100, 64, 0, n),
            private_key: PrivateKey::from_bytes([n; 32]),
            secret: Secret::new("x".repeat(43)),
        };
        Agent::new(settings, identity, cached).unwrap()
    }

    /// `peers.json` written and read back, as a restart does.
    fn through_json(peers: &[KnownPeer]) -> Vec<KnownPeer> {
        serde_json::from_str(&serde_json::to_string(peers).unwrap()).unwrap()
    }

    fn ip(n: u8) -> Ipv4Addr {
        Ipv4Addr::new(100, 64, 0, n)
    }

    #[test]
    fn a_restarted_owner_filters_a_cached_guest_before_any_sync() {
        // The PC (1) last synced with the laptop (2, owner) and a friend
        // (3) with 25565 on the PC and 8080 on the laptop.
        let mut friend = api(3, Some("203.0.113.3:41641"));
        friend.device.role = Role::guest([(DeviceId(1), [25565]), (DeviceId(2), [8080])]);
        let synced = desired_peers(
            &key(1),
            ME,
            &[api(2, Some("203.0.113.2:41641")), friend.clone()],
        )
        .peers;
        assert_eq!(synced[1].role, Some(friend.device.role.clone()));
        assert_eq!(synced[1].reach, Some(proto::Reach::All));

        let agent = offline_agent(1, through_json(&synced));
        let engine = agent.engine();
        let engine = engine.lock().unwrap();
        let policy = engine.policy();
        // Exactly the rules a sync with the same list gives.
        assert_eq!(
            policy,
            &Policy::from_peers(DeviceId(1), &Role::Owner, &[api(2, None), friend])
        );
        let guest = policy.rule(ip(3));
        assert_eq!(guest.inbound, Ports::Only([25565].into()));
        assert_eq!(guest.outbound, Ports::Any);
        assert!(policy.rule(ip(2)).is_open());
        // A device the cache does not know stays closed.
        assert_eq!(policy.rule(ip(9)), &PeerRule::closed());
        assert_eq!(engine.status().len(), 2);
    }

    #[test]
    fn a_restarted_guest_keeps_its_reach_before_any_sync() {
        // A friend's device (3) with 25565 on the PC (1).
        let mut pc = api(1, Some("203.0.113.1:41641"));
        pc.reach = proto::Reach::Ports {
            ports: [25565].into(),
        };
        let synced = desired_peers(&key(3), ip(3), &[pc]).peers;
        let agent = offline_agent(3, through_json(&synced));
        let engine = agent.engine();
        let rule = engine.lock().unwrap().policy().rule(ip(1)).clone();
        assert_eq!(rule.outbound, Ports::Only([25565].into()));
        assert_eq!(rule.inbound, Ports::Any, "the owner may reach the guest");

        // A guest told `all` (not something a coordinator says) gets
        // nothing out: the cache cannot prove it is an owner.
        let mut odd = synced[0].clone();
        odd.reach = Some(proto::Reach::All);
        let mut other = synced[0].clone();
        other.device_id = DeviceId(2);
        other.public_key = key(2);
        other.virtual_ip = ip(2);
        let policy = cached_policy(DeviceId(3), &[odd, other]);
        assert_eq!(policy.rule(ip(1)).outbound, Ports::Only(Default::default()));
        assert_eq!(policy.rule(ip(2)).outbound, Ports::Only([25565].into()));
    }

    #[test]
    fn peers_files_without_role_and_reach_still_load_and_stay_closed() {
        // A peers.json entry written before P3-05.
        let old = format!(
            r#"[{{"device_id": 3, "name": "Friend", "public_key": "{}",
                "virtual_ip": "100.64.0.3", "endpoint": "203.0.113.3:41641",
                "path": "direct"}}]"#,
            key(3).to_base64()
        );
        let cached: Vec<KnownPeer> = serde_json::from_str(&old).unwrap();
        assert_eq!(cached[0].role, None);
        assert_eq!(cached[0].reach, None);
        assert_eq!(cached[0].path, Some(PathKind::Direct));
        let agent = offline_agent(1, cached.clone());
        assert_eq!(agent.known_peers(), &cached[..]);
        let engine = agent.engine();
        let engine = engine.lock().unwrap();
        assert_eq!(engine.policy().rule(ip(3)), &PeerRule::closed());
        assert_eq!(engine.status().len(), 1, "the tunnel is still configured");
        // Written back, the file has no empty fields.
        let text = serde_json::to_string(&cached).unwrap();
        assert!(!text.contains("role") && !text.contains("reach"), "{text}");
        // Only a peer with both is filtered by its stored rule.
        let mut half = cached[0].clone();
        half.role = Some(Role::Owner);
        assert_eq!(
            cached_policy(DeviceId(1), &[half]).rule(ip(3)),
            &PeerRule::closed()
        );
    }

    #[test]
    fn unreachable_coordinator_keeps_cached_peers_and_backs_off() {
        // Port 9 on localhost: nothing listens, so connections fail fast.
        let settings = AgentSettings {
            coordinator: "127.0.0.1:9".into(),
            fingerprint: "ab".repeat(32),
            wireguard_port: 41641,
            advertised_endpoint: None,
            sync_interval: Duration::from_secs(15),
        };
        let identity = Identity {
            device_id: DeviceId(1),
            virtual_ip: ME,
            private_key: PrivateKey::from_bytes([1; 32]),
            secret: Secret::new("x".repeat(43)),
        };
        let cached = desired_peers(
            &key(1),
            ME,
            &[api(2, Some("203.0.113.2:41641")), api(1, None)],
        )
        .peers;
        let mut agent = Agent::new(settings, identity, cached.clone()).unwrap();
        assert_eq!(agent.known_peers(), &cached[..]);
        // The cached owner peer keeps the rule of the last sync.
        assert!(agent
            .engine()
            .lock()
            .unwrap()
            .policy()
            .rule(Ipv4Addr::new(100, 64, 0, 2))
            .is_open());
        assert_eq!(agent.engine().lock().unwrap().status().len(), 1);

        let (out, events, wait) = agent.step();
        assert_eq!(out, Output::default());
        assert!(matches!(
            events.as_slice(),
            [AgentEvent::SyncFailed {
                error: CoordError::Connect { .. },
                ..
            }]
        ));
        assert_eq!(wait, Duration::from_secs(15));
        let (_, _, wait) = agent.step();
        assert_eq!(wait, Duration::from_secs(30));
        // The tunnel to the cached peer is still configured.
        assert_eq!(agent.engine().lock().unwrap().status().len(), 1);
    }
}
