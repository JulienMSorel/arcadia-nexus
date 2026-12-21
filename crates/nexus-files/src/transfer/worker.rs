//! One run of one transfer: everything that blocks. What must survive
//! until the next run (after a pause or a cut) is in [`Job`].

use std::collections::VecDeque;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use nexus_core::files::{Entry, EntryKind, ErrorCode, RelPath};
use sha2::{Digest, Sha256};

use super::local::{self, Claim, Claims, Holder, MAX_COPIES};
use super::machine::{Gauge, Outcome, Spec};
use super::{Conflict, Direction, FailCode};
use crate::client::{ClientError, FileClient, LocalError, ProtocolError, WritePart, BLOCK};
use crate::fsops::{hex, set_hidden};

/// Most files and folders in one folder transfer.
pub const MAX_FILES: usize = 100_000;

/// How often a file that changes while it is transferred is started
/// again within one run.
const MAX_RESTARTS: u32 = 3;

// ---------------------------------------------------------------- memory

/// What a transfer remembers between two runs.
#[derive(Debug, Default)]
pub struct Job {
    /// Set at the first run; the cleanup needs it.
    pub spec: Option<Spec>,
    /// Our right to the target's name.
    claim: Option<Claim>,
    /// Download: where it goes (a free name with "keep both").
    target: Option<PathBuf>,
    /// Download: the partial file, once created.
    partial: Option<PathBuf>,
    /// Download: the remote file the partial comes from.
    remote_version: Option<RemoteVersion>,
    /// Upload: where it goes.
    remote: Option<RelPath>,
    /// Upload: the local file the server's partial comes from.
    local_version: Option<LocalVersion>,
    /// Upload: the server holds a partial of ours.
    on_server: bool,
    /// Upload: do not go on from what the server holds.
    from_zero: bool,
    /// Upload: the server already found a mismatch once.
    mismatched: bool,
    /// Upload: the SHA-256 of a finish whose answer never came: the file
    /// may be in place.
    unconfirmed: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct RemoteVersion {
    size: u64,
    modified: Option<i64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LocalVersion {
    size: u64,
    modified: Option<SystemTime>,
}

impl RemoteVersion {
    fn of(entry: &Entry) -> Option<Self> {
        (entry.kind == EntryKind::File).then_some(Self {
            size: entry.size,
            modified: entry.modified,
        })
    }
}

impl LocalVersion {
    fn of(meta: &Metadata) -> Self {
        Self {
            size: meta.len(),
            modified: meta.modified().ok(),
        }
    }
}

impl Job {
    /// Says what the target's name is held for from now on. If another
    /// transfer took it meanwhile, everything about it is forgotten: the
    /// partial file is the other one's now.
    pub fn hold(&mut self, holder: Holder) {
        if self.claim.as_ref().is_some_and(|c| !c.hold(holder)) {
            *self = Self {
                spec: self.spec.take(),
                ..Self::default()
            };
        }
    }

    /// Removes the local partial file.
    pub fn discard_local(&mut self) -> io::Result<()> {
        self.remote_version = None;
        match &self.partial {
            Some(partial) => local::remove(partial)?,
            None => return Ok(()),
        }
        self.partial = None;
        Ok(())
    }

    /// The upload whose partial must be dropped on the server.
    pub fn left_on_server(&self) -> Option<(&Spec, String)> {
        let spec = self.spec.as_ref()?;
        let remote = self.remote.as_ref()?;
        self.on_server.then(|| (spec, remote.to_string()))
    }
}

// ---------------------------------------------------------------- report

/// Where a run writes its numbers. `changed` is called when it starts or
/// ends verifying.
pub struct Report {
    pub gauge: Arc<Mutex<Gauge>>,
    pub changed: Box<dyn Fn(Gauge) + Send>,
}

impl Report {
    fn update(&self, change: impl FnOnce(&mut Gauge)) {
        let (before, after) = {
            let mut gauge = self.gauge.lock().unwrap_or_else(|e| e.into_inner());
            let before = gauge.verifying;
            change(&mut gauge);
            (before, *gauge)
        };
        if before != after.verifying {
            (self.changed)(after);
        }
    }

    /// Moving bytes from `done` on.
    fn begin(&self, done: u64, total: u64) {
        self.update(|g| {
            g.done = done;
            g.total = Some(total);
            g.verifying = false;
        });
    }

    fn moved(&self, bytes: u64) {
        self.update(|g| {
            g.done += bytes;
            g.moved += bytes;
        });
    }

    fn verifying(&self) {
        self.update(|g| g.verifying = true);
    }
}

// ---------------------------------------------------------------- run

/// Why a run ends early.
#[derive(Debug)]
enum Stop {
    Interrupted,
    /// The target exists and stays.
    Skipped,
    Failed(FailCode),
}

impl From<ClientError> for Stop {
    fn from(e: ClientError) -> Self {
        match e {
            ClientError::Cancelled => Stop::Interrupted,
            other => Stop::Failed(other.into()),
        }
    }
}

impl From<FailCode> for Stop {
    fn from(code: FailCode) -> Self {
        Stop::Failed(code)
    }
}

/// Only for errors of the local disk.
impl From<io::Error> for Stop {
    fn from(e: io::Error) -> Self {
        Stop::Failed(FailCode::Local(LocalError::from(&e)))
    }
}

const BUSY: FailCode = FailCode::Server(ErrorCode::Busy);

pub struct Run {
    pub spec: Spec,
    pub job: Job,
    pub client: FileClient,
    pub claims: Claims,
    pub report: Report,
}

impl Run {
    pub fn go(&mut self) -> Outcome {
        self.job.spec = Some(self.spec.clone());
        self.job.hold(Holder::Transfer);
        let result = match (self.spec.direction, self.spec.kind) {
            (Direction::Download, EntryKind::File) => self.download().map(|()| None),
            (Direction::Download, EntryKind::Dir) => self.scan_remote().map(Some),
            (Direction::Upload, _) => match fs::metadata(&self.spec.local) {
                Ok(meta) if meta.is_dir() => self.scan_local().map(Some),
                Ok(_) => self.upload().map(|()| None),
                Err(e) => Err(e.into()),
            },
        };
        match result {
            Ok(None) => Outcome::Finished { skipped: false },
            Ok(Some((files, left_out))) => Outcome::Expanded { files, left_out },
            Err(Stop::Skipped) => {
                let _ = self.job.discard_local();
                if let Some((spec, remote)) = self.job.left_on_server() {
                    let _ = self.client.upload_cancel(&spec.share, &remote);
                }
                Outcome::Finished { skipped: true }
            }
            Err(Stop::Interrupted) => Outcome::Stopped,
            Err(Stop::Failed(code)) => Outcome::Failed(code),
        }
    }

    fn interrupted(&self) -> Result<(), Stop> {
        Ok(self.client.cancel_token().check()?)
    }

    // ------------------------------------------------------------ download

    fn download(&mut self) -> Result<(), Stop> {
        for _ in 0..=MAX_RESTARTS {
            if self.download_once()? {
                return Ok(());
            }
            // The remote file is another one now.
            self.job.discard_local()?;
        }
        Err(FailCode::RemoteChanging.into())
    }

    /// False if the remote file changed since the partial was started.
    fn download_once(&mut self) -> Result<bool, Stop> {
        let partial = self.local_target()?;
        let share = self.spec.share.clone();
        let path = self.spec.remote.clone();

        let mut have = 0;
        if let Some(version) = self.job.remote_version {
            have = fs::metadata(&partial).map(|m| m.len()).unwrap_or(0);
            let entry = self.client.stat(&share, &path)?;
            if have > version.size || RemoteVersion::of(&entry) != Some(version) {
                return Ok(false);
            }
        }
        let mut hasher = Sha256::new();
        if have > 0 {
            let mut old = File::open(&partial)?;
            if !self.hash_start(&mut old, have, &mut hasher)? {
                return Ok(false);
            }
        }

        let mut stream = match self.client.read(&share, &path, have, None) {
            // Shorter than what we have: it changed after the check.
            Err(e) if have > 0 && e.code() == Some(ErrorCode::TooLarge) => return Ok(false),
            other => other?,
        };
        let info = stream.info();
        let version = RemoteVersion {
            size: info.size,
            modified: info.modified,
        };
        if have > 0 && self.job.remote_version != Some(version) {
            return Ok(false);
        }
        // Only now, so a refusal leaves nothing here.
        let mut file = if have > 0 {
            OpenOptions::new().append(true).open(&partial)?
        } else {
            let file = File::create(&partial)?;
            self.job.partial = Some(partial.clone());
            set_hidden(&partial, true);
            file
        };
        self.job.remote_version = Some(version);
        self.report.begin(have, info.size);
        let mut buf = vec![0u8; BLOCK.min(usize::try_from(info.length).unwrap_or(BLOCK))];
        loop {
            let n = stream.next(&mut buf)?;
            if n == 0 {
                break;
            }
            file.write_all(&buf[..n])?;
            hasher.update(&buf[..n]);
            self.report.moved(n as u64);
        }
        drop(stream);
        file.sync_all()?;
        drop(file);

        self.report.verifying();
        let ours = hex(&hasher.finalize());
        let theirs = self.client.hash(&share, &path)?;
        if theirs.sha256 != ours || theirs.size != version.size {
            let entry = self.client.stat(&share, &path)?;
            if RemoteVersion::of(&entry) != Some(version) {
                return Ok(false);
            }
            self.job.discard_local()?;
            return Err(FailCode::HashMismatch.into());
        }
        self.interrupted()?;
        self.put_in_place()?;
        Ok(true)
    }

    /// Adds the first `length` bytes of `file` to `hasher`; false if it is
    /// shorter.
    fn hash_start(&self, file: &mut File, length: u64, hasher: &mut Sha256) -> Result<bool, Stop> {
        let mut buf = vec![0u8; BLOCK];
        let mut left = length;
        while left > 0 {
            self.interrupted()?;
            let want = left.min(BLOCK as u64) as usize;
            let n = match file.read(&mut buf[..want]) {
                Ok(0) => return Ok(false),
                Ok(n) => n,
                Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e.into()),
            };
            hasher.update(&buf[..n]);
            left -= n as u64;
        }
        Ok(true)
    }

    /// Decides where the download goes, following the caller's choice if
    /// something is there; the partial file to write to.
    fn local_target(&mut self) -> Result<PathBuf, Stop> {
        let conflict = self.spec.conflict;
        if self.job.claim.is_none() {
            let target = self.spec.local.clone();
            if let Some(dir) = target.parent() {
                fs::create_dir_all(dir)?;
            }
            match self.claims.take(local_key(&target)) {
                Ok(claim) => {
                    self.job.claim = Some(claim);
                    self.job.target = Some(target);
                }
                Err(holder) => {
                    taken(holder, conflict)?;
                    self.free_target()?;
                }
            }
        }
        let target = self.target();
        if let Ok(meta) = fs::symlink_metadata(&target) {
            match conflict {
                Conflict::Ask => return Err(FailCode::AlreadyExists.into()),
                Conflict::Skip => return Err(Stop::Skipped),
                Conflict::Replace if meta.is_dir() => {
                    return Err(FailCode::Local(LocalError::WrongKind).into())
                }
                Conflict::Replace => {}
                Conflict::KeepBoth => self.free_target()?,
            }
        }
        Ok(local::partial_path(&self.target()))
    }

    fn target(&self) -> PathBuf {
        let target = self.job.target.as_ref();
        target.unwrap_or(&self.spec.local).clone()
    }

    /// Takes the next free "name (2)"; a partial file goes along.
    fn free_target(&mut self) -> Result<(), Stop> {
        let name = file_name(&self.spec.local);
        for n in 2..MAX_COPIES {
            let target = self
                .spec
                .local
                .with_file_name(local::numbered_name(&name, n, false));
            if local::exists(&target) {
                continue;
            }
            let Ok(claim) = self.claims.take(local_key(&target)) else {
                continue;
            };
            if let Some(partial) = &self.job.partial {
                let moved = local::partial_path(&target);
                fs::rename(partial, &moved)?;
                self.job.partial = Some(moved);
            }
            self.job.claim = Some(claim);
            self.job.target = Some(target);
            return Ok(());
        }
        Err(FailCode::AlreadyExists.into())
    }

    fn put_in_place(&mut self) -> Result<(), Stop> {
        loop {
            let target = self.target();
            let partial = local::partial_path(&target);
            let replace = self.spec.conflict == Conflict::Replace;
            match local::place(&partial, &target, replace) {
                Ok(()) => {
                    self.job.partial = None;
                    return Ok(());
                }
                // Something appeared there during the download.
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => match self.spec.conflict {
                    Conflict::KeepBoth => self.free_target()?,
                    Conflict::Skip => return Err(Stop::Skipped),
                    Conflict::Ask | Conflict::Replace => return Err(FailCode::AlreadyExists.into()),
                },
                Err(e) => return Err(e.into()),
            }
        }
    }

    /// Reads a remote folder, creates its folders here (also the empty
    /// ones) and lists its files.
    fn scan_remote(&mut self) -> Result<(Vec<Spec>, u32), Stop> {
        let base = self.local_folder()?;
        let root = parse(&self.spec.remote)?;
        let (mut files, mut left_out, mut seen) = (Vec::new(), 0, 0);
        let mut folders = VecDeque::from([(root, base)]);
        while let Some((remote, here)) = folders.pop_front() {
            let entries = match self.client.list_all(&self.spec.share, &remote.to_string()) {
                Ok(entries) => entries,
                // Gone or refused meanwhile: the rest still counts.
                Err(ClientError::Server { .. }) if seen > 0 => {
                    left_out += 1;
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            for entry in entries {
                self.interrupted()?;
                seen += 1;
                if seen > MAX_FILES {
                    return Err(FailCode::TooManyFiles.into());
                }
                // `join` checks the name (again): nothing from the server
                // reaches a local path unchecked.
                let Ok(path) = remote.join(&entry.name) else {
                    left_out += 1;
                    continue;
                };
                let local = here.join(&entry.name);
                match entry.kind {
                    EntryKind::Dir => {
                        make_folder(&local)?;
                        folders.push_back((path, local));
                    }
                    EntryKind::File => files.push(Spec {
                        remote: path.to_string(),
                        local,
                        kind: EntryKind::File,
                        size: Some(entry.size),
                        ..self.spec.clone()
                    }),
                }
            }
        }
        Ok((files, left_out))
    }

    /// The folder a downloaded folder goes into, created if needed.
    fn local_folder(&mut self) -> Result<PathBuf, Stop> {
        if let Some(target) = &self.job.target {
            // Chosen by an earlier run.
            make_folder(target)?;
            return Ok(target.clone());
        }
        let wanted = self.spec.local.clone();
        if let Some(dir) = wanted.parent() {
            fs::create_dir_all(dir)?;
        }
        let mut target = wanted.clone();
        if self.spec.conflict == Conflict::KeepBoth {
            let name = file_name(&wanted);
            let mut n = 1;
            while let Err(e) = fs::create_dir(&target) {
                n += 1;
                if e.kind() != io::ErrorKind::AlreadyExists || n > MAX_COPIES {
                    return Err(e.into());
                }
                target = wanted.with_file_name(local::numbered_name(&name, n, true));
            }
        } else {
            make_folder(&target)?;
        }
        self.job.target = Some(target.clone());
        Ok(target)
    }

    // ------------------------------------------------------------ upload

    fn upload(&mut self) -> Result<(), Stop> {
        for _ in 0..=MAX_RESTARTS {
            if self.upload_once()? {
                return Ok(());
            }
        }
        Err(FailCode::LocalChanging.into())
    }

    /// False to start again: the local file changed, or what the server
    /// held came from another version of it.
    fn upload_once(&mut self) -> Result<bool, Stop> {
        let mut file = File::open(&self.spec.local)?;
        let version = LocalVersion::of(&file.metadata()?);
        if self.remote_target()? {
            return Ok(true);
        }
        let share = self.spec.share.clone();
        let path = self.remote().to_string();
        if self.job.local_version.is_some_and(|old| old != version) {
            self.job.from_zero = true;
        }
        self.job.local_version = Some(version);

        let held = self.client.upload_status(&share, &path)?;
        let offset = if self.job.from_zero || held > version.size {
            0
        } else {
            held
        };
        let mut hasher = Sha256::new();
        if !self.hash_start(&mut file, offset, &mut hasher)? {
            return Ok(false);
        }
        self.report.begin(offset, version.size);
        self.job.on_server = true;
        if offset < version.size {
            let part = WritePart {
                offset,
                length: version.size - offset,
                ..WritePart::default()
            };
            let mut source = Hashing {
                source: &mut file,
                hasher: &mut hasher,
            };
            let (report, from_zero) = (&self.report, &mut self.job.from_zero);
            let sent = self
                .client
                .write(&share, &path, &part, &mut source, &mut |n| {
                    // The server dropped what it had before.
                    *from_zero = false;
                    report.moved(n);
                });
            match sent {
                Err(ClientError::SourceTooShort) => return Ok(false),
                other => other?,
            };
        }
        // What was sent may be a mix of two versions.
        if LocalVersion::of(&fs::metadata(&self.spec.local)?) != version {
            return Ok(false);
        }

        self.report.verifying();
        let sha256 = hex(&hasher.finalize());
        self.interrupted()?;
        self.job.unconfirmed = Some(sha256.clone());
        let part = WritePart {
            offset: version.size,
            length: 0,
            finish: true,
            overwrite: self.spec.conflict == Conflict::Replace,
            sha256: Some(sha256.clone()),
        };
        let finished = self
            .client
            .write(&share, &path, &part, &mut io::empty(), &mut |_| {});
        match finished {
            Ok(written) if written.sha256 == Some(sha256) => {
                self.job.on_server = false;
                Ok(true)
            }
            Ok(_) => Err(FailCode::Protocol(ProtocolError::Unexpected).into()),
            Err(e) => {
                if e.code().is_some() {
                    // Refused, so not in place.
                    self.job.unconfirmed = None;
                }
                match (e.code(), self.spec.conflict) {
                    (Some(ErrorCode::HashMismatch), _) => {
                        self.job.on_server = false;
                        if std::mem::replace(&mut self.job.mismatched, true) {
                            // A retry by hand gets a second chance again.
                            self.job.mismatched = false;
                            return Err(FailCode::HashMismatch.into());
                        }
                        self.job.from_zero = true;
                        Ok(false)
                    }
                    // Something appeared there during the upload.
                    (Some(ErrorCode::AlreadyExists), Conflict::KeepBoth) => Ok(false),
                    (Some(ErrorCode::AlreadyExists), Conflict::Skip) => Err(Stop::Skipped),
                    // Still finishing from before the connection was cut?
                    (Some(ErrorCode::Busy), _) => {
                        self.job.unconfirmed = Some(part.sha256.unwrap_or_default());
                        Err(e.into())
                    }
                    _ => Err(e.into()),
                }
            }
        }
    }

    fn remote(&self) -> RelPath {
        self.job.remote.clone().unwrap_or_default()
    }

    /// Decides where the upload goes, following the caller's choice if
    /// something is there. True if our own file is already in place.
    fn remote_target(&mut self) -> Result<bool, Stop> {
        let conflict = self.spec.conflict;
        if self.job.claim.is_none() {
            let remote = parse(&self.spec.remote)?;
            match self.claims.take(self.remote_key(&remote)) {
                Ok(claim) => {
                    self.job.claim = Some(claim);
                    self.job.remote = Some(remote);
                }
                Err(holder) => {
                    taken(holder, conflict)?;
                    self.free_remote()?;
                }
            }
        }
        let share = self.spec.share.clone();
        let path = self.remote().to_string();
        let entry = match self.client.stat(&share, &path) {
            Ok(entry) => entry,
            Err(e) if e.code() == Some(ErrorCode::NotFound) => return Ok(false),
            Err(e) => return Err(e.into()),
        };
        if let (Some(sha256), EntryKind::File) = (&self.job.unconfirmed, entry.kind) {
            // The answer to our finish was lost, but it worked.
            if self.client.hash(&share, &path)?.sha256 == *sha256 {
                self.job.on_server = false;
                return Ok(true);
            }
        }
        if conflict == Conflict::KeepBoth {
            self.free_remote()?;
            return Ok(false);
        }
        // A read-only share says so instead of a question about replacing.
        self.client.upload_status(&share, &path)?;
        match conflict {
            Conflict::Skip => Err(Stop::Skipped),
            Conflict::Replace => Ok(false),
            Conflict::Ask | Conflict::KeepBoth => Err(FailCode::AlreadyExists.into()),
        }
    }

    fn remote_key(&self, remote: &RelPath) -> String {
        format!("{}|{}|{}", self.spec.device, self.spec.share, remote.key())
    }

    /// Takes the next free "name (2)" on the server.
    fn free_remote(&mut self) -> Result<(), Stop> {
        let share = self.spec.share.clone();
        let wanted = parse(&self.spec.remote)?;
        let folder = wanted.parent().unwrap_or_default();
        for n in 2..MAX_COPIES {
            let name = local::numbered_name(wanted.name().unwrap_or_default(), n, false);
            let remote = folder.join(&name).map_err(ClientError::from)?;
            match self.client.stat(&share, &remote.to_string()) {
                Ok(_) => continue,
                Err(e) if e.code() == Some(ErrorCode::NotFound) => {}
                Err(e) => return Err(e.into()),
            }
            let Ok(claim) = self.claims.take(self.remote_key(&remote)) else {
                continue;
            };
            if self.job.on_server {
                // The partial has the old name; it cannot be renamed.
                let _ = self
                    .client
                    .upload_cancel(&share, &self.remote().to_string());
                self.job.on_server = false;
            }
            self.job.unconfirmed = None;
            self.job.claim = Some(claim);
            self.job.remote = Some(remote);
            return Ok(());
        }
        Err(FailCode::AlreadyExists.into())
    }

    /// Reads a local folder, creates its folders on the server (also the
    /// empty ones) and lists its files.
    fn scan_local(&mut self) -> Result<(Vec<Spec>, u32), Stop> {
        let root = self.remote_folder()?;
        let (mut files, mut left_out, mut seen) = (Vec::new(), 0, 0);
        let mut folders = VecDeque::from([(root, self.spec.local.clone())]);
        while let Some((remote, here)) = folders.pop_front() {
            let entries = match fs::read_dir(&here) {
                Ok(entries) => entries,
                Err(_) if seen > 0 => {
                    left_out += 1;
                    continue;
                }
                Err(e) => return Err(e.into()),
            };
            for entry in entries {
                self.interrupted()?;
                seen += 1;
                if seen > MAX_FILES {
                    return Err(FailCode::TooManyFiles.into());
                }
                // Not through links: they may lead anywhere, or in circles.
                let known = entry.ok().and_then(|entry| {
                    let path = remote.join(entry.file_name().to_str()?).ok()?;
                    let meta = fs::symlink_metadata(entry.path()).ok()?;
                    (meta.is_dir() || meta.is_file()).then(|| (path, entry.path(), meta))
                });
                let Some((path, local, meta)) = known else {
                    left_out += 1;
                    continue;
                };
                if meta.is_dir() {
                    self.make_remote_folder(&path)?;
                    folders.push_back((path, local));
                } else {
                    files.push(Spec {
                        remote: path.to_string(),
                        local,
                        kind: EntryKind::File,
                        size: Some(meta.len()),
                        ..self.spec.clone()
                    });
                }
            }
        }
        Ok((files, left_out))
    }

    /// The folder an uploaded folder goes into, created if needed.
    fn remote_folder(&mut self) -> Result<RelPath, Stop> {
        if let Some(remote) = self.job.remote.clone() {
            // Chosen by an earlier run.
            self.make_remote_folder(&remote)?;
            return Ok(remote);
        }
        let wanted = parse(&self.spec.remote)?;
        let mut remote = wanted.clone();
        if self.spec.conflict == Conflict::KeepBoth {
            let folder = wanted.parent().unwrap_or_default();
            let mut n = 1;
            while let Err(e) = self.client.mkdir(&self.spec.share, &remote.to_string()) {
                n += 1;
                if e.code() != Some(ErrorCode::AlreadyExists) || n > MAX_COPIES {
                    return Err(e.into());
                }
                let name = local::numbered_name(wanted.name().unwrap_or_default(), n, true);
                remote = folder.join(&name).map_err(ClientError::from)?;
            }
        } else {
            self.make_remote_folder(&remote)?;
        }
        self.job.remote = Some(remote.clone());
        Ok(remote)
    }

    /// Creates one folder on the server; an existing one is fine.
    fn make_remote_folder(&mut self, path: &RelPath) -> Result<(), Stop> {
        let (share, path) = (&self.spec.share, path.to_string());
        match self.client.mkdir(share, &path) {
            Err(e) if e.code() == Some(ErrorCode::AlreadyExists) => {
                match self.client.stat(share, &path)?.kind {
                    EntryKind::Dir => Ok(()),
                    EntryKind::File => Err(e.into()),
                }
            }
            other => Ok(other?),
        }
    }
}

/// Another transfer of this queue has the name. `Ok`: look for another.
fn taken(holder: Holder, conflict: Conflict) -> Result<(), Stop> {
    match (holder, conflict) {
        // Replacing: after the other one. A cleanup is over in a moment.
        (Holder::Cleanup, _) | (_, Conflict::Replace) => Err(BUSY.into()),
        (_, Conflict::Ask) => Err(FailCode::AlreadyExists.into()),
        (_, Conflict::Skip) => Err(Stop::Skipped),
        (_, Conflict::KeepBoth) => Ok(()),
    }
}

fn make_folder(path: &Path) -> Result<(), Stop> {
    match local::ensure_dir(path) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(FailCode::AlreadyExists.into()),
        other => Ok(other?),
    }
}

fn parse(path: &str) -> Result<RelPath, Stop> {
    Ok(RelPath::parse(path).map_err(ClientError::from)?)
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

fn local_key(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

/// Hashes what is read from it.
struct Hashing<'a> {
    source: &'a mut File,
    hasher: &'a mut Sha256,
}

impl Read for Hashing<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.source.read(buf)?;
        self.hasher.update(&buf[..n]);
        Ok(n)
    }
}
