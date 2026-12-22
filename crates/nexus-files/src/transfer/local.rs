//! Names and files on this device's disk: free names, partial files, and
//! putting a finished download in place without ever replacing a file
//! nobody asked to replace.

use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

use nexus_core::files::{partial_name, MAX_NAME_UNITS};
use sha2::{Digest, Sha256};

use crate::fsops::{hex, set_hidden};

/// Longest `name` (2), `name` (3)... looked for.
pub const MAX_COPIES: u32 = 10_000;

fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

/// The start of `text`, at most `max` UTF-16 units.
fn clip(text: &str, max: usize) -> &str {
    let mut left = max;
    for (at, c) in text.char_indices() {
        match left.checked_sub(c.len_utf16()) {
            Some(rest) => left = rest,
            None => return &text[..at],
        }
    }
    text
}

/// `photo.jpg` → `photo (2).jpg`; a folder's or dot file's whole name is
/// kept: `v1.0` → `v1.0 (2)`. A name that gets too long is shortened.
pub fn numbered_name(name: &str, n: u32, is_dir: bool) -> String {
    let dot = name.rfind('.').filter(|at| !is_dir && *at > 0);
    let (stem, ext) = name.split_at(dot.unwrap_or(name.len()));
    let end = format!(" ({n}){ext}");
    if units(&end) >= MAX_NAME_UNITS {
        // A huge "extension" is no extension.
        return numbered_name(name, n, true);
    }
    format!("{}{end}", clip(stem, MAX_NAME_UNITS - units(&end)))
}

/// The hidden partial file of a download to `target`, in the same folder.
/// If the shared suffix does not fit, a shortened name with a hash.
pub fn partial_path(target: &Path) -> PathBuf {
    let name = target.file_name().unwrap_or_default().to_string_lossy();
    let mut partial = partial_name(&name);
    if units(&partial) > MAX_NAME_UNITS {
        let hash = hex(&Sha256::digest(name.as_bytes())[..8]);
        partial = partial_name(&format!("{}-{hash}", clip(&name, 200)));
    }
    target.with_file_name(partial)
}

/// Does anything have this name (also a broken link)?
pub fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

/// Creates one folder; an existing one is fine.
pub fn ensure_dir(path: &Path) -> io::Result<()> {
    match fs::create_dir(path) {
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists && path.is_dir() => Ok(()),
        other => other,
    }
}

/// How often something another program holds for a moment (a virus
/// scanner, the search indexer) is tried.
const TRIES: u32 = 10;
const PAUSE: Duration = Duration::from_millis(100);

fn patiently(mut action: impl FnMut() -> io::Result<()>) -> io::Result<()> {
    let mut tries = 1;
    loop {
        match action() {
            Err(e) if tries < TRIES && is_held(&e) => {
                tries += 1;
                thread::sleep(PAUSE);
            }
            other => return other,
        }
    }
}

fn is_held(e: &io::Error) -> bool {
    // ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION, ERROR_LOCK_VIOLATION.
    cfg!(windows) && matches!(e.raw_os_error(), Some(5 | 32 | 33))
}

/// Gives the finished partial file its real name in one step. Without
/// `replace` an existing target is [`io::ErrorKind::AlreadyExists`].
pub fn place(partial: &Path, target: &Path, replace: bool) -> io::Result<()> {
    set_hidden(partial, false);
    let result = patiently(|| {
        if replace {
            fs::rename(partial, target)
        } else {
            rename_new(partial, target)
        }
    });
    if result.is_err() {
        set_hidden(partial, true);
    }
    result
}

/// A rename that fails if the target exists, with no gap between looking
/// and renaming (`std::fs::rename` replaces).
#[cfg(windows)]
fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::MoveFileExW;
    // The `\\?\` form, so long paths work.
    let wide = |path: &Path| -> io::Result<Vec<u16>> {
        let dir = fs::canonicalize(path.parent().unwrap_or(Path::new(".")))?;
        let full = dir.join(path.file_name().unwrap_or_default());
        Ok(full.as_os_str().encode_wide().chain([0]).collect())
    };
    let (from, to) = (wide(from)?, wide(to)?);
    // SAFETY: both are NUL-terminated UTF-16 strings alive for the call.
    // Without MOVEFILE_REPLACE_EXISTING it never replaces.
    if unsafe { MoveFileExW(from.as_ptr(), to.as_ptr(), 0) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(not(windows))]
fn rename_new(from: &Path, to: &Path) -> io::Result<()> {
    // A hard link never replaces; not every file system has them.
    match fs::hard_link(from, to) {
        Ok(()) => fs::remove_file(from),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => Err(e),
        Err(_) if exists(to) => Err(io::ErrorKind::AlreadyExists.into()),
        Err(_) => fs::rename(from, to),
    }
}

/// Deletes a file; a missing one is fine.
pub fn remove(path: &Path) -> io::Result<()> {
    match patiently(|| fs::remove_file(path)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        other => other,
    }
}

// ---------------------------------------------------------------- claims

/// Targets the transfers of this queue are writing to (here or on a
/// server), so two of them never share a partial file.
#[derive(Debug, Clone, Default)]
pub struct Claims(Arc<Mutex<ClaimMap>>);

#[derive(Debug, Default)]
struct ClaimMap {
    /// Target to its claim's number and use.
    held: HashMap<String, (u64, Holder)>,
    last: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Holder {
    /// Running, or paused with something to go on with.
    Transfer,
    /// Failed: may try again, but another transfer may take the name.
    Failed,
    /// Cancelled; its partial is being removed.
    Cleanup,
}

impl Claims {
    fn map(&self) -> MutexGuard<'_, ClaimMap> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Takes a name, or says who has it.
    pub fn take(&self, key: String) -> Result<Claim, Holder> {
        let mut map = self.map();
        match map.held.get(&key) {
            None | Some((_, Holder::Failed)) => {}
            Some((_, holder)) => return Err(*holder),
        }
        map.last += 1;
        let number = map.last;
        map.held.insert(key.clone(), (number, Holder::Transfer));
        Ok(Claim {
            claims: self.clone(),
            key,
            number,
        })
    }
}

/// Given back when dropped.
#[derive(Debug)]
pub struct Claim {
    claims: Claims,
    key: String,
    number: u64,
}

impl Claim {
    /// Changes what the name is held for; false if another transfer took
    /// it after this one failed (then the partial file is not ours).
    pub fn hold(&self, holder: Holder) -> bool {
        match self.claims.map().held.get_mut(&self.key) {
            Some((number, current)) if *number == self.number => {
                *current = holder;
                true
            }
            _ => false,
        }
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        let mut map = self.claims.map();
        if map
            .held
            .get(&self.key)
            .is_some_and(|(n, _)| *n == self.number)
        {
            map.held.remove(&self.key);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nexus_core::files::{is_internal_name, validate_name};

    #[test]
    fn free_names() {
        let file = |n| numbered_name(n, 2, false);
        assert_eq!(file("photo.jpg"), "photo (2).jpg");
        assert_eq!(file("a.tar.gz"), "a.tar (2).gz");
        assert_eq!(file("README"), "README (2)");
        assert_eq!(file(".gitignore"), ".gitignore (2)");
        assert_eq!(numbered_name("v1.0", 13, true), "v1.0 (13)");
        // Long names stay valid, also with characters of two units.
        for name in [
            format!("{}.jpg", "x".repeat(251)),
            format!("{}.jpg", "\u{1f600}".repeat(125)),
            format!("a.{}", "x".repeat(253)),
        ] {
            let free = numbered_name(&name, 10, false);
            validate_name(&free).unwrap();
            assert!(free.contains(" (10)"));
        }
    }

    #[test]
    fn partial_names_are_internal_and_fit() {
        let p = partial_path(Path::new("d/photo.jpg"));
        assert_eq!(p, Path::new("d/.photo.jpg.nexus-part"));
        let (a, b) = ("x".repeat(255), format!("{}y", "x".repeat(254)));
        let (a, b) = (partial_path(Path::new(&a)), partial_path(Path::new(&b)));
        assert_ne!(a, b);
        let name = a.file_name().unwrap().to_str().unwrap();
        assert!(units(name) <= MAX_NAME_UNITS && is_internal_name(name));
    }

    #[test]
    fn a_finished_file_never_replaces_another_unasked() {
        let dir = tempfile::tempdir().unwrap();
        let (partial, target) = (dir.path().join("p"), dir.path().join("t"));
        fs::write(&partial, "new").unwrap();
        fs::write(&target, "old").unwrap();
        let error = place(&partial, &target, false).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(fs::read(&target).unwrap(), b"old");
        place(&partial, &target, true).unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"new");
        assert!(!exists(&partial));
        // A free target, and a path over 260 characters.
        let deep = (0..6).fold(dir.path().to_path_buf(), |d, _| d.join("x".repeat(50)));
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join("p"), "long").unwrap();
        place(&deep.join("p"), &deep.join("t"), false).unwrap();
        assert_eq!(fs::read(deep.join("t")).unwrap(), b"long");
        remove(&deep.join("t")).unwrap();
        remove(&deep.join("t")).unwrap();
    }

    #[test]
    fn a_folder_may_exist_a_file_in_its_place_not() {
        let dir = tempfile::tempdir().unwrap();
        ensure_dir(&dir.path().join("d")).unwrap();
        ensure_dir(&dir.path().join("d")).unwrap();
        fs::write(dir.path().join("f"), "").unwrap();
        assert!(ensure_dir(&dir.path().join("f")).is_err());
    }

    #[test]
    fn claims_are_given_back() {
        let claims = Claims::default();
        let claim = claims.take("a".into()).unwrap();
        assert_eq!(claims.take("a".into()).err(), Some(Holder::Transfer));
        assert!(claim.hold(Holder::Cleanup));
        assert_eq!(claims.take("a".into()).err(), Some(Holder::Cleanup));
        drop(claim);
        // A failed transfer keeps its name until another one wants it.
        let failed = claims.take("a".into()).unwrap();
        assert!(failed.hold(Holder::Failed));
        assert!(failed.hold(Holder::Transfer));
        assert!(failed.hold(Holder::Failed));
        let new = claims.take("a".into()).unwrap();
        assert!(!failed.hold(Holder::Transfer));
        drop(failed);
        assert_eq!(claims.take("a".into()).err(), Some(Holder::Transfer));
        drop(new);
        assert!(claims.take("a".into()).is_ok());
    }
}
