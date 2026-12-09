//! What the app prints, in English or Spanish: errors, what the running
//! agent reports, and the `status` page. Pure: data and texts in, lines
//! out.

use std::collections::HashMap;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::Path;

use nexus_core::config::Config;
use nexus_core::proto::relay::RefuseReason;
use nexus_core::proto::ErrorCode;
use nexus_net::adapter::ADAPTER_NAME;
use nexus_net::agent::NoEndpoint;
use nexus_net::engine::Event;
use nexus_net::{AgentEvent, CoordError, Identity, Notice, PathKind, RelayEvent, TunnelError};

use crate::i18n::Texts;
use crate::store::{PeersFile, StoreError};

/// A coordinator error as a sentence.
pub fn coord_error(t: &Texts, e: &CoordError) -> String {
    match e {
        CoordError::BadAddress(v) => t.tf("agent.coord.bad_address", &[("value", v)]),
        CoordError::BadFingerprint => t.t("agent.coord.bad_fingerprint"),
        CoordError::Resolve { host, error } => {
            t.tf("agent.coord.resolve", &[("host", host), ("detail", error)])
        }
        CoordError::Connect { address, error } => t.tf(
            "agent.coord.connect",
            &[("address", address), ("detail", error)],
        ),
        CoordError::WrongCertificate => t.t("agent.coord.wrong_certificate"),
        CoordError::Tls(d) => t.tf("agent.coord.tls", &[("detail", d)]),
        CoordError::Io(d) => t.tf("agent.coord.io", &[("detail", d)]),
        CoordError::BadResponse(d) => t.tf("agent.coord.bad_response", &[("detail", d)]),
        CoordError::Refused { code, .. } => match code {
            ErrorCode::InviteUsed => t.t("agent.coord.invite_used"),
            ErrorCode::InviteExpired => t.t("agent.coord.invite_expired"),
            ErrorCode::InviteRevoked => t.t("agent.coord.invite_revoked"),
            ErrorCode::InviteUnknown => t.t("agent.coord.invite_unknown"),
            ErrorCode::InvalidInvite => t.t("agent.coord.invalid_invite"),
            ErrorCode::InvalidName => t.t("agent.coord.invalid_name"),
            ErrorCode::PublicKeyTaken => t.t("agent.coord.public_key_taken"),
            ErrorCode::Unauthorized => t.t("agent.coord.unauthorized"),
            ErrorCode::AddressSpaceFull => t.t("agent.coord.address_space_full"),
            other => t.tf("agent.coord.refused", &[("code", other.as_str())]),
        },
    }
}

/// A tunnel setup error as a sentence.
pub fn tunnel_error(t: &Texts, e: &TunnelError) -> String {
    match e {
        TunnelError::WintunMissing(path) => t.tf(
            "agent.tunnel.wintun_missing",
            &[("path", &path.display().to_string())],
        ),
        TunnelError::WintunLoad { path, error } => t.tf(
            "agent.tunnel.wintun_load",
            &[("path", &path.display().to_string()), ("detail", error)],
        ),
        TunnelError::Adapter(d) => t.tf("agent.tunnel.adapter", &[("detail", d)]),
        TunnelError::SetAddress(d) => t.tf("agent.tunnel.set_address", &[("detail", d)]),
        TunnelError::Bind { port, error } => t.tf(
            "agent.tunnel.bind",
            &[("port", &port.to_string()), ("detail", error)],
        ),
        TunnelError::Io(d) => t.tf("agent.tunnel.io", &[("detail", d)]),
        TunnelError::NotWindows => t.t("agent.tunnel.not_windows"),
    }
}

/// A data folder error as a sentence.
pub fn store_error(t: &Texts, e: &StoreError) -> String {
    t.tf(
        e.key,
        &[
            ("path", &e.path.display().to_string()),
            ("detail", &e.detail),
        ],
    )
}

/// `5 s`, `3 min`, `2 h`, `4 d`.
pub fn duration(t: &Texts, secs: u64) -> String {
    let (key, n) = match secs {
        0..=119 => ("agent.time.seconds", secs),
        120..=7199 => ("agent.time.minutes", secs / 60),
        7200..=172_799 => ("agent.time.hours", secs / 3600),
        _ => ("agent.time.days", secs / 86_400),
    };
    t.tf(key, &[("n", &n.to_string())])
}

fn endpoint_text(t: &Texts, endpoint: Option<SocketAddr>) -> String {
    endpoint.map_or_else(|| t.t("agent.status.endpoint_unknown"), |e| e.to_string())
}

/// `direct` or `relay` (`directo` / `relay`).
pub fn path_text(t: &Texts, path: Option<PathKind>) -> String {
    t.t(match path {
        Some(PathKind::Direct) => "agent.path.direct",
        Some(PathKind::Relay) => "agent.path.relay",
        None => "agent.path.unknown",
    })
}

/// What the running agent prints for a notice (nothing for some).
/// `names` maps virtual IPs to device names; `config_path` is named in
/// hints about `advertised_endpoint`.
pub fn notice_lines(
    t: &Texts,
    notice: &Notice,
    names: &HashMap<Ipv4Addr, String>,
    config_path: &Path,
) -> Vec<String> {
    let ip = |a: &Ipv4Addr| a.to_string();
    let config = config_path.display().to_string();
    let line = match notice {
        Notice::AdapterUp { address } => t.tf(
            "agent.run.adapter_up",
            &[("adapter", ADAPTER_NAME), ("ip", &ip(address))],
        ),
        Notice::Listening { port } => t.tf("agent.run.listening", &[("port", &port.to_string())]),
        Notice::MtuNotSet(d) => t.tf("agent.run.mtu", &[("detail", d)]),
        Notice::Warning(d) => t.tf("agent.run.warning", &[("detail", d)]),
        Notice::Engine(event) => match event {
            Event::HandshakeComplete { peer } => t.tf("agent.run.handshake", &[("ip", &ip(peer))]),
            Event::EndpointChanged { peer, endpoint } => t.tf(
                "agent.run.peer_moved",
                &[("ip", &ip(peer)), ("endpoint", &endpoint.to_string())],
            ),
            Event::ConnectionExpired {
                peer,
                retrying: true,
            } => t.tf("agent.run.expired_retrying", &[("ip", &ip(peer))]),
            Event::ConnectionExpired {
                peer,
                retrying: false,
            } => t.tf("agent.run.expired_waiting", &[("ip", &ip(peer))]),
            Event::PeerError { peer, error } => t.tf(
                "agent.run.peer_error",
                &[("ip", &ip(peer)), ("detail", error)],
            ),
            Event::PathChanged {
                peer,
                path: PathKind::Relay,
            } => t.tf("agent.run.path_relay", &[("ip", &ip(peer))]),
            Event::PathChanged {
                peer,
                path: PathKind::Direct,
            } => t.tf("agent.run.path_direct", &[("ip", &ip(peer))]),
        },
        Notice::Relay(event) => match event {
            RelayEvent::Connected => t.t("agent.relay.connected"),
            RelayEvent::Disconnected { error, retry_in } => t.tf(
                "agent.relay.down",
                &[
                    ("detail", &coord_error(t, error)),
                    ("secs", &retry_in.as_secs().to_string()),
                ],
            ),
            RelayEvent::Refused {
                to,
                reason: RefuseReason::NotAllowed,
            } => t.tf("agent.relay.not_allowed", &[("id", &to.to_string())]),
            // The other device is off or not connected to the relay yet:
            // normal, and the handshake retries say enough.
            RelayEvent::Refused {
                reason: RefuseReason::Offline,
                ..
            } => return Vec::new(),
        },
        Notice::Status { peers, .. } => {
            if peers.is_empty() {
                return Vec::new();
            }
            let mut lines = vec![t.t("agent.run.status_header")];
            for p in peers {
                let name = names.get(&p.address).map_or("?", String::as_str);
                let endpoint = endpoint_text(t, p.endpoint);
                let address = ip(&p.address);
                let path = path_text(t, Some(p.path));
                lines.push(match p.last_handshake {
                    Some(ago) => t.tf(
                        "agent.run.peer_connected",
                        &[
                            ("name", name),
                            ("ip", &address),
                            ("endpoint", &endpoint),
                            ("path", &path),
                            ("time", &duration(t, ago.as_secs())),
                            ("tx", &p.tx_bytes.to_string()),
                            ("rx", &p.rx_bytes.to_string()),
                        ],
                    ),
                    None => t.tf(
                        "agent.run.peer_waiting",
                        &[
                            ("name", name),
                            ("ip", &address),
                            ("endpoint", &endpoint),
                            ("path", &path),
                        ],
                    ),
                });
            }
            return lines;
        }
        Notice::Agent(event) => match event {
            AgentEvent::PeerAdded {
                name,
                address,
                endpoint: Some(endpoint),
            } => t.tf(
                "agent.run.peer_added",
                &[
                    ("name", name),
                    ("ip", &ip(address)),
                    ("endpoint", &endpoint.to_string()),
                ],
            ),
            AgentEvent::PeerAdded {
                name,
                address,
                endpoint: None,
            } => t.tf(
                "agent.run.peer_added_unknown",
                &[("name", name), ("ip", &ip(address))],
            ),
            AgentEvent::PeerRemoved { name, address } => t.tf(
                "agent.run.peer_removed",
                &[("name", name), ("ip", &ip(address))],
            ),
            AgentEvent::PeerEndpoint {
                name,
                address,
                endpoint,
            } => t.tf(
                "agent.run.peer_endpoint",
                &[
                    ("name", name),
                    ("ip", &ip(address)),
                    ("endpoint", &endpoint.to_string()),
                ],
            ),
            AgentEvent::PeersSkipped(n) => {
                t.tf("agent.run.peers_skipped", &[("count", &n.to_string())])
            }
            // Both go to status.json (the window), not to the console.
            AgentEvent::PeersSynced(_) | AgentEvent::Server(_) => return Vec::new(),
            AgentEvent::EndpointReported(e) => t.tf(
                "agent.run.endpoint_reported",
                &[("endpoint", &e.to_string())],
            ),
            AgentEvent::NoEndpoint(why) => match why {
                NoEndpoint::Loopback(a) => t.tf(
                    "agent.run.no_endpoint_loopback",
                    &[("ip", &a.to_string()), ("path", &config)],
                ),
                NoEndpoint::NotIpv4(a) => {
                    t.tf("agent.run.no_endpoint_not_ipv4", &[("ip", &a.to_string())])
                }
                NoEndpoint::BadAdvertised(v) => t.tf(
                    "agent.run.no_endpoint_bad",
                    &[("value", v), ("path", &config)],
                ),
                NoEndpoint::Unresolvable { advertised, error } => t.tf(
                    "agent.run.no_endpoint_unresolvable",
                    &[("value", advertised), ("detail", error)],
                ),
            },
            AgentEvent::SyncFailed { error, retry_in } => t.tf(
                "agent.run.sync_failed",
                &[
                    ("detail", &coord_error(t, error)),
                    ("secs", &retry_in.as_secs().to_string()),
                ],
            ),
            AgentEvent::CoordinatorBack => t.t("agent.run.coordinator_back"),
        },
    };
    vec![line]
}

/// The `status` page.
pub fn status_lines(
    t: &Texts,
    config: Option<&Config>,
    device: Option<&Identity>,
    peers: &PeersFile,
    now: u64,
) -> Vec<String> {
    let Some(device) = device else {
        return vec![t.t("agent.status.not_joined")];
    };
    let name = config.map_or("", |c| c.device_name.as_str());
    let mut lines = vec![t.tf(
        "agent.status.joined",
        &[
            ("name", name),
            ("id", &device.device_id.to_string()),
            ("ip", &device.virtual_ip.to_string()),
        ],
    )];
    if let Some(c) = config {
        lines.push(t.tf(
            "agent.status.coordinator",
            &[("coordinator", &c.coordinator)],
        ));
        let advertised = c.advertised_endpoint.trim();
        lines.push(if advertised.is_empty() {
            t.tf(
                "agent.status.advertised_auto",
                &[("port", &c.wireguard_port.to_string())],
            )
        } else {
            t.tf("agent.status.advertised", &[("value", advertised)])
        });
    }
    let ago = |at: u64| {
        t.tf(
            "agent.time.ago",
            &[("time", &duration(t, now.saturating_sub(at)))],
        )
    };
    let when = peers
        .last_sync
        .map_or_else(|| t.t("agent.status.never"), ago);
    lines.push(t.tf("agent.status.last_sync", &[("when", &when)]));
    if peers.peers.is_empty() {
        lines.push(t.t("agent.status.no_peers"));
        return lines;
    }
    lines.push(t.t("agent.status.peers"));
    for p in &peers.peers {
        let handshake = p
            .last_handshake
            .map_or_else(|| t.t("agent.status.handshake_never"), ago);
        lines.push(t.tf(
            "agent.status.peer",
            &[
                ("name", &p.peer.name),
                ("ip", &p.peer.virtual_ip.to_string()),
                ("endpoint", &endpoint_text(t, p.peer.endpoint)),
                ("path", &path_text(t, p.peer.path)),
                ("handshake", &handshake),
            ],
        ));
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::Lang;
    use nexus_core::device::DeviceId;
    use nexus_core::identity::PrivateKey;
    use nexus_net::engine::{DropCounts, PeerStatus};
    use nexus_net::{KnownPeer, Secret};
    use std::path::PathBuf;
    use std::time::Duration;

    const LAPTOP: Ipv4Addr = Ipv4Addr::new(100, 64, 0, 2);

    fn en() -> Texts {
        Texts::new(Lang::En)
    }

    fn es() -> Texts {
        Texts::new(Lang::Es)
    }

    fn names() -> HashMap<Ipv4Addr, String> {
        HashMap::from([(LAPTOP, "Laptop".to_string())])
    }

    fn lines(t: &Texts, n: Notice) -> Vec<String> {
        notice_lines(t, &n, &names(), Path::new("C:\\data\\config.toml"))
    }

    #[test]
    fn coordinator_errors_explain_what_to_do() {
        let connect = CoordError::Connect {
            address: "example.duckdns.org:8443".into(),
            error: "refused".into(),
        };
        assert!(coord_error(&en(), &connect).contains("8443 forwarded"));
        assert!(coord_error(&es(), &connect).contains("reenviado"));
        assert!(coord_error(&en(), &CoordError::WrongCertificate).contains("fingerprint"));
        let used = CoordError::Refused {
            status: 403,
            code: ErrorCode::InviteUsed,
        };
        assert!(coord_error(&en(), &used).contains("already used"));
        for (code, en_word, es_word) in [
            (ErrorCode::InviteExpired, "expired", "venció"),
            (ErrorCode::InviteRevoked, "cancelled", "canceló"),
        ] {
            let refused = CoordError::Refused { status: 403, code };
            assert!(coord_error(&en(), &refused).contains(en_word));
            assert!(coord_error(&es(), &refused).contains(es_word));
        }
        let other = CoordError::Refused {
            status: 500,
            code: ErrorCode::Internal,
        };
        assert!(coord_error(&en(), &other).contains("internal"));
        for e in [
            CoordError::BadAddress("x".into()),
            CoordError::BadFingerprint,
            CoordError::Resolve {
                host: "h".into(),
                error: "e".into(),
            },
            CoordError::Tls("t".into()),
            CoordError::Io("i".into()),
            CoordError::BadResponse("b".into()),
        ] {
            let text = coord_error(&es(), &e);
            assert!(!text.contains('{') && !text.starts_with("agent."), "{text}");
        }
    }

    #[test]
    fn tunnel_errors_are_translated() {
        let missing = TunnelError::WintunMissing(PathBuf::from("D:\\n\\wintun.dll"));
        let text = tunnel_error(&es(), &missing);
        assert!(text.contains("D:\\n\\wintun.dll") && text.contains("wintun.net"));
        assert!(
            tunnel_error(&en(), &TunnelError::Adapter("denied".into())).contains("administrator")
        );
        assert!(tunnel_error(
            &en(),
            &TunnelError::Bind {
                port: 41641,
                error: "in use".into()
            }
        )
        .contains("41641"));
    }

    #[test]
    fn durations_pick_a_unit() {
        let t = en();
        assert_eq!(duration(&t, 5), "5 s");
        assert_eq!(duration(&t, 119), "119 s");
        assert_eq!(duration(&t, 600), "10 min");
        assert_eq!(duration(&t, 7200), "2 h");
        assert_eq!(duration(&t, 3 * 86_400), "3 d");
    }

    #[test]
    fn agent_notices_read_well() {
        let ep: SocketAddr = "203.0.113.2:41641".parse().unwrap();
        assert_eq!(
            lines(
                &en(),
                Notice::Agent(AgentEvent::PeerAdded {
                    name: "Laptop".into(),
                    address: LAPTOP,
                    endpoint: Some(ep)
                })
            ),
            ["Peer Laptop (100.64.0.2) added, reached at 203.0.113.2:41641."]
        );
        assert!(lines(
            &es(),
            Notice::Agent(AgentEvent::NoEndpoint(NoEndpoint::Loopback(
                "127.0.0.1".parse().unwrap()
            )))
        )[0]
        .contains("C:\\data\\config.toml"));
        assert!(lines(&en(), Notice::Agent(AgentEvent::PeersSynced(vec![]))).is_empty());
        let failed = lines(
            &en(),
            Notice::Agent(AgentEvent::SyncFailed {
                error: CoordError::Io("reset".into()),
                retry_in: Duration::from_secs(30),
            }),
        );
        assert!(failed[0].contains("30 s") && failed[0].contains("keep running"));
        assert_eq!(
            lines(
                &en(),
                Notice::Engine(Event::HandshakeComplete { peer: LAPTOP })
            ),
            ["Tunnel to 100.64.0.2 is up."]
        );
        assert!(lines(
            &en(),
            Notice::AdapterUp {
                address: "100.64.0.1".parse().unwrap()
            }
        )[0]
        .contains("ArcadiaNexus"));
    }

    #[test]
    fn status_notice_lists_peers_by_name() {
        let status = Notice::Status {
            peers: vec![PeerStatus {
                public_key: PrivateKey::from_bytes([2; 32]).public_key(),
                address: LAPTOP,
                endpoint: None,
                last_handshake: Some(Duration::from_secs(12)),
                tx_bytes: 840,
                rx_bytes: 420,
                path: PathKind::Relay,
            }],
            drops: DropCounts::default(),
        };
        let out = lines(&en(), status);
        assert_eq!(out[0], "Peers:");
        assert_eq!(
            out[1],
            "  Laptop 100.64.0.2 at address unknown (relay): connected, last handshake 12 s ago, \
             sent 840 B, received 420 B"
        );
        let empty = Notice::Status {
            peers: vec![],
            drops: DropCounts::default(),
        };
        assert!(lines(&en(), empty).is_empty());
    }

    #[test]
    fn status_page() {
        let t = en();
        assert_eq!(
            status_lines(&t, None, None, &PeersFile::default(), 0),
            ["Joined: no. Run ArcadiaNexus.exe join first."]
        );
        let device = Identity {
            device_id: DeviceId(2),
            virtual_ip: LAPTOP,
            private_key: PrivateKey::from_bytes([2; 32]),
            secret: Secret::new("secret-value"),
        };
        let config = Config {
            device_name: "Laptop".into(),
            coordinator: "example.duckdns.org:8443".into(),
            ..Config::default()
        };
        let mut peers = PeersFile::default();
        let out = status_lines(&t, Some(&config), Some(&device), &peers, 1000);
        assert_eq!(
            out[0],
            "Joined: yes, as \"Laptop\" (device #2), virtual IP 100.64.0.2"
        );
        assert!(out[2].contains("UDP port 41641"));
        assert!(out[3].contains("never"));
        assert_eq!(out[4], "Peers: none yet.");
        assert!(!out.join("\n").contains("secret-value"));

        peers.synced(
            vec![KnownPeer {
                device_id: DeviceId(1),
                name: "PC".into(),
                public_key: PrivateKey::from_bytes([1; 32]).public_key(),
                virtual_ip: Ipv4Addr::new(100, 64, 0, 1),
                endpoint: Some("203.0.113.1:41641".parse().unwrap()),
                path: Some(PathKind::Direct),
                role: None,
                reach: None,
            }],
            990,
        );
        peers.peers[0].last_handshake = Some(400);
        let out = status_lines(&es(), Some(&config), Some(&device), &peers, 1000);
        assert!(out[3].contains("hace 10 s"), "{}", out[3]);
        assert_eq!(out[4], "Pares:");
        assert_eq!(
            out[5],
            "  PC  100.64.0.1  203.0.113.1:41641  directo  último handshake: hace 10 min"
        );
        peers.peers[0].peer.path = Some(PathKind::Relay);
        let out = status_lines(&en(), Some(&config), Some(&device), &peers, 1000);
        assert_eq!(
            out[5],
            "  PC  100.64.0.1  203.0.113.1:41641  relay  last handshake: 10 min ago"
        );
        peers.peers[0].peer.path = None;
        let out = status_lines(&en(), Some(&config), Some(&device), &peers, 1000);
        assert!(out[5].contains("path unknown"), "{}", out[5]);
    }

    #[test]
    fn relay_notices_read_well() {
        let pc = Ipv4Addr::new(100, 64, 0, 1);
        let to_relay = lines(
            &en(),
            Notice::Engine(Event::PathChanged {
                peer: pc,
                path: PathKind::Relay,
            }),
        );
        assert!(to_relay[0].starts_with("100.64.0.1 is not reachable directly"));
        assert!(lines(
            &es(),
            Notice::Engine(Event::PathChanged {
                peer: pc,
                path: PathKind::Direct,
            })
        )[0]
        .contains("directamente"));
        assert_eq!(
            lines(&es(), Notice::Relay(RelayEvent::Connected)),
            ["Conectado al relay."]
        );
        let down = lines(
            &en(),
            Notice::Relay(RelayEvent::Disconnected {
                error: CoordError::Io("reset".into()),
                retry_in: Duration::from_secs(4),
            }),
        );
        assert!(down[0].contains("4 s") && down[0].contains("Direct tunnels keep working"));
        assert_eq!(
            lines(
                &en(),
                Notice::Relay(RelayEvent::Refused {
                    to: DeviceId(2),
                    reason: RefuseReason::NotAllowed,
                })
            ),
            ["The relay refused to forward to device #2: this device may not reach it."]
        );
        assert!(lines(
            &en(),
            Notice::Relay(RelayEvent::Refused {
                to: DeviceId(2),
                reason: RefuseReason::Offline,
            })
        )
        .is_empty());
    }
}
