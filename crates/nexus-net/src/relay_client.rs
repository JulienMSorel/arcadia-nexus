//! Client side of the coordinator's relay ([`nexus_core::proto::relay`]):
//! one long-lived TLS connection to the coordinator (same address, same
//! pinned certificate, same device secret as the API), upgraded to relay
//! frames. WireGuard datagrams for peers on the relay path go out as
//! `Send` frames; `Deliver` frames come back on a channel.
//!
//! The connection opens lazily, on the first datagram that needs it, and
//! reconnects with a growing delay ([`backoff`]) when it breaks. While it
//! is down, relay datagrams are dropped (WireGuard retries); peers on the
//! direct path do not use it at all. A keepalive every
//! [`KEEPALIVE_EVERY`] keeps it (and NAT mappings) open; the coordinator
//! answers each one, so [`IDLE_TIMEOUT`] without a byte means it is dead.
//!
//! Pure parts with unit tests: [`upgrade_request`],
//! [`parse_upgrade_response`], [`backoff`]. The threads: one worker per
//! client (connect, write), plus a reader per connection. rustls state is
//! shared between them behind a mutex; neither holds it while waiting on
//! the socket.

use std::collections::HashSet;
use std::io::{ErrorKind, Read, Write};
use std::net::{Shutdown, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use nexus_core::device::DeviceId;
use nexus_core::proto as api;
use nexus_core::proto::relay::{self, Frame, FrameReader, RefuseReason};
use rustls::ClientConnection;

use crate::coord_client::{error_code, io_error, parse_response, CoordClient, CoordError, Secret};

/// A keepalive frame goes out after this long without sending.
pub const KEEPALIVE_EVERY: Duration = Duration::from_secs(25);
/// A connection that receives nothing for this long is dead.
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(60);
/// Longest wait between two connection attempts.
pub const MAX_BACKOFF: Duration = Duration::from_secs(60);
/// Datagrams waiting for the connection; more are dropped.
pub const QUEUE_LEN: usize = 512;
/// Time allowed for one write to the coordinator.
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
/// Largest answer head accepted before the upgrade.
const MAX_HEAD: usize = 8 * 1024;
/// Bytes written in one go when datagrams are waiting.
const WRITE_BATCH: usize = 32 * 1024;
/// How often the worker looks at the stop flag while idle.
const POLL: Duration = Duration::from_millis(250);

/// What the relay connection reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelayEvent {
    /// Connected (or connected again) to the relay.
    Connected,
    /// The connection failed or broke; the next try is in `retry_in`.
    Disconnected {
        error: CoordError,
        retry_in: Duration,
    },
    /// The coordinator refused to forward to `to` (once per target,
    /// reason and connection).
    Refused { to: DeviceId, reason: RefuseReason },
}

/// What comes out of a [`RelayClient`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelayInbound {
    /// A datagram device `from` sent through the relay: for
    /// [`crate::engine::Engine::handle_relayed`].
    Deliver {
        from: DeviceId,
        payload: Vec<u8>,
    },
    Event(RelayEvent),
}

/// The upgrade request for `GET /v1/relay`.
pub fn upgrade_request(host_header: &str, secret: &Secret) -> Vec<u8> {
    format!(
        "GET {} HTTP/1.1\r\nHost: {host_header}\r\nAuthorization: Bearer {}\r\n\
         Connection: Upgrade\r\nUpgrade: {}\r\n\r\n",
        api::path::RELAY,
        secret.expose(),
        relay::UPGRADE
    )
    .into_bytes()
}

/// Reads the coordinator's answer to [`upgrade_request`] from the bytes so
/// far: `Ok(Some(n))` for a `101` with the relay's `Upgrade` header,
/// where frames start at byte `n`; `Ok(None)` when more bytes are needed;
/// an error for any other answer (with the API's error code, e.g.
/// `unauthorized`) or a connection closed early (`eof`).
pub fn parse_upgrade_response(raw: &[u8], eof: bool) -> Result<Option<usize>, CoordError> {
    let Some(head_end) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        if raw.len() > MAX_HEAD {
            return Err(CoordError::BadResponse(
                "relay answer head too large".into(),
            ));
        }
        return if eof {
            Err(CoordError::BadResponse(
                "connection closed before the relay answered".into(),
            ))
        } else {
            Ok(None)
        };
    };
    let head = std::str::from_utf8(&raw[..head_end])
        .map_err(|_| CoordError::BadResponse("relay answer is not text".into()))?;
    let mut lines = head.split("\r\n");
    let status_line = lines.next().unwrap_or_default();
    let status: Option<u16> = status_line
        .strip_prefix("HTTP/1.1 ")
        .and_then(|rest| rest.get(..3))
        .and_then(|code| code.parse().ok());
    match status {
        Some(101) => {
            let upgrade = lines.find_map(|line| {
                let (name, value) = line.split_once(':')?;
                name.trim()
                    .eq_ignore_ascii_case("upgrade")
                    .then(|| value.trim())
            });
            if upgrade.is_some_and(|u| u.eq_ignore_ascii_case(relay::UPGRADE)) {
                Ok(Some(head_end + 4))
            } else {
                Err(CoordError::BadResponse(format!(
                    "upgraded to {:?}, not {}",
                    upgrade.unwrap_or(""),
                    relay::UPGRADE
                )))
            }
        }
        Some(_) => match parse_response(raw, eof).map_err(CoordError::BadResponse)? {
            Some(response) => Err(CoordError::Refused {
                status: response.status,
                code: error_code(&response.body),
            }),
            None => Ok(None),
        },
        None => Err(CoordError::BadResponse(format!(
            "not an HTTP/1.1 answer: {status_line}"
        ))),
    }
}

/// Wait before connection attempt number `failures + 1`: 1, 2, 4 ... s,
/// at most [`MAX_BACKOFF`].
pub fn backoff(failures: u32) -> Duration {
    let secs = 1u64 << failures.saturating_sub(1).min(16);
    Duration::from_secs(secs).min(MAX_BACKOFF)
}

/// A datagram waiting for the relay: destination device and bytes.
type Outgoing = (DeviceId, Vec<u8>);

struct Shared {
    coord: CoordClient,
    secret: Secret,
    queue_tx: SyncSender<Outgoing>,
    queue_rx: Mutex<Option<Receiver<Outgoing>>>,
    inbound: Mutex<Sender<RelayInbound>>,
    /// The socket of the live connection, to unblock it on stop.
    socket: Mutex<Option<TcpStream>>,
    started: AtomicBool,
    connected: AtomicBool,
    stop: AtomicBool,
    dropped: AtomicU64,
}

impl Shared {
    fn emit(&self, item: RelayInbound) {
        let _ = lock(&self.inbound).send(item);
    }

    fn stopping(&self) -> bool {
        self.stop.load(Ordering::Relaxed)
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

/// This device's relay connection. Cheap to clone; every clone is the
/// same connection.
#[derive(Clone)]
pub struct RelayClient {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for RelayClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RelayClient")
            .field("coordinator", &self.shared.coord.address())
            .field("connected", &self.is_connected())
            .finish()
    }
}

impl RelayClient {
    /// A client that will connect to `coord` with `secret` when first
    /// needed, and the receiver of what comes back.
    pub fn new(coord: CoordClient, secret: Secret) -> (RelayClient, Receiver<RelayInbound>) {
        let (queue_tx, queue_rx) = mpsc::sync_channel(QUEUE_LEN);
        let (inbound_tx, inbound_rx) = mpsc::channel();
        let shared = Arc::new(Shared {
            coord,
            secret,
            queue_tx,
            queue_rx: Mutex::new(Some(queue_rx)),
            inbound: Mutex::new(inbound_tx),
            socket: Mutex::new(None),
            started: AtomicBool::new(false),
            connected: AtomicBool::new(false),
            stop: AtomicBool::new(false),
            dropped: AtomicU64::new(0),
        });
        (RelayClient { shared }, inbound_rx)
    }

    /// Queues a WireGuard datagram for device `to`, connecting first if
    /// this is the first one. Dropped (like UDP) when the queue is full or
    /// the datagram does not fit in a frame.
    pub fn send(&self, to: DeviceId, payload: Vec<u8>) {
        if payload.is_empty() || payload.len() > relay::MAX_PAYLOAD {
            self.shared.dropped.fetch_add(1, Ordering::Relaxed);
            return;
        }
        self.start();
        if self.shared.queue_tx.try_send((to, payload)).is_err() {
            self.shared.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }

    /// Starts connecting (once; later calls do nothing).
    pub fn start(&self) {
        if self.shared.started.swap(true, Ordering::SeqCst) {
            return;
        }
        let Some(queue) = lock(&self.shared.queue_rx).take() else {
            return;
        };
        let shared = self.shared.clone();
        thread::spawn(move || worker(shared, queue));
    }

    /// Is the relay connection up right now?
    pub fn is_connected(&self) -> bool {
        self.shared.connected.load(Ordering::Relaxed)
    }

    /// Has the connection been started (by [`RelayClient::send`] or
    /// [`RelayClient::start`])?
    pub fn is_started(&self) -> bool {
        self.shared.started.load(Ordering::Relaxed)
    }

    /// Datagrams dropped so far (queue full, too large, or not sent).
    pub fn dropped(&self) -> u64 {
        self.shared.dropped.load(Ordering::Relaxed)
    }

    /// Closes the connection and stops reconnecting.
    pub fn stop(&self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        if let Some(socket) = lock(&self.shared.socket).as_ref() {
            let _ = socket.shutdown(Shutdown::Both);
        }
    }
}

/// Connects, serves the connection until it ends, waits, and again.
fn worker(shared: Arc<Shared>, queue: Receiver<Outgoing>) {
    let mut failures = 0u32;
    while !shared.stopping() {
        let ended = session(&shared, &queue);
        shared.connected.store(false, Ordering::SeqCst);
        *lock(&shared.socket) = None;
        if shared.stopping() {
            break;
        }
        let Err((was_up, error)) = ended else {
            break;
        };
        failures = if was_up {
            1
        } else {
            failures.saturating_add(1)
        };
        let retry_in = backoff(failures);
        shared.emit(RelayInbound::Event(RelayEvent::Disconnected {
            error,
            retry_in,
        }));
        let until = Instant::now() + retry_in;
        while !shared.stopping() && Instant::now() < until {
            thread::sleep(POLL.min(retry_in));
        }
    }
}

/// One connection: connect, upgrade, then write queued datagrams here
/// while a reader thread delivers what comes in. `Ok` only when stopped;
/// the error says whether the connection had come up.
fn session(
    shared: &Arc<Shared>,
    queue: &Receiver<Outgoing>,
) -> Result<(), (bool, CoordError)> {
    let not_up = |e| (false, e);
    let mut stream = shared.coord.connect_tls().map_err(not_up)?;
    let request = upgrade_request(&shared.coord.address(), &shared.secret);
    stream
        .write_all(&request)
        .and_then(|_| stream.flush())
        .map_err(|e| not_up(io_error(e)))?;
    let mut raw = Vec::new();
    let mut chunk = [0u8; 4096];
    let frames_start = loop {
        let eof = match stream.read(&mut chunk) {
            Ok(0) => true,
            Ok(n) => {
                raw.extend_from_slice(&chunk[..n]);
                false
            }
            Err(e) if e.kind() == ErrorKind::UnexpectedEof => true,
            Err(e) => return Err(not_up(io_error(e))),
        };
        if let Some(start) = parse_upgrade_response(&raw, eof).map_err(not_up)? {
            break start;
        }
    };
    let mut frames = FrameReader::new();
    frames.push(&raw[frames_start..]);

    let rustls::StreamOwned { conn, sock } = stream;
    let up = |e: std::io::Error| (true, CoordError::Io(e.to_string()));
    sock.set_read_timeout(Some(IDLE_TIMEOUT)).map_err(up)?;
    sock.set_write_timeout(Some(WRITE_TIMEOUT)).map_err(up)?;
    let reader_sock = sock.try_clone().map_err(up)?;
    *lock(&shared.socket) = Some(sock.try_clone().map_err(up)?);
    let conn = Arc::new(Mutex::new(conn));
    let dead = Arc::new(AtomicBool::new(false));
    shared.connected.store(true, Ordering::SeqCst);
    shared.emit(RelayInbound::Event(RelayEvent::Connected));

    let reader = {
        let (shared, conn, dead) = (shared.clone(), conn.clone(), dead.clone());
        thread::spawn(move || {
            let error = read_loop(&shared, &conn, &reader_sock, frames);
            dead.store(true, Ordering::SeqCst);
            let _ = reader_sock.shutdown(Shutdown::Both);
            error
        })
    };
    let write_error = write_loop(shared, &conn, &sock, queue, &dead);
    let _ = sock.shutdown(Shutdown::Both);
    let read_error = reader
        .join()
        .unwrap_or_else(|_| CoordError::Io("relay reader stopped".into()));
    if shared.stopping() {
        return Ok(());
    }
    // The reader usually knows best why the connection ended.
    Err((true, write_error.unwrap_or(read_error)))
}

/// Writes queued datagrams (batched) and keepalives until the connection
/// dies or the client stops. `Some(error)` when a write failed.
fn write_loop(
    shared: &Shared,
    conn: &Mutex<ClientConnection>,
    sock: &TcpStream,
    queue: &Receiver<Outgoing>,
    dead: &AtomicBool,
) -> Option<CoordError> {
    let mut buf = Vec::with_capacity(WRITE_BATCH + relay::MAX_FRAME);
    let mut last_sent = Instant::now();
    loop {
        if shared.stopping() || dead.load(Ordering::SeqCst) {
            return None;
        }
        buf.clear();
        match queue.recv_timeout(POLL) {
            Ok((to, payload)) => {
                encode_send(&mut buf, to, payload);
                while buf.len() < WRITE_BATCH {
                    match queue.try_recv() {
                        Ok((to, payload)) => encode_send(&mut buf, to, payload),
                        Err(_) => break,
                    }
                }
            }
            Err(RecvTimeoutError::Timeout) => {
                if last_sent.elapsed() < KEEPALIVE_EVERY {
                    continue;
                }
                let _ = Frame::KeepAlive.encode_into(&mut buf);
            }
            Err(RecvTimeoutError::Disconnected) => return None,
        }
        if let Err(e) = write_tls(conn, sock, &buf) {
            return Some(io_error(e));
        }
        last_sent = Instant::now();
    }
}

fn encode_send(buf: &mut Vec<u8>, to: DeviceId, payload: Vec<u8>) {
    // Sizes were checked in `RelayClient::send`.
    let _ = Frame::Send { to, payload }.encode_into(buf);
}

/// Encrypts `bytes` and writes them to the socket.
fn write_tls(
    conn: &Mutex<ClientConnection>,
    sock: &TcpStream,
    bytes: &[u8],
) -> std::io::Result<()> {
    let mut conn = lock(conn);
    conn.writer().write_all(bytes)?;
    let mut sock = sock;
    while conn.wants_write() {
        conn.write_tls(&mut sock)?;
    }
    Ok(())
}

/// Reads from the socket, decrypts and hands out frames until the
/// connection ends; returns why.
fn read_loop(
    shared: &Shared,
    conn: &Mutex<ClientConnection>,
    sock: &TcpStream,
    mut frames: FrameReader,
) -> CoordError {
    let mut refused = HashSet::new();
    let mut buf = vec![0u8; 16 * 1024];
    let mut plain = vec![0u8; 16 * 1024];
    // Bytes rustls already decrypted during the upgrade come first.
    let mut incoming: Vec<u8> = Vec::new();
    loop {
        // Feed what was read to rustls and take out the plaintext.
        let mut data: &[u8] = &incoming;
        loop {
            let closed = {
                let mut c = lock(conn);
                if !data.is_empty() {
                    if let Err(e) = c.read_tls(&mut data) {
                        return CoordError::Io(e.to_string());
                    }
                }
                let state = match c.process_new_packets() {
                    Ok(state) => state,
                    Err(e) => return CoordError::Tls(e.to_string()),
                };
                loop {
                    match c.reader().read(&mut plain) {
                        Ok(0) => break,
                        Ok(n) => frames.push(&plain[..n]),
                        Err(e) if e.kind() == ErrorKind::WouldBlock => break,
                        Err(e) => return CoordError::Io(e.to_string()),
                    }
                }
                let mut out = sock;
                while c.wants_write() {
                    if let Err(e) = c.write_tls(&mut out) {
                        return CoordError::Io(e.to_string());
                    }
                }
                state.peer_has_closed()
            };
            if let Some(error) = hand_out(shared, &mut frames, &mut refused) {
                return error;
            }
            if closed {
                return CoordError::Io("the coordinator closed the relay connection".into());
            }
            if data.is_empty() {
                break;
            }
        }
        if shared.stopping() {
            return CoordError::Io("stopped".into());
        }
        let n = match (&*sock).read(&mut buf) {
            Ok(0) => return CoordError::Io("the coordinator closed the relay connection".into()),
            Ok(n) => n,
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                return CoordError::Io(format!(
                    "no answer from the relay for {} s",
                    IDLE_TIMEOUT.as_secs()
                ))
            }
            Err(e) => return CoordError::Io(e.to_string()),
        };
        incoming.clear();
        incoming.extend_from_slice(&buf[..n]);
    }
}

/// Passes on every complete frame; `Some(error)` for a frame the
/// coordinator must not send or one that does not decode.
fn hand_out(
    shared: &Shared,
    frames: &mut FrameReader,
    refused: &mut HashSet<(DeviceId, RefuseReason)>,
) -> Option<CoordError> {
    loop {
        match frames.next_frame() {
            Ok(None) => return None,
            Ok(Some(Frame::Deliver { from, payload })) => {
                shared.emit(RelayInbound::Deliver { from, payload });
            }
            Ok(Some(Frame::Refused { to, reason })) => {
                if refused.insert((to, reason)) {
                    shared.emit(RelayInbound::Event(RelayEvent::Refused { to, reason }));
                }
            }
            Ok(Some(Frame::KeepAlive)) => {}
            Ok(Some(Frame::Send { .. })) => {
                return Some(CoordError::BadResponse(
                    "the relay sent a frame only devices may send".into(),
                ))
            }
            Err(e) => return Some(CoordError::BadResponse(e.to_string())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nexus_core::proto::ErrorCode;

    #[test]
    fn the_upgrade_request_carries_the_secret_and_the_protocol() {
        let req = String::from_utf8(upgrade_request(
            "example.duckdns.org:8443",
            &Secret::new("s3cret"),
        ))
        .unwrap();
        assert!(req.starts_with("GET /v1/relay HTTP/1.1\r\n"));
        assert!(req.contains("Host: example.duckdns.org:8443\r\n"));
        assert!(req.contains("Authorization: Bearer s3cret\r\n"));
        assert!(req.contains("Connection: Upgrade\r\nUpgrade: arcadia-relay/1\r\n"));
        assert!(req.ends_with("\r\n\r\n"));
    }

    #[test]
    fn a_101_with_the_relay_protocol_starts_the_frames() {
        let head = b"HTTP/1.1 101 Switching Protocols\r\nconnection: upgrade\r\nupgrade: arcadia-relay/1\r\ndate: x\r\n\r\n";
        let mut raw = head.to_vec();
        raw.extend_from_slice(&[4, 0, 0]);
        assert_eq!(parse_upgrade_response(&raw, false), Ok(Some(head.len())));
        assert_eq!(parse_upgrade_response(&head[..20], false), Ok(None));
        assert!(parse_upgrade_response(&head[..20], true).is_err());
        let ws = b"HTTP/1.1 101 Switching Protocols\r\nUpgrade: websocket\r\n\r\n";
        assert!(matches!(
            parse_upgrade_response(ws, false),
            Err(CoordError::BadResponse(_))
        ));
    }

    #[test]
    fn refusals_keep_the_api_error_code() {
        let raw = b"HTTP/1.1 401 Unauthorized\r\ncontent-type: application/json\r\ncontent-length: 24\r\n\r\n{\"error\":\"unauthorized\"}";
        let error = parse_upgrade_response(raw, false).unwrap_err();
        assert_eq!(error.code(), Some(ErrorCode::Unauthorized));
        // Body not complete yet: wait.
        assert_eq!(
            parse_upgrade_response(&raw[..raw.len() - 3], false),
            Ok(None)
        );
        let old = b"HTTP/1.1 404 Not Found\r\ncontent-length: 21\r\n\r\n{\"error\":\"not_found\"}";
        assert_eq!(
            parse_upgrade_response(old, false).unwrap_err().code(),
            Some(ErrorCode::NotFound)
        );
        assert!(parse_upgrade_response(b"SSH-2.0-x\r\n\r\n", false).is_err());
        assert!(parse_upgrade_response(&vec![b'a'; MAX_HEAD + 1], false).is_err());
    }

    #[test]
    fn backoff_doubles_up_to_a_minute() {
        let s = Duration::from_secs;
        assert_eq!(backoff(0), s(1));
        assert_eq!(backoff(1), s(1));
        assert_eq!(backoff(2), s(2));
        assert_eq!(backoff(4), s(8));
        assert_eq!(backoff(7), s(60));
        assert_eq!(backoff(u32::MAX), MAX_BACKOFF);
    }

    #[test]
    fn oversize_or_empty_datagrams_are_dropped_without_connecting() {
        let coord = CoordClient::new("127.0.0.1:9", &"ab".repeat(32)).unwrap();
        let (client, _rx) = RelayClient::new(coord, Secret::new("x"));
        client.send(DeviceId(2), vec![]);
        client.send(DeviceId(2), vec![0; relay::MAX_PAYLOAD + 1]);
        assert_eq!(client.dropped(), 2);
        assert!(!client.is_started());
        assert!(!client.is_connected());
    }

    #[test]
    fn an_unreachable_relay_reports_and_retries() {
        // Port 9 on localhost: nothing listens, connections fail at once.
        let coord = CoordClient::new("127.0.0.1:9", &"ab".repeat(32))
            .unwrap()
            .with_timeout(Duration::from_secs(2));
        let (client, rx) = RelayClient::new(coord, Secret::new("x"));
        client.send(DeviceId(2), vec![1, 2, 3]);
        assert!(client.is_started());
        let event = rx.recv_timeout(Duration::from_secs(10)).unwrap();
        assert!(
            matches!(
                event,
                RelayInbound::Event(RelayEvent::Disconnected {
                    error: CoordError::Connect { .. },
                    retry_in
                }) if retry_in == Duration::from_secs(1)
            ),
            "{event:?}"
        );
        client.stop();
    }
}
