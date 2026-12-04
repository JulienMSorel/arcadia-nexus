//! Windows I/O around the [`Engine`]: the wintun adapter and the UDP
//! socket. Everything here is thin glue; decisions live in the pure
//! modules. Needs admin (the adapter) and `wintun.dll` next to the exe.

use std::net::{Ipv4Addr, UdpSocket};
use std::process::Command;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

use crate::adapter::{
    is_transient_udp_error, set_address_args, set_mtu_args, wintun_dll_path, TunnelError,
    ADAPTER_GUID, ADAPTER_NAME, MTU, PREFIX_LEN, TUNNEL_TYPE,
};
use crate::engine::{Engine, Output};
use crate::test_config::TestConfig;

/// How often the WireGuard timers run.
const TICK: Duration = Duration::from_millis(250);
/// Status line every this many ticks (10 s).
const STATUS_EVERY: u32 = 40;
/// `netsh` can fail while Windows is still bringing a new adapter up.
const NETSH_ATTEMPTS: u32 = 5;

/// Brings the adapter and tunnels up and runs until the process is stopped
/// (Ctrl+C; Windows removes the wintun adapter when the process exits).
/// Returns only on an error.
pub fn run(config: &TestConfig) -> Result<(), TunnelError> {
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
    netsh(&set_address_args(ADAPTER_NAME, config.address, PREFIX_LEN))
        .map_err(TunnelError::SetAddress)?;
    if let Err(e) = netsh(&set_mtu_args(ADAPTER_NAME, MTU)) {
        eprintln!("warning: could not set MTU {MTU} on {ADAPTER_NAME}: {e}");
    }
    println!(
        "adapter {ADAPTER_NAME} is up with {}/{PREFIX_LEN}",
        config.address
    );

    let socket = Arc::new(
        UdpSocket::bind((Ipv4Addr::UNSPECIFIED, config.listen_port)).map_err(|e| {
            TunnelError::Bind {
                port: config.listen_port,
                error: e.to_string(),
            }
        })?,
    );
    println!("listening on UDP port {}", config.listen_port);

    let engine = Arc::new(Mutex::new(Engine::new(config)));
    let start = lock(&engine).start();
    carry_out(start, &socket, &session);

    // Adapter -> encrypt -> UDP.
    {
        let (engine, socket, session) = (engine.clone(), socket.clone(), session.clone());
        thread::spawn(move || loop {
            let out = match session.receive_blocking() {
                Ok(packet) => lock(&engine).handle_tunnel_packet(packet.bytes()),
                Err(e) => {
                    eprintln!("adapter read stopped: {e}");
                    return;
                }
            };
            carry_out(out, &socket, &session);
        });
    }

    // Timers, plus a status line now and then.
    {
        let (engine, socket, session) = (engine.clone(), socket.clone(), session.clone());
        thread::spawn(move || {
            let mut ticks = 0u32;
            loop {
                thread::sleep(TICK);
                let out = lock(&engine).tick();
                carry_out(out, &socket, &session);
                ticks += 1;
                if ticks % STATUS_EVERY == 0 {
                    let engine = lock(&engine);
                    for peer in engine.status() {
                        println!("{}", peer.line());
                    }
                    let drops = engine.drops();
                    if drops != Default::default() {
                        println!(
                            "dropped: {} without route, {} unknown datagrams, {} not allowed",
                            drops.no_route, drops.unknown_datagram, drops.not_allowed
                        );
                    }
                }
            }
        });
    }

    // UDP -> decrypt -> adapter, on this thread.
    let mut buf = vec![0u8; 65_536];
    loop {
        match socket.recv_from(&mut buf) {
            Ok((n, src)) => {
                let out = lock(&engine).handle_datagram(src, &buf[..n]);
                carry_out(out, &socket, &session);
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

/// Sends datagrams, writes packets to the adapter and prints events.
fn carry_out(out: Output, socket: &UdpSocket, session: &Arc<wintun::Session>) {
    for (dst, bytes) in out.to_network {
        if let Err(e) = socket.send_to(&bytes, dst) {
            eprintln!("send to {dst} failed: {e}");
        }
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
            Err(e) => eprintln!("adapter write failed: {e}"),
        }
    }
    for event in out.events {
        println!("{event}");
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
