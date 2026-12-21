//! Downloads and uploads in the background: the queue behind the
//! explorer's transfer list.
//!
//! # Using it from the window
//!
//! ```no_run
//! # use nexus_files::transfer::*;
//! # use nexus_core::files::EntryKind;
//! # let (device, repaint) = ("100.64.0.2:41642".parse().unwrap(), || {});
//! // Once, when the window opens. The callback runs on the queue's own
//! // thread: only wake the window up there.
//! let transfers = TransferManager::start(
//!     ManagerOptions::default(),
//!     std::sync::Arc::new(move |_event| repaint()),
//! )?;
//!
//! // On a click. Nothing here blocks: no call does I/O.
//! let id = transfers.download(Download {
//!     device,
//!     share: "fotos".into(),
//!     path: "2026/playa.jpg".into(),
//!     kind: EntryKind::File,
//!     into: r"C:\Users\greg\Downloads".into(),
//!     conflict: Conflict::Ask,
//! })?;
//!
//! // Every frame.
//! for t in transfers.snapshot() {
//!     if t.state == TransferState::Failed(FailCode::AlreadyExists) {
//!         // Ask, then:
//!         transfers.resolve(t.id, Conflict::KeepBoth);
//!     }
//! }
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! Commands ([`TransferManager::pause`], `resume`, `cancel`, `retry`,
//! `resolve`, `remove`...) change the state at once; the worker behind it
//! stops a moment later. A folder is one entry in the snapshot, with the
//! totals of its files; commands on it act on all of them, and
//! [`TransferManager::children`] lists them.
//!
//! # What it promises
//!
//! - **Downloads** go to a hidden `.<name>.nexus-part` next to the target
//!   and get their name only when the SHA-256 matches the server's. A
//!   local file is replaced only with [`Conflict::Replace`], also if it
//!   appears during the download. A download that goes on after a cut or
//!   a pause first checks that the size and time of the remote file are
//!   the same; if not it starts again.
//! - **Uploads** go on from what the server already holds and end with
//!   the SHA-256 of the local file. If the server finds a mismatch (its
//!   partial came from another version of the file) the upload starts
//!   from 0 once. A local file that changes meanwhile starts it again.
//! - A lost connection is tried again for ever (1, 2, 4... 30 s apart),
//!   the whole device at a time. A device that connects but moves nothing
//!   ten times in a row fails.
//! - At most 2 transfers per device run at once: the server allows 4 (and
//!   8 connections) per caller, which leaves room to browse.
//! - Cancelling removes the local partial file and the server's partial
//!   upload. If the device cannot be reached for about a minute the
//!   server's partial stays, hidden, until the same upload is made again.
//! - The queue lives as long as the [`TransferManager`]; dropping it stops
//!   everything and removes local partials (those on the server stay, so
//!   the same upload goes on from there next time).
//!
//! Names from the server are checked before they become local paths, so
//! nothing is ever written outside the chosen folder. Links are not
//! followed inside an uploaded folder; what cannot be uploaded (links,
//! names the protocol does not allow, folders that cannot be read) is
//! counted in [`TransferView::left_out`].
//!
//! Modules: `machine` (the pure state machine), `speed`, `worker` (one
//! run of one transfer), `local` (names and renames on this disk),
//! `manager` (threads).

use std::fmt;
use std::net::SocketAddrV4;
use std::path::PathBuf;
use std::time::Duration;

use nexus_core::files::{EntryKind, ErrorCode};

use crate::client::{ClientError, LocalError, NetworkError, ProtocolError};

mod local;
mod machine;
mod manager;
mod speed;
mod worker;

pub use machine::Rules;
pub use manager::{AddError, Download, ManagerOptions, Notify, TransferManager, Upload};

/// A transfer in the queue; never used twice.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct TransferId(pub(crate) u64);

impl fmt::Display for TransferId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Direction {
    Download,
    Upload,
}

/// What to do when the target already exists.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum Conflict {
    /// Fail with [`FailCode::AlreadyExists`], so the app can ask and call
    /// [`TransferManager::resolve`].
    #[default]
    Ask,
    /// Replace the file. (Folders are never replaced: their files go into
    /// the existing one.)
    Replace,
    /// Use a free name: `photo (2).jpg`. A folder gets one too.
    KeepBoth,
    /// Leave the existing file: done, `skipped`.
    Skip,
}

/// Where a transfer stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TransferState {
    Queued,
    Running,
    /// Everything was sent; checking the SHA-256 (slow for big files).
    Verifying,
    Paused,
    /// Waiting to try again; [`TransferView::retry_in`] says how long.
    Retrying(FailCode),
    Done,
    Failed(FailCode),
    Cancelled,
}

impl TransferState {
    /// Done, failed or cancelled: may be removed from the list.
    pub fn is_finished(self) -> bool {
        matches!(
            self,
            TransferState::Done | TransferState::Failed(_) | TransferState::Cancelled
        )
    }

    /// Will go on by itself.
    pub fn is_active(self) -> bool {
        !self.is_finished() && self != TransferState::Paused
    }

    /// A worker is on it.
    pub fn is_running(self) -> bool {
        matches!(self, TransferState::Running | TransferState::Verifying)
    }
}

/// Why a transfer failed or waits; the app shows its own text for
/// [`FailCode::as_str`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum FailCode {
    /// The target exists ([`Conflict::Ask`]), here or on the server.
    AlreadyExists,
    /// The SHA-256 does not match; what was transferred is gone.
    HashMismatch,
    /// The remote file changed again and again during the download.
    RemoteChanging,
    /// The local file changed again and again during the upload.
    LocalChanging,
    /// More than 100 000 files and folders in one folder.
    TooManyFiles,
    /// The server refused.
    Server(ErrorCode),
    Network(NetworkError),
    /// The server does not follow the protocol.
    Protocol(ProtocolError),
    /// This device's disk.
    Local(LocalError),
    /// A bug in the app.
    Internal,
}

impl FailCode {
    /// A stable name for i18n keys and logs.
    pub fn as_str(self) -> &'static str {
        match self {
            FailCode::AlreadyExists => ErrorCode::AlreadyExists.as_str(),
            FailCode::HashMismatch => ErrorCode::HashMismatch.as_str(),
            FailCode::RemoteChanging => "remote_changing",
            FailCode::LocalChanging => "local_changing",
            FailCode::TooManyFiles => "too_many_files",
            FailCode::Server(e) => e.as_str(),
            FailCode::Network(e) => e.as_str(),
            FailCode::Protocol(e) => e.as_str(),
            FailCode::Local(e) => e.as_str(),
            FailCode::Internal => "internal",
        }
    }

    pub(crate) fn is_network(self) -> bool {
        matches!(self, FailCode::Network(_))
    }

    /// Worth trying again without asking.
    pub(crate) fn is_retryable(self) -> bool {
        match self {
            FailCode::Network(_) => true,
            FailCode::Server(e) => matches!(
                e,
                // Another transfer of the same file, or the server has not
                // noticed yet that our last connection is gone.
                ErrorCode::Busy | ErrorCode::RateLimited | ErrorCode::OffsetMismatch
            ),
            _ => false,
        }
    }

    /// Connected, but it broke: not to be tried for ever.
    pub(crate) fn is_stall(self) -> bool {
        matches!(
            self,
            FailCode::Network(NetworkError::Closed | NetworkError::TimedOut)
                | FailCode::Server(ErrorCode::OffsetMismatch)
        )
    }
}

impl From<ClientError> for FailCode {
    fn from(e: ClientError) -> Self {
        match e {
            ClientError::Server { code, .. } => match code {
                ErrorCode::AlreadyExists => FailCode::AlreadyExists,
                ErrorCode::HashMismatch => FailCode::HashMismatch,
                code => FailCode::Server(code),
            },
            ClientError::Network(e) => FailCode::Network(e),
            ClientError::Protocol(e) => FailCode::Protocol(e),
            ClientError::InvalidPath(_) => FailCode::Server(ErrorCode::InvalidPath),
            ClientError::Local(e) => FailCode::Local(e),
            ClientError::SourceTooShort => FailCode::LocalChanging,
            // Callers handle this one; it is no failure.
            ClientError::Cancelled => FailCode::Internal,
        }
    }
}

/// How the files of a folder ended so far.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FileCounts {
    pub total: u32,
    pub done: u32,
    pub skipped: u32,
    pub failed: u32,
    pub cancelled: u32,
}

/// One transfer as the window shows it.
#[derive(Debug, Clone, PartialEq)]
pub struct TransferView {
    pub id: TransferId,
    /// The folder transfer it belongs to.
    pub parent: Option<TransferId>,
    pub direction: Direction,
    pub device: SocketAddrV4,
    pub share: String,
    /// Path inside the share, `/` separated.
    pub remote: String,
    pub local: PathBuf,
    /// For an uploaded folder [`EntryKind::Dir`] once it was read.
    pub kind: EntryKind,
    pub state: TransferState,
    /// Done without doing anything: it existed ([`Conflict::Skip`]).
    pub skipped: bool,
    /// Bytes. For a folder, of all its files.
    pub done: u64,
    pub total: Option<u64>,
    /// Bytes per second, smoothed, while running.
    pub speed: Option<u64>,
    pub time_left: Option<Duration>,
    /// While [`TransferState::Retrying`].
    pub retry_in: Option<Duration>,
    /// Only for a folder whose files are known.
    pub files: Option<FileCounts>,
    /// Entries of a folder that could not be included (links and names the
    /// protocol does not allow, folders that cannot be read).
    pub left_out: u32,
}

/// What happened. Events come in order from one thread. A file inside a
/// folder has its own events once it started; the folder's come with them.
// Few and short-lived: a box would only make them harder to use.
#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone, PartialEq)]
pub enum TransferEvent {
    /// New state (at once) or new numbers (at most about 5 per second).
    Changed(TransferView),
    /// Gone from the list, with its files.
    Removed(TransferId),
}
