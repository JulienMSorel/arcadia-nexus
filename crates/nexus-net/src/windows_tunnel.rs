//! Windows I/O around the [`Engine`]: the wintun adapter and the UDP
//! socket, plus the agent loop's thread and the relay connection when
//! there is an agent. Everything here is thin glue; decisions live in the
//! pure modules. Needs admin (the adapter) and `wintun.dll` next to the
//! exe.

use std::net::{Ipv4Addr, UdpSocket};
use std::process::Command;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use crate::adapter::{
    is_transient_udp_error, set_address_args, set_mtu_args, wintun_dll_path, TunnelError,
    ADAPTER_GUID, ADAPTER_NAME, MTU, PREFIX_LEN, TUNNEL_TYPE,
};
use crate::agent::Agent;
use crate::engine::{Engine, Output};
use crate::notice::{Notice, Notify};
use crate::relay_client::RelayInbound;
use crate::transport::Transport;

/// How often the WireGuard timers run.
const TICK: Duration = Duration::from_millis(250);
/// `netsh` can fail while Windows is still bringing a new adapter up.
const NETSH_ATTEMPTS: u32 = 5;

/// Brings the adapter and tunnels up and runs until the process is stopped
/// (Ctrl+C; Windows removes the wintun adapter when the process exits).
/// With an `agent`, its sync loop runs on its own thread and peers that
/// cannot be reached directly go through the relay. Returns only on an
/// error.
pub fn run(
    engine: Arc<Mutex<Engine>>,
    listen_port: u16,
    status_every: Duration,
    notify: Notify,
    agent: Option<Agent>,
) -> Result<(), TunnelError> {
    let address = lock(&engine).address();
    let exe = std::env::current_exe().map_err(|e| TunnelError::Io(e.to_string()))?;
    let dll = wintun_dll_path(&exe);
    if !dll.is_file() {
        return Err(TunnelError::WintunMissing(dll));
    }
    // SAFETY: loads the DLL by full path from the exe's own folder, not via
    // the DLL search path; the user put the official signed wintun.dll there.
    let wintun = unsafe { wintun::load_from_path(&dll) }.map_err(|e| TunnelError::WintunLoad {
        path: dll.clone(),
        error: e.to_string(),
    })?;

    let adapter = match wintun::Adapter::open(&wintun, ADAPTER_NAME) {
        Ok(adapter) => adapter,
        Err(_) => wintun::Adapter::create(&wintun, ADAPTER_NAME, TUNNEL_TYPE, Some(ADAPTER_GUID))
            .map_err(|e| TunnelError::Adapter(e.to_string()))?,
    };
    let session = Arc::new(
        adapter
            .start_session(wintun::MAX_RING_CAPACITY)
            .map_err(|e| TunnelError::Adapter(e.to_string()))?,
    );
    netsh(&set_address_args(ADAPTER_NAME, address, PREFIX_LEN)).map_err(TunnelError::SetAddress)?;
    if let Err(e) = netsh(&set_mtu_args(ADAPTER_NAME, MTU)) {
        notify(Notice::MtuNotSet(e));
    }
    notify(Notice::AdapterUp { address });

    let socket = Arc::new(
        UdpSocket::bind((Ipv4Addr::UNSPECIFIED, listen_port)).map_err(|e| TunnelError::Bind {
            port: listen_port,
            error: e.to_string(),
        })?,
    );
    notify(Notice::Listening { port: listen_port });

    // The relay connection opens only when a peer first needs it.
    let (relay, relay_rx) = match &agent {
        Some(agent) => {
            let (client, rx) = agent.relay_client();
            (Some(client), Some(rx))
        }
        None => (None, None),
    };
    let transport = Transport::new(socket.clone(), relay);

    let start = lock(&engine).start();
    carry_out(start, &transport, &session, &notify);

    // Adapter -> encrypt -> UDP or relay.
    {
        let (engine, transport, session, notify) = (
            engine.clone(),
            transport.clone(),
            session.clone(),
            notify.clone(),
        );
        thread::spawn(move || loop {
            let out = match session.receive_blocking() {
                Ok(packet) => lock(&engine).handle_tunnel_packet(packet.bytes()),
                Err(e) => {
                    notify(Notice::Warning(format!("adapter read stopped: {e}")));
                    return;
                }
            };
            carry_out(out, &transport, &session, &notify);
        });
    }

    // Timers and path checks, plus the status now and then.
    {
        let (engine, transport, session, notify) = (
            engine.clone(),
            transport.clone(),
            session.clone(),
            notify.clone(),
        );
        thread::spawn(move || {
            let mut next_status = Instant::now() + status_every;
            loop {
                thread::sleep(TICK);
                let out = lock(&engine).tick();
                carry_out(out, &transport, &session, &notify);
                if Instant::now() >= next_status {
                    next_status += status_every;
                    let (peers, drops) = {
                        let engine = lock(&engine);
                        (engine.status(), engine.drops())
                    };
                    notify(Notice::Status { peers, drops });
                }
            }
        });
    }

    // Relay -> decrypt -> adapter, and the relay's own news.
    if let Some(relay_rx) = relay_rx {
        let (engine, transport, session, notify) = (
            engine.clone(),
            transport.clone(),
            session.clone(),
            notify.clone(),
        );
        thread::spawn(move || {
            for inbound in relay_rx {
                match inbound {
                    RelayInbound::Deliver { from, payload } => {
                        let out = lock(&engine).handle_relayed(from, &payload);
                        carry_out(out, &transport, &session, &notify);
                    }
                    RelayInbound::Event(event) => notify(Notice::Relay(event)),
                }
            }
        });
    }

    // The agent loop: peers from the coordinator.
    if let Some(agent) = agent {
        let (transport, session, notify) = (transport.clone(), session.clone(), notify.clone());
        thread::spawn(move || {
            let never = AtomicBool::new(false);
            let events = notify.clone();
            agent.run(
                |out| carry_out(out, &transport, &session, &notify),
                |event| events(Notice::Agent(event)),
                &never,
            );
        });
    }

    // UDP -> decrypt -> adapter, on this thread.
    let mut buf = vec![0u8; 65_536];
    loop {
        match socket.recv_from(&mut buf) {
            Ok((n, src)) => {
                let out = lock(&engine).handle_datagram(src, &buf[..n]);
                carry_out(out, &transport, &session, &notify);
            }
            Err(e) if is_transient_udp_error(e.kind()) => continue,
            Err(e) => return Err(TunnelError::Io(format!("UDP receive failed: {e}"))),
        }
    }
}

fn lock(engine: &Mutex<Engine>) -> MutexGuard<'_, Engine> {
    engine
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Sends datagrams (UDP or relay), writes packets to the adapter and
/// passes events on.
fn carry_out(
    mut out: Output,
    transport: &Transport,
    session: &Arc<wintun::Session>,
    notify: &Notify,
) {
    for warning in transport.send(&mut out) {
        notify(Notice::Warning(warning));
    }
    for packet in out.to_tunnel {
        let Ok(len) = u16::try_from(packet.len()) else {
            continue;
        };
        match session.allocate_send_packet(len) {
            Ok(mut p) => {
                p.bytes_mut().copy_from_slice(&packet);
                session.send_packet(p);
            }
            Err(e) => notify(Notice::Warning(format!("adapter write failed: {e}"))),
        }
    }
    for event in out.events {
        notify(Notice::Engine(event));
    }
}

/// Runs `netsh` with the given arguments, retrying while a new adapter is
/// still coming up.
fn netsh(args: &[String]) -> Result<(), String> {
    let mut last = String::new();
    for attempt in 1..=NETSH_ATTEMPTS {
        match Command::new("netsh").args(args).output() {
            Ok(out) if out.status.success() => return Ok(()),
            Ok(out) => {
                last = format!(
                    "netsh {} -> {}{}",
                    args.join(" "),
                    String::from_utf8_lossy(&out.stdout).trim(),
                    String::from_utf8_lossy(&out.stderr).trim()
                );
            }
            Err(e) => last = format!("could not run netsh: {e}"),
        }
        if attempt < NETSH_ATTEMPTS {
            thread::sleep(Duration::from_secs(1));
        }
    }
    Err(last)
}
