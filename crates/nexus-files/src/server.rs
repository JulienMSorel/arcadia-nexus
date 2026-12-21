//! The file server: TCP on this device's virtual IP, a thread per
//! connection, owner devices only.
//!
//! The server has no coordinator code: the agent hands it a
//! [`AllowedCallers`] handle (from `nexus_core::files::allowed_callers` at
//! every sync) and a [`SharedShares`] handle (from `shares.toml`), and
//! changes them while it runs; every request looks them up again, so a
//! removed device or share stops at once.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::io::{self, Read, Write};
use std::net::{IpAddr, Ipv4Addr, Shutdown, SocketAddr, SocketAddrV4, TcpListener, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use nexus_core::files::{
    Caller, ErrorCode, Reply, Request, Response, Share, ShareInfo, MAGIC, MAX_LIST_PAGE,
    MAX_REQUEST_FRAME, MAX_RESPONSE_FRAME, PROTOCOL_VERSION,
};
use nexus_core::vip::is_device_ip;

use crate::fsops::{check_sha256, purge_expired, OpError, OpResult, ShareFs};
use crate::limits::{Counters, Limits};
use crate::wire::{read_frame, read_magic, write_frame, ReadError};

/// Who may call: virtual IP → device. Cheap to clone; all clones share
/// the same set.
#[derive(Debug, Clone, Default)]
pub struct AllowedCallers(Arc<RwLock<BTreeMap<Ipv4Addr, Caller>>>);

impl AllowedCallers {
    pub fn new(callers: BTreeMap<Ipv4Addr, Caller>) -> Self {
        Self(Arc::new(RwLock::new(callers)))
    }

    /// Replaces the set (the agent calls this after every sync).
    pub fn set(&self, callers: BTreeMap<Ipv4Addr, Caller>) {
        *self.0.write().unwrap_or_else(|e| e.into_inner()) = callers;
    }

    pub fn get(&self, ip: Ipv4Addr) -> Option<Caller> {
        self.0
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .get(&ip)
            .cloned()
    }
}

/// The shares being served. Cheap to clone; all clones share the list.
#[derive(Debug, Clone, Default)]
pub struct SharedShares(Arc<RwLock<Vec<Share>>>);

impl SharedShares {
    pub fn new(shares: Vec<Share>) -> Self {
        Self(Arc::new(RwLock::new(shares)))
    }

    /// Replaces the list (after `shares.toml` changes).
    pub fn set(&self, shares: Vec<Share>) {
        *self.0.write().unwrap_or_else(|e| e.into_inner()) = shares;
    }

    pub fn get(&self, id: &str) -> Option<Share> {
        self.0
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .find(|s| s.id == id)
            .cloned()
    }

    pub fn all(&self) -> Vec<Share> {
        self.0.read().unwrap_or_else(|e| e.into_inner()).clone()
    }
}

/// How to run the server.
#[derive(Debug, Clone)]
pub struct ServerOptions {
    /// This device's virtual IP and [`nexus_core::files::DEFAULT_PORT`].
    /// An unspecified address (0.0.0.0) is refused.
    pub bind: SocketAddrV4,
    /// The agent's trash folder (`<data dir>/trash`), one subfolder per
    /// share. Never served, even when a share contains it.
    pub trash_dir: PathBuf,
    /// Folders never served, listed, moved or deleted even when a share
    /// contains them: always the agent data folder (it holds the device's
    /// private key).
    pub protected: Vec<PathBuf>,
    pub limits: Limits,
}

/// Why a connection was dropped before any byte.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefuseReason {
    /// Not an owner device in the current peers list (a guest, an unknown
    /// address).
    NotAllowed,
    /// This device's own address.
    OwnAddress,
    /// Not IPv4 (virtual IPs are IPv4).
    NotIpv4,
}

/// What the server reports. Lines are safe to log: share ids and relative
/// paths at most (only in [`ServerEvent::Request`], debug level), never
/// file contents or local paths.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServerEvent {
    Listening(SocketAddrV4),
    Refused {
        caller: IpAddr,
        reason: RefuseReason,
    },
    /// Over the connection limits; answered `busy` and closed.
    TooManyConnections {
        caller: Ipv4Addr,
    },
    /// One request (debug level).
    Request {
        caller: Ipv4Addr,
        op: &'static str,
        share: Option<String>,
        path: Option<String>,
    },
    /// A request answered with an error.
    Failed {
        caller: Ipv4Addr,
        op: &'static str,
        code: ErrorCode,
    },
    /// A connection ended on an error (timeout, reset, bad frame).
    ConnectionError {
        caller: Ipv4Addr,
        error: String,
    },
    /// Expired trash items purged.
    Purged {
        count: u32,
    },
}

impl ServerEvent {
    /// Only for debug logs.
    pub fn is_debug(&self) -> bool {
        matches!(self, ServerEvent::Request { .. })
    }
}

impl fmt::Display for ServerEvent {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ServerEvent::Listening(addr) => write!(f, "file service listening on {addr}"),
            ServerEvent::Refused { caller, reason } => {
                write!(f, "file service refused {caller}: {reason:?}")
            }
            ServerEvent::TooManyConnections { caller } => {
                write!(f, "file service: too many connections from {caller}")
            }
            ServerEvent::Request {
                caller,
                op,
                share,
                path,
            } => write!(
                f,
                "file service: {caller} {op} {}:{}",
                share.as_deref().unwrap_or("-"),
                path.as_deref().unwrap_or("")
            ),
            ServerEvent::Failed { caller, op, code } => {
                write!(f, "file service: {caller} {op} failed: {code}")
            }
            ServerEvent::ConnectionError { caller, error } => {
                write!(f, "file service: connection from {caller} ended: {error}")
            }
            ServerEvent::Purged { count } => {
                write!(f, "file service: purged {count} expired trash items")
            }
        }
    }
}

/// Where events go. Called from several threads.
pub type Notify = Arc<dyn Fn(ServerEvent) + Send + Sync>;

/// A running server; stops when dropped.
pub struct FileServer {
    addr: SocketAddrV4,
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
}

impl FileServer {
    pub fn local_addr(&self) -> SocketAddrV4 {
        self.addr
    }

    /// Stops accepting and waits for the accept loop. Open connections
    /// serve nothing more: a running transfer stops at its next block, an
    /// idle connection closes at its next request or timeout.
    pub fn shutdown(mut self) {
        self.stop_now();
    }

    fn stop_now(&mut self) {
        self.shared.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for FileServer {
    fn drop(&mut self) {
        self.stop_now();
    }
}

struct Shared {
    stop: AtomicBool,
    own_ip: Ipv4Addr,
    callers: AllowedCallers,
    shares: SharedShares,
    trash_dir: PathBuf,
    protected: Vec<PathBuf>,
    limits: Limits,
    counters: Mutex<Counters>,
    /// Uploads running: (share id, lowercase path).
    uploads: Mutex<HashSet<(String, String)>>,
    notify: Notify,
}

impl Shared {
    fn counters(&self) -> std::sync::MutexGuard<'_, Counters> {
        self.counters.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// May this transfer go on? Checked for every block, so stopping the
    /// server, removing the caller, or removing or changing the share ends
    /// a long transfer at once.
    fn still_serving(&self, ip: Ipv4Addr, share: &Share) -> Result<(), Failure> {
        if self.stop.load(Ordering::SeqCst)
            || self.callers.get(ip).is_none()
            || self.shares.get(&share.id).as_ref() != Some(share)
        {
            return Err(Failure::Fatal("no longer served".into()));
        }
        Ok(())
    }
}

/// Bytes moved between two checks of a running transfer.
const BLOCK: usize = 64 * 1024;

/// How long a client may take to notice an error answer in the middle of
/// what it sends.
const DRAIN: Duration = Duration::from_secs(2);

/// How often expired trash items are purged.
const PURGE_EVERY: Duration = Duration::from_secs(60 * 60);

/// How long the accept loop sleeps when there is nothing to accept.
const ACCEPT_POLL: Duration = Duration::from_millis(50);

/// Starts the server on `options.bind`.
pub fn start(
    options: ServerOptions,
    callers: AllowedCallers,
    shares: SharedShares,
    notify: Notify,
) -> io::Result<FileServer> {
    // Loopback is for tests: no other device can reach it.
    if !is_device_ip(*options.bind.ip()) && !options.bind.ip().is_loopback() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "the file service binds to the virtual IP only",
        ));
    }
    let listener = TcpListener::bind(options.bind)?;
    listener.set_nonblocking(true)?;
    let addr = match listener.local_addr()? {
        SocketAddr::V4(a) => a,
        SocketAddr::V6(_) => return Err(io::Error::other("bound to IPv6")),
    };
    let shared = Arc::new(Shared {
        stop: AtomicBool::new(false),
        own_ip: *addr.ip(),
        callers,
        shares,
        trash_dir: options.trash_dir,
        protected: options.protected,
        counters: Mutex::new(Counters::new(options.limits.clone())),
        limits: options.limits,
        uploads: Mutex::new(HashSet::new()),
        notify,
    });
    let thread = {
        let shared = shared.clone();
        thread::Builder::new()
            .name("nexus-files-accept".into())
            .spawn(move || accept_loop(listener, shared))?
    };
    (shared.notify)(ServerEvent::Listening(addr));
    Ok(FileServer {
        addr,
        shared,
        thread: Some(thread),
    })
}

fn now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn purge_all(shared: &Shared) {
    let count = purge_expired(&shared.trash_dir, now_secs());
    if count > 0 {
        (shared.notify)(ServerEvent::Purged { count });
    }
}

fn accept_loop(listener: TcpListener, shared: Arc<Shared>) {
    let mut next_purge = Instant::now();
    while !shared.stop.load(Ordering::SeqCst) {
        if Instant::now() >= next_purge {
            purge_all(&shared);
            next_purge = Instant::now() + PURGE_EVERY;
        }
        match listener.accept() {
            Ok((stream, peer)) => accept(stream, peer, &shared),
            // Nothing to accept, or an error caused by one bad connection
            // (reset before accept, out of handles): try again shortly.
            Err(_) => thread::sleep(ACCEPT_POLL),
        }
    }
}

fn accept(stream: TcpStream, peer: SocketAddr, shared: &Arc<Shared>) {
    let refuse = |reason| {
        let _ = stream.shutdown(Shutdown::Both);
        (shared.notify)(ServerEvent::Refused {
            caller: peer.ip(),
            reason,
        });
    };
    let ip = match peer.ip() {
        IpAddr::V4(ip) => ip,
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(ip) => ip,
            None => return refuse(RefuseReason::NotIpv4),
        },
    };
    if ip == shared.own_ip {
        return refuse(RefuseReason::OwnAddress);
    }
    if shared.callers.get(ip).is_none() {
        return refuse(RefuseReason::NotAllowed);
    }
    let admitted = shared.counters().open(ip, Instant::now());
    let conn = shared.clone();
    let spawned = thread::Builder::new()
        .name("nexus-files-conn".into())
        .spawn(move || {
            let result = if admitted {
                serve(stream, ip, &conn)
            } else {
                (conn.notify)(ServerEvent::TooManyConnections { caller: ip });
                answer_busy(stream, &conn.limits)
            };
            if admitted {
                conn.counters().close(ip);
            }
            if let Err(error) = result {
                (conn.notify)(ServerEvent::ConnectionError { caller: ip, error });
            }
        });
    if spawned.is_err() && admitted {
        // No thread (the stream went with the closure): give the slot back.
        shared.counters().close(ip);
    }
}

/// Greets, reads the first request and answers `busy`.
fn answer_busy(mut stream: TcpStream, limits: &Limits) -> Result<(), String> {
    prepare(&stream, limits).map_err(|e| e.to_string())?;
    if !handshake(&mut stream).map_err(|e| e.to_string())? {
        return Ok(());
    }
    let _ = read_frame::<serde_json::Value>(&mut stream, MAX_REQUEST_FRAME);
    let busy = Response::error(ErrorCode::Busy, "too many connections");
    let _ = write_frame(&mut stream, &busy, MAX_RESPONSE_FRAME);
    let _ = stream.shutdown(Shutdown::Both);
    Ok(())
}

fn prepare(stream: &TcpStream, limits: &Limits) -> io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_nodelay(true)?;
    stream.set_read_timeout(Some(limits.handshake_timeout))?;
    stream.set_write_timeout(Some(limits.io_timeout))
}

/// Reads the client's magic and answers with ours; false on a wrong magic.
fn handshake(stream: &mut TcpStream) -> io::Result<bool> {
    if !read_magic(stream)? {
        let _ = stream.shutdown(Shutdown::Both);
        return Ok(false);
    }
    stream.write_all(&MAGIC)?;
    Ok(true)
}

fn serve(mut stream: TcpStream, ip: Ipv4Addr, shared: &Shared) -> Result<(), String> {
    let limits = &shared.limits;
    prepare(&stream, limits).map_err(|e| e.to_string())?;
    if !handshake(&mut stream).map_err(|e| e.to_string())? {
        return Err("wrong greeting".into());
    }
    loop {
        stream
            .set_read_timeout(Some(limits.idle_timeout))
            .map_err(|e| e.to_string())?;
        // Waiting for the next request: the idle timeout (a request frame
        // is small, so it is read whole under the same timeout).
        let request = match read_frame::<Request>(&mut stream, MAX_REQUEST_FRAME) {
            Ok(r) => r,
            Err(ReadError::Closed) => return Ok(()),
            Err(ReadError::Io(e)) if is_timeout(&e) => return Ok(()),
            Err(ReadError::Io(e)) => return Err(e.to_string()),
            Err(ReadError::Frame(e)) => {
                let _ = send(
                    &mut stream,
                    &Response::error(ErrorCode::BadRequest, e.to_string()),
                );
                let _ = drain(&mut stream);
                return Err(e.to_string());
            }
            Err(ReadError::Json(e)) => {
                send(
                    &mut stream,
                    &Response::error(ErrorCode::BadRequest, e.to_string()),
                )
                .map_err(|e| e.to_string())?;
                (shared.notify)(ServerEvent::Failed {
                    caller: ip,
                    op: "?",
                    code: ErrorCode::BadRequest,
                });
                continue;
            }
        };
        stream
            .set_read_timeout(Some(limits.io_timeout))
            .map_err(|e| e.to_string())?;
        // The peers list may have changed since the connection opened, or
        // the server stopped.
        let stopped = shared.stop.load(Ordering::SeqCst);
        let Some(caller) = shared.callers.get(ip).filter(|_| !stopped) else {
            let _ = stream.shutdown(Shutdown::Both);
            return Err("caller no longer allowed".into());
        };
        (shared.notify)(ServerEvent::Request {
            caller: ip,
            op: request.op(),
            share: request.share().map(str::to_string),
            path: request.log_path().map(str::to_string),
        });
        let op = request.op();
        match handle(&mut stream, request, ip, &caller, shared) {
            Ok(()) => {}
            Err(Failure::Answer(e)) => {
                (shared.notify)(ServerEvent::Failed {
                    caller: ip,
                    op,
                    code: e.code,
                });
                send(&mut stream, &Response::error(e.code, e.message))
                    .map_err(|e| e.to_string())?;
            }
            Err(Failure::Fatal(e)) => {
                let _ = stream.shutdown(Shutdown::Both);
                return Err(e);
            }
        }
    }
}

fn is_timeout(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    )
}

fn send(stream: &mut TcpStream, response: &Response) -> io::Result<()> {
    write_frame(stream, response, MAX_RESPONSE_FRAME)
}

/// Before closing after an error answer while the client may still be
/// sending: closing with bytes unread resets the connection, and the
/// client would lose the answer. Ends when the client closes, or after
/// [`DRAIN`].
fn drain(stream: &mut TcpStream) -> io::Result<()> {
    stream.shutdown(Shutdown::Write)?;
    let end = Instant::now() + DRAIN;
    let mut buf = vec![0u8; BLOCK];
    loop {
        let left = end.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Ok(());
        }
        stream.set_read_timeout(Some(left.max(Duration::from_millis(1))))?;
        if stream.read(&mut buf)? == 0 {
            return Ok(());
        }
    }
}

enum Failure {
    /// Answer with this error and go on.
    Answer(OpError),
    /// The stream is out of step or broken: close it.
    Fatal(String),
}

impl From<OpError> for Failure {
    fn from(e: OpError) -> Self {
        Failure::Answer(e)
    }
}

fn fatal(e: io::Error) -> Failure {
    Failure::Fatal(e.to_string())
}

fn bad_path(e: nexus_core::files::PathError) -> OpError {
    OpError::new(ErrorCode::InvalidPath, e.to_string())
}

fn parse(path: &str) -> OpResult<nexus_core::files::RelPath> {
    nexus_core::files::RelPath::parse(path).map_err(bad_path)
}

/// Releases a transfer slot when dropped.
struct TransferSlot<'a> {
    shared: &'a Shared,
    ip: Ipv4Addr,
}

impl Drop for TransferSlot<'_> {
    fn drop(&mut self) {
        self.shared.counters().end_transfer(self.ip);
    }
}

/// Releases an upload lock when dropped.
struct UploadLock<'a> {
    shared: &'a Shared,
    key: (String, String),
}

impl Drop for UploadLock<'_> {
    fn drop(&mut self) {
        self.shared
            .uploads
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.key);
    }
}

fn handle(
    stream: &mut TcpStream,
    request: Request,
    ip: Ipv4Addr,
    caller: &Caller,
    shared: &Shared,
) -> Result<(), Failure> {
    let now = Instant::now();
    if !shared.counters().request(ip, now) {
        return Err(OpError::new(ErrorCode::RateLimited, "too many requests").into());
    }
    if let Request::Shares = request {
        let shares: Vec<ShareInfo> = shared.shares.all().iter().map(Share::info).collect();
        let reply = Reply::Shares {
            protocol: PROTOCOL_VERSION,
            shares,
        };
        send(stream, &Response::Ok(reply)).map_err(fatal)?;
        return Ok(());
    }
    let share_id = request.share().unwrap_or_default();
    let share = shared
        .shares
        .get(share_id)
        .ok_or_else(|| OpError::new(ErrorCode::UnknownShare, "no such share"))?;
    if request.is_write() && share.read_only {
        return Err(OpError::new(ErrorCode::ReadOnly, "the share is read-only").into());
    }
    let fs = ShareFs::open(&share, &shared.trash_dir, &shared.protected)?;
    let _slot = if request.is_transfer() {
        if !shared.counters().start_transfer(ip, now) {
            return Err(OpError::new(ErrorCode::Busy, "too many transfers at once").into());
        }
        Some(TransferSlot { shared, ip })
    } else {
        None
    };
    let reply = match request {
        Request::Shares => unreachable!("answered above"),
        Request::List {
            path, start, limit, ..
        } => {
            let rel = parse(&path)?;
            let (total, entries) = fs.list(&rel, start, limit)?;
            Reply::Entries {
                path: rel.to_string(),
                total,
                start,
                entries,
            }
        }
        Request::Stat { path, .. } => Reply::Entry {
            entry: fs.stat(&parse(&path)?)?,
        },
        Request::Hash { path, .. } => {
            let (size, sha256) = fs.hash(&parse(&path)?)?;
            Reply::Hash { size, sha256 }
        }
        Request::Read {
            path,
            offset,
            length,
            ..
        } => {
            let go_on = || shared.still_serving(ip, &share);
            return read(stream, &fs, &parse(&path)?, offset, length, go_on);
        }
        Request::UploadStatus { path, .. } => Reply::UploadStatus {
            partial: fs.partial_size(&parse(&path)?)?,
        },
        Request::Write {
            path,
            offset,
            length,
            finish,
            overwrite,
            sha256,
            ..
        } => {
            let upload = Upload {
                offset,
                length,
                finish,
                overwrite,
                sha256,
            };
            let rel = parse(&path)?;
            let _lock = lock_upload(shared, &share.id, &rel)?;
            let go_on = || shared.still_serving(ip, &share);
            return write(stream, &fs, &rel, upload, go_on);
        }
        Request::UploadCancel { share, path } => {
            let rel = parse(&path)?;
            let _lock = lock_upload(shared, &share, &rel)?;
            fs.cancel_upload(&rel)?;
            Reply::Done
        }
        Request::Mkdir { path, .. } => {
            fs.mkdir(&parse(&path)?)?;
            Reply::Done
        }
        Request::Rename { path, name, .. } => {
            fs.rename(&parse(&path)?, &name)?;
            Reply::Done
        }
        Request::Move { from, to, .. } => {
            fs.move_to(&parse(&from)?, &parse(&to)?)?;
            Reply::Done
        }
        Request::Delete { path, .. } => Reply::Deleted {
            trash_id: fs.delete(&parse(&path)?, Some(caller.clone()), now_secs())?,
        },
        Request::TrashList { start, limit, .. } => {
            let items = fs.trash_list(now_secs())?;
            let limit = limit.unwrap_or(MAX_LIST_PAGE).min(MAX_LIST_PAGE);
            Reply::Trash {
                total: u32::try_from(items.len()).unwrap_or(u32::MAX),
                start,
                items: items
                    .into_iter()
                    .skip(start as usize)
                    .take(limit as usize)
                    .collect(),
            }
        }
        Request::TrashRestore { id, to, .. } => {
            let to = to.as_deref().map(parse).transpose()?;
            Reply::Restored {
                path: fs.trash_restore(&id, to.as_ref())?.to_string(),
            }
        }
        Request::TrashPurge { id, .. } => Reply::Purged {
            count: fs.trash_purge(id.as_deref())?,
        },
    };
    send(stream, &Response::Ok(reply)).map_err(fatal)?;
    Ok(())
}

fn read(
    stream: &mut TcpStream,
    fs: &ShareFs,
    rel: &nexus_core::files::RelPath,
    offset: u64,
    length: Option<u64>,
    go_on: impl Fn() -> Result<(), Failure>,
) -> Result<(), Failure> {
    let mut plan = fs.read(rel, offset, length)?;
    let reply = Reply::Data {
        offset: plan.offset,
        length: plan.length,
        size: plan.size,
        modified: plan.modified,
    };
    send(stream, &Response::Ok(reply)).map_err(fatal)?;
    let mut remaining = plan.length;
    let mut buf = vec![0u8; BLOCK];
    while remaining > 0 {
        go_on()?;
        let want = remaining.min(BLOCK as u64) as usize;
        let n = match plan.file.read(&mut buf[..want]) {
            // The file shrank while we sent it: the stream cannot be kept
            // in step, so the client sees a short read and a closed
            // connection.
            Ok(0) => return Err(Failure::Fatal("the file changed while being read".into())),
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(fatal(e)),
        };
        stream.write_all(&buf[..n]).map_err(fatal)?;
        remaining -= n as u64;
    }
    stream.flush().map_err(fatal)?;
    Ok(())
}

struct Upload {
    offset: u64,
    length: u64,
    finish: bool,
    overwrite: bool,
    sha256: Option<String>,
}

fn lock_upload<'a>(
    shared: &'a Shared,
    share: &str,
    rel: &nexus_core::files::RelPath,
) -> OpResult<UploadLock<'a>> {
    let key = (share.to_string(), rel.key());
    let mut uploads = shared.uploads.lock().unwrap_or_else(|e| e.into_inner());
    if !uploads.insert(key.clone()) {
        return Err(OpError::new(
            ErrorCode::Busy,
            "this file is already being uploaded",
        ));
    }
    Ok(UploadLock { shared, key })
}

fn write(
    stream: &mut TcpStream,
    fs: &ShareFs,
    rel: &nexus_core::files::RelPath,
    upload: Upload,
    go_on: impl Fn() -> Result<(), Failure>,
) -> Result<(), Failure> {
    check_sha256(upload.sha256.as_deref())?;
    if upload.offset.checked_add(upload.length).is_none() {
        return Err(OpError::new(ErrorCode::TooLarge, "offset + length overflows").into());
    }
    let paths = fs.upload_paths(rel)?;
    if upload.finish && !upload.overwrite && paths.target.exists() {
        // Say so before the client sends everything (checked again at the
        // end).
        return Err(OpError::new(ErrorCode::AlreadyExists, "already exists").into());
    }
    let mut file = fs.open_partial(&paths, upload.offset)?;
    send(
        stream,
        &Response::Ok(Reply::Ready {
            offset: upload.offset,
        }),
    )
    .map_err(fatal)?;

    // Copy exactly `length` bytes; whatever arrives is kept, so a cut
    // connection can resume from the partial size.
    let mut remaining = upload.length;
    let mut buf = vec![0u8; BLOCK];
    while remaining > 0 {
        go_on()?;
        let want = remaining.min(buf.len() as u64) as usize;
        let n = match stream.read(&mut buf[..want]) {
            Ok(0) => {
                let _ = file.flush();
                return Err(Failure::Fatal("connection closed during an upload".into()));
            }
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => {
                let _ = file.flush();
                return Err(fatal(e));
            }
        };
        if let Err(e) = file.write_all(&buf[..n]) {
            // Out of step (the client is still sending): answer and close.
            let _ = send(stream, &Response::error(ErrorCode::Io, e.to_string()));
            let _ = drain(stream);
            return Err(fatal(e));
        }
        remaining -= n as u64;
    }
    file.sync_all()
        .map_err(|e| OpError::new(ErrorCode::Io, e.to_string()))?;
    drop(file);
    let reply = if upload.finish {
        let (size, sha256) =
            fs.finish_upload(&paths, upload.overwrite, upload.sha256.as_deref())?;
        Reply::Written {
            size,
            finished: true,
            sha256: Some(sha256),
        }
    } else {
        Reply::Written {
            size: upload.offset + upload.length,
            finished: false,
            sha256: None,
        }
    };
    send(stream, &Response::Ok(reply)).map_err(fatal)?;
    Ok(())
}
