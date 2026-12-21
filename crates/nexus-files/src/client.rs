//! The file client: blocking calls for every request of protocol v1 (see
//! `nexus_core::files`).
//!
//! A [`FileClient`] talks to one device. It connects at the first request,
//! keeps the connection for the next ones and connects again by itself when
//! the server has closed an idle one. Every call blocks: use it from a
//! background thread, never from the window's. A [`CancelToken`] ends a
//! call that is waiting, from any thread, at once.
//!
//! Everything the server sends is untrusted: frames are capped at
//! [`MAX_RESPONSE_FRAME`], a whole listing at [`MAX_LISTING`] entries, and
//! every name, path and id is checked before a caller sees it. A server
//! that breaks these rules gives [`ClientError::Protocol`].
//!
//! Errors are typed: the app shows its own text for
//! [`ClientError::as_str`]; `Display` is for logs.

use std::fmt;
use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, SocketAddrV4, TcpStream};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use nexus_core::files::{
    is_sha256_hex, is_valid_share_id, is_valid_trash_id, validate_name, Entry, ErrorCode,
    PathError, RelPath, Reply, Request, Response, ShareInfo, TrashItem, MAGIC, MAX_LIST_PAGE,
    MAX_REQUEST_FRAME, MAX_RESPONSE_FRAME, PROTOCOL_VERSION,
};
use socket2::{Domain, Protocol, Socket, TcpKeepalive, Type};

use crate::wire::{read_frame, write_frame, ReadError};

/// Most entries accepted in one whole folder or trash listing.
pub const MAX_LISTING: usize = 100_000;

/// Block size of downloads and uploads.
pub(crate) const BLOCK: usize = 256 * 1024;

// ---------------------------------------------------------------- errors

/// The connection failed.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NetworkError {
    /// No connection: the device is off, the tunnel is down, or nothing
    /// listens there.
    Connect,
    /// The device closed the connection before greeting: it does not know
    /// this device as one of the owner's (yet).
    NotAccepted,
    /// No answer in time.
    TimedOut,
    /// The connection was cut.
    Closed,
}

/// The device answered something the protocol does not allow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ProtocolError {
    /// Another service, or another protocol version.
    Greeting,
    /// A frame that is empty, too large or not the expected JSON.
    BadFrame,
    /// An answer of another kind, or with impossible values.
    Unexpected,
    /// A name, path or id that is not allowed.
    BadName,
    /// More entries than [`MAX_LISTING`].
    TooManyEntries,
}

/// A failure on this device's own disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum LocalError {
    NotFound,
    AccessDenied,
    DiskFull,
    /// The drive cannot hold a file this big (FAT32: 4 GB).
    FileTooLarge,
    /// Another program has the file open.
    InUse,
    /// A folder where a file should be, or the other way round.
    WrongKind,
    Other,
}

impl From<&io::Error> for LocalError {
    fn from(e: &io::Error) -> Self {
        // ERROR_SHARING_VIOLATION and ERROR_LOCK_VIOLATION.
        if cfg!(windows) && matches!(e.raw_os_error(), Some(32 | 33)) {
            return LocalError::InUse;
        }
        match e.kind() {
            io::ErrorKind::NotFound => LocalError::NotFound,
            io::ErrorKind::PermissionDenied => LocalError::AccessDenied,
            io::ErrorKind::StorageFull | io::ErrorKind::QuotaExceeded => LocalError::DiskFull,
            io::ErrorKind::FileTooLarge => LocalError::FileTooLarge,
            io::ErrorKind::IsADirectory | io::ErrorKind::NotADirectory => LocalError::WrongKind,
            _ => LocalError::Other,
        }
    }
}

/// Why a call failed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ClientError {
    /// The server refused: `message` is for logs only.
    Server {
        code: ErrorCode,
        message: String,
    },
    Network(NetworkError),
    Protocol(ProtocolError),
    /// The path or name given to the call is not allowed; nothing was sent.
    InvalidPath(PathError),
    /// Reading the local file of an upload failed.
    Local(LocalError),
    /// The local file of an upload ended before the announced length.
    SourceTooShort,
    /// The [`CancelToken`] was used.
    Cancelled,
}

impl ClientError {
    /// The server's code, if it answered one.
    pub fn code(&self) -> Option<ErrorCode> {
        match self {
            ClientError::Server { code, .. } => Some(*code),
            _ => None,
        }
    }

    /// A stable name for i18n keys and logs.
    pub fn as_str(&self) -> &'static str {
        match self {
            ClientError::Server { code, .. } => code.as_str(),
            ClientError::Network(e) => e.as_str(),
            ClientError::Protocol(e) => e.as_str(),
            ClientError::InvalidPath(_) => ErrorCode::InvalidPath.as_str(),
            ClientError::Local(e) => e.as_str(),
            ClientError::SourceTooShort => "local_changed",
            ClientError::Cancelled => "cancelled",
        }
    }
}

impl NetworkError {
    pub fn as_str(self) -> &'static str {
        match self {
            NetworkError::Connect => "net_connect",
            NetworkError::NotAccepted => "net_not_accepted",
            NetworkError::TimedOut => "net_timed_out",
            NetworkError::Closed => "net_closed",
        }
    }
}

impl ProtocolError {
    pub fn as_str(self) -> &'static str {
        match self {
            ProtocolError::Greeting => "protocol_greeting",
            ProtocolError::BadFrame => "protocol_bad_frame",
            ProtocolError::Unexpected => "protocol_unexpected",
            ProtocolError::BadName => "protocol_bad_name",
            ProtocolError::TooManyEntries => "protocol_too_many_entries",
        }
    }
}

impl LocalError {
    pub fn as_str(self) -> &'static str {
        match self {
            LocalError::NotFound => "local_not_found",
            LocalError::AccessDenied => "local_access_denied",
            LocalError::DiskFull => "local_disk_full",
            LocalError::FileTooLarge => "local_file_too_large",
            LocalError::InUse => "local_in_use",
            LocalError::WrongKind => "local_wrong_kind",
            LocalError::Other => "local_other",
        }
    }
}

impl fmt::Display for ClientError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ClientError::Server { code, message } => write!(f, "server: {code}: {message}"),
            ClientError::InvalidPath(e) => write!(f, "invalid path: {e}"),
            other => f.write_str(other.as_str()),
        }
    }
}

impl std::error::Error for ClientError {}

impl From<NetworkError> for ClientError {
    fn from(e: NetworkError) -> Self {
        ClientError::Network(e)
    }
}

impl From<ProtocolError> for ClientError {
    fn from(e: ProtocolError) -> Self {
        ClientError::Protocol(e)
    }
}

impl From<PathError> for ClientError {
    fn from(e: PathError) -> Self {
        ClientError::InvalidPath(e)
    }
}

pub type ClientResult<T> = Result<T, ClientError>;

// ---------------------------------------------------------------- cancel

#[derive(Debug, Default)]
struct CancelState {
    cancelled: bool,
    /// The connection to cut when cancelled. Shared, not `try_clone`d: on
    /// Windows `shutdown` on a clone of a fresh connection now and then
    /// fails with "not connected".
    stream: Option<Arc<TcpStream>>,
}

/// Ends blocking calls from another thread. Clones share the state; once
/// cancelled it stays so (give the client a new one to go on).
#[derive(Debug, Clone, Default)]
pub struct CancelToken(Arc<(Mutex<CancelState>, Condvar)>);

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    fn state(&self) -> MutexGuard<'_, CancelState> {
        self.0 .0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Ends the running call and every later one with
    /// [`ClientError::Cancelled`]. Never blocks. Only a connection attempt
    /// goes on until its timeout.
    pub fn cancel(&self) {
        let mut state = self.state();
        state.cancelled = true;
        if let Some(stream) = state.stream.take() {
            wake(&stream);
        }
        self.0 .1.notify_all();
    }

    pub fn is_cancelled(&self) -> bool {
        self.state().cancelled
    }

    pub(crate) fn check(&self) -> ClientResult<()> {
        if self.is_cancelled() {
            Err(ClientError::Cancelled)
        } else {
            Ok(())
        }
    }

    /// Waits, unless cancelled first.
    pub(crate) fn sleep(&self, time: Duration) -> ClientResult<()> {
        let state = self.state();
        let (state, _) = self
            .0
             .1
            .wait_timeout_while(state, time, |s| !s.cancelled)
            .unwrap_or_else(|e| e.into_inner());
        if state.cancelled {
            Err(ClientError::Cancelled)
        } else {
            Ok(())
        }
    }

    fn attach(&self, stream: &Arc<TcpStream>) -> ClientResult<()> {
        let mut state = self.state();
        if state.cancelled {
            return Err(ClientError::Cancelled);
        }
        state.stream = Some(stream.clone());
        Ok(())
    }

    fn detach(&self) {
        self.state().stream = None;
    }
}

/// Ends every read and write on a connection, also those already waiting
/// in another thread.
fn wake(stream: &TcpStream) {
    // From here on, reads and writes fail at once.
    let _ = stream.shutdown(Shutdown::Both);
    // On Windows a call that is already waiting does not notice that
    // (elsewhere it does).
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawSocket;
        use windows_sys::Win32::System::IO::CancelIoEx;
        // SAFETY: the socket is open (we hold the stream); no OVERLAPPED
        // means every operation of this process on it.
        unsafe {
            CancelIoEx(stream.as_raw_socket() as _, std::ptr::null());
        }
    }
}

// ---------------------------------------------------------------- client

/// Timeouts and the local address.
#[derive(Debug, Clone, PartialEq)]
pub struct ClientOptions {
    /// Connect from this address: this device's virtual IP. Without the
    /// tunnel the connection then fails, instead of going out to whoever
    /// holds the address on the network around. `None`: the system picks.
    pub local_ip: Option<Ipv4Addr>,
    /// Connecting and greeting.
    pub connect_timeout: Duration,
    /// An ordinary answer, and any pause inside a stream of bytes.
    pub io_timeout: Duration,
    /// Answers that come only after the server read or copied a whole
    /// file: `hash`, the end of an upload, a delete across drives. TCP
    /// keepalive notices a dead device long before.
    pub long_timeout: Duration,
}

impl Default for ClientOptions {
    fn default() -> Self {
        Self {
            local_ip: None,
            connect_timeout: Duration::from_secs(10),
            io_timeout: Duration::from_secs(30),
            long_timeout: Duration::from_secs(2 * 60 * 60),
        }
    }
}

/// One page of a folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListPage {
    /// Entries in the whole folder.
    pub total: u32,
    pub start: u32,
    pub entries: Vec<Entry>,
}

/// One page of a share's trash.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TrashPage {
    pub total: u32,
    pub start: u32,
    pub items: Vec<TrashItem>,
}

/// SHA-256 (lowercase hex) of a file on the server.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileHash {
    pub size: u64,
    pub sha256: String,
}

/// What a running [`FileClient::read`] sends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DataInfo {
    pub offset: u64,
    pub length: u64,
    /// The whole file.
    pub size: u64,
    pub modified: Option<i64>,
}

/// One `write` request (see `nexus_core::files::Request::Write`).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WritePart {
    pub offset: u64,
    pub length: u64,
    pub finish: bool,
    pub overwrite: bool,
    pub sha256: Option<String>,
}

/// The server's answer to a whole [`WritePart`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Written {
    pub size: u64,
    pub finished: bool,
    pub sha256: Option<String>,
}

/// How often a refused `rate_limited` request is sent again (the server
/// did nothing yet), and the pause between two tries.
const RATE_TRIES: u32 = 20;
const RATE_PAUSE: Duration = Duration::from_millis(250);

/// How often an upload looks for an early error answer.
const EARLY_ANSWER_EVERY: Duration = Duration::from_millis(100);

/// The file service of one device. See the module docs.
#[derive(Debug)]
pub struct FileClient {
    server: SocketAddrV4,
    options: ClientOptions,
    cancel: CancelToken,
    stream: Option<Arc<TcpStream>>,
}

impl Drop for FileClient {
    fn drop(&mut self) {
        self.disconnect();
    }
}

impl FileClient {
    /// A client for the device at `server` (virtual IP and
    /// `nexus_core::files::DEFAULT_PORT`). Connects at the first request.
    pub fn new(server: SocketAddrV4, options: ClientOptions) -> Self {
        Self {
            server,
            options,
            cancel: CancelToken::new(),
            stream: None,
        }
    }

    pub fn server(&self) -> SocketAddrV4 {
        self.server
    }

    /// The token that ends this client's calls.
    pub fn cancel_token(&self) -> CancelToken {
        self.cancel.clone()
    }

    /// Uses another token from now on (the old one no longer has any
    /// effect).
    pub fn set_cancel_token(&mut self, token: CancelToken) {
        self.cancel.detach();
        self.cancel = token;
        if let Some(stream) = &self.stream {
            if self.cancel.attach(stream).is_err() {
                self.disconnect();
            }
        }
    }

    /// Closes the connection (the next request opens a new one).
    pub fn disconnect(&mut self) {
        self.cancel.detach();
        if let Some(stream) = self.stream.take() {
            let _ = stream.shutdown(Shutdown::Both);
        }
    }

    // ------------------------------------------------------------ requests

    /// The shares the device offers.
    pub fn shares(&mut self) -> ClientResult<Vec<ShareInfo>> {
        match self.call(&Request::Shares)? {
            Reply::Shares { protocol, shares } => {
                if protocol != PROTOCOL_VERSION {
                    return Err(self.broken(ProtocolError::Greeting));
                }
                if shares.iter().any(|s| !is_valid_share_id(&s.id)) {
                    return Err(self.broken(ProtocolError::BadName));
                }
                Ok(shares)
            }
            _ => Err(self.broken(ProtocolError::Unexpected)),
        }
    }

    /// One page of a folder, at most [`MAX_LIST_PAGE`] entries.
    pub fn list(
        &mut self,
        share: &str,
        path: &str,
        start: u32,
        limit: Option<u32>,
    ) -> ClientResult<ListPage> {
        let request = Request::List {
            share: share.into(),
            path: checked(path)?,
            start,
            limit,
        };
        match self.call(&request)? {
            Reply::Entries {
                total,
                start: got,
                entries,
                ..
            } => {
                self.check_page(start, limit, got, entries.len())?;
                if entries.iter().any(|e| validate_name(&e.name).is_err()) {
                    return Err(self.broken(ProtocolError::BadName));
                }
                Ok(ListPage {
                    total,
                    start,
                    entries,
                })
            }
            _ => Err(self.broken(ProtocolError::Unexpected)),
        }
    }

    /// A whole folder, page by page (at most [`MAX_LISTING`] entries).
    pub fn list_all(&mut self, share: &str, path: &str) -> ClientResult<Vec<Entry>> {
        self.all_pages(|c, start| {
            let page = c.list(share, path, start, None)?;
            Ok((page.total, page.entries))
        })
    }

    /// One entry.
    pub fn stat(&mut self, share: &str, path: &str) -> ClientResult<Entry> {
        let rel = RelPath::parse(path)?;
        let request = Request::Stat {
            share: share.into(),
            path: rel.to_string(),
        };
        match self.call(&request)? {
            Reply::Entry { mut entry } => {
                // The name we asked for, whatever the server says.
                entry.name = rel.name().unwrap_or_default().to_string();
                Ok(entry)
            }
            _ => Err(self.broken(ProtocolError::Unexpected)),
        }
    }

    /// SHA-256 of a whole file; the server reads all of it first.
    pub fn hash(&mut self, share: &str, path: &str) -> ClientResult<FileHash> {
        let request = Request::Hash {
            share: share.into(),
            path: checked(path)?,
        };
        match self.call_long(&request)? {
            Reply::Hash { size, sha256 } if is_sha256_hex(&sha256) => Ok(FileHash {
                size,
                sha256: sha256.to_ascii_lowercase(),
            }),
            _ => Err(self.broken(ProtocolError::Unexpected)),
        }
    }

    /// Reads `length` bytes (`None`: to the end) from `offset`. Take the
    /// bytes from the returned stream; dropping it early closes the
    /// connection (the next request opens a new one).
    pub fn read(
        &mut self,
        share: &str,
        path: &str,
        offset: u64,
        length: Option<u64>,
    ) -> ClientResult<DataStream<'_>> {
        let request = Request::Read {
            share: share.into(),
            path: checked(path)?,
            offset,
            length,
        };
        let info = match self.call(&request)? {
            Reply::Data {
                offset: got,
                length: len,
                size,
                modified,
            } => {
                let expected = size
                    .checked_sub(offset)
                    .map(|rest| length.unwrap_or(u64::MAX).min(rest));
                if got != offset || expected != Some(len) {
                    return Err(self.broken(ProtocolError::Unexpected));
                }
                DataInfo {
                    offset,
                    length: len,
                    size,
                    modified,
                }
            }
            _ => return Err(self.broken(ProtocolError::Unexpected)),
        };
        let timeout = self.options.io_timeout;
        if let Some(stream) = &self.stream {
            if stream.set_read_timeout(Some(timeout)).is_err() {
                return Err(self.cut(NetworkError::Closed));
            }
        }
        Ok(DataStream {
            remaining: info.length,
            info,
            client: self,
        })
    }

    /// Bytes the server holds of an unfinished upload.
    pub fn upload_status(&mut self, share: &str, path: &str) -> ClientResult<u64> {
        let request = Request::UploadStatus {
            share: share.into(),
            path: checked(path)?,
        };
        match self.call(&request)? {
            Reply::UploadStatus { partial } => Ok(partial),
            _ => Err(self.broken(ProtocolError::Unexpected)),
        }
    }

    /// Sends one part of an upload: exactly `part.length` bytes from
    /// `source`. `sent` hears about every block (its size).
    pub fn write(
        &mut self,
        share: &str,
        path: &str,
        part: &WritePart,
        source: &mut dyn Read,
        sent: &mut dyn FnMut(u64),
    ) -> ClientResult<Written> {
        let request = Request::Write {
            share: share.into(),
            path: checked(path)?,
            offset: part.offset,
            length: part.length,
            finish: part.finish,
            overwrite: part.overwrite,
            sha256: part.sha256.clone(),
        };
        match self.call(&request)? {
            Reply::Ready { offset } if offset == part.offset => {}
            _ => return Err(self.broken(ProtocolError::Unexpected)),
        }
        self.send_bytes(part.length, source, sent)?;
        match self.answer(self.options.long_timeout)? {
            Response::Ok(Reply::Written {
                size,
                finished,
                sha256,
            }) if finished == part.finish
                && part.offset.checked_add(part.length) == Some(size)
                && sha256.as_deref().is_none_or(is_sha256_hex) =>
            {
                Ok(Written {
                    size,
                    finished,
                    sha256: sha256.map(|s| s.to_ascii_lowercase()),
                })
            }
            Response::Ok(_) => Err(self.broken(ProtocolError::Unexpected)),
            Response::Error(e) => Err(server_error(e)),
        }
    }

    /// Drops an unfinished upload.
    pub fn upload_cancel(&mut self, share: &str, path: &str) -> ClientResult<()> {
        let path = checked(path)?;
        self.done(&Request::UploadCancel {
            share: share.into(),
            path,
        })
    }

    /// Creates one folder; its parent must exist.
    pub fn mkdir(&mut self, share: &str, path: &str) -> ClientResult<()> {
        let path = checked(path)?;
        self.done(&Request::Mkdir {
            share: share.into(),
            path,
        })
    }

    /// A new name in the same folder.
    pub fn rename(&mut self, share: &str, path: &str, name: &str) -> ClientResult<()> {
        let path = checked(path)?;
        validate_name(name)?;
        self.done(&Request::Rename {
            share: share.into(),
            path,
            name: name.into(),
        })
    }

    /// Another place in the same share; nothing may exist there.
    pub fn move_to(&mut self, share: &str, from: &str, to: &str) -> ClientResult<()> {
        let (from, to) = (checked(from)?, checked(to)?);
        self.done(&Request::Move {
            share: share.into(),
            from,
            to,
        })
    }

    /// Moves an entry to the share's trash; its id there. Slow when the
    /// trash is on another drive of that device.
    pub fn delete(&mut self, share: &str, path: &str) -> ClientResult<String> {
        let request = Request::Delete {
            share: share.into(),
            path: checked(path)?,
        };
        match self.call_long(&request)? {
            Reply::Deleted { trash_id } if is_valid_trash_id(&trash_id) => Ok(trash_id),
            _ => Err(self.broken(ProtocolError::Unexpected)),
        }
    }

    /// One page of the share's trash, newest first.
    pub fn trash_list(
        &mut self,
        share: &str,
        start: u32,
        limit: Option<u32>,
    ) -> ClientResult<TrashPage> {
        let request = Request::TrashList {
            share: share.into(),
            start,
            limit,
        };
        match self.call(&request)? {
            Reply::Trash {
                total,
                start: got,
                items,
            } => {
                self.check_page(start, limit, got, items.len())?;
                if items
                    .iter()
                    .any(|i| !is_valid_trash_id(&i.id) || RelPath::parse(&i.path).is_err())
                {
                    return Err(self.broken(ProtocolError::BadName));
                }
                Ok(TrashPage {
                    total,
                    start,
                    items,
                })
            }
            _ => Err(self.broken(ProtocolError::Unexpected)),
        }
    }

    /// The whole trash (at most [`MAX_LISTING`] items).
    pub fn trash_list_all(&mut self, share: &str) -> ClientResult<Vec<TrashItem>> {
        self.all_pages(|c, start| {
            let page = c.trash_list(share, start, None)?;
            Ok((page.total, page.items))
        })
    }

    /// Puts a trashed item back at its old path or at `to`; where it is
    /// now.
    pub fn trash_restore(
        &mut self,
        share: &str,
        id: &str,
        to: Option<&str>,
    ) -> ClientResult<String> {
        let request = Request::TrashRestore {
            share: share.into(),
            id: id.into(),
            to: to.map(checked).transpose()?,
        };
        match self.call_long(&request)? {
            Reply::Restored { path } => match RelPath::parse(&path) {
                Ok(rel) => Ok(rel.to_string()),
                Err(_) => Err(self.broken(ProtocolError::BadName)),
            },
            _ => Err(self.broken(ProtocolError::Unexpected)),
        }
    }

    /// Deletes for good one trashed item, or everything (`None`); how
    /// many went.
    pub fn trash_purge(&mut self, share: &str, id: Option<&str>) -> ClientResult<u32> {
        let request = Request::TrashPurge {
            share: share.into(),
            id: id.map(str::to_string),
        };
        match self.call_long(&request)? {
            Reply::Purged { count } => Ok(count),
            _ => Err(self.broken(ProtocolError::Unexpected)),
        }
    }

    // ------------------------------------------------------------ inside

    fn done(&mut self, request: &Request) -> ClientResult<()> {
        match self.call(request)? {
            Reply::Done => Ok(()),
            _ => Err(self.broken(ProtocolError::Unexpected)),
        }
    }

    fn check_page(
        &mut self,
        start: u32,
        limit: Option<u32>,
        got: u32,
        len: usize,
    ) -> ClientResult<()> {
        let most = limit.unwrap_or(MAX_LIST_PAGE).min(MAX_LIST_PAGE) as usize;
        if got != start || len > most {
            return Err(self.broken(ProtocolError::Unexpected));
        }
        Ok(())
    }

    fn all_pages<T>(
        &mut self,
        mut page: impl FnMut(&mut Self, u32) -> ClientResult<(u32, Vec<T>)>,
    ) -> ClientResult<Vec<T>> {
        let mut all: Vec<T> = Vec::new();
        loop {
            let (total, items) = page(self, all.len() as u32)?;
            if total as usize > MAX_LISTING || all.len() + items.len() > MAX_LISTING {
                return Err(self.broken(ProtocolError::TooManyEntries));
            }
            let empty = items.is_empty();
            all.extend(items);
            if empty || all.len() >= total as usize {
                return Ok(all);
            }
        }
    }

    fn call(&mut self, request: &Request) -> ClientResult<Reply> {
        self.call_within(request, self.options.io_timeout)
    }

    fn call_long(&mut self, request: &Request) -> ClientResult<Reply> {
        self.call_within(request, self.options.long_timeout)
    }

    /// Sends a request and reads its answer. A `rate_limited` one is sent
    /// again after a pause.
    fn call_within(&mut self, request: &Request, wait: Duration) -> ClientResult<Reply> {
        let mut tries = 0;
        loop {
            self.cancel.check()?;
            self.ensure_connected()?;
            let mut stream = self.stream.as_deref().ok_or(NetworkError::Closed)?;
            if let Err(e) = write_frame(&mut stream, request, MAX_REQUEST_FRAME) {
                return Err(self.io_error(&e));
            }
            match self.answer(wait)? {
                Response::Ok(reply) => return Ok(reply),
                Response::Error(e) if e.code == ErrorCode::RateLimited && tries < RATE_TRIES => {
                    tries += 1;
                    self.cancel.sleep(RATE_PAUSE)?;
                }
                Response::Error(e) => return Err(server_error(e)),
            }
        }
    }

    /// Reads one answer whose first byte may take `wait`.
    fn answer(&mut self, wait: Duration) -> ClientResult<Response> {
        let body = self.options.io_timeout;
        let stream = self.stream.as_deref().ok_or(NetworkError::Closed)?;
        let mut timed = TimedReader {
            stream,
            deadline: Instant::now() + wait,
            body: Some(body),
        };
        match read_frame::<Response>(&mut timed, MAX_RESPONSE_FRAME) {
            Ok(response) => Ok(response),
            Err(ReadError::Closed) => Err(self.cut(NetworkError::Closed)),
            Err(ReadError::Io(e)) => Err(self.io_error(&e)),
            Err(ReadError::Frame(_) | ReadError::Json(_)) => {
                Err(self.broken(ProtocolError::BadFrame))
            }
        }
    }

    fn send_bytes(
        &mut self,
        length: u64,
        source: &mut dyn Read,
        sent: &mut dyn FnMut(u64),
    ) -> ClientResult<()> {
        let mut remaining = length;
        let mut buf = vec![0u8; BLOCK.min(usize::try_from(length).unwrap_or(BLOCK))];
        let mut last_look = Instant::now();
        while remaining > 0 {
            if let Err(e) = self.cancel.check() {
                self.disconnect();
                return Err(e);
            }
            let want = remaining.min(buf.len() as u64) as usize;
            let n = match source.read(&mut buf[..want]) {
                Ok(0) => {
                    self.disconnect();
                    return Err(ClientError::SourceTooShort);
                }
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    self.disconnect();
                    return Err(ClientError::Local(LocalError::from(&e)));
                }
            };
            // The server answers before the end only when it cannot go on
            // (its disk is full): stop there, the error says why.
            if last_look.elapsed() >= EARLY_ANSWER_EVERY {
                last_look = Instant::now();
                self.early_answer()?;
            }
            let mut stream = self.stream.as_deref().ok_or(NetworkError::Closed)?;
            if let Err(e) = stream.write_all(&buf[..n]) {
                self.early_answer()?;
                return Err(self.io_error(&e));
            }
            remaining -= n as u64;
            sent(n as u64);
        }
        Ok(())
    }

    /// An error if the server already answered, or closed, in the middle
    /// of an upload.
    fn early_answer(&mut self) -> ClientResult<()> {
        let Some(stream) = &self.stream else {
            return Ok(());
        };
        match peek_now(stream) {
            Ok(1..) => {}
            // Without this, a server that only closed its side would leave
            // us sending until the buffers are full and the time is up.
            Ok(0) => return Err(self.cut(NetworkError::Closed)),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(()),
            Err(e) => return Err(self.io_error(&e)),
        }
        let answer = self.answer(self.options.io_timeout);
        self.disconnect();
        match answer? {
            Response::Error(e) => Err(server_error(e)),
            Response::Ok(_) => Err(ProtocolError::Unexpected.into()),
        }
    }

    /// Connects, unless there is a connection the server has not closed.
    fn ensure_connected(&mut self) -> ClientResult<()> {
        if let Some(stream) = &self.stream {
            // Nothing should arrive between two requests: bytes or an end
            // of stream mean this connection is of no use.
            match peek_now(stream) {
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => return Ok(()),
                _ => self.disconnect(),
            }
        }
        let stream = Arc::new(self.connect()?);
        self.cancel.attach(&stream)?;
        self.stream = Some(stream);
        self.greet()
    }

    fn connect(&self) -> ClientResult<TcpStream> {
        let open = || -> io::Result<TcpStream> {
            let socket = Socket::new(Domain::IPV4, Type::STREAM, Some(Protocol::TCP))?;
            if let Some(ip) = self.options.local_ip {
                socket.bind(&SocketAddr::from((ip, 0)).into())?;
            }
            socket.connect_timeout(
                &SocketAddr::V4(self.server).into(),
                self.options.connect_timeout,
            )?;
            // A device that vanished while it computes a long answer shows
            // up in about a minute and a half.
            socket.set_tcp_keepalive(
                &TcpKeepalive::new()
                    .with_time(Duration::from_secs(30))
                    .with_interval(Duration::from_secs(5)),
            )?;
            let stream: TcpStream = socket.into();
            stream.set_nodelay(true)?;
            stream.set_read_timeout(Some(self.options.connect_timeout))?;
            stream.set_write_timeout(Some(self.options.io_timeout))?;
            Ok(stream)
        };
        open().map_err(|_| self.or_cancelled(NetworkError::Connect))
    }

    fn greet(&mut self) -> ClientResult<()> {
        let mut stream = self.stream.as_deref().ok_or(NetworkError::Closed)?;
        let mut magic = [0u8; 4];
        let result = stream
            .write_all(&MAGIC)
            .and_then(|()| stream.read_exact(&mut magic));
        match result {
            Ok(()) if magic == MAGIC => Ok(()),
            Ok(()) => Err(self.broken(ProtocolError::Greeting)),
            Err(e) if is_timeout(&e) => Err(self.cut(NetworkError::Connect)),
            Err(_) => Err(self.cut(NetworkError::NotAccepted)),
        }
    }

    /// `Cancelled` when that is why the connection failed.
    fn or_cancelled(&self, e: impl Into<ClientError>) -> ClientError {
        if self.cancel.is_cancelled() {
            ClientError::Cancelled
        } else {
            e.into()
        }
    }

    fn cut(&mut self, e: NetworkError) -> ClientError {
        self.disconnect();
        self.or_cancelled(e)
    }

    fn broken(&mut self, e: ProtocolError) -> ClientError {
        self.disconnect();
        self.or_cancelled(e)
    }

    fn io_error(&mut self, e: &io::Error) -> ClientError {
        self.cut(if is_timeout(e) {
            NetworkError::TimedOut
        } else {
            NetworkError::Closed
        })
    }
}

/// The bytes of a running [`FileClient::read`].
#[derive(Debug)]
pub struct DataStream<'a> {
    client: &'a mut FileClient,
    info: DataInfo,
    remaining: u64,
}

impl DataStream<'_> {
    pub fn info(&self) -> DataInfo {
        self.info
    }

    /// The next bytes into `buf`; 0 only when everything arrived.
    pub fn next(&mut self, buf: &mut [u8]) -> ClientResult<usize> {
        let want = self.remaining.min(buf.len() as u64) as usize;
        if want == 0 {
            return Ok(0);
        }
        loop {
            self.client.cancel.check()?;
            let mut stream = self.client.stream.as_deref().ok_or(NetworkError::Closed)?;
            match stream.read(&mut buf[..want]) {
                Ok(0) => return Err(self.client.cut(NetworkError::Closed)),
                Ok(n) => {
                    self.remaining -= n as u64;
                    return Ok(n);
                }
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) => return Err(self.client.io_error(&e)),
            }
        }
    }
}

impl Drop for DataStream<'_> {
    fn drop(&mut self) {
        if self.remaining > 0 {
            // The rest is still coming: this connection is out of step.
            self.client.disconnect();
        }
    }
}

/// Reads with a deadline: one for the first byte, then `body` more for
/// the rest, so a server that trickles bytes cannot hold a call forever.
struct TimedReader<'a> {
    stream: &'a TcpStream,
    deadline: Instant,
    body: Option<Duration>,
}

impl Read for TimedReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(io::ErrorKind::TimedOut.into());
        }
        self.stream
            .set_read_timeout(Some(left.max(Duration::from_millis(1))))?;
        let mut stream = self.stream;
        let n = stream.read(buf)?;
        if let Some(body) = self.body.take() {
            self.deadline = Instant::now() + body;
        }
        Ok(n)
    }
}

/// What is waiting to be read, without blocking: `Ok(0)` closed, `Ok(1)`
/// bytes, `WouldBlock` nothing.
fn peek_now(stream: &TcpStream) -> io::Result<usize> {
    stream.set_nonblocking(true)?;
    let result = stream.peek(&mut [0u8; 1]);
    stream.set_nonblocking(false)?;
    result
}

fn is_timeout(e: &io::Error) -> bool {
    matches!(
        e.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    )
}

fn server_error(e: nexus_core::files::ErrorBody) -> ClientError {
    ClientError::Server {
        code: e.code,
        message: e.message,
    }
}

/// The path as the protocol sends it, checked here first.
fn checked(path: &str) -> ClientResult<String> {
    Ok(RelPath::parse(path)?.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_errors_from_io() {
        let kind = |k: io::ErrorKind| LocalError::from(&io::Error::from(k));
        assert_eq!(kind(io::ErrorKind::NotFound), LocalError::NotFound);
        assert_eq!(
            kind(io::ErrorKind::PermissionDenied),
            LocalError::AccessDenied
        );
        assert_eq!(kind(io::ErrorKind::StorageFull), LocalError::DiskFull);
        assert_eq!(kind(io::ErrorKind::BrokenPipe), LocalError::Other);
    }

    #[test]
    fn a_cancelled_token_ends_calls_and_waits() {
        let mut client = FileClient::new(
            SocketAddrV4::new(Ipv4Addr::LOCALHOST, 1),
            ClientOptions::default(),
        );
        let token = client.cancel_token();
        token.cancel();
        assert_eq!(client.shares(), Err(ClientError::Cancelled));
        assert_eq!(
            token.sleep(Duration::from_secs(60)),
            Err(ClientError::Cancelled)
        );
    }

    #[test]
    fn bad_paths_are_refused_before_connecting() {
        // Nothing listens there: only a local check can answer.
        let mut client = FileClient::new(
            SocketAddrV4::new(Ipv4Addr::LOCALHOST, 1),
            ClientOptions::default(),
        );
        for path in ["../x", "C:/x", "/x", "a/NUL"] {
            assert!(matches!(
                client.stat("s", path),
                Err(ClientError::InvalidPath(_))
            ));
        }
        assert!(matches!(
            client.rename("s", "a", "b/c"),
            Err(ClientError::InvalidPath(_))
        ));
    }
}
