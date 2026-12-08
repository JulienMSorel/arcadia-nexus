//! The relay server: forwards already-encrypted WireGuard datagrams
//! between two devices that cannot reach each other directly. Each device
//! keeps one relay connection (`GET /v1/relay`, upgraded, see
//! [`nexus_core::proto::relay`] for the protocol); a `Send` frame from one
//! becomes a `Deliver` frame on the other's connection.
//!
//! The coordinator never looks inside a payload (CLAUDE.md rule 2) and
//! forwards only between devices [`relay::may_relay`] allows, checked
//! against the devices in the store (cached per connection, refreshed
//! every [`POLICY_TTL`], and sooner for a target it does not know yet).
//! Each connection has a queue of [`QUEUE_LEN`] frames; when it is full,
//! frames are dropped like UDP datagrams. A new connection of a device
//! replaces (closes) its old one.
//!
//! Pure parts with unit tests: [`relay_targets`], [`needs_refresh`],
//! [`Refusals`]. The rest is the tokio glue.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use nexus_core::device::DeviceId;
use nexus_core::proto::relay::{self, Frame, FrameError, FrameReader, RefuseReason};
use nexus_core::proto::DeviceRecord;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};

use crate::store::Store;

/// Frames waiting to be written to one device; more are dropped.
pub const QUEUE_LEN: usize = 256;
/// A connection that sends nothing for this long is closed (devices send
/// a keepalive every 25 s).
pub const IDLE_TIMEOUT: Duration = Duration::from_secs(90);
/// How long a connection trusts its list of allowed targets.
pub const POLICY_TTL: Duration = Duration::from_secs(30);
/// A target not in the list is looked up again after this long (a device
/// that registered a moment ago).
pub const POLICY_MISS_REFRESH: Duration = Duration::from_secs(5);
/// At most one `Refused` frame per target per this long.
pub const REFUSAL_EVERY: Duration = Duration::from_secs(5);
/// Time the writer gets to finish after the reader stopped.
const WRITER_GRACE: Duration = Duration::from_secs(5);
const READ_BUF: usize = 16 * 1024;
/// Bytes written in one go when frames are waiting.
const WRITE_BATCH: usize = 16 * 1024;
/// Refusal timestamps kept per connection before starting over.
const MAX_REFUSALS: usize = 1024;

/// Why a relay connection ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloseReason {
    /// The device closed it.
    Closed,
    /// A newer connection of the same device took over.
    Replaced,
    /// Nothing received for [`IDLE_TIMEOUT`].
    Idle,
    /// A frame that does not decode.
    Malformed(FrameError),
    /// A frame only the coordinator may send (`Deliver`, `Refused`).
    Unexpected,
    /// The device is no longer registered.
    Removed,
    /// The connection broke.
    Io(String),
}

impl fmt::Display for CloseReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CloseReason::Closed => write!(f, "closed by the device"),
            CloseReason::Replaced => write!(f, "replaced by a new connection"),
            CloseReason::Idle => write!(f, "silent for {} s", IDLE_TIMEOUT.as_secs()),
            CloseReason::Malformed(e) => write!(f, "{e}"),
            CloseReason::Unexpected => write!(f, "unexpected frame"),
            CloseReason::Removed => write!(f, "device no longer registered"),
            CloseReason::Io(e) => write!(f, "{e}"),
        }
    }
}

/// What the relay reports for the coordinator's console. Device ids and
/// names only, never addresses (CLAUDE.md rule 1).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RelayEvent {
    Connected {
        device: DeviceId,
        name: String,
    },
    Disconnected {
        device: DeviceId,
        name: String,
        reason: CloseReason,
    },
    /// The first frame a device sent to a target it may not relay to
    /// (once per target and connection).
    NotAllowed {
        device: DeviceId,
        name: String,
        to: DeviceId,
    },
}

/// Where relay events go.
pub type RelayLog = Arc<dyn Fn(RelayEvent) + Send + Sync>;

/// A log that drops everything.
pub fn quiet_log() -> RelayLog {
    Arc::new(|_| {})
}

/// The devices `me` may relay to, out of every registered device; `None`
/// when `me` is no longer registered.
pub fn relay_targets(me: DeviceId, all: &[DeviceRecord]) -> Option<HashSet<DeviceId>> {
    let me = all.iter().find(|d| d.device_id == me)?.device();
    Some(
        all.iter()
            .filter(|d| relay::may_relay(&me, &d.device()))
            .map(|d| d.device_id)
            .collect(),
    )
}

/// Should a connection reload its allowed targets? Always the first time,
/// after [`POLICY_TTL`], and after [`POLICY_MISS_REFRESH`] when the
/// target is not in the list (`hit` false).
pub fn needs_refresh(fetched: Option<Instant>, now: Instant, hit: bool) -> bool {
    match fetched {
        None => true,
        Some(at) => {
            let age = now.saturating_duration_since(at);
            age >= POLICY_TTL || (!hit && age >= POLICY_MISS_REFRESH)
        }
    }
}

/// Limits `Refused` frames to one per target per [`REFUSAL_EVERY`].
#[derive(Debug, Default)]
pub struct Refusals {
    last: HashMap<DeviceId, Instant>,
}

impl Refusals {
    /// True when a refusal for `to` may be sent now (and records it).
    pub fn allow(&mut self, to: DeviceId, now: Instant) -> bool {
        if let Some(at) = self.last.get(&to) {
            if now.saturating_duration_since(*at) < REFUSAL_EVERY {
                return false;
            }
        }
        if self.last.len() >= MAX_REFUSALS {
            self.last.clear();
        }
        self.last.insert(to, now);
        true
    }
}

/// What happened to a frame handed to [`RelayHub::deliver`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    Queued,
    /// The target's queue is full: dropped.
    QueueFull,
    /// The target has no relay connection.
    Offline,
}

struct Conn {
    id: u64,
    tx: mpsc::Sender<Frame>,
    /// Stops the connection's reader: dropped when the connection is
    /// replaced ([`CloseReason::Replaced`]), or sent a reason
    /// ([`RelayHub::disconnect`]).
    kick: oneshot::Sender<CloseReason>,
}

/// The live relay connections, one per device.
pub struct RelayHub {
    conns: Mutex<HashMap<DeviceId, Conn>>,
    next_id: AtomicU64,
    dropped: AtomicU64,
    log: RelayLog,
}

impl RelayHub {
    pub fn new(log: RelayLog) -> Self {
        RelayHub {
            conns: Mutex::new(HashMap::new()),
            next_id: AtomicU64::new(1),
            dropped: AtomicU64::new(0),
            log,
        }
    }

    fn conns(&self) -> MutexGuard<'_, HashMap<DeviceId, Conn>> {
        self.conns.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// Registers a connection of `device`, closing the one it had.
    fn attach(
        &self,
        device: DeviceId,
        tx: mpsc::Sender<Frame>,
        kick: oneshot::Sender<CloseReason>,
    ) -> u64 {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        self.conns().insert(device, Conn { id, tx, kick });
        id
    }

    /// Closes the relay connection of `device` (removed from the
    /// network); true when it had one. Frames already queued for it are
    /// dropped.
    pub fn disconnect(&self, device: DeviceId) -> bool {
        match self.conns().remove(&device) {
            Some(conn) => {
                let _ = conn.kick.send(CloseReason::Removed);
                true
            }
            None => false,
        }
    }

    /// Forgets connection `id` of `device`, unless a newer one replaced it.
    fn detach(&self, device: DeviceId, id: u64) {
        let mut conns = self.conns();
        if conns.get(&device).is_some_and(|c| c.id == id) {
            conns.remove(&device);
        }
    }

    /// Queues `frame` on the connection of `to`.
    pub fn deliver(&self, to: DeviceId, frame: Frame) -> Delivery {
        let tx = match self.conns().get(&to) {
            Some(conn) => conn.tx.clone(),
            None => return Delivery::Offline,
        };
        match tx.try_send(frame) {
            Ok(()) => Delivery::Queued,
            Err(mpsc::error::TrySendError::Full(_)) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                Delivery::QueueFull
            }
            Err(mpsc::error::TrySendError::Closed(_)) => Delivery::Offline,
        }
    }

    /// Devices with a relay connection now, sorted.
    pub fn connected(&self) -> Vec<DeviceId> {
        let mut ids: Vec<DeviceId> = self.conns().keys().copied().collect();
        ids.sort();
        ids
    }

    /// Frames dropped because a queue was full, since the start.
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    fn log(&self, event: RelayEvent) {
        (self.log)(event);
    }
}

/// Serves one upgraded relay connection of device `me` until it ends.
pub async fn run_connection<IO>(hub: Arc<RelayHub>, store: Arc<Store>, me: DeviceRecord, io: IO)
where
    IO: AsyncRead + AsyncWrite + Unpin + Send + 'static,
{
    let (rd, wr) = tokio::io::split(io);
    let (tx, rx) = mpsc::channel(QUEUE_LEN);
    let (kick_tx, kick_rx) = oneshot::channel();
    let id = hub.attach(me.device_id, tx.clone(), kick_tx);
    hub.log(RelayEvent::Connected {
        device: me.device_id,
        name: me.name.clone(),
    });
    let writer = tokio::spawn(write_loop(wr, rx));
    let reason = read_loop(&hub, &store, &me, rd, &tx, kick_rx).await;
    hub.detach(me.device_id, id);
    drop(tx);
    let abort = writer.abort_handle();
    if tokio::time::timeout(WRITER_GRACE, writer).await.is_err() {
        abort.abort();
    }
    hub.log(RelayEvent::Disconnected {
        device: me.device_id,
        name: me.name.clone(),
        reason,
    });
}

/// Writes queued frames until every sender is gone, then closes.
async fn write_loop<W: AsyncWrite + Unpin>(mut wr: W, mut rx: mpsc::Receiver<Frame>) {
    let mut buf = Vec::with_capacity(WRITE_BATCH + relay::MAX_FRAME);
    while let Some(frame) = rx.recv().await {
        buf.clear();
        // Only frames that decoded (or the coordinator's own) get here,
        // so encoding cannot fail; a failure would just drop the frame.
        let _ = frame.encode_into(&mut buf);
        while buf.len() < WRITE_BATCH {
            match rx.try_recv() {
                Ok(frame) => {
                    let _ = frame.encode_into(&mut buf);
                }
                Err(_) => break,
            }
        }
        if wr.write_all(&buf).await.is_err() || wr.flush().await.is_err() {
            return;
        }
    }
    let _ = wr.shutdown().await;
}

/// The targets one connection may relay to.
#[derive(Default)]
struct Policy {
    allowed: HashSet<DeviceId>,
    fetched: Option<Instant>,
}

impl Policy {
    /// May `me` relay to `to`? `Err` when `me` is no longer registered.
    async fn allows(
        &mut self,
        me: DeviceId,
        to: DeviceId,
        store: &Arc<Store>,
        now: Instant,
    ) -> Result<bool, CloseReason> {
        if needs_refresh(self.fetched, now, self.allowed.contains(&to)) {
            self.refresh(me, store, now).await?;
        }
        Ok(self.allowed.contains(&to))
    }

    /// Reloads the list when it is older than [`POLICY_TTL`] (on
    /// keepalives, so a device removed from the command line, outside
    /// `serve`, is closed even if it sends nothing else).
    async fn refresh_if_stale(
        &mut self,
        me: DeviceId,
        store: &Arc<Store>,
        now: Instant,
    ) -> Result<(), CloseReason> {
        if needs_refresh(self.fetched, now, true) {
            self.refresh(me, store, now).await?;
        }
        Ok(())
    }

    async fn refresh(
        &mut self,
        me: DeviceId,
        store: &Arc<Store>,
        now: Instant,
    ) -> Result<(), CloseReason> {
        let store = store.clone();
        let all = tokio::task::spawn_blocking(move || store.devices()).await;
        self.fetched = Some(now);
        // On a database error the last list stays in use.
        if let Ok(Ok(all)) = all {
            self.allowed = relay_targets(me, &all).ok_or(CloseReason::Removed)?;
        }
        Ok(())
    }
}

async fn read_loop<R: AsyncRead + Unpin>(
    hub: &RelayHub,
    store: &Arc<Store>,
    me: &DeviceRecord,
    mut rd: R,
    own: &mpsc::Sender<Frame>,
    mut kick: oneshot::Receiver<CloseReason>,
) -> CloseReason {
    let mut reader = FrameReader::new();
    let mut buf = vec![0u8; READ_BUF];
    let mut policy = Policy::default();
    let mut refusals = Refusals::default();
    let mut logged = HashSet::new();
    loop {
        let read = tokio::select! {
            // Sender dropped: a newer connection replaced this one.
            reason = &mut kick => return reason.unwrap_or(CloseReason::Replaced),
            read = tokio::time::timeout(IDLE_TIMEOUT, rd.read(&mut buf)) => read,
        };
        let n = match read {
            Err(_) => return CloseReason::Idle,
            Ok(Ok(0)) => return CloseReason::Closed,
            Ok(Ok(n)) => n,
            Ok(Err(e)) => return CloseReason::Io(e.to_string()),
        };
        reader.push(&buf[..n]);
        loop {
            let frame = match reader.next_frame() {
                Ok(Some(frame)) => frame,
                Ok(None) => break,
                Err(e) => return CloseReason::Malformed(e),
            };
            match frame {
                Frame::Send { to, payload } => {
                    let now = Instant::now();
                    let reason = match policy.allows(me.device_id, to, store, now).await {
                        Err(reason) => return reason,
                        Ok(true) => {
                            let deliver = Frame::Deliver {
                                from: me.device_id,
                                payload,
                            };
                            match hub.deliver(to, deliver) {
                                Delivery::Queued | Delivery::QueueFull => continue,
                                Delivery::Offline => RefuseReason::Offline,
                            }
                        }
                        Ok(false) => {
                            if logged.insert(to) {
                                hub.log(RelayEvent::NotAllowed {
                                    device: me.device_id,
                                    name: me.name.clone(),
                                    to,
                                });
                            }
                            RefuseReason::NotAllowed
                        }
                    };
                    if refusals.allow(to, now) {
                        let _ = own.try_send(Frame::Refused { to, reason });
                    }
                }
                Frame::KeepAlive => {
                    if let Err(reason) = policy
                        .refresh_if_stale(me.device_id, store, Instant::now())
                        .await
                    {
                        return reason;
                    }
                    let _ = own.try_send(Frame::KeepAlive);
                }
                Frame::Deliver { .. } | Frame::Refused { .. } => return CloseReason::Unexpected,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nexus_core::device::Role;
    use nexus_core::identity::PublicKey;
    use std::net::Ipv4Addr;

    fn record(id: u64, role: Role) -> DeviceRecord {
        DeviceRecord {
            device_id: DeviceId(id),
            name: format!("Device {id}"),
            public_key: PublicKey::from_bytes([id as u8; 32]),
            virtual_ip: Ipv4Addr::new(100, 64, 0, id as u8),
            role,
            endpoint: None,
            endpoint_updated: None,
        }
    }

    fn ids(set: Option<HashSet<DeviceId>>) -> Vec<u64> {
        let mut v: Vec<u64> = set.unwrap().into_iter().map(|d| d.0).collect();
        v.sort();
        v
    }

    #[test]
    fn targets_follow_the_relay_rule() {
        let all = vec![
            record(1, Role::Owner),
            record(2, Role::Owner),
            record(3, Role::guest([(DeviceId(1), [25565])])),
            record(4, Role::guest([(DeviceId(1), [25565])])),
        ];
        assert_eq!(ids(relay_targets(DeviceId(1), &all)), [2, 3, 4]);
        // The laptop has no guest with ports on it.
        assert_eq!(ids(relay_targets(DeviceId(2), &all)), [1]);
        // A guest: only the PC, never the laptop or the other guest.
        assert_eq!(ids(relay_targets(DeviceId(3), &all)), [1]);
        assert_eq!(relay_targets(DeviceId(9), &all), None);
    }

    #[test]
    fn policy_refresh_rule() {
        let t0 = Instant::now();
        assert!(needs_refresh(None, t0, true));
        assert!(!needs_refresh(Some(t0), t0 + Duration::from_secs(4), false));
        assert!(needs_refresh(Some(t0), t0 + POLICY_MISS_REFRESH, false));
        assert!(!needs_refresh(Some(t0), t0 + Duration::from_secs(29), true));
        assert!(needs_refresh(Some(t0), t0 + POLICY_TTL, true));
    }

    #[test]
    fn refusals_are_rate_limited_per_target() {
        let t0 = Instant::now();
        let mut r = Refusals::default();
        assert!(r.allow(DeviceId(2), t0));
        assert!(!r.allow(DeviceId(2), t0 + Duration::from_secs(1)));
        assert!(r.allow(DeviceId(3), t0 + Duration::from_secs(1)));
        assert!(r.allow(DeviceId(2), t0 + REFUSAL_EVERY));
        for i in 0..(MAX_REFUSALS as u64 + 10) {
            r.allow(DeviceId(100 + i), t0);
        }
        assert!(r.last.len() <= MAX_REFUSALS);
    }

    #[tokio::test]
    async fn hub_delivers_replaces_and_drops_when_full() {
        let hub = RelayHub::new(quiet_log());
        assert_eq!(
            hub.deliver(DeviceId(2), Frame::KeepAlive),
            Delivery::Offline
        );

        let (tx, mut rx) = mpsc::channel(2);
        let (kick, mut kicked) = oneshot::channel();
        let first = hub.attach(DeviceId(2), tx, kick);
        assert_eq!(hub.connected(), [DeviceId(2)]);
        assert_eq!(hub.deliver(DeviceId(2), Frame::KeepAlive), Delivery::Queued);
        assert_eq!(hub.deliver(DeviceId(2), Frame::KeepAlive), Delivery::Queued);
        assert_eq!(
            hub.deliver(DeviceId(2), Frame::KeepAlive),
            Delivery::QueueFull
        );
        assert_eq!(hub.dropped(), 1);
        assert_eq!(rx.recv().await, Some(Frame::KeepAlive));

        // A second connection replaces the first and kicks it.
        let (tx2, mut rx2) = mpsc::channel(2);
        let (kick2, _kicked2) = oneshot::channel();
        let second = hub.attach(DeviceId(2), tx2, kick2);
        assert_eq!(
            kicked.try_recv(),
            Err(oneshot::error::TryRecvError::Closed),
            "old connection told to stop"
        );
        hub.detach(DeviceId(2), first);
        assert_eq!(hub.connected(), [DeviceId(2)], "old detach is a no-op");
        assert_eq!(hub.deliver(DeviceId(2), Frame::KeepAlive), Delivery::Queued);
        assert_eq!(rx2.recv().await, Some(Frame::KeepAlive));
        hub.detach(DeviceId(2), second);
        assert!(hub.connected().is_empty());

        // A removed device's connection is told why it closes.
        let (tx3, _rx3) = mpsc::channel(2);
        let (kick3, mut kicked3) = oneshot::channel();
        hub.attach(DeviceId(3), tx3, kick3);
        assert!(hub.disconnect(DeviceId(3)));
        assert_eq!(kicked3.try_recv(), Ok(CloseReason::Removed));
        assert!(hub.connected().is_empty());
        assert!(!hub.disconnect(DeviceId(3)));
        assert_eq!(
            hub.deliver(DeviceId(3), Frame::KeepAlive),
            Delivery::Offline
        );
    }

    #[test]
    fn close_reasons_read_well() {
        assert!(CloseReason::Idle.to_string().contains("90"));
        assert!(CloseReason::Malformed(FrameError::UnknownKind(7))
            .to_string()
            .contains('7'));
    }
}
