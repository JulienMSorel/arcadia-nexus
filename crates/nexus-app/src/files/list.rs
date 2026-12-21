//! `shares.toml` with the protection of [`super::acl`]: read only when
//! nobody but an administrator could have written it, written with its own
//! access list. The format and its upgrades are
//! `nexus_core::files::parse_shares`. (`nexus_files::shares_file` has the
//! same steps without the protection: a file it writes gets whatever the
//! folder hands down, so it is not used here.)
//!
//! The changes themselves ([`add`], [`set`], [`remove`]) are pure; the
//! elevated helper checks the folder first and calls them.

use std::collections::hash_map::RandomState;
use std::hash::{BuildHasher, Hasher};
use std::io;
use std::path::{Path, PathBuf};

use nexus_core::files::{parse_shares, Share, SharesConfig};
use serde::{Deserialize, Serialize};

use super::acl::{disk, Guard, ReadError, Untrusted};
use super::policy::{check_name, overlap, NameProblem, Refusal};

/// The trash folder inside the data folder, one subfolder per share id.
pub const TRASH_DIR: &str = "trash";

/// Why the list cannot be used (nothing is shared then).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ListProblem {
    /// Its owner is not Administrators or SYSTEM.
    Owner,
    /// Ordinary users may write it.
    Writable,
    /// It is a link.
    Link,
    /// Not TOML.
    Damaged,
    Unreadable,
    /// From a newer version.
    #[serde(other)]
    Other,
}

impl ListProblem {
    #[cfg(test)]
    pub const ALL: [ListProblem; 6] = [
        ListProblem::Owner,
        ListProblem::Writable,
        ListProblem::Link,
        ListProblem::Damaged,
        ListProblem::Unreadable,
        ListProblem::Other,
    ];

    /// The sentence for it.
    pub fn key(self) -> &'static str {
        match self {
            ListProblem::Owner | ListProblem::Writable | ListProblem::Link => {
                "files.list.untrusted"
            }
            ListProblem::Damaged => "files.list.damaged",
            ListProblem::Unreadable | ListProblem::Other => "files.list.unreadable",
        }
    }
}

impl From<ReadError> for ListProblem {
    fn from(e: ReadError) -> Self {
        match e {
            ReadError::Untrusted(Untrusted::Owner) => ListProblem::Owner,
            ReadError::Untrusted(Untrusted::Writable) => ListProblem::Writable,
            ReadError::Untrusted(Untrusted::Link) => ListProblem::Link,
            ReadError::Io(e) if e.kind() == io::ErrorKind::InvalidData => ListProblem::Damaged,
            ReadError::Io(_) => ListProblem::Unreadable,
        }
    }
}

/// The list as read.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Loaded {
    pub config: SharesConfig,
    /// The file is older, or had values of the wrong type: write it again.
    pub upgraded: bool,
    /// Entries left out, as `shares[i]: why`. While there are any, nothing
    /// rewrites the file but the repair the person asks for.
    pub dropped: Vec<String>,
}

/// The list from the file's text (a missing file is an empty list).
pub fn parse(text: Option<&str>) -> Result<Loaded, ListProblem> {
    let Some(text) = text else {
        return Ok(Loaded::default());
    };
    let loaded = parse_shares(text).map_err(|_| ListProblem::Damaged)?;
    Ok(Loaded {
        upgraded: loaded.needs_save(),
        config: loaded.config,
        dropped: loaded.dropped,
    })
}

/// The text of `shares.toml`, if it can be trusted.
pub fn read_text(data: &Path, guard: &Guard) -> Result<Option<String>, ListProblem> {
    disk::read_trusted(&nexus_files::shares_file::path_in(data), guard).map_err(ListProblem::from)
}

/// Reads the list, if it can be trusted.
pub fn read(data: &Path, guard: &Guard) -> Result<Loaded, ListProblem> {
    parse(read_text(data, guard)?.as_deref())
}

/// Writes the list: Administrators and SYSTEM may change it, and the
/// accounts that can read `device.toml` may read it.
pub fn write(data: &Path, config: &SharesConfig, guard: &Guard) -> io::Result<()> {
    let text = config.to_toml().map_err(io::Error::other)?;
    let readers = disk::readers_of(&data.join(crate::store::DEVICE_FILE));
    disk::write_locked(
        &nexus_files::shares_file::path_in(data),
        &text,
        &guard.file_sddl(&readers),
    )
}

/// Locks the data folder and the trash inside it (deleted files keep
/// their own access lists, but their names stay private). The data folder
/// comes first: once it is locked, nobody can swap the trash.
pub fn lock(data: &Path, guard: &Guard) -> Result<(), ReadError> {
    disk::lock_folder(data, guard.folder_sddl(), guard)?;
    disk::lock_folder(&data.join(TRASH_DIR), guard.private_sddl(), guard)
}

/// The ids whose trash is still on disk.
pub fn trash_ids(data: &Path) -> Vec<String> {
    std::fs::read_dir(data.join(TRASH_DIR))
        .map(|dir| {
            dir.flatten()
                .map(|e| e.file_name().to_string_lossy().to_lowercase())
                .collect()
        })
        .unwrap_or_default()
}

/// Six random characters. `RandomState` gets its keys from the system's
/// random generator; this is for uniqueness, not a secret.
pub fn random_suffix() -> String {
    const LETTERS: &[u8; 36] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    let mut n = RandomState::new().build_hasher().finish();
    (0..6)
        .map(|_| {
            let c = LETTERS[(n % 36) as usize] as char;
            n /= 36;
            c
        })
        .collect()
}

/// A share id that was never used on this PC: the trash is kept per id for
/// 30 days, so a new share with the id of a removed one would show that
/// one's deleted files. A random end makes the same id twice practically
/// impossible also after the old trash is gone; the ids in use and those
/// with trash are checked anyway.
pub fn fresh_id(
    config: &SharesConfig,
    trash: &[String],
    name: &str,
    suffix: &mut dyn FnMut() -> String,
) -> String {
    // At most 24 characters, so 31 with the end (the limit is 32).
    let base = SharesConfig::default().new_id(name);
    loop {
        let id = format!("{base}-{}", suffix());
        if config.find(&id).is_none() && !trash.contains(&id) {
            return id;
        }
    }
}

/// Why a change was not made.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeError {
    Name(NameProblem),
    Folder(Refusal),
    /// No share with that id (any more).
    Gone,
}

/// Adds `folder` (already checked and resolved) under `id`.
pub fn add(
    config: &mut SharesConfig,
    id: String,
    name: &str,
    folder: &Path,
    read_only: bool,
) -> Result<(), ChangeError> {
    let name = check_name(name, &config.shares, None).map_err(ChangeError::Name)?;
    overlap(folder, &config.shares, None).map_err(ChangeError::Folder)?;
    let mut share = Share::new(id, name, folder.to_string_lossy());
    share.read_only = read_only;
    config.shares.push(share);
    Ok(())
}

/// Changes a share's name and mode.
pub fn set(
    config: &mut SharesConfig,
    id: &str,
    name: &str,
    read_only: bool,
) -> Result<(), ChangeError> {
    let name = check_name(name, &config.shares, Some(id)).map_err(ChangeError::Name)?;
    let share = config
        .shares
        .iter_mut()
        .find(|s| s.id == id)
        .ok_or(ChangeError::Gone)?;
    share.name = name;
    share.read_only = read_only;
    Ok(())
}

pub fn remove(config: &mut SharesConfig, id: &str) -> Result<(), ChangeError> {
    let before = config.shares.len();
    config.shares.retain(|s| s.id != id);
    if config.shares.len() == before {
        Err(ChangeError::Gone)
    } else {
        Ok(())
    }
}

/// Where the old file goes when the person asks to start a clean list.
pub fn backup_path(data: &Path, now: u64) -> PathBuf {
    data.join(format!("{}.old-{now}", nexus_files::shares_file::FILE_NAME))
}

#[cfg(test)]
mod tests {
    use super::*;
    use nexus_core::files::is_valid_share_id;

    fn config() -> SharesConfig {
        SharesConfig {
            shares: vec![
                Share::new("fotos-aaaaaa", "Fotos", "D:\\Fotos"),
                Share::new("docs-bbbbbb", "Docs", "D:\\Docs"),
            ],
            ..SharesConfig::default()
        }
    }

    #[test]
    fn ids_are_never_used_twice() {
        let c = config();
        let trash = vec!["fotos-cccccc".to_string()];
        let mut tries = ["aaaaaa", "cccccc", "dddddd"].into_iter();
        let id = fresh_id(&c, &trash, "Fotos", &mut || {
            tries.next().unwrap().to_string()
        });
        assert_eq!(id, "fotos-dddddd", "not a current one, not one with trash");
        // Real suffixes: valid ids, also for long and odd names.
        for name in ["Música de los años ochenta y noventa", "日本語", "a"] {
            let a = fresh_id(&c, &[], name, &mut random_suffix);
            let b = fresh_id(&c, &[], name, &mut random_suffix);
            assert!(is_valid_share_id(&a), "{a}");
            assert_ne!(a, b);
        }
    }

    #[test]
    fn adding_changing_and_removing() {
        let mut c = config();
        add(&mut c, "m-1".into(), " Música ", Path::new("E:\\M"), true).unwrap();
        assert_eq!(c.shares[2].name, "Música");
        assert!(c.shares[2].read_only);
        let same = add(&mut c, "x".into(), "Otra", Path::new("d:\\fotos"), true);
        assert_eq!(same, Err(ChangeError::Folder(Refusal::Duplicate)));
        let name = add(&mut c, "x".into(), "docs", Path::new("E:\\x"), true);
        assert_eq!(name, Err(ChangeError::Name(NameProblem::Taken)));
        // Inside another share is allowed (the screen warns).
        add(
            &mut c,
            "y".into(),
            "2024",
            Path::new("D:\\Fotos\\24"),
            false,
        )
        .unwrap();
        assert!(!c.find("y").unwrap().read_only);

        set(&mut c, "m-1", "Canciones", false).unwrap();
        let m = c.find("m-1").unwrap();
        assert_eq!((m.name.as_str(), m.read_only), ("Canciones", false));
        assert_eq!(set(&mut c, "no", "N", true), Err(ChangeError::Gone));
        assert_eq!(
            set(&mut c, "m-1", "Fotos", true),
            Err(ChangeError::Name(NameProblem::Taken))
        );
        remove(&mut c, "m-1").unwrap();
        assert_eq!(remove(&mut c, "m-1"), Err(ChangeError::Gone));
    }

    #[test]
    fn texts_and_problems() {
        assert_eq!(parse(None).unwrap(), Loaded::default());
        assert_eq!(parse(Some("not toml [")), Err(ListProblem::Damaged));
        let old = parse(Some("[[shares]]\nid = \"a\"\npath = \"D:/a\"\n")).unwrap();
        assert!(old.upgraded && old.dropped.is_empty());
        let bad = parse(Some("[[shares]]\nid = \"Bad Id\"\npath = \"D:/a\"\n")).unwrap();
        assert_eq!(bad.dropped.len(), 1);
    }

    #[cfg(windows)]
    #[test]
    fn a_locked_folder_keeps_the_list() {
        use crate::files::acl::disk::tests::test_guard;
        let dir = tempfile::tempdir().unwrap();
        let data = dir.path().join("Agent");
        let (guard, _) = test_guard();
        lock(&data, &guard).unwrap();
        assert_eq!(read(&data, &guard), Ok(Loaded::default()));
        write(&data, &config(), &guard).unwrap();
        assert_eq!(read(&data, &guard).unwrap().config, config());
        // To the real service this file is somebody else's.
        let real = read(&data, &Guard::system());
        assert!(
            matches!(real, Err(ListProblem::Owner | ListProblem::Writable)),
            "{real:?}"
        );
        std::fs::create_dir(data.join(TRASH_DIR).join("fotos-cccccc")).unwrap();
        assert_eq!(trash_ids(&data), ["fotos-cccccc"]);
    }
}
