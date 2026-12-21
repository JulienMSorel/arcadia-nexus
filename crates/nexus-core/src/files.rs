//! Shared folders (phase 3): the file protocol's wire types, the share
//! list (`shares.toml`) with `defaults_version`, path validation for a
//! relative path inside a share, and who may call the file service. No
//! I/O here; the server is `nexus-files`.
//!
//! # Protocol (version 1, TCP [`DEFAULT_PORT`] on the virtual IP)
//!
//! - The client opens a TCP connection and sends the 4 bytes [`MAGIC`]
//!   (`NXF1`); the server answers the same 4 bytes. A caller that is not
//!   allowed (see [`allowed_callers`]) is disconnected before any byte.
//! - Then any number of requests, one at a time. A request is a frame: a
//!   4-byte big-endian length (1..=[`MAX_REQUEST_FRAME`]) and that many
//!   bytes of JSON ([`Request`]). The server answers with one frame of
//!   JSON ([`Response`], at most [`MAX_RESPONSE_FRAME`]).
//! - [`Request::Read`]: an `ok` answer of kind `data` is followed by
//!   exactly `length` raw bytes of the file.
//! - [`Request::Write`]: the server first answers `ready` (or an error, and
//!   then the client sends nothing); then the client sends exactly `length`
//!   raw bytes and the server answers `written`. The server appends the
//!   bytes to a partial file as they arrive, so a dropped connection keeps
//!   what was received ([`Request::UploadStatus`] says how much).
//! - If the server cannot keep the stream in step (a failure in the middle
//!   of raw bytes, a frame too large), it closes the connection.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use toml::{Table, Value};

use crate::device::{DeviceId, Role};
use crate::proto::{DeviceRecord, Peer};

/// TCP port of the file service, on the virtual IP only.
pub const DEFAULT_PORT: u16 = 41642;

/// First 4 bytes in both directions; the trailing `1` is the protocol
/// version.
pub const MAGIC: [u8; 4] = *b"NXF1";

/// Protocol version, also reported by [`Reply::Shares`].
pub const PROTOCOL_VERSION: u32 = 1;

/// Largest request frame (JSON) the server reads.
pub const MAX_REQUEST_FRAME: usize = 16 * 1024;

/// Largest answer frame (JSON) a client should accept.
pub const MAX_RESPONSE_FRAME: usize = 4 * 1024 * 1024;

/// Most entries in one [`Reply::Entries`] page.
pub const MAX_LIST_PAGE: u32 = 1000;

/// Deleted items stay in the share's trash this long (30 days).
pub const TRASH_KEEP_SECS: i64 = 30 * 24 * 60 * 60;

/// An upload in progress is the file `<name>` + this suffix, hidden, in
/// the target folder (same volume, so the final rename is atomic). Names
/// with this suffix are never listed and never accepted in a path.
pub const PARTIAL_SUFFIX: &str = ".nexus-part";

/// Longest relative path, in UTF-16 units (what Windows counts).
pub const MAX_PATH_UNITS: usize = 1024;

/// Longest single name, in UTF-16 units (NTFS limit).
pub const MAX_NAME_UNITS: usize = 255;

/// Most components in a relative path.
pub const MAX_DEPTH: usize = 64;

// ---------------------------------------------------------------- frames

/// Why a frame cannot be sent or read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FrameError {
    /// A zero-length frame.
    Empty,
    /// Longer than the limit.
    TooLarge { len: usize, max: usize },
}

impl fmt::Display for FrameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FrameError::Empty => write!(f, "empty frame"),
            FrameError::TooLarge { len, max } => {
                write!(f, "frame of {len} bytes is over the {max}-byte limit")
            }
        }
    }
}

impl std::error::Error for FrameError {}

/// The length prefix and the payload, ready to send.
pub fn encode_frame(payload: &[u8], max: usize) -> Result<Vec<u8>, FrameError> {
    check_len(payload.len(), max)?;
    let mut out = Vec::with_capacity(4 + payload.len());
    out.extend_from_slice(&(payload.len() as u32).to_be_bytes());
    out.extend_from_slice(payload);
    Ok(out)
}

/// The payload length announced by a 4-byte prefix, checked against `max`.
pub fn decode_frame_len(prefix: [u8; 4], max: usize) -> Result<usize, FrameError> {
    let len = u32::from_be_bytes(prefix) as usize;
    check_len(len, max)?;
    Ok(len)
}

fn check_len(len: usize, max: usize) -> Result<(), FrameError> {
    if len == 0 {
        Err(FrameError::Empty)
    } else if len > max || len > u32::MAX as usize {
        Err(FrameError::TooLarge { len, max })
    } else {
        Ok(())
    }
}

// ---------------------------------------------------------------- requests

/// One request. JSON: `{"op": "list", "share": "docs", "path": "a/b"}`.
/// Paths are relative to the share, `/` or `\` separated, `""` for the
/// share's own folder (see [`RelPath::parse`]).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    /// The shares this device offers. Answer: [`Reply::Shares`].
    Shares,
    /// A folder's entries, sorted by name (case-insensitive), one page of
    /// at most `limit` (default and cap [`MAX_LIST_PAGE`]) from `start`.
    /// Answer: [`Reply::Entries`].
    List {
        share: String,
        path: String,
        #[serde(default)]
        start: u32,
        #[serde(default)]
        limit: Option<u32>,
    },
    /// One entry. Answer: [`Reply::Entry`].
    Stat { share: String, path: String },
    /// SHA-256 of a whole file. Answer: [`Reply::Hash`].
    Hash { share: String, path: String },
    /// Bytes `offset..offset + length` of a file (`length` absent: to the
    /// end). Answer: [`Reply::Data`] followed by the raw bytes.
    Read {
        share: String,
        path: String,
        #[serde(default)]
        offset: u64,
        #[serde(default)]
        length: Option<u64>,
    },
    /// How many bytes of an unfinished upload the server holds. Answer:
    /// [`Reply::UploadStatus`].
    UploadStatus { share: String, path: String },
    /// Upload bytes at `offset` of the partial file (0 starts again, any
    /// other offset must equal the partial size). With `finish`, the
    /// partial becomes the file by an atomic rename after its SHA-256 is
    /// checked against `sha256` (if given); an existing file is replaced
    /// only with `overwrite`. Answers: [`Reply::Ready`], raw bytes from the
    /// client, then [`Reply::Written`].
    Write {
        share: String,
        path: String,
        offset: u64,
        length: u64,
        #[serde(default)]
        finish: bool,
        #[serde(default)]
        overwrite: bool,
        #[serde(default)]
        sha256: Option<String>,
    },
    /// Drop an unfinished upload. Answer: [`Reply::Done`].
    UploadCancel { share: String, path: String },
    /// Create one folder (its parent must exist). Answer: [`Reply::Done`].
    Mkdir { share: String, path: String },
    /// Give an entry a new name in the same folder. Answer: [`Reply::Done`].
    Rename {
        share: String,
        path: String,
        name: String,
    },
    /// Move an entry to another path in the same share (the target must
    /// not exist; its parent must). Answer: [`Reply::Done`].
    Move {
        share: String,
        from: String,
        to: String,
    },
    /// Move an entry to the share's trash on this device. Answer:
    /// [`Reply::Deleted`].
    Delete { share: String, path: String },
    /// The share's trash, newest first, in pages like [`Request::List`].
    /// Answer: [`Reply::Trash`].
    TrashList {
        share: String,
        #[serde(default)]
        start: u32,
        #[serde(default)]
        limit: Option<u32>,
    },
    /// Put a trashed item back at its original path, or at `to`. An
    /// existing entry there gives [`ErrorCode::AlreadyExists`]. Answer:
    /// [`Reply::Restored`].
    TrashRestore {
        share: String,
        id: String,
        #[serde(default)]
        to: Option<String>,
    },
    /// Delete for good one trashed item, or (no `id`) empty the trash.
    /// Answer: [`Reply::Purged`].
    TrashPurge {
        share: String,
        #[serde(default)]
        id: Option<String>,
    },
}

impl Request {
    /// Short name for logs and counters.
    pub fn op(&self) -> &'static str {
        match self {
            Request::Shares => "shares",
            Request::List { .. } => "list",
            Request::Stat { .. } => "stat",
            Request::Hash { .. } => "hash",
            Request::Read { .. } => "read",
            Request::UploadStatus { .. } => "upload_status",
            Request::Write { .. } => "write",
            Request::UploadCancel { .. } => "upload_cancel",
            Request::Mkdir { .. } => "mkdir",
            Request::Rename { .. } => "rename",
            Request::Move { .. } => "move",
            Request::Delete { .. } => "delete",
            Request::TrashList { .. } => "trash_list",
            Request::TrashRestore { .. } => "trash_restore",
            Request::TrashPurge { .. } => "trash_purge",
        }
    }

    /// The share the request is about (`None` for [`Request::Shares`]).
    pub fn share(&self) -> Option<&str> {
        match self {
            Request::Shares => None,
            Request::List { share, .. }
            | Request::Stat { share, .. }
            | Request::Hash { share, .. }
            | Request::Read { share, .. }
            | Request::UploadStatus { share, .. }
            | Request::Write { share, .. }
            | Request::UploadCancel { share, .. }
            | Request::Mkdir { share, .. }
            | Request::Rename { share, .. }
            | Request::Move { share, .. }
            | Request::Delete { share, .. }
            | Request::TrashList { share, .. }
            | Request::TrashRestore { share, .. }
            | Request::TrashPurge { share, .. } => Some(share),
        }
    }

    /// The relative path to show in a debug log line (never a local path).
    pub fn log_path(&self) -> Option<&str> {
        match self {
            Request::List { path, .. }
            | Request::Stat { path, .. }
            | Request::Hash { path, .. }
            | Request::Read { path, .. }
            | Request::UploadStatus { path, .. }
            | Request::Write { path, .. }
            | Request::UploadCancel { path, .. }
            | Request::Mkdir { path, .. }
            | Request::Rename { path, .. }
            | Request::Delete { path, .. } => Some(path),
            Request::Move { from, .. } => Some(from),
            Request::TrashRestore { id, .. } => Some(id),
            Request::TrashPurge { id, .. } => id.as_deref(),
            Request::Shares | Request::TrashList { .. } => None,
        }
    }

    /// Does it change anything in the share? A read-only share refuses
    /// these with [`ErrorCode::ReadOnly`].
    pub fn is_write(&self) -> bool {
        matches!(
            self,
            Request::UploadStatus { .. }
                | Request::Write { .. }
                | Request::UploadCancel { .. }
                | Request::Mkdir { .. }
                | Request::Rename { .. }
                | Request::Move { .. }
                | Request::Delete { .. }
                | Request::TrashRestore { .. }
                | Request::TrashPurge { .. }
        )
    }

    /// Does it move file contents (counted against the per-caller transfer
    /// limit)?
    pub fn is_transfer(&self) -> bool {
        matches!(
            self,
            Request::Read { .. } | Request::Write { .. } | Request::Hash { .. }
        )
    }
}

// ---------------------------------------------------------------- answers

/// One answer. JSON: `{"ok": {"kind": "done"}}` or
/// `{"error": {"code": "read_only", "message": "..."}}`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Response {
    Ok(Reply),
    Error(ErrorBody),
}

impl Response {
    pub fn error(code: ErrorCode, message: impl Into<String>) -> Self {
        Response::Error(ErrorBody {
            code,
            message: message.into(),
        })
    }
}

/// A successful answer, tagged by `kind`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Reply {
    Shares {
        protocol: u32,
        shares: Vec<ShareInfo>,
    },
    Entries {
        /// The folder, normalised (`/` separated).
        path: String,
        /// Entries in the whole folder.
        total: u32,
        start: u32,
        entries: Vec<Entry>,
    },
    Entry {
        entry: Entry,
    },
    Hash {
        size: u64,
        sha256: String,
    },
    /// Followed by exactly `length` raw bytes.
    Data {
        offset: u64,
        length: u64,
        /// The whole file's size.
        size: u64,
        modified: Option<i64>,
    },
    UploadStatus {
        /// Bytes held in the partial file (0 when there is none).
        partial: u64,
    },
    /// Send the `length` raw bytes now; they go at `offset`.
    Ready {
        offset: u64,
    },
    Written {
        /// Size of the partial file, or of the finished file.
        size: u64,
        /// True when the file is in place.
        finished: bool,
        /// SHA-256 of the finished file.
        sha256: Option<String>,
    },
    Done,
    Deleted {
        trash_id: String,
    },
    Trash {
        /// Items in the whole trash.
        total: u32,
        start: u32,
        items: Vec<TrashItem>,
    },
    Restored {
        /// Where the item is now.
        path: String,
    },
    Purged {
        count: u32,
    },
}

/// What went wrong. `message` is for developers and logs; the app shows
/// its own text for `code`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ErrorBody {
    pub code: ErrorCode,
    pub message: String,
}

/// Error codes, `snake_case` in JSON.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorCode {
    /// Not valid JSON, unknown op, bad field.
    BadRequest,
    /// The path is not allowed (see [`PathError`]).
    InvalidPath,
    /// No share with that id (or it was just removed).
    UnknownShare,
    /// The share's folder does not exist on this device any more.
    ShareMissing,
    NotFound,
    AlreadyExists,
    NotADirectory,
    IsADirectory,
    /// The share is read-only.
    ReadOnly,
    /// The path goes through a symbolic link, junction or mount point, or
    /// otherwise ends up outside the share.
    LinkRefused,
    /// `offset` of a write does not match the partial file.
    OffsetMismatch,
    /// The finished upload's SHA-256 differs from the one given; the
    /// partial file was dropped.
    HashMismatch,
    /// Too many connections or transfers from this caller, or the same
    /// upload is already running.
    Busy,
    /// Too many requests; try again in a moment.
    RateLimited,
    /// A range, length or listing beyond what is allowed.
    TooLarge,
    /// The app's own folder (agent data, trash) inside a share: never
    /// served, moved or deleted.
    Protected,
    /// Another error on this device (disk full, access denied, ...).
    Io,
}

impl fmt::Display for ErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // The serde name, so logs and JSON agree.
        f.write_str(self.as_str())
    }
}

impl ErrorCode {
    /// The JSON name (`read_only`), for logs and i18n keys.
    pub fn as_str(self) -> &'static str {
        error_code_name(self)
    }
}

fn error_code_name(code: ErrorCode) -> &'static str {
    match code {
        ErrorCode::Protected => "protected",
        ErrorCode::BadRequest => "bad_request",
        ErrorCode::InvalidPath => "invalid_path",
        ErrorCode::UnknownShare => "unknown_share",
        ErrorCode::ShareMissing => "share_missing",
        ErrorCode::NotFound => "not_found",
        ErrorCode::AlreadyExists => "already_exists",
        ErrorCode::NotADirectory => "not_a_directory",
        ErrorCode::IsADirectory => "is_a_directory",
        ErrorCode::ReadOnly => "read_only",
        ErrorCode::LinkRefused => "link_refused",
        ErrorCode::OffsetMismatch => "offset_mismatch",
        ErrorCode::HashMismatch => "hash_mismatch",
        ErrorCode::Busy => "busy",
        ErrorCode::RateLimited => "rate_limited",
        ErrorCode::TooLarge => "too_large",
        ErrorCode::Io => "io",
    }
}

/// A share as callers see it (never its local folder).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShareInfo {
    pub id: String,
    pub name: String,
    pub read_only: bool,
}

/// File or folder.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryKind {
    File,
    Dir,
}

/// One entry of a folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// The name (`""` for the share's own folder).
    pub name: String,
    pub kind: EntryKind,
    /// Bytes (0 for folders).
    pub size: u64,
    /// Last change, Unix seconds.
    pub modified: Option<i64>,
    /// Hidden or system file on Windows.
    #[serde(default)]
    pub hidden: bool,
}

/// The device that did something, as the agent knows it from the peers
/// list.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Caller {
    pub device_id: DeviceId,
    pub name: String,
}

/// One item of a share's trash, as the protocol shows it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrashItem {
    pub id: String,
    /// Where it was, relative to the share.
    pub path: String,
    pub kind: EntryKind,
    /// Bytes (for a folder, the files inside it).
    pub size: u64,
    /// Unix seconds.
    pub deleted_at: i64,
    /// Unix seconds; purged automatically after this.
    pub expires_at: i64,
    /// The device that deleted it.
    pub deleted_by: Option<Caller>,
}

/// What the trash keeps next to each item (`<id>.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrashMeta {
    pub path: String,
    pub kind: EntryKind,
    pub size: u64,
    pub deleted_at: i64,
    pub deleted_by: Option<Caller>,
}

impl TrashMeta {
    pub fn item(&self, id: &str) -> TrashItem {
        TrashItem {
            id: id.to_string(),
            path: self.path.clone(),
            kind: self.kind,
            size: self.size,
            deleted_at: self.deleted_at,
            expires_at: self.deleted_at.saturating_add(TRASH_KEEP_SECS),
            deleted_by: self.deleted_by.clone(),
        }
    }

    /// Is it older than [`TRASH_KEEP_SECS`] at `now`?
    pub fn expired(&self, now: i64) -> bool {
        now >= self.deleted_at.saturating_add(TRASH_KEEP_SECS)
    }
}

/// Trash ids are made by the server: 1..=64 of `0-9 a-z -`.
pub fn is_valid_trash_id(id: &str) -> bool {
    (1..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || b.is_ascii_lowercase() || b == b'-')
}

/// Is `text` 64 hex digits (a SHA-256)?
pub fn is_sha256_hex(text: &str) -> bool {
    text.len() == 64 && text.bytes().all(|b| b.is_ascii_hexdigit())
}

// ---------------------------------------------------------------- callers

/// Who may call this device's file service: every **owner** device in the
/// peers list, by virtual IP, never this device itself. A guest device
/// (`me` not an owner) serves nobody. The agent recomputes this at every
/// sync and hands it to the server.
pub fn allowed_callers(me: &DeviceRecord, peers: &[Peer]) -> BTreeMap<Ipv4Addr, Caller> {
    if me.role != Role::Owner {
        return BTreeMap::new();
    }
    peers
        .iter()
        .map(|p| &p.device)
        .filter(|d| d.role == Role::Owner && d.virtual_ip != me.virtual_ip)
        .map(|d| {
            (
                d.virtual_ip,
                Caller {
                    device_id: d.device_id,
                    name: d.name.clone(),
                },
            )
        })
        .collect()
}

// ---------------------------------------------------------------- paths

/// Why a relative path (or a name) is refused.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PathError {
    /// Starts with `/` or `\` (absolute, UNC, `\\?\`).
    Absolute,
    /// A `..` component.
    Parent,
    /// A `.` component.
    CurrentDir,
    /// A `:` (drive letter or alternate data stream).
    Colon,
    /// A character Windows does not allow in names (`<>"|?*`).
    InvalidChar(char),
    /// A control character.
    Control,
    /// A reserved device name (CON, PRN, AUX, NUL, COM0-9, LPT0-9, ...).
    DeviceName(String),
    /// A name ending in `.` or space.
    TrailingDotOrSpace,
    /// A name ending in [`PARTIAL_SUFFIX`] (uploads in progress).
    PartialName,
    /// An empty name (only for [`validate_name`]).
    Empty,
    /// A separator inside a single name (only for [`validate_name`]).
    Separator,
    /// Longer than [`MAX_PATH_UNITS`] or a name over [`MAX_NAME_UNITS`].
    TooLong,
    /// More than [`MAX_DEPTH`] components.
    TooDeep,
}

impl fmt::Display for PathError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PathError::Absolute => write!(f, "absolute paths are not allowed"),
            PathError::Parent => write!(f, "'..' is not allowed"),
            PathError::CurrentDir => write!(f, "'.' is not allowed"),
            PathError::Colon => write!(f, "':' (drive or stream) is not allowed"),
            PathError::InvalidChar(c) => write!(f, "character {c:?} is not allowed"),
            PathError::Control => write!(f, "control characters are not allowed"),
            PathError::DeviceName(n) => write!(f, "{n:?} is a reserved device name"),
            PathError::TrailingDotOrSpace => write!(f, "a name cannot end in '.' or space"),
            PathError::PartialName => write!(f, "names ending in {PARTIAL_SUFFIX} are reserved"),
            PathError::Empty => write!(f, "empty name"),
            PathError::Separator => write!(f, "a name cannot contain '/' or '\\'"),
            PathError::TooLong => write!(f, "path or name too long"),
            PathError::TooDeep => write!(f, "too many folders deep"),
        }
    }
}

impl std::error::Error for PathError {}

/// A checked path inside a share: zero or more names, each valid on
/// Windows, none of them `.`/`..`. Shown with `/` separators.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct RelPath {
    parts: Vec<String>,
}

impl RelPath {
    /// The share's own folder.
    pub fn root() -> Self {
        Self::default()
    }

    /// Checks and normalises a path from a caller: `/` and `\` both
    /// separate names; empty names (`a//b`, a trailing `/`) are skipped;
    /// `""` is the share's folder. Refused: a leading separator (absolute,
    /// UNC, `\\?\`), `..`, `.`, `:` (drive letters, alternate data
    /// streams), `<>"|?*`, control characters, reserved device names with
    /// or without extension, names ending in `.` or space, names ending in
    /// [`PARTIAL_SUFFIX`], and overly long or deep paths.
    pub fn parse(text: &str) -> Result<Self, PathError> {
        if text.starts_with(['/', '\\']) {
            return Err(PathError::Absolute);
        }
        if text.encode_utf16().count() > MAX_PATH_UNITS {
            return Err(PathError::TooLong);
        }
        let mut parts = Vec::new();
        for name in text.split(['/', '\\']).filter(|n| !n.is_empty()) {
            check_name(name)?;
            parts.push(name.to_string());
            if parts.len() > MAX_DEPTH {
                return Err(PathError::TooDeep);
            }
        }
        Ok(Self { parts })
    }

    pub fn parts(&self) -> &[String] {
        &self.parts
    }

    pub fn is_root(&self) -> bool {
        self.parts.is_empty()
    }

    /// The last name (`None` for the root).
    pub fn name(&self) -> Option<&str> {
        self.parts.last().map(String::as_str)
    }

    /// The folder it is in (`None` for the root).
    pub fn parent(&self) -> Option<RelPath> {
        if self.parts.is_empty() {
            None
        } else {
            Some(Self {
                parts: self.parts[..self.parts.len() - 1].to_vec(),
            })
        }
    }

    /// This path with one more name (checked).
    pub fn join(&self, name: &str) -> Result<RelPath, PathError> {
        validate_name(name)?;
        let mut parts = self.parts.clone();
        parts.push(name.to_string());
        let joined = Self { parts };
        if joined.to_string().encode_utf16().count() > MAX_PATH_UNITS {
            return Err(PathError::TooLong);
        }
        if joined.parts.len() > MAX_DEPTH {
            return Err(PathError::TooDeep);
        }
        Ok(joined)
    }

    /// Is `self` equal to `other` or inside it? Case-insensitive, as on
    /// Windows.
    pub fn is_within(&self, other: &RelPath) -> bool {
        other.parts.len() <= self.parts.len()
            && other
                .parts
                .iter()
                .zip(&self.parts)
                .all(|(a, b)| same_name(a, b))
    }

    /// Same path, ignoring case (Windows)?
    pub fn same_as(&self, other: &RelPath) -> bool {
        self.parts.len() == other.parts.len() && self.is_within(other)
    }

    /// The local path under `root`.
    pub fn under(&self, root: &Path) -> PathBuf {
        let mut path = root.to_path_buf();
        for part in &self.parts {
            path.push(part);
        }
        path
    }

    /// A lowercase key for "the same file on Windows" (upload locks).
    pub fn key(&self) -> String {
        self.to_string().to_lowercase()
    }
}

impl fmt::Display for RelPath {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.parts.join("/"))
    }
}

/// Case-insensitive name comparison, as Windows does it for most names.
pub fn same_name(a: &str, b: &str) -> bool {
    a == b || a.to_lowercase() == b.to_lowercase()
}

/// Checks a single name (rename target, folder entry): the rules of
/// [`RelPath::parse`] for one component, plus no separators and not empty.
pub fn validate_name(name: &str) -> Result<(), PathError> {
    if name.is_empty() {
        return Err(PathError::Empty);
    }
    if name.contains(['/', '\\']) {
        return Err(PathError::Separator);
    }
    check_name(name)
}

/// Device names Windows reserves in every folder.
const DEVICE_NAMES: [&str; 6] = ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"];

fn check_name(name: &str) -> Result<(), PathError> {
    if name == ".." {
        return Err(PathError::Parent);
    }
    if name == "." {
        return Err(PathError::CurrentDir);
    }
    if name.encode_utf16().count() > MAX_NAME_UNITS {
        return Err(PathError::TooLong);
    }
    for c in name.chars() {
        match c {
            ':' => return Err(PathError::Colon),
            '<' | '>' | '"' | '|' | '?' | '*' => return Err(PathError::InvalidChar(c)),
            c if c.is_control() => return Err(PathError::Control),
            _ => {}
        }
    }
    if name.ends_with(['.', ' ']) {
        return Err(PathError::TrailingDotOrSpace);
    }
    if is_device_name(name) {
        return Err(PathError::DeviceName(name.to_string()));
    }
    if name.to_lowercase().ends_with(PARTIAL_SUFFIX) {
        return Err(PathError::PartialName);
    }
    Ok(())
}

/// `CON`, `nul.txt`, `Com1.tar.gz`, `LPT¹`, `aux .txt`: the part before
/// the first dot, without trailing spaces, is a device name.
fn is_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or(name).trim_end_matches(' ');
    let upper = stem.to_uppercase();
    if DEVICE_NAMES.contains(&upper.as_str()) {
        return true;
    }
    for prefix in ["COM", "LPT"] {
        if let Some(rest) = upper.strip_prefix(prefix) {
            let mut chars = rest.chars();
            if let (Some(c), None) = (chars.next(), chars.next()) {
                if c.is_ascii_digit() || matches!(c, '¹' | '²' | '³') {
                    return true;
                }
            }
        }
    }
    false
}

/// The hidden partial file of an upload to `name`.
pub fn partial_name(name: &str) -> String {
    format!(".{name}{PARTIAL_SUFFIX}")
}

/// Is a name on disk one the protocol never shows (a partial upload)?
pub fn is_internal_name(name: &str) -> bool {
    name.to_lowercase().ends_with(PARTIAL_SUFFIX)
}

// ---------------------------------------------------------------- shares.toml

/// The `defaults_version` this build writes to `shares.toml`.
///
/// Version history:
/// - 0: files without `defaults_version`.
/// - 1: `defaults_version` and `[[shares]]` with `id`, `name`, `path`,
///   `read_only` (P3-01).
pub const SHARES_DEFAULTS_VERSION: u32 = 1;

/// One shared folder, as stored on the sharing device.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Share {
    /// Stable id used on the wire (see [`is_valid_share_id`]).
    pub id: String,
    /// Name shown to the other devices.
    pub name: String,
    /// The local folder (absolute). Never sent to other devices.
    pub path: String,
    /// True unless Greg chose read-write (CLAUDE.md rule 3).
    pub read_only: bool,
    /// Keys this version does not know.
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
}

impl Share {
    /// A new read-only share.
    pub fn new(id: impl Into<String>, name: impl Into<String>, path: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            path: path.into(),
            read_only: true,
            extra: BTreeMap::new(),
        }
    }

    pub fn info(&self) -> ShareInfo {
        ShareInfo {
            id: self.id.clone(),
            name: self.name.clone(),
            read_only: self.read_only,
        }
    }
}

/// `shares.toml`: the folders this device shares.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SharesConfig {
    pub defaults_version: u32,
    /// Keys this version does not know (kept before the tables).
    #[serde(flatten)]
    pub extra: BTreeMap<String, Value>,
    pub shares: Vec<Share>,
}

impl Default for SharesConfig {
    fn default() -> Self {
        Self {
            defaults_version: SHARES_DEFAULTS_VERSION,
            extra: BTreeMap::new(),
            shares: Vec::new(),
        }
    }
}

impl SharesConfig {
    pub fn to_toml(&self) -> Result<String, crate::config::ConfigError> {
        toml::to_string(self).map_err(|e| crate::config::ConfigError::Write(e.to_string()))
    }

    pub fn find(&self, id: &str) -> Option<&Share> {
        self.shares.iter().find(|s| s.id == id)
    }

    /// A free id made from `name` (`[a-z0-9-]`, at most 24 characters,
    /// `-2`, `-3`, ... when taken).
    pub fn new_id(&self, name: &str) -> String {
        let mut slug = String::new();
        for c in name.chars().flat_map(char::to_lowercase) {
            if c.is_ascii_alphanumeric() {
                slug.push(c);
            } else if !slug.ends_with('-') && !slug.is_empty() {
                slug.push('-');
            }
            if slug.len() >= 24 {
                break;
            }
        }
        let slug = slug.trim_matches('-');
        let base = if slug.is_empty() { "share" } else { slug };
        let mut id = base.to_string();
        let mut n = 2;
        while self.find(&id).is_some() {
            id = format!("{base}-{n}");
            n += 1;
        }
        id
    }
}

/// Share ids: 1..=32 of `a-z 0-9 - _`.
pub fn is_valid_share_id(id: &str) -> bool {
    (1..=32).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
}

/// `shares.toml` read from text, with what happened while upgrading it.
#[derive(Debug, Clone, PartialEq)]
pub struct SharesLoaded {
    pub config: SharesConfig,
    pub from_version: u32,
    /// Keys whose value had the wrong type and were reset (`shares[0].read_only`).
    pub reset: Vec<String>,
    /// Share entries that could not be used and were left out (no valid
    /// id or path, or a repeated id), as `shares[i]: why`.
    pub dropped: Vec<String>,
}

impl SharesLoaded {
    /// Should the file be rewritten? (Dropped entries are not a reason: the
    /// app tells Greg instead of silently losing them.)
    pub fn needs_save(&self) -> bool {
        self.from_version < SHARES_DEFAULTS_VERSION || !self.reset.is_empty()
    }
}

/// Reads `shares.toml` of any version and upgrades it (CLAUDE.md rule 5).
/// Missing `read_only` means read-only.
pub fn parse_shares(text: &str) -> Result<SharesLoaded, crate::config::ConfigError> {
    let table: Table = text.parse().map_err(|e: toml::de::Error| {
        crate::config::ConfigError::Syntax(e.message().to_string())
    })?;
    Ok(upgrade_shares(table))
}

/// One step per version: `SHARES_STEPS[n]` turns version `n` into `n + 1`.
const SHARES_STEPS: [fn(&mut Table); SHARES_DEFAULTS_VERSION as usize] = [shares_step_0_to_1];

/// Version 1 only introduced `defaults_version`.
fn shares_step_0_to_1(_: &mut Table) {}

/// Upgrades a parsed `shares.toml`. Never fails.
pub fn upgrade_shares(mut table: Table) -> SharesLoaded {
    let from_version = match table.remove("defaults_version") {
        Some(Value::Integer(n)) => u32::try_from(n).unwrap_or(0),
        _ => 0,
    };
    for step in SHARES_STEPS.iter().skip(from_version as usize) {
        step(&mut table);
    }
    let mut reset = Vec::new();
    let mut dropped = Vec::new();
    let mut shares: Vec<Share> = Vec::new();
    match table.remove("shares") {
        None => {}
        Some(Value::Array(items)) => {
            for (i, item) in items.into_iter().enumerate() {
                let Value::Table(mut t) = item else {
                    dropped.push(format!("shares[{i}]: not a table"));
                    continue;
                };
                let key = |k: &str| format!("shares[{i}].{k}");
                let mut r = Vec::new();
                let id: Option<String> = take(&mut t, "id", &key("id"), &mut r);
                let path: Option<String> = take(&mut t, "path", &key("path"), &mut r);
                let name: Option<String> = take(&mut t, "name", &key("name"), &mut r);
                let read_only: Option<bool> = take(&mut t, "read_only", &key("read_only"), &mut r);
                let Some(id) = id.filter(|id| is_valid_share_id(id)) else {
                    dropped.push(format!("shares[{i}]: missing or invalid id"));
                    continue;
                };
                let Some(path) = path.filter(|p| !p.trim().is_empty()) else {
                    dropped.push(format!("shares[{i}]: missing path"));
                    continue;
                };
                if shares.iter().any(|s| s.id == id) {
                    dropped.push(format!("shares[{i}]: repeated id {id:?}"));
                    continue;
                }
                reset.extend(r);
                shares.push(Share {
                    name: name.filter(|n| !n.trim().is_empty()).unwrap_or(id.clone()),
                    id,
                    path,
                    read_only: read_only.unwrap_or(true),
                    extra: t.into_iter().collect(),
                });
            }
        }
        Some(_) => reset.push("shares".to_string()),
    }
    SharesLoaded {
        config: SharesConfig {
            defaults_version: from_version.max(SHARES_DEFAULTS_VERSION),
            extra: table.into_iter().collect(),
            shares,
        },
        from_version,
        reset,
        dropped,
    }
}

fn take<T: DeserializeOwned>(
    table: &mut Table,
    key: &str,
    label: &str,
    reset: &mut Vec<String>,
) -> Option<T> {
    let value = table.remove(key)?;
    match value.try_into() {
        Ok(v) => Some(v),
        Err(_) => {
            reset.push(label.to_string());
            None
        }
    }
}

/// The share ids in a config, for quick membership checks.
pub fn share_ids(config: &SharesConfig) -> BTreeSet<&str> {
    config.shares.iter().map(|s| s.id.as_str()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::Device;
    use crate::identity::KeyPair;

    // ------------------------------------------------------------ paths

    fn err(text: &str) -> PathError {
        RelPath::parse(text).unwrap_err()
    }

    #[test]
    fn normal_paths_are_normalised() {
        assert!(RelPath::parse("").unwrap().is_root());
        let p = RelPath::parse("Fotos\\2024/viaje.jpg").unwrap();
        assert_eq!(p.parts(), ["Fotos", "2024", "viaje.jpg"]);
        assert_eq!(p.to_string(), "Fotos/2024/viaje.jpg");
        assert_eq!(RelPath::parse("a//b/").unwrap().to_string(), "a/b");
        assert_eq!(p.name(), Some("viaje.jpg"));
        assert_eq!(p.parent().unwrap().to_string(), "Fotos/2024");
        assert!(RelPath::parse(".hidden/file name with spaces.txt").is_ok());
        assert!(RelPath::parse("ñandú/日本語/emoji 🎮.txt").is_ok());
        assert!(RelPath::parse("con.d/x").is_err());
        assert!(RelPath::parse("console/x").is_ok());
        assert!(RelPath::parse("a..b").is_ok());
    }

    #[test]
    fn traversal_is_refused() {
        assert_eq!(err(".."), PathError::Parent);
        assert_eq!(err("a/../b"), PathError::Parent);
        assert_eq!(err("a\\..\\..\\Windows"), PathError::Parent);
        assert_eq!(err("a/./b"), PathError::CurrentDir);
        assert_eq!(err("."), PathError::CurrentDir);
    }

    #[test]
    fn absolute_unc_and_verbatim_are_refused() {
        assert_eq!(err("/etc/passwd"), PathError::Absolute);
        assert_eq!(err("\\Windows"), PathError::Absolute);
        assert_eq!(err("\\\\server\\share\\x"), PathError::Absolute);
        assert_eq!(err("//server/share"), PathError::Absolute);
        assert_eq!(err("\\\\?\\C:\\Windows"), PathError::Absolute);
        assert_eq!(err("\\\\.\\PhysicalDrive0"), PathError::Absolute);
    }

    #[test]
    fn drive_letters_and_streams_are_refused() {
        assert_eq!(err("C:\\Windows"), PathError::Colon);
        assert_eq!(err("C:"), PathError::Colon);
        assert_eq!(err("c:secret"), PathError::Colon);
        assert_eq!(err("file.txt:hidden"), PathError::Colon);
        assert_eq!(err("file.txt::$DATA"), PathError::Colon);
        assert_eq!(err("dir/a:b/c"), PathError::Colon);
    }

    #[test]
    fn reserved_device_names_are_refused() {
        for name in [
            "CON",
            "con",
            "PRN",
            "AUX",
            "NUL",
            "nul.txt",
            "COM1",
            "com9.log",
            "LPT1",
            "lpt9",
            "COM0",
            "LPT¹",
            "com²",
            "CONIN$",
            "conout$",
            "aux .txt",
            "Nul.tar.gz",
        ] {
            assert!(
                matches!(err(name), PathError::DeviceName(_)),
                "{name} should be refused"
            );
            assert!(matches!(
                err(&format!("ok/{name}")),
                PathError::DeviceName(_)
            ));
        }
        for name in ["COM10", "LPT", "CONSOLE", "nulls.txt", "com1x", "PRN2"] {
            assert!(RelPath::parse(name).is_ok(), "{name} should be allowed");
        }
    }

    #[test]
    fn trailing_dot_or_space_is_refused() {
        assert_eq!(err("file."), PathError::TrailingDotOrSpace);
        assert_eq!(err("file "), PathError::TrailingDotOrSpace);
        assert_eq!(err("dir./x"), PathError::TrailingDotOrSpace);
        assert_eq!(err("dir /x"), PathError::TrailingDotOrSpace);
        assert_eq!(err("..."), PathError::TrailingDotOrSpace);
    }

    #[test]
    fn bad_characters_are_refused() {
        assert_eq!(err("a\0b"), PathError::Control);
        assert_eq!(err("a\nb"), PathError::Control);
        assert_eq!(err("a\u{7f}"), PathError::Control);
        for c in ['<', '>', '"', '|', '?', '*'] {
            assert_eq!(err(&format!("a{c}b")), PathError::InvalidChar(c));
        }
    }

    #[test]
    fn long_and_deep_paths_are_refused() {
        assert_eq!(err(&"a".repeat(256)), PathError::TooLong);
        assert!(RelPath::parse(&"a".repeat(255)).is_ok());
        assert_eq!(err(&"ab/".repeat(400)), PathError::TooLong);
        assert_eq!(err(&"a/".repeat(65)), PathError::TooDeep);
        assert!(RelPath::parse(&"a/".repeat(64)).is_ok());
        // UTF-16 units, not bytes: 255 two-unit characters are too long.
        assert_eq!(err(&"🎮".repeat(128)), PathError::TooLong);
    }

    #[test]
    fn partial_upload_names_are_reserved() {
        assert_eq!(err("x/.a.txt.nexus-part"), PathError::PartialName);
        assert_eq!(err("A.NEXUS-PART"), PathError::PartialName);
        assert_eq!(partial_name("a.txt"), ".a.txt.nexus-part");
        assert!(is_internal_name(&partial_name("a.txt")));
        assert!(!is_internal_name("a.txt"));
    }

    #[test]
    fn single_names() {
        assert!(validate_name("ok.txt").is_ok());
        assert_eq!(validate_name(""), Err(PathError::Empty));
        assert_eq!(validate_name("a/b"), Err(PathError::Separator));
        assert_eq!(validate_name("a\\b"), Err(PathError::Separator));
        assert_eq!(validate_name(".."), Err(PathError::Parent));
        assert!(matches!(
            validate_name("CON"),
            Err(PathError::DeviceName(_))
        ));
        assert_eq!(validate_name("x:y"), Err(PathError::Colon));
    }

    #[test]
    fn within_is_case_insensitive() {
        let a = RelPath::parse("Docs").unwrap();
        let b = RelPath::parse("docs/Sub/x").unwrap();
        assert!(b.is_within(&a));
        assert!(!a.is_within(&b));
        assert!(a.is_within(&RelPath::root()));
        assert!(!RelPath::parse("Docs2").unwrap().is_within(&a));
        assert!(a.same_as(&RelPath::parse("DOCS").unwrap()));
        assert_eq!(b.key(), "docs/sub/x");
        let joined = a.join("x.txt").unwrap();
        assert_eq!(joined.to_string(), "Docs/x.txt");
        assert!(a.join("..").is_err());
        assert_eq!(
            RelPath::parse("a/b").unwrap().under(Path::new("root")),
            Path::new("root").join("a").join("b")
        );
    }

    // ------------------------------------------------------------ frames

    #[test]
    fn frames_round_trip_and_limits() {
        let f = encode_frame(b"{}", 10).unwrap();
        assert_eq!(f, [0, 0, 0, 2, b'{', b'}']);
        assert_eq!(decode_frame_len([0, 0, 0, 2], 10), Ok(2));
        assert_eq!(decode_frame_len([0, 0, 0, 0], 10), Err(FrameError::Empty));
        assert_eq!(
            decode_frame_len([0, 0, 0, 11], 10),
            Err(FrameError::TooLarge { len: 11, max: 10 })
        );
        assert_eq!(
            decode_frame_len([0xff, 0xff, 0xff, 0xff], MAX_REQUEST_FRAME),
            Err(FrameError::TooLarge {
                len: u32::MAX as usize,
                max: MAX_REQUEST_FRAME
            })
        );
        assert!(encode_frame(&[], 10).is_err());
        assert!(encode_frame(&[0; 11], 10).is_err());
    }

    // ------------------------------------------------------------ wire types

    #[test]
    fn requests_have_the_documented_json() {
        let r: Request =
            serde_json::from_str(r#"{"op":"list","share":"docs","path":"a/b"}"#).unwrap();
        assert_eq!(
            r,
            Request::List {
                share: "docs".into(),
                path: "a/b".into(),
                start: 0,
                limit: None
            }
        );
        let w = Request::Write {
            share: "s".into(),
            path: "f".into(),
            offset: 5,
            length: 10,
            finish: true,
            overwrite: false,
            sha256: None,
        };
        let json = serde_json::to_value(&w).unwrap();
        assert_eq!(json["op"], "write");
        assert_eq!(json["offset"], 5);
        assert_eq!(
            serde_json::from_value::<Request>(json).unwrap(),
            w,
            "round trip"
        );
        let shares: Request = serde_json::from_str(r#"{"op":"shares"}"#).unwrap();
        assert_eq!(shares, Request::Shares);
        assert!(serde_json::from_str::<Request>(r#"{"op":"format_disk"}"#).is_err());
        assert!(serde_json::from_str::<Request>(r#"{"op":"list","share":"x"}"#).is_err());
    }

    #[test]
    fn request_classes() {
        let read = Request::Read {
            share: "s".into(),
            path: "p".into(),
            offset: 0,
            length: None,
        };
        assert!(!read.is_write());
        assert!(read.is_transfer());
        assert_eq!(read.op(), "read");
        assert_eq!(read.share(), Some("s"));
        assert_eq!(read.log_path(), Some("p"));
        for w in [
            Request::Mkdir {
                share: "s".into(),
                path: "p".into(),
            },
            Request::Delete {
                share: "s".into(),
                path: "p".into(),
            },
            Request::TrashPurge {
                share: "s".into(),
                id: None,
            },
            Request::UploadStatus {
                share: "s".into(),
                path: "p".into(),
            },
        ] {
            assert!(w.is_write(), "{}", w.op());
        }
        let list: Request = serde_json::from_str(r#"{"op":"trash_list","share":"s"}"#).unwrap();
        assert!(!list.is_write());
        assert_eq!(list.share(), Some("s"));
        assert_eq!(Request::Shares.share(), None);
    }

    #[test]
    fn responses_have_the_documented_json() {
        let ok = Response::Ok(Reply::Done);
        assert_eq!(
            serde_json::to_string(&ok).unwrap(),
            r#"{"ok":{"kind":"done"}}"#
        );
        let e = Response::error(ErrorCode::ReadOnly, "share is read-only");
        assert_eq!(
            serde_json::to_string(&e).unwrap(),
            r#"{"error":{"code":"read_only","message":"share is read-only"}}"#
        );
        let data = Response::Ok(Reply::Data {
            offset: 1,
            length: 2,
            size: 3,
            modified: None,
        });
        let back: Response = serde_json::from_str(&serde_json::to_string(&data).unwrap()).unwrap();
        assert_eq!(back, data);
        for code in [
            ErrorCode::BadRequest,
            ErrorCode::LinkRefused,
            ErrorCode::OffsetMismatch,
            ErrorCode::Io,
            ErrorCode::NotADirectory,
            ErrorCode::Protected,
        ] {
            let json = serde_json::to_string(&code).unwrap();
            assert_eq!(json, format!("\"{code}\""));
        }
    }

    #[test]
    fn trash_items_expire_after_30_days() {
        let meta = TrashMeta {
            path: "a/b.txt".into(),
            kind: EntryKind::File,
            size: 3,
            deleted_at: 1_000,
            deleted_by: Some(Caller {
                device_id: DeviceId(2),
                name: "laptop".into(),
            }),
        };
        assert!(!meta.expired(1_000 + TRASH_KEEP_SECS - 1));
        assert!(meta.expired(1_000 + TRASH_KEEP_SECS));
        let item = meta.item("x-1");
        assert_eq!(item.expires_at, 1_000 + TRASH_KEEP_SECS);
        assert_eq!(item.deleted_by.unwrap().device_id, DeviceId(2));
        assert!(is_valid_trash_id("1700000000-00ab"));
        assert!(!is_valid_trash_id("../x"));
        assert!(!is_valid_trash_id(""));
        assert!(!is_valid_trash_id("A"));
        assert!(is_sha256_hex(&"ab".repeat(32)));
        assert!(!is_sha256_hex("abc"));
    }

    // ------------------------------------------------------------ callers

    fn record(id: u64, ip: [u8; 4], role: Role) -> DeviceRecord {
        DeviceRecord::from_device(Device {
            id: DeviceId(id),
            name: format!("d{id}"),
            public_key: KeyPair::generate().public_key(),
            vip: Ipv4Addr::from(ip),
            role,
        })
    }

    #[test]
    fn only_owner_peers_may_call() {
        let me = record(1, [100, 64, 0, 1], Role::Owner);
        let laptop = record(2, [100, 64, 0, 2], Role::Owner);
        let guest = record(
            3,
            [100, 64, 0, 3],
            Role::Guest {
                access: Default::default(),
            },
        );
        let itself = me.clone();
        let peers: Vec<Peer> = [laptop, guest, itself]
            .into_iter()
            .map(|d| Peer {
                device: d,
                reach: crate::proto::Reach::All,
            })
            .collect();
        let allowed = allowed_callers(&me, &peers);
        assert_eq!(
            allowed.keys().copied().collect::<Vec<_>>(),
            [Ipv4Addr::new(100, 64, 0, 2)]
        );
        assert_eq!(allowed[&Ipv4Addr::new(100, 64, 0, 2)].name, "d2");

        let guest_me = record(
            4,
            [100, 64, 0, 4],
            Role::Guest {
                access: Default::default(),
            },
        );
        assert!(allowed_callers(&guest_me, &peers).is_empty());
    }

    // ------------------------------------------------------------ shares.toml

    #[test]
    fn shares_round_trip() {
        let mut config = SharesConfig::default();
        let mut s = Share::new("fotos", "Fotos", "D:\\Fotos");
        s.read_only = false;
        config.shares.push(s);
        config
            .shares
            .push(Share::new("docs", "Docs", "C:\\Users\\x\\Docs"));
        let text = config.to_toml().unwrap();
        let loaded = parse_shares(&text).unwrap();
        assert_eq!(loaded.config, config);
        assert!(!loaded.needs_save());
        assert!(loaded.dropped.is_empty());
        assert!(config.find("docs").unwrap().read_only);
        assert_eq!(share_ids(&config).len(), 2);
    }

    #[test]
    fn shares_upgrade_from_version_0() {
        let text = r#"
future_key = "kept"

[[shares]]
id = "fotos"
path = "D:\\Fotos"

[[shares]]
id = "musica"
name = "Música"
path = "D:\\Music"
read_only = "yes please"
color = "gold"

[[shares]]
name = "no id"
path = "D:\\x"

[[shares]]
id = "Bad Id!"
path = "D:\\y"

[[shares]]
id = "fotos"
path = "D:\\Again"

[[shares]]
id = "nopath"
"#;
        let loaded = parse_shares(text).unwrap();
        assert_eq!(loaded.from_version, 0);
        assert!(loaded.needs_save());
        let c = &loaded.config;
        assert_eq!(c.defaults_version, SHARES_DEFAULTS_VERSION);
        assert_eq!(c.extra["future_key"], Value::String("kept".into()));
        assert_eq!(c.shares.len(), 2);
        // Missing read_only and name: read-only, named after the id.
        assert_eq!(c.shares[0].name, "fotos");
        assert!(c.shares[0].read_only);
        // Wrong type: reset to read-only, unknown keys kept.
        assert!(c.shares[1].read_only);
        assert_eq!(c.shares[1].name, "Música");
        assert_eq!(c.shares[1].extra["color"], Value::String("gold".into()));
        assert_eq!(loaded.reset, ["shares[1].read_only"]);
        assert_eq!(loaded.dropped.len(), 4, "{:?}", loaded.dropped);
        // The rewritten file reads back the same and keeps the unknown keys.
        let again = parse_shares(&c.to_toml().unwrap()).unwrap();
        assert_eq!(&again.config, c);
        assert!(!again.needs_save());
    }

    #[test]
    fn shares_odd_files() {
        let empty = parse_shares("").unwrap();
        assert!(empty.config.shares.is_empty());
        assert!(empty.needs_save());
        let wrong = parse_shares("shares = 3").unwrap();
        assert_eq!(wrong.reset, ["shares"]);
        assert!(parse_shares("not [ toml").is_err());
        let newer = parse_shares("defaults_version = 9").unwrap();
        assert_eq!(newer.config.defaults_version, 9);
        assert!(!newer.needs_save());
    }

    #[test]
    fn new_share_ids() {
        let mut c = SharesConfig::default();
        assert_eq!(c.new_id("Mis Fotos 2024!"), "mis-fotos-2024");
        assert_eq!(c.new_id("Música"), "m-sica");
        assert_eq!(c.new_id("***"), "share");
        c.shares.push(Share::new("fotos", "Fotos", "D:\\Fotos"));
        assert_eq!(c.new_id("Fotos"), "fotos-2");
        assert!(is_valid_share_id(&c.new_id(&"x".repeat(100))));
    }
}
