//! Who may change `shares.toml`. The service is SYSTEM and shares what
//! that file says, so whoever writes it can read any folder of this PC
//! from another device. Windows' own rule for `%ProgramData%` is not
//! enough: it lets every user create files and folders there, and gives
//! full control to whoever created them.
//!
//! - [`check`] (pure) decides whether an object can be trusted: owned by
//!   Administrators or SYSTEM, and no write-like right for anybody else.
//! - [`disk::read_trusted`] reads a file through the same handle whose
//!   owner and access list it checked, never through a link, so nothing
//!   can be swapped in between.
//! - [`disk::lock_folder`] takes a folder: owner Administrators, only
//!   Administrators and SYSTEM may write. It does not touch what is
//!   already inside (`device.toml` keeps its own list; trash items keep
//!   their files' original rights).
//! - [`disk::write_locked`] creates a new file **with** its final access
//!   list and renames it over the old one, so there is no moment, and no
//!   inherited rule, that lets anybody else in.
//!
//! [`Guard`] says who counts as trusted. The real one is
//! [`Guard::system`]; tests, which run without administrator rights, use
//! one that also trusts the test's own user.

use serde::{Deserialize, Serialize};

/// `BUILTIN\Administrators`.
pub const ADMINISTRATORS: &str = "S-1-5-32-544";
/// `NT AUTHORITY\SYSTEM`.
pub const SYSTEM: &str = "S-1-5-18";

/// Every right that lets somebody change a file, its folder entry or its
/// access list: write and append (in a folder: create files and folders),
/// extended and basic attributes, delete, delete child, change the list,
/// take ownership, and the generic forms.
const WRITE_LIKE: u32 = 0x0002
    | 0x0004
    | 0x0010
    | 0x0040
    | 0x0100
    | 0x0001_0000
    | 0x0004_0000
    | 0x0008_0000
    | 0x0200_0000
    | 0x1000_0000
    | 0x4000_0000;
/// `FILE_READ_DATA`, `GENERIC_READ`, `GENERIC_ALL`.
const READ_LIKE: u32 = 0x0001 | 0x8000_0000 | 0x1000_0000;

/// One entry of an access list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ace {
    /// False only for entries known to deny.
    pub allow: bool,
    /// Applies to new children, not to the object itself.
    pub inherit_only: bool,
    pub mask: u32,
    /// `S-1-...`; empty for an entry type this code does not read.
    pub sid: String,
}

/// An object's owner and access list.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Security {
    pub owner: String,
    /// `None`: no list at all, which Windows reads as "everybody, all".
    pub dacl: Option<Vec<Ace>>,
}

/// Why a file or folder is not trusted. The names go to `status.json`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Untrusted {
    /// A link or junction instead of the real thing.
    Link,
    /// The owner is not Administrators or SYSTEM.
    Owner,
    /// Somebody else may write it.
    Writable,
}

/// Is an object with this owner and list out of reach of everybody but
/// `trusted`? Deny entries are ignored: they can only take away.
pub fn check(security: &Security, trusted: &[String]) -> Result<(), Untrusted> {
    if !trusted.contains(&security.owner) {
        return Err(Untrusted::Owner);
    }
    let Some(dacl) = &security.dacl else {
        return Err(Untrusted::Writable);
    };
    let open = dacl.iter().any(|a| {
        a.allow && !a.inherit_only && a.mask & WRITE_LIKE != 0 && !trusted.contains(&a.sid)
    });
    if open {
        Err(Untrusted::Writable)
    } else {
        Ok(())
    }
}

/// The people's accounts (not groups or services) that may read an
/// object: `device.toml` is readable by the account that joined, and the
/// same accounts may see the shares' local folders.
pub fn reader_accounts(security: &Security) -> Vec<String> {
    let mut sids: Vec<String> = security
        .dacl
        .iter()
        .flatten()
        .filter(|a| a.allow && !a.inherit_only && a.mask & READ_LIKE != 0)
        .map(|a| a.sid.clone())
        // Local and domain accounts, and Microsoft Entra ones. The
        // well-known groups of a domain end below 1000.
        .filter(|sid| {
            let account = sid.starts_with("S-1-5-21-")
                && sid
                    .rsplit('-')
                    .next()
                    .and_then(|n| n.parse::<u32>().ok())
                    .is_some_and(|rid| rid >= 1000 || rid == 500);
            account || sid.starts_with("S-1-12-1-")
        })
        .collect();
    sids.sort();
    sids.dedup();
    sids
}

/// Who is trusted, and the access lists this app sets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Guard {
    pub trusted: Vec<String>,
    /// SDDL for the agent data folder.
    folder: String,
    /// SDDL for the trash folder.
    private: String,
    /// SDDL for `shares.toml`, before the readers.
    file: String,
}

impl Guard {
    /// Administrators and SYSTEM only.
    pub fn system() -> Guard {
        Guard {
            trusted: vec![ADMINISTRATORS.into(), SYSTEM.into()],
            // Users keep reading (status.json, config.toml), as they did
            // through what %ProgramData% hands down.
            folder: "O:BAG:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;0x1200a9;;;BU)".into(),
            private: "O:BAG:BAD:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)".into(),
            file: "O:BAG:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)".into(),
        }
    }

    /// For tests without administrator rights: `sid` counts as trusted
    /// too, and the owner is left alone.
    #[cfg(test)]
    pub fn also_trusting(sid: &str) -> Guard {
        Guard {
            trusted: vec![ADMINISTRATORS.into(), SYSTEM.into(), sid.into()],
            folder: format!(
                "D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;{sid})(A;OICI;0x1200a9;;;BU)"
            ),
            private: format!("D:P(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)(A;OICI;FA;;;{sid})"),
            file: format!("D:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FA;;;{sid})"),
        }
    }

    pub fn folder_sddl(&self) -> &str {
        &self.folder
    }

    pub fn private_sddl(&self) -> &str {
        &self.private
    }

    /// `shares.toml`: read-only for `readers`, nothing for anybody else.
    pub fn file_sddl(&self, readers: &[String]) -> String {
        let mut sddl = self.file.clone();
        for sid in readers.iter().filter(|r| !self.trusted.contains(r)) {
            sddl.push_str(&format!("(A;;FR;;;{sid})"));
        }
        sddl
    }
}

/// Why a file could not be read, or a folder not locked.
#[derive(Debug)]
pub enum ReadError {
    Untrusted(Untrusted),
    Io(std::io::Error),
}

/// The Win32 side.
#[cfg(windows)]
#[path = "acl_windows.rs"]
pub mod disk;

/// Other systems: no shares yet (phase 5 decides how).
#[cfg(not(windows))]
pub mod disk {
    use std::io;
    use std::path::Path;

    use super::{Guard, ReadError};

    fn unsupported() -> io::Error {
        io::Error::new(io::ErrorKind::Unsupported, "Windows only")
    }
    pub fn readers_of(_: &Path) -> Vec<String> {
        Vec::new()
    }
    pub fn verify_folder(_: &Path, _: &Guard) -> Result<(), ReadError> {
        Err(ReadError::Io(unsupported()))
    }
    pub fn read_trusted(_: &Path, _: &Guard) -> Result<Option<String>, ReadError> {
        Err(ReadError::Io(unsupported()))
    }
    pub fn lock_folder(_: &Path, _: &str, _: &Guard) -> Result<(), ReadError> {
        Err(ReadError::Io(unsupported()))
    }
    pub fn write_locked(_: &Path, _: &str, _: &str) -> io::Result<()> {
        Err(unsupported())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ANA: &str = "S-1-5-21-1-2-3-1001";
    const USERS: &str = "S-1-5-32-545";

    fn ace(sid: &str, mask: u32) -> Ace {
        Ace {
            allow: true,
            inherit_only: false,
            mask,
            sid: sid.into(),
        }
    }

    fn admin_file(extra: Vec<Ace>) -> Security {
        let mut dacl = vec![ace(SYSTEM, 0x1f01ff), ace(ADMINISTRATORS, 0x1f01ff)];
        dacl.extend(extra);
        Security {
            owner: ADMINISTRATORS.into(),
            dacl: Some(dacl),
        }
    }

    fn verdict(s: &Security) -> Result<(), Untrusted> {
        check(s, &Guard::system().trusted)
    }

    #[test]
    fn only_administrators_and_system_may_own_or_write() {
        assert_eq!(verdict(&admin_file(vec![])), Ok(()));
        // Reading is fine.
        assert_eq!(verdict(&admin_file(vec![ace(USERS, 0x1200a9)])), Ok(()));
        let mut s = admin_file(vec![]);
        s.owner = SYSTEM.into();
        assert_eq!(verdict(&s), Ok(()));
        s.owner = ANA.into();
        assert_eq!(verdict(&s), Err(Untrusted::Owner));
        s.owner = String::new();
        assert_eq!(verdict(&s), Err(Untrusted::Owner));
    }

    #[test]
    fn any_write_like_right_for_others_is_refused() {
        for mask in [
            0x2,         // write
            0x4,         // append, or create a folder
            0x10,        // extended attributes
            0x40,        // delete child
            0x100,       // attributes
            0x1_0000,    // delete
            0x4_0000,    // change the list
            0x8_0000,    // take ownership
            0x1000_0000, // GENERIC_ALL
            0x4000_0000, // GENERIC_WRITE
        ] {
            for sid in [ANA, USERS, "S-1-1-0", "S-1-5-11", ""] {
                assert_eq!(
                    verdict(&admin_file(vec![ace(sid, mask)])),
                    Err(Untrusted::Writable),
                    "{sid} {mask:#x}"
                );
            }
        }
        // No list at all means everybody.
        let open = Security {
            owner: ADMINISTRATORS.into(),
            dacl: None,
        };
        assert_eq!(verdict(&open), Err(Untrusted::Writable));
        // An empty list means nobody.
        let closed = Security {
            dacl: Some(vec![]),
            ..open
        };
        assert_eq!(verdict(&closed), Ok(()));
    }

    #[test]
    fn deny_and_inherit_only_entries_do_not_count() {
        let mut deny = ace(ANA, 0x2);
        deny.allow = false;
        let mut children = ace("S-1-3-0", 0x1000_0000);
        children.inherit_only = true;
        assert_eq!(verdict(&admin_file(vec![deny, children])), Ok(()));
    }

    #[test]
    fn what_program_data_hands_down_is_not_trusted() {
        // icacls C:\ProgramData: Users may create files and folders, and
        // CREATOR OWNER gives the creator everything.
        assert_eq!(
            verdict(&admin_file(vec![ace(USERS, 0x1200a9), ace(USERS, 0x116)])),
            Err(Untrusted::Writable)
        );
    }

    #[test]
    fn readers_are_the_accounts_of_the_identity_file() {
        let device = admin_file(vec![
            ace(ANA, 0x1f01ff),
            ace(USERS, 0x1200a9),
            ace("S-1-1-0", 0x1200a9),
            ace("S-1-5-21-1-2-3-513", 0x1200a9),
            ace("S-1-5-21-1-2-3-1002", 0x10_0000),
        ]);
        assert_eq!(reader_accounts(&device), [ANA]);
        let sddl = Guard::system().file_sddl(&[ANA.to_string(), SYSTEM.to_string()]);
        assert_eq!(
            sddl,
            format!("O:BAG:BAD:P(A;;FA;;;SY)(A;;FA;;;BA)(A;;FR;;;{ANA})")
        );
    }
}
