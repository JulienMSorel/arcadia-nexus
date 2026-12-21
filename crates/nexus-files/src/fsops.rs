//! File operations confined to one share. Every path a caller gives is
//! checked by [`RelPath`] and then resolved here one component at a time:
//! a symbolic link, junction or mount point anywhere on the way is refused
//! ([`ErrorCode::LinkRefused`]), and the final path, once resolved by the
//! operating system, must still be inside the share's folder.
//!
//! On Windows, `std` reports name-surrogate reparse points (symbolic links,
//! junctions, mount points) as links; other reparse points (OneDrive
//! placeholders, deduplicated files) do not redirect names and are
//! allowed, but the canonical-path check still applies to them.
//!
//! Errors carry only a code and a short text: never a local path.

use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::UNIX_EPOCH;

use nexus_core::files::{
    is_internal_name, is_sha256_hex, is_valid_trash_id, partial_name, validate_name, Caller, Entry,
    EntryKind, ErrorCode, RelPath, Share, TrashItem, TrashMeta, MAX_LIST_PAGE,
};
use sha2::{Digest, Sha256};

/// A failed operation: what the caller gets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OpError {
    pub code: ErrorCode,
    pub message: String,
}

impl OpError {
    pub fn new(code: ErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
        }
    }
}

impl std::fmt::Display for OpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.code, self.message)
    }
}

impl std::error::Error for OpError {}

pub type OpResult<T> = Result<T, OpError>;

/// An I/O error as the caller sees it. `std::io::Error` texts carry the OS
/// message only, never the path.
pub fn io_error(e: io::Error) -> OpError {
    let code = match e.kind() {
        io::ErrorKind::NotFound => ErrorCode::NotFound,
        io::ErrorKind::AlreadyExists => ErrorCode::AlreadyExists,
        _ => ErrorCode::Io,
    };
    OpError::new(code, e.to_string())
}

/// Is this entry a link that may lead out of the share?
fn is_link(meta: &Metadata) -> bool {
    meta.file_type().is_symlink()
}

/// Hidden or system on Windows; never on other systems.
fn is_hidden(meta: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_ATTRIBUTE_HIDDEN, FILE_ATTRIBUTE_SYSTEM,
        };
        meta.file_attributes() & (FILE_ATTRIBUTE_HIDDEN | FILE_ATTRIBUTE_SYSTEM) != 0
    }
    #[cfg(not(windows))]
    {
        let _ = meta;
        false
    }
}

/// Marks a file hidden or visible (Windows only; best effort).
pub(crate) fn set_hidden(path: &Path, hidden: bool) {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::{
            GetFileAttributesW, SetFileAttributesW, FILE_ATTRIBUTE_HIDDEN, INVALID_FILE_ATTRIBUTES,
        };
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: `wide` is a NUL-terminated UTF-16 string alive for both calls.
        unsafe {
            let attrs = GetFileAttributesW(wide.as_ptr());
            if attrs != INVALID_FILE_ATTRIBUTES {
                let attrs = if hidden {
                    attrs | FILE_ATTRIBUTE_HIDDEN
                } else {
                    attrs & !FILE_ATTRIBUTE_HIDDEN
                };
                SetFileAttributesW(wide.as_ptr(), attrs);
            }
        }
    }
    #[cfg(not(windows))]
    let _ = (path, hidden);
}

fn unix_secs(meta: &Metadata) -> Option<i64> {
    let t = meta.modified().ok()?;
    match t.duration_since(UNIX_EPOCH) {
        Ok(d) => i64::try_from(d.as_secs()).ok(),
        Err(e) => i64::try_from(e.duration().as_secs()).ok().map(|s| -s),
    }
}

fn entry(name: &str, meta: &Metadata) -> Entry {
    let dir = meta.is_dir();
    Entry {
        name: name.to_string(),
        kind: if dir { EntryKind::Dir } else { EntryKind::File },
        size: if dir { 0 } else { meta.len() },
        modified: unix_secs(meta),
        hidden: is_hidden(meta),
    }
}

/// Lowercase hex.
pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// SHA-256 of everything `r` yields, and how many bytes that was.
pub fn sha256_of(mut r: impl Read) -> io::Result<(u64, String)> {
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = match r.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    Ok((total, hex(&hasher.finalize())))
}

/// Was this error a move between two volumes (`rename` cannot do it)?
fn crosses_devices(e: &io::Error) -> bool {
    // ERROR_NOT_SAME_DEVICE on Windows, EXDEV elsewhere.
    #[cfg(windows)]
    let code = 17;
    #[cfg(not(windows))]
    let code = 18;
    e.raw_os_error() == Some(code)
}

/// Moves a file or folder, also between volumes (copy, then delete the
/// original; links inside a copied folder are left out, never followed).
fn move_any(from: &Path, to: &Path) -> io::Result<()> {
    match fs::rename(from, to) {
        Ok(()) => Ok(()),
        Err(e) if crosses_devices(&e) => copy_move(from, to),
        Err(e) => Err(e),
    }
}

/// The move between volumes. The copy is made under a hidden partial name
/// and renamed when complete, so `to` never exists half copied. If the
/// original cannot be removed afterwards, that is an error but the
/// complete copy stays: nothing is lost.
fn copy_move(from: &Path, to: &Path) -> io::Result<()> {
    let name = to.file_name().unwrap_or_default().to_string_lossy();
    let staging = to.with_file_name(partial_name(&name));
    if let Err(e) = copy_tree(from, &staging).and_then(|()| fs::rename(&staging, to)) {
        let _ = remove_any(&staging);
        return Err(e);
    }
    remove_any(from)
}

fn copy_tree(from: &Path, to: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(from)?;
    if is_link(&meta) {
        return Ok(());
    }
    if meta.is_dir() {
        fs::create_dir(to)?;
        for item in fs::read_dir(from)? {
            let item = item?;
            copy_tree(&item.path(), &to.join(item.file_name()))?;
        }
        Ok(())
    } else {
        fs::copy(from, to).map(|_| ())
    }
}

/// Deletes a file, a link, or a folder with everything in it (links inside
/// are removed, not followed).
fn remove_any(path: &Path) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if meta.is_dir() && !is_link(&meta) {
        fs::remove_dir_all(path)
    } else if meta.is_dir() {
        // A directory link or junction: remove the link itself.
        fs::remove_dir(path)
    } else {
        fs::remove_file(path)
    }
}

/// Bytes in the files under `path` (links skipped; stops counting after a
/// million entries).
fn tree_size(path: &Path) -> u64 {
    let mut total = 0u64;
    let mut seen = 0u32;
    let mut stack = vec![path.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let Ok(items) = fs::read_dir(&dir) else {
            continue;
        };
        for item in items.flatten() {
            seen += 1;
            if seen > 1_000_000 {
                return total;
            }
            let Ok(meta) = fs::symlink_metadata(item.path()) else {
                continue;
            };
            if is_link(&meta) {
                continue;
            }
            if meta.is_dir() {
                stack.push(item.path());
            } else {
                total = total.saturating_add(meta.len());
            }
        }
    }
    total
}

/// Whether the last component may be missing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Want {
    Existing,
    MayBeMissing,
}

/// A file being read: positioned at `offset`, `length` bytes to send.
#[derive(Debug)]
pub struct ReadPlan {
    pub file: File,
    pub offset: u64,
    pub length: u64,
    pub size: u64,
    pub modified: Option<i64>,
}

/// Where an upload goes.
#[derive(Debug, Clone)]
pub struct UploadPaths {
    pub target: PathBuf,
    pub partial: PathBuf,
}

/// One share's folder and its trash.
#[derive(Debug, Clone)]
pub struct ShareFs {
    /// The share's folder, canonical.
    root: PathBuf,
    /// `<trash base>/<share id>`; outside the shared folder.
    trash: PathBuf,
    /// Folders never served even when a share contains them (the agent
    /// data folder with the device key, the trash), canonical.
    protected: Vec<PathBuf>,
    pub read_only: bool,
}

static TRASH_COUNTER: AtomicU64 = AtomicU64::new(0);

fn protected_error() -> OpError {
    OpError::new(ErrorCode::Protected, "this folder belongs to the app")
}

impl ShareFs {
    /// Opens a share. `trash_base` is the agent's trash folder (one
    /// subfolder per share id). `protected` folders (the agent data folder,
    /// which holds `device.toml`, and the trash) are never served, listed,
    /// moved or deleted, even if Greg shares a folder above them (`C:\`).
    pub fn open(share: &Share, trash_base: &Path, protected: &[PathBuf]) -> OpResult<Self> {
        let missing = || OpError::new(ErrorCode::ShareMissing, "the shared folder is missing");
        let root = fs::canonicalize(&share.path).map_err(|_| missing())?;
        if !fs::metadata(&root).map_err(|_| missing())?.is_dir() {
            return Err(missing());
        }
        let mut guarded: Vec<PathBuf> = protected
            .iter()
            .chain([&trash_base.to_path_buf()])
            .filter_map(|p| fs::canonicalize(p).ok())
            .collect();
        guarded.dedup();
        Ok(Self {
            root,
            trash: trash_base.join(&share.id),
            protected: guarded,
            read_only: share.read_only,
        })
    }

    /// Is this canonical path inside a protected folder?
    fn is_protected(&self, canon: &Path) -> bool {
        self.protected.iter().any(|p| canon.starts_with(p))
    }

    /// Refuses to delete, move or rename `path` when a protected folder is
    /// inside it (or is it).
    fn guard_contents(&self, path: &Path) -> OpResult<()> {
        let canon = fs::canonicalize(path).map_err(io_error)?;
        if self.protected.iter().any(|p| p.starts_with(&canon)) {
            return Err(protected_error());
        }
        Ok(())
    }

    /// The canonical folder (for tests and the owner's own screens).
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Walks `rel` from the root, refusing links on the way, and checks the
    /// final path is still inside the share.
    fn resolve(&self, rel: &RelPath, want: Want) -> OpResult<PathBuf> {
        let mut cur = self.root.clone();
        let last = rel.parts().len();
        let mut missing = false;
        for (i, part) in rel.parts().iter().enumerate() {
            cur.push(part);
            match fs::symlink_metadata(&cur) {
                Ok(meta) => {
                    if is_link(&meta) {
                        return Err(OpError::new(
                            ErrorCode::LinkRefused,
                            "the path goes through a link or junction",
                        ));
                    }
                    if i + 1 < last && !meta.is_dir() {
                        return Err(OpError::new(ErrorCode::NotADirectory, "not a folder"));
                    }
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    if i + 1 == last && want == Want::MayBeMissing {
                        missing = true;
                    } else {
                        return Err(OpError::new(ErrorCode::NotFound, "not found"));
                    }
                }
                Err(e) => return Err(io_error(e)),
            }
        }
        // The deepest existing path, resolved by the OS, must stay inside.
        let check = if missing {
            cur.parent().unwrap_or(&self.root)
        } else {
            &cur
        };
        let canon = fs::canonicalize(check).map_err(io_error)?;
        if !canon.starts_with(&self.root) {
            return Err(OpError::new(
                ErrorCode::LinkRefused,
                "the path leaves the shared folder",
            ));
        }
        if self.is_protected(&canon) {
            return Err(protected_error());
        }
        Ok(cur)
    }

    fn existing(&self, rel: &RelPath) -> OpResult<(PathBuf, Metadata)> {
        let path = self.resolve(rel, Want::Existing)?;
        let meta = fs::symlink_metadata(&path).map_err(io_error)?;
        Ok((path, meta))
    }

    fn not_root(rel: &RelPath) -> OpResult<()> {
        if rel.is_root() {
            Err(OpError::new(
                ErrorCode::InvalidPath,
                "not allowed on the share's own folder",
            ))
        } else {
            Ok(())
        }
    }

    /// The parent folder of `rel`, which must exist.
    fn parent_dir(&self, rel: &RelPath) -> OpResult<PathBuf> {
        let parent = rel.parent().unwrap_or_default();
        let (path, meta) = self.existing(&parent)?;
        if !meta.is_dir() {
            return Err(OpError::new(ErrorCode::NotADirectory, "not a folder"));
        }
        Ok(path)
    }

    /// A free path for `rel` (parent exists, nothing there yet).
    fn free_target(&self, rel: &RelPath) -> OpResult<PathBuf> {
        Self::not_root(rel)?;
        self.parent_dir(rel)?;
        let path = self.resolve(rel, Want::MayBeMissing)?;
        if fs::symlink_metadata(&path).is_ok() {
            return Err(OpError::new(ErrorCode::AlreadyExists, "already exists"));
        }
        Ok(path)
    }

    // ------------------------------------------------------------ reading

    /// One page of a folder's entries, sorted by name ignoring case.
    /// Links, partial uploads and names the protocol cannot carry are left
    /// out.
    pub fn list(
        &self,
        rel: &RelPath,
        start: u32,
        limit: Option<u32>,
    ) -> OpResult<(u32, Vec<Entry>)> {
        let (path, meta) = self.existing(rel)?;
        if !meta.is_dir() {
            return Err(OpError::new(ErrorCode::NotADirectory, "not a folder"));
        }
        // Entry names come from the file system, so joined to the canonical
        // folder they compare exactly with the protected folders.
        let canon_dir = fs::canonicalize(&path).map_err(io_error)?;
        let mut entries = Vec::new();
        for item in fs::read_dir(&path).map_err(io_error)? {
            let Ok(item) = item else { continue };
            let Ok(name) = item.file_name().into_string() else {
                continue;
            };
            if validate_name(&name).is_err() || is_internal_name(&name) {
                continue;
            }
            let Ok(meta) = fs::symlink_metadata(item.path()) else {
                continue;
            };
            if is_link(&meta) || self.is_protected(&canon_dir.join(&name)) {
                continue;
            }
            entries.push(entry(&name, &meta));
        }
        entries.sort_by(|a, b| {
            a.name
                .to_lowercase()
                .cmp(&b.name.to_lowercase())
                .then_with(|| a.name.cmp(&b.name))
        });
        let total = u32::try_from(entries.len()).unwrap_or(u32::MAX);
        let limit = limit.unwrap_or(MAX_LIST_PAGE).min(MAX_LIST_PAGE) as usize;
        let page = entries
            .into_iter()
            .skip(start as usize)
            .take(limit)
            .collect();
        Ok((total, page))
    }

    pub fn stat(&self, rel: &RelPath) -> OpResult<Entry> {
        let (_, meta) = self.existing(rel)?;
        Ok(entry(rel.name().unwrap_or(""), &meta))
    }

    fn existing_file(&self, rel: &RelPath) -> OpResult<(PathBuf, Metadata)> {
        let (path, meta) = self.existing(rel)?;
        if meta.is_dir() {
            return Err(OpError::new(ErrorCode::IsADirectory, "is a folder"));
        }
        Ok((path, meta))
    }

    /// SHA-256 of a whole file.
    pub fn hash(&self, rel: &RelPath) -> OpResult<(u64, String)> {
        let (path, _) = self.existing_file(rel)?;
        let file = File::open(path).map_err(io_error)?;
        sha256_of(file).map_err(io_error)
    }

    /// Opens a file for a ranged read: `offset` up to the size, `length`
    /// clipped at the end of the file.
    pub fn read(&self, rel: &RelPath, offset: u64, length: Option<u64>) -> OpResult<ReadPlan> {
        let (path, _) = self.existing_file(rel)?;
        let mut file = File::open(path).map_err(io_error)?;
        let meta = file.metadata().map_err(io_error)?;
        let size = meta.len();
        if offset > size {
            return Err(OpError::new(ErrorCode::TooLarge, "offset is past the end"));
        }
        let length = length.unwrap_or(u64::MAX).min(size - offset);
        file.seek(SeekFrom::Start(offset)).map_err(io_error)?;
        Ok(ReadPlan {
            file,
            offset,
            length,
            size,
            modified: unix_secs(&meta),
        })
    }

    // ------------------------------------------------------------ uploads

    /// The target and partial file of an upload to `rel`.
    pub fn upload_paths(&self, rel: &RelPath) -> OpResult<UploadPaths> {
        Self::not_root(rel)?;
        let dir = self.parent_dir(rel)?;
        let target = self.resolve(rel, Want::MayBeMissing)?;
        if let Ok(meta) = fs::symlink_metadata(&target) {
            if meta.is_dir() {
                return Err(OpError::new(ErrorCode::IsADirectory, "is a folder"));
            }
        }
        let name = rel.name().unwrap_or_default();
        let partial = dir.join(partial_name(name));
        if let Ok(meta) = fs::symlink_metadata(&partial) {
            if is_link(&meta) || meta.is_dir() {
                return Err(OpError::new(
                    ErrorCode::LinkRefused,
                    "the partial upload is not a plain file",
                ));
            }
        }
        Ok(UploadPaths { target, partial })
    }

    /// Bytes already held for an upload (0 when none).
    pub fn partial_size(&self, rel: &RelPath) -> OpResult<u64> {
        let paths = self.upload_paths(rel)?;
        Ok(fs::metadata(&paths.partial).map(|m| m.len()).unwrap_or(0))
    }

    /// Opens the partial file to write at `offset`: 0 starts again, any
    /// other offset must equal what is already there.
    pub fn open_partial(&self, paths: &UploadPaths, offset: u64) -> OpResult<File> {
        if offset == 0 {
            let file = OpenOptions::new()
                .write(true)
                .create(true)
                .truncate(true)
                .open(&paths.partial)
                .map_err(io_error)?;
            set_hidden(&paths.partial, true);
            return Ok(file);
        }
        let have = fs::metadata(&paths.partial).map(|m| m.len()).unwrap_or(0);
        if have != offset {
            return Err(OpError::new(
                ErrorCode::OffsetMismatch,
                format!("the partial upload has {have} bytes"),
            ));
        }
        OpenOptions::new()
            .append(true)
            .open(&paths.partial)
            .map_err(io_error)
    }

    /// Checks the partial file's SHA-256 and puts it in place by an atomic
    /// rename. A hash mismatch drops the partial file.
    pub fn finish_upload(
        &self,
        paths: &UploadPaths,
        overwrite: bool,
        expected: Option<&str>,
    ) -> OpResult<(u64, String)> {
        let file = File::open(&paths.partial).map_err(io_error)?;
        let (size, sha) = sha256_of(file).map_err(io_error)?;
        if let Some(expected) = expected {
            if !sha.eq_ignore_ascii_case(expected) {
                let _ = fs::remove_file(&paths.partial);
                return Err(OpError::new(
                    ErrorCode::HashMismatch,
                    "the uploaded file's SHA-256 does not match",
                ));
            }
        }
        if let Ok(meta) = fs::symlink_metadata(&paths.target) {
            if meta.is_dir() || is_link(&meta) {
                return Err(OpError::new(ErrorCode::IsADirectory, "is a folder"));
            }
            if !overwrite {
                return Err(OpError::new(ErrorCode::AlreadyExists, "already exists"));
            }
        }
        set_hidden(&paths.partial, false);
        if let Err(e) = fs::rename(&paths.partial, &paths.target) {
            set_hidden(&paths.partial, true);
            return Err(io_error(e));
        }
        Ok((size, sha))
    }

    /// Drops an unfinished upload (nothing to do if there is none).
    pub fn cancel_upload(&self, rel: &RelPath) -> OpResult<()> {
        let paths = self.upload_paths(rel)?;
        match fs::remove_file(&paths.partial) {
            Ok(()) => Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            Err(e) => Err(io_error(e)),
        }
    }

    // ------------------------------------------------------------ changes

    pub fn mkdir(&self, rel: &RelPath) -> OpResult<()> {
        let path = self.free_target(rel)?;
        fs::create_dir(path).map_err(io_error)
    }

    /// A new name in the same folder (a change of case only is allowed).
    pub fn rename(&self, rel: &RelPath, name: &str) -> OpResult<()> {
        Self::not_root(rel)?;
        validate_name(name).map_err(|e| OpError::new(ErrorCode::InvalidPath, e.to_string()))?;
        let (from, _) = self.existing(rel)?;
        self.guard_contents(&from)?;
        let parent = rel.parent().unwrap_or_default();
        let to_rel = parent
            .join(name)
            .map_err(|e| OpError::new(ErrorCode::InvalidPath, e.to_string()))?;
        let old = rel.name().unwrap_or_default();
        if old == name {
            return Ok(());
        }
        let to = if to_rel.same_as(rel) {
            from.with_file_name(name)
        } else {
            self.free_target(&to_rel)?
        };
        fs::rename(from, to).map_err(io_error)
    }

    /// Moves within the share; the target must not exist.
    pub fn move_to(&self, from: &RelPath, to: &RelPath) -> OpResult<()> {
        Self::not_root(from)?;
        Self::not_root(to)?;
        if to.is_within(from) {
            return Err(OpError::new(
                ErrorCode::InvalidPath,
                "cannot move a folder into itself",
            ));
        }
        let (src, _) = self.existing(from)?;
        self.guard_contents(&src)?;
        let dst = self.free_target(to)?;
        fs::rename(src, dst).map_err(io_error)
    }

    // ------------------------------------------------------------ trash

    fn trash_item(&self, id: &str) -> OpResult<(PathBuf, PathBuf)> {
        if !is_valid_trash_id(id) {
            return Err(OpError::new(ErrorCode::NotFound, "no such trash item"));
        }
        Ok((self.trash.join(id), self.trash.join(format!("{id}.json"))))
    }

    fn new_trash_id(&self, now: i64) -> String {
        loop {
            let n = TRASH_COUNTER.fetch_add(1, Ordering::Relaxed);
            let id = format!("{}-{n:x}-{:x}", now.max(0), std::process::id());
            if fs::symlink_metadata(self.trash.join(&id)).is_err()
                && fs::symlink_metadata(self.trash.join(format!("{id}.json"))).is_err()
            {
                return id;
            }
        }
    }

    /// Moves an entry to the share's trash (outside the shared folder).
    pub fn delete(&self, rel: &RelPath, by: Option<Caller>, now: i64) -> OpResult<String> {
        Self::not_root(rel)?;
        let (path, meta) = self.existing(rel)?;
        self.guard_contents(&path)?;
        fs::create_dir_all(&self.trash).map_err(io_error)?;
        let id = self.new_trash_id(now);
        let (item, meta_path) = self.trash_item(&id)?;
        let dir = meta.is_dir();
        let record = TrashMeta {
            path: rel.to_string(),
            kind: if dir { EntryKind::Dir } else { EntryKind::File },
            size: if dir { tree_size(&path) } else { meta.len() },
            deleted_at: now,
            deleted_by: by,
        };
        let json = serde_json::to_vec_pretty(&record)
            .map_err(|e| OpError::new(ErrorCode::Io, e.to_string()))?;
        fs::write(&meta_path, json).map_err(io_error)?;
        if let Err(e) = move_any(&path, &item) {
            // A complete copy may be there even so (the original could not
            // be removed, maybe only in part): then it must stay listed.
            if fs::symlink_metadata(&item).is_err() {
                let _ = fs::remove_file(&meta_path);
            }
            return Err(io_error(e));
        }
        Ok(id)
    }

    /// The trash, newest first. Expired items are purged on the way.
    pub fn trash_list(&self, now: i64) -> OpResult<Vec<TrashItem>> {
        match scan_trash(&self.trash, now) {
            Ok((items, _)) => Ok(items),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Vec::new()),
            Err(e) => Err(io_error(e)),
        }
    }

    /// Puts an item back at its original path or at `to`; never over an
    /// existing entry, never outside the share. Missing parent folders are
    /// created again.
    pub fn trash_restore(&self, id: &str, to: Option<&RelPath>) -> OpResult<RelPath> {
        let (item, meta_path) = self.trash_item(id)?;
        let meta = read_meta(&meta_path)
            .filter(|_| fs::symlink_metadata(&item).is_ok())
            .ok_or_else(|| OpError::new(ErrorCode::NotFound, "no such trash item"))?;
        let target = match to {
            Some(to) => to.clone(),
            None => RelPath::parse(&meta.path)
                .map_err(|e| OpError::new(ErrorCode::InvalidPath, e.to_string()))?,
        };
        Self::not_root(&target)?;
        self.make_parents(&target)?;
        let dst = self.free_target(&target)?;
        move_any(&item, &dst).map_err(io_error)?;
        let _ = fs::remove_file(&meta_path);
        Ok(target)
    }

    /// Creates the missing folders above `rel`, refusing links on the way.
    fn make_parents(&self, rel: &RelPath) -> OpResult<()> {
        let Some(parent) = rel.parent() else {
            return Ok(());
        };
        let mut cur = RelPath::root();
        for part in parent.parts() {
            cur = cur
                .join(part)
                .map_err(|e| OpError::new(ErrorCode::InvalidPath, e.to_string()))?;
            let path = self.resolve(&cur, Want::MayBeMissing)?;
            match fs::symlink_metadata(&path) {
                Ok(meta) if meta.is_dir() => {}
                Ok(_) => return Err(OpError::new(ErrorCode::NotADirectory, "not a folder")),
                Err(_) => fs::create_dir(&path).map_err(io_error)?,
            }
        }
        Ok(())
    }

    /// Deletes for good one item, or (no id) everything in the trash.
    pub fn trash_purge(&self, id: Option<&str>) -> OpResult<u32> {
        match id {
            Some(id) => {
                let (item, meta_path) = self.trash_item(id)?;
                if fs::symlink_metadata(&meta_path).is_err() {
                    return Err(OpError::new(ErrorCode::NotFound, "no such trash item"));
                }
                if fs::symlink_metadata(&item).is_ok() {
                    remove_any(&item).map_err(io_error)?;
                }
                let _ = fs::remove_file(&meta_path);
                Ok(1)
            }
            None => {
                let mut count = 0;
                let dir = match fs::read_dir(&self.trash) {
                    Ok(dir) => dir,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(0),
                    Err(e) => return Err(io_error(e)),
                };
                for item in dir.flatten() {
                    let path = item.path();
                    let is_meta = path.extension().is_some_and(|e| e == "json");
                    remove_any(&path).map_err(io_error)?;
                    if is_meta {
                        count += 1;
                    }
                }
                Ok(count)
            }
        }
    }
}

fn read_meta(meta_path: &Path) -> Option<TrashMeta> {
    let bytes = fs::read(meta_path).ok()?;
    serde_json::from_slice(&bytes).ok()
}

/// The items in one share's trash folder, newest first, and how many
/// expired ones were purged. An item whose file is not there (yet: another
/// request may be moving it in) is skipped, never forgotten.
fn scan_trash(dir: &Path, now: i64) -> io::Result<(Vec<TrashItem>, u32)> {
    let mut items = Vec::new();
    let mut purged = 0;
    for file in fs::read_dir(dir)?.flatten() {
        let name = file.file_name().to_string_lossy().into_owned();
        let Some(id) = name
            .strip_suffix(".json")
            .filter(|id| is_valid_trash_id(id))
        else {
            continue;
        };
        let (item, meta_path) = (dir.join(id), file.path());
        let Some(meta) = read_meta(&meta_path) else {
            continue;
        };
        let present = fs::symlink_metadata(&item).is_ok();
        if meta.expired(now) {
            // Kept for the next round if something still holds it open.
            if !present || remove_any(&item).is_ok() {
                let _ = fs::remove_file(&meta_path);
                purged += 1;
            }
        } else if present {
            items.push(meta.item(id));
        }
    }
    items.sort_by(|a, b| b.deleted_at.cmp(&a.deleted_at).then(b.id.cmp(&a.id)));
    Ok((items, purged))
}

/// Purges the items older than 30 days in every share's trash, also of
/// shares that were removed or whose folder is missing; how many went.
pub fn purge_expired(trash_base: &Path, now: i64) -> u32 {
    let Ok(shares) = fs::read_dir(trash_base) else {
        return 0;
    };
    shares
        .flatten()
        .filter_map(|dir| scan_trash(&dir.path(), now).ok())
        .map(|(_, purged)| purged)
        .sum()
}

/// Checks a SHA-256 given by a caller.
pub fn check_sha256(text: Option<&str>) -> OpResult<()> {
    match text {
        Some(t) if !is_sha256_hex(t) => Err(OpError::new(
            ErrorCode::BadRequest,
            "sha256 must be 64 hex digits",
        )),
        _ => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    struct Fixture {
        _dir: tempfile::TempDir,
        share_dir: PathBuf,
        outside: PathBuf,
        fs: ShareFs,
    }

    fn fixture(read_only: bool) -> Fixture {
        let dir = tempfile::tempdir().unwrap();
        let share_dir = dir.path().join("share");
        let outside = dir.path().join("outside");
        let trash = dir.path().join("agent").join("trash");
        fs::create_dir_all(share_dir.join("sub")).unwrap();
        fs::create_dir_all(&outside).unwrap();
        fs::write(share_dir.join("a.txt"), b"hello").unwrap();
        fs::write(share_dir.join("sub").join("b.txt"), b"world!").unwrap();
        fs::write(outside.join("secret.txt"), b"secret").unwrap();
        let mut share = Share::new("s", "S", share_dir.to_string_lossy());
        share.read_only = read_only;
        let fs = ShareFs::open(&share, &trash, &[]).unwrap();
        Fixture {
            _dir: dir,
            share_dir,
            outside,
            fs,
        }
    }

    fn rel(s: &str) -> RelPath {
        RelPath::parse(s).unwrap()
    }

    #[test]
    fn list_stat_and_read() {
        let f = fixture(true);
        fs::write(f.share_dir.join(partial_name("x")), b"..").unwrap();
        let (total, entries) = f.fs.list(&RelPath::root(), 0, None).unwrap();
        let names: Vec<_> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["a.txt", "sub"], "partial uploads are hidden");
        assert_eq!(total, 2);
        assert_eq!(entries[0].size, 5);
        assert_eq!(entries[1].kind, EntryKind::Dir);
        let (_, page) = f.fs.list(&RelPath::root(), 1, Some(5)).unwrap();
        assert_eq!(page.len(), 1);
        assert_eq!(f.fs.stat(&rel("sub/b.txt")).unwrap().size, 6);
        assert_eq!(f.fs.stat(&RelPath::root()).unwrap().kind, EntryKind::Dir);
        assert_eq!(
            f.fs.stat(&rel("nope")).unwrap_err().code,
            ErrorCode::NotFound
        );
        assert_eq!(
            f.fs.list(&rel("a.txt"), 0, None).unwrap_err().code,
            ErrorCode::NotADirectory
        );
        assert_eq!(
            f.fs.stat(&rel("a.txt/x")).unwrap_err().code,
            ErrorCode::NotADirectory
        );

        let mut plan = f.fs.read(&rel("sub/b.txt"), 2, Some(100)).unwrap();
        assert_eq!((plan.length, plan.size), (4, 6));
        let mut s = String::new();
        plan.file.read_to_string(&mut s).unwrap();
        assert_eq!(s, "rld!");
        assert_eq!(f.fs.read(&rel("a.txt"), 5, None).unwrap().length, 0);
        assert_eq!(
            f.fs.read(&rel("a.txt"), 6, None).unwrap_err().code,
            ErrorCode::TooLarge
        );
        assert_eq!(
            f.fs.read(&rel("sub"), 0, None).unwrap_err().code,
            ErrorCode::IsADirectory
        );
        let (size, sha) = f.fs.hash(&rel("a.txt")).unwrap();
        assert_eq!(size, 5);
        assert_eq!(
            sha,
            "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824"
        );
    }

    #[test]
    fn missing_share_folder() {
        let dir = tempfile::tempdir().unwrap();
        let share = Share::new("s", "S", dir.path().join("gone").to_string_lossy());
        assert_eq!(
            ShareFs::open(&share, dir.path(), &[]).unwrap_err().code,
            ErrorCode::ShareMissing
        );
    }

    #[test]
    fn upload_resume_and_finish() {
        let f = fixture(false);
        let target = rel("sub/new.bin");
        assert_eq!(f.fs.partial_size(&target).unwrap(), 0);
        let paths = f.fs.upload_paths(&target).unwrap();
        f.fs.open_partial(&paths, 0)
            .unwrap()
            .write_all(b"abc")
            .unwrap();
        assert_eq!(f.fs.partial_size(&target).unwrap(), 3);
        assert_eq!(
            f.fs.open_partial(&paths, 2).unwrap_err().code,
            ErrorCode::OffsetMismatch
        );
        f.fs.open_partial(&paths, 3)
            .unwrap()
            .write_all(b"def")
            .unwrap();
        let (_, expected) = sha256_of(&b"abcdef"[..]).unwrap();
        let (size, sha) = f.fs.finish_upload(&paths, false, Some(&expected)).unwrap();
        assert_eq!((size, sha.as_str()), (6, expected.as_str()));
        assert_eq!(
            fs::read(f.share_dir.join("sub/new.bin")).unwrap(),
            b"abcdef"
        );
        assert!(!paths.partial.exists());
        assert!(!f.fs.stat(&target).unwrap().hidden, "visible in Explorer");

        // Existing file: refused without overwrite, replaced with it.
        f.fs.open_partial(&paths, 0)
            .unwrap()
            .write_all(b"xyz")
            .unwrap();
        assert_eq!(
            f.fs.finish_upload(&paths, false, None).unwrap_err().code,
            ErrorCode::AlreadyExists
        );
        f.fs.finish_upload(&paths, true, None).unwrap();
        assert_eq!(fs::read(f.share_dir.join("sub/new.bin")).unwrap(), b"xyz");

        // Wrong hash: the partial is dropped.
        f.fs.open_partial(&paths, 0)
            .unwrap()
            .write_all(b"q")
            .unwrap();
        assert_eq!(
            f.fs.finish_upload(&paths, true, Some(&"0".repeat(64)))
                .unwrap_err()
                .code,
            ErrorCode::HashMismatch
        );
        assert!(!paths.partial.exists());

        f.fs.open_partial(&paths, 0)
            .unwrap()
            .write_all(b"q")
            .unwrap();
        f.fs.cancel_upload(&target).unwrap();
        assert!(!paths.partial.exists());
        f.fs.cancel_upload(&target).unwrap();

        assert_eq!(
            f.fs.upload_paths(&rel("sub")).unwrap_err().code,
            ErrorCode::IsADirectory
        );
        assert_eq!(
            f.fs.upload_paths(&rel("nodir/x")).unwrap_err().code,
            ErrorCode::NotFound
        );
        assert_eq!(
            f.fs.upload_paths(&RelPath::root()).unwrap_err().code,
            ErrorCode::InvalidPath
        );
        assert!(check_sha256(Some("zz")).is_err());
        assert!(check_sha256(Some(&expected)).is_ok());
        assert!(check_sha256(None).is_ok());
    }

    #[test]
    fn mkdir_rename_move() {
        let f = fixture(false);
        f.fs.mkdir(&rel("new")).unwrap();
        assert!(f.share_dir.join("new").is_dir());
        assert_eq!(
            f.fs.mkdir(&rel("new")).unwrap_err().code,
            ErrorCode::AlreadyExists
        );
        assert_eq!(
            f.fs.mkdir(&rel("x/y")).unwrap_err().code,
            ErrorCode::NotFound
        );

        f.fs.rename(&rel("a.txt"), "renamed.txt").unwrap();
        assert!(f.share_dir.join("renamed.txt").is_file());
        assert_eq!(
            f.fs.rename(&rel("renamed.txt"), "sub").unwrap_err().code,
            ErrorCode::AlreadyExists
        );
        assert_eq!(
            f.fs.rename(&rel("renamed.txt"), "../x").unwrap_err().code,
            ErrorCode::InvalidPath
        );
        assert_eq!(
            f.fs.rename(&rel("renamed.txt"), "CON").unwrap_err().code,
            ErrorCode::InvalidPath
        );
        // Case only.
        f.fs.rename(&rel("renamed.txt"), "Renamed.txt").unwrap();
        let (_, entries) = f.fs.list(&RelPath::root(), 0, None).unwrap();
        assert!(entries.iter().any(|e| e.name == "Renamed.txt"));

        f.fs.move_to(&rel("Renamed.txt"), &rel("new/moved.txt"))
            .unwrap();
        assert!(f.share_dir.join("new/moved.txt").is_file());
        assert_eq!(
            f.fs.move_to(&rel("new"), &rel("new/inner"))
                .unwrap_err()
                .code,
            ErrorCode::InvalidPath
        );
        assert_eq!(
            f.fs.move_to(&rel("new"), &rel("sub/b.txt"))
                .unwrap_err()
                .code,
            ErrorCode::AlreadyExists
        );
        f.fs.move_to(&rel("new"), &rel("sub/new")).unwrap();
        assert!(f.share_dir.join("sub/new/moved.txt").is_file());
        assert_eq!(
            f.fs.move_to(&RelPath::root(), &rel("x")).unwrap_err().code,
            ErrorCode::InvalidPath
        );
    }

    #[test]
    fn delete_restore_and_purge() {
        let f = fixture(false);
        let by = Caller {
            device_id: nexus_core::device::DeviceId(7),
            name: "laptop".into(),
        };
        let id = f.fs.delete(&rel("sub"), Some(by.clone()), 1_000).unwrap();
        assert!(!f.share_dir.join("sub").exists());
        // The trash is outside the shared folder.
        let (_, entries) = f.fs.list(&RelPath::root(), 0, None).unwrap();
        assert_eq!(entries.len(), 1);
        let items = f.fs.trash_list(1_001).unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].path, "sub");
        assert_eq!(items[0].kind, EntryKind::Dir);
        assert_eq!(items[0].size, 6);
        assert_eq!(items[0].deleted_by, Some(by));

        // Restore to the original place, then delete again and restore
        // under another name when the original is taken.
        assert_eq!(f.fs.trash_restore(&id, None).unwrap().to_string(), "sub");
        assert_eq!(fs::read(f.share_dir.join("sub/b.txt")).unwrap(), b"world!");
        let id = f.fs.delete(&rel("sub/b.txt"), None, 1_000).unwrap();
        fs::write(f.share_dir.join("sub/b.txt"), b"new").unwrap();
        assert_eq!(
            f.fs.trash_restore(&id, None).unwrap_err().code,
            ErrorCode::AlreadyExists
        );
        let other = rel("sub/b (restored).txt");
        f.fs.trash_restore(&id, Some(&other)).unwrap();
        assert_eq!(
            fs::read(f.share_dir.join("sub/b (restored).txt")).unwrap(),
            b"world!"
        );
        assert!(f.fs.trash_list(1_001).unwrap().is_empty());

        // Restore re-creates a missing parent folder.
        let id = f.fs.delete(&rel("sub/b.txt"), None, 1_000).unwrap();
        f.fs.delete(&rel("sub"), None, 1_000).unwrap();
        assert_eq!(
            f.fs.trash_restore(&id, None).unwrap().to_string(),
            "sub/b.txt"
        );
        assert_eq!(fs::read(f.share_dir.join("sub/b.txt")).unwrap(), b"new");

        // Purge one, purge all, expiry after 30 days.
        let a = f.fs.delete(&rel("a.txt"), None, 1_000).unwrap();
        assert_eq!(f.fs.trash_purge(Some(&a)).unwrap(), 1);
        assert_eq!(
            f.fs.trash_purge(Some(&a)).unwrap_err().code,
            ErrorCode::NotFound
        );
        assert_eq!(f.fs.trash_list(1_000).unwrap().len(), 1);
        assert_eq!(f.fs.trash_purge(None).unwrap(), 1);
        assert!(f.fs.trash_list(1_000).unwrap().is_empty());
        f.fs.delete(&rel("sub"), None, 1_000).unwrap();
        let keep = nexus_core::files::TRASH_KEEP_SECS;
        // Purging needs only the trash folder: the share may be gone.
        let base = f.fs.trash.parent().unwrap();
        assert_eq!(purge_expired(base, 1_000 + keep - 1), 0);
        assert_eq!(purge_expired(base, 1_000 + keep), 1);
        assert_eq!(purge_expired(&base.join("nowhere"), 0), 0);

        // An item still being moved in is not listed, and not forgotten.
        fs::write(f.share_dir.join("c.txt"), b"c").unwrap();
        let id = f.fs.delete(&rel("c.txt"), None, 1_000).unwrap();
        let (item, _) = f.fs.trash_item(&id).unwrap();
        fs::rename(&item, item.with_extension("moving")).unwrap();
        assert!(f.fs.trash_list(1_000).unwrap().is_empty());
        fs::rename(item.with_extension("moving"), &item).unwrap();
        assert_eq!(f.fs.trash_list(1_000).unwrap().len(), 1);
        f.fs.trash_purge(None).unwrap();
        assert!(f.fs.trash_list(0).unwrap().is_empty());

        assert_eq!(
            f.fs.trash_restore("../../x", None).unwrap_err().code,
            ErrorCode::NotFound
        );
        assert_eq!(
            f.fs.delete(&RelPath::root(), None, 0).unwrap_err().code,
            ErrorCode::InvalidPath
        );
        let _ = &f.outside;
    }

    /// Creates a directory junction (Windows) or symlink (elsewhere) at
    /// `link` pointing to `target`. False when the OS refuses.
    fn make_dir_link(target: &Path, link: &Path) -> bool {
        #[cfg(windows)]
        {
            let ok = std::process::Command::new("cmd")
                .arg("/C")
                .arg("mklink")
                .arg("/J")
                .arg(link)
                .arg(target)
                .output()
                .map(|o| o.status.success())
                .unwrap_or(false);
            ok || std::os::windows::fs::symlink_dir(target, link).is_ok()
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link).is_ok()
        }
    }

    fn make_file_link(target: &Path, link: &Path) -> bool {
        #[cfg(windows)]
        {
            std::os::windows::fs::symlink_file(target, link).is_ok()
        }
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(target, link).is_ok()
        }
    }

    #[test]
    fn junctions_and_symlinks_cannot_escape() {
        let f = fixture(false);
        let link = f.share_dir.join("escape");
        if !make_dir_link(&f.outside, &link) {
            eprintln!("SKIPPED: the OS refused to create a junction or directory symlink");
            return;
        }
        assert!(link.join("secret.txt").exists(), "the link works locally");
        let code = |r: OpResult<_>| r.map(|_: ()| ()).unwrap_err().code;
        let refused = ErrorCode::LinkRefused;
        assert_eq!(f.fs.stat(&rel("escape")).unwrap_err().code, refused);
        assert_eq!(
            f.fs.stat(&rel("escape/secret.txt")).unwrap_err().code,
            refused
        );
        assert_eq!(
            f.fs.list(&rel("escape"), 0, None).unwrap_err().code,
            refused
        );
        assert_eq!(
            f.fs.read(&rel("escape/secret.txt"), 0, None)
                .unwrap_err()
                .code,
            refused
        );
        assert_eq!(
            f.fs.hash(&rel("escape/secret.txt")).unwrap_err().code,
            refused
        );
        assert_eq!(
            f.fs.upload_paths(&rel("escape/new.txt")).unwrap_err().code,
            refused
        );
        assert_eq!(code(f.fs.mkdir(&rel("escape/d"))), refused);
        assert_eq!(code(f.fs.rename(&rel("escape/secret.txt"), "x")), refused);
        assert_eq!(
            code(f.fs.move_to(&rel("escape/secret.txt"), &rel("x"))),
            refused
        );
        assert_eq!(
            code(f.fs.move_to(&rel("a.txt"), &rel("escape/a.txt"))),
            refused
        );
        assert_eq!(
            f.fs.delete(&rel("escape/secret.txt"), None, 0)
                .unwrap_err()
                .code,
            refused
        );
        // The link is not listed.
        let (_, entries) = f.fs.list(&RelPath::root(), 0, None).unwrap();
        assert!(entries.iter().all(|e| e.name != "escape"));
        // Deleting the link itself is refused too, so nothing outside is
        // touched.
        assert_eq!(
            f.fs.delete(&rel("escape"), None, 0).unwrap_err().code,
            refused
        );
        assert!(f.outside.join("secret.txt").exists());

        // A restore onto a path through the link is refused.
        let id = f.fs.delete(&rel("a.txt"), None, 0).unwrap();
        assert_eq!(
            f.fs.trash_restore(&id, Some(&rel("escape/a.txt")))
                .unwrap_err()
                .code,
            refused
        );
        assert!(!f.outside.join("a.txt").exists());

        // A file symbolic link (needs Developer Mode or admin on Windows).
        let file_link = f.share_dir.join("secret-link.txt");
        if make_file_link(&f.outside.join("secret.txt"), &file_link) {
            assert_eq!(
                f.fs.read(&rel("secret-link.txt"), 0, None)
                    .unwrap_err()
                    .code,
                refused
            );
            assert_eq!(
                f.fs.stat(&rel("secret-link.txt")).unwrap_err().code,
                refused
            );
        } else {
            eprintln!("SKIPPED (file symlink part): the OS refused to create a file symlink");
        }
    }

    #[test]
    fn share_folder_through_a_link_still_works() {
        // The share's own folder may be a junction: everything is checked
        // against its resolved path.
        let dir = tempfile::tempdir().unwrap();
        let real = dir.path().join("real");
        fs::create_dir(&real).unwrap();
        fs::write(real.join("x.txt"), b"x").unwrap();
        let link = dir.path().join("link");
        if !make_dir_link(&real, &link) {
            eprintln!("SKIPPED: the OS refused to create a junction or directory symlink");
            return;
        }
        let share = Share::new("s", "S", link.to_string_lossy());
        let fs = ShareFs::open(&share, &dir.path().join("trash"), &[]).unwrap();
        assert_eq!(fs.stat(&rel("x.txt")).unwrap().size, 1);
    }

    #[test]
    fn moves_between_volumes_copy_everything() {
        // The copy path itself, then a real move from the temp folder to
        // the build folder, which on some PCs is another drive.
        let dir = tempfile::tempdir().unwrap();
        let build = tempfile::tempdir_in(env!("CARGO_MANIFEST_DIR")).unwrap();
        type Move = fn(&Path, &Path) -> io::Result<()>;
        for (to_dir, mv) in [
            (dir.path(), copy_move as Move),
            (build.path(), move_any as Move),
        ] {
            let from = dir.path().join("from");
            fs::create_dir_all(from.join("deep")).unwrap();
            fs::write(from.join("deep").join("x.bin"), b"content").unwrap();
            let secret = dir.path().join("secret");
            fs::create_dir_all(&secret).unwrap();
            fs::write(secret.join("s.txt"), b"s").unwrap();
            make_dir_link(&secret, &from.join("link"));
            let to = to_dir.join("moved");
            mv(&from, &to).unwrap();
            assert!(!from.exists());
            assert_eq!(fs::read(to.join("deep").join("x.bin")).unwrap(), b"content");
            assert!(secret.join("s.txt").exists(), "links are not followed");
            assert_eq!(
                fs::read_dir(to_dir)
                    .unwrap()
                    .flatten()
                    .filter(|i| is_internal_name(&i.file_name().to_string_lossy()))
                    .count(),
                0,
                "no staging copy left"
            );
        }
    }

    #[test]
    fn app_folders_inside_a_share_are_protected() {
        // Greg shares a folder above the agent data folder (like C:\).
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("ProgramData").join("Agent");
        let trash = data.join("trash");
        fs::create_dir_all(&trash).unwrap();
        fs::write(data.join("device.toml"), b"private key").unwrap();
        fs::write(dir.path().join("ProgramData").join("other.txt"), b"ok").unwrap();
        let mut share = Share::new("c", "C", dir.path().to_string_lossy());
        share.read_only = false;
        let fs = ShareFs::open(&share, &trash, std::slice::from_ref(&data)).unwrap();

        let protected = ErrorCode::Protected;
        let (_, entries) = fs.list(&rel("ProgramData"), 0, None).unwrap();
        let names: Vec<_> = entries.iter().map(|e| e.name.as_str()).collect();
        assert_eq!(names, ["other.txt"], "the data folder is not listed");
        assert_eq!(
            fs.stat(&rel("ProgramData/Agent")).unwrap_err().code,
            protected
        );
        // Windows names are case-insensitive: other spellings are refused too.
        let other_case = fs.read(&rel("programdata/agent/device.toml"), 0, None);
        assert!(matches!(
            other_case.unwrap_err().code,
            ErrorCode::Protected | ErrorCode::NotFound
        ));
        assert_eq!(
            fs.read(&rel("ProgramData/Agent/device.toml"), 0, None)
                .unwrap_err()
                .code,
            protected
        );
        assert_eq!(
            fs.upload_paths(&rel("ProgramData/Agent/x"))
                .unwrap_err()
                .code,
            protected
        );
        // Folders that contain it cannot be deleted, moved or renamed.
        assert_eq!(
            fs.delete(&rel("ProgramData"), None, 0).unwrap_err().code,
            protected
        );
        assert_eq!(
            fs.move_to(&rel("ProgramData"), &rel("Moved"))
                .unwrap_err()
                .code,
            protected
        );
        assert_eq!(
            fs.rename(&rel("ProgramData"), "X").unwrap_err().code,
            protected
        );
        assert!(data.join("device.toml").exists());
        // Its neighbours still work, and deleted items stay unlisted.
        fs.delete(&rel("ProgramData/other.txt"), None, 0).unwrap();
        let (_, entries) = fs.list(&rel("ProgramData"), 0, None).unwrap();
        assert!(entries.is_empty());
        assert_eq!(fs.trash_list(0).unwrap().len(), 1);
    }
}
