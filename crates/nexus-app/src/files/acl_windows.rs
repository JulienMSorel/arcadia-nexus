//! The Win32 side of [`super`]: reading and setting owners and access
//! lists on open handles.

use std::fs::File;
use std::io::{self, Read, Write};
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle};
use std::path::Path;

use windows_sys::Win32::Foundation::{LocalFree, ERROR_SUCCESS, HANDLE, INVALID_HANDLE_VALUE};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, GetSecurityInfo,
    SDDL_REVISION_1, SE_FILE_OBJECT,
};
use windows_sys::Win32::Security::{
    GetAce, GetSecurityDescriptorOwner, SetKernelObjectSecurity, ACCESS_ALLOWED_ACE, ACE_HEADER,
    ACL, DACL_SECURITY_INFORMATION, INHERIT_ONLY_ACE, OWNER_SECURITY_INFORMATION,
    PSECURITY_DESCRIPTOR, PSID, SECURITY_ATTRIBUTES,
};
use windows_sys::Win32::Storage::FileSystem::{
    CreateDirectoryW, CreateFileW, GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
    CREATE_NEW, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS,
    FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_READ, FILE_GENERIC_WRITE, FILE_SHARE_DELETE,
    FILE_SHARE_READ, FILE_SHARE_WRITE, OPEN_EXISTING, READ_CONTROL, WRITE_DAC, WRITE_OWNER,
};

use super::{check, reader_accounts, Ace, Guard, ReadError, Security, Untrusted};

/// The largest list file worth reading.
const MAX_FILE: u64 = 1024 * 1024;

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

/// Opens an existing file or folder, the link itself if it is one.
fn open(path: &Path, access: u32) -> io::Result<File> {
    let name = wide(path);
    // SAFETY: valid NUL-terminated path; the handle is owned by `File`.
    unsafe {
        let h = CreateFileW(
            name.as_ptr(),
            access,
            FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
            std::ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_OPEN_REPARSE_POINT | FILE_FLAG_BACKUP_SEMANTICS,
            std::ptr::null_mut(),
        );
        if h == INVALID_HANDLE_VALUE {
            Err(io::Error::last_os_error())
        } else {
            Ok(File::from_raw_handle(h as _))
        }
    }
}

fn handle(file: &File) -> HANDLE {
    file.as_raw_handle() as HANDLE
}

fn is_link(file: &File) -> io::Result<bool> {
    // SAFETY: a zeroed struct is valid; the handle is open.
    unsafe {
        let mut info: BY_HANDLE_FILE_INFORMATION = std::mem::zeroed();
        if GetFileInformationByHandle(handle(file), &mut info) == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT != 0)
    }
}

/// `S-1-...`, empty when `sid` is null.
///
/// # Safety
/// `sid` must be null or point to a valid SID.
pub(in crate::files) unsafe fn sid_text(sid: PSID) -> String {
    let mut text = std::ptr::null_mut();
    if sid.is_null() || ConvertSidToStringSidW(sid, &mut text) == 0 {
        return String::new();
    }
    let mut len = 0;
    while *text.add(len) != 0 {
        len += 1;
    }
    let out = String::from_utf16_lossy(std::slice::from_raw_parts(text, len));
    LocalFree(text as _);
    out
}

/// An entry that cannot be read: assume the worst.
fn unknown_ace(inherit_only: bool) -> Ace {
    Ace {
        allow: true,
        inherit_only,
        mask: u32::MAX,
        sid: String::new(),
    }
}

/// The owner and access list of an open file or folder.
fn security(file: &File) -> io::Result<Security> {
    // SAFETY: the pointers GetSecurityInfo gives point into `sd`, which is
    // freed after they are read; the entry count is the list's own.
    unsafe {
        let mut owner: PSID = std::ptr::null_mut();
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let mut sd: PSECURITY_DESCRIPTOR = std::ptr::null_mut();
        let code = GetSecurityInfo(
            handle(file),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
            &mut owner,
            std::ptr::null_mut(),
            &mut dacl,
            std::ptr::null_mut(),
            &mut sd,
        );
        if code != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(code as i32));
        }
        let owner = sid_text(owner);
        let list = (!dacl.is_null()).then(|| {
            (0..u32::from((*dacl).AceCount))
                .map(|i| read_ace(dacl, i))
                .collect()
        });
        LocalFree(sd as _);
        Ok(Security { owner, dacl: list })
    }
}

/// # Safety
/// `dacl` must point to a valid access list.
unsafe fn read_ace(dacl: *const ACL, i: u32) -> Ace {
    let mut ace = std::ptr::null_mut();
    if GetAce(dacl, i, &mut ace) == 0 {
        return unknown_ace(false);
    }
    let header = &*(ace as *const ACE_HEADER);
    let inherit_only = u32::from(header.AceFlags) & INHERIT_ONLY_ACE != 0;
    match header.AceType {
        // ACCESS_ALLOWED (0) and ACCESS_DENIED (1) share a layout.
        kind @ (0 | 1) => {
            let a = ace as *const ACCESS_ALLOWED_ACE;
            Ace {
                allow: kind == 0,
                inherit_only,
                mask: (*a).Mask,
                sid: sid_text(std::ptr::addr_of!((*a).SidStart) as PSID),
            }
        }
        // Conditional and object entries never appear on what this app
        // makes: do not trust them.
        _ => unknown_ace(inherit_only),
    }
}

/// The owner and access list of a path (of the link, if it is one).
fn security_of(path: &Path) -> io::Result<Security> {
    security(&open(path, READ_CONTROL)?)
}

/// The accounts that may read `path`; empty when that cannot be told.
pub fn readers_of(path: &Path) -> Vec<String> {
    security_of(path)
        .map(|s| reader_accounts(&s))
        .unwrap_or_default()
}

/// Checks an open object: not a link, trusted owner, nobody else writes.
fn verify(file: &File, guard: &Guard) -> Result<(), ReadError> {
    if is_link(file).map_err(ReadError::Io)? {
        return Err(ReadError::Untrusted(Untrusted::Link));
    }
    let s = security(file).map_err(ReadError::Io)?;
    check(&s, &guard.trusted).map_err(ReadError::Untrusted)
}

/// Is this folder locked down?
pub fn verify_folder(path: &Path, guard: &Guard) -> Result<(), ReadError> {
    verify(&open(path, READ_CONTROL).map_err(ReadError::Io)?, guard)
}

/// Reads a file only if it is trusted (checked on the handle that is then
/// read). `Ok(None)`: there is no file.
pub fn read_trusted(path: &Path, guard: &Guard) -> Result<Option<String>, ReadError> {
    let file = match open(path, FILE_GENERIC_READ) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(ReadError::Io(e)),
    };
    verify(&file, guard)?;
    let mut text = String::new();
    let read = file
        .take(MAX_FILE + 1)
        .read_to_string(&mut text)
        .map_err(ReadError::Io)?;
    if read as u64 > MAX_FILE {
        return Err(ReadError::Io(io::ErrorKind::FileTooLarge.into()));
    }
    Ok(Some(text))
}

/// A security descriptor made from SDDL.
struct Descriptor(PSECURITY_DESCRIPTOR);

impl Descriptor {
    fn new(sddl: &str) -> io::Result<Descriptor> {
        let text: Vec<u16> = sddl.encode_utf16().chain([0]).collect();
        let mut sd = std::ptr::null_mut();
        // SAFETY: valid NUL-terminated text; `sd` is freed on drop.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                text.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(Descriptor(sd))
        }
    }

    fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0,
            bInheritHandle: 0,
        }
    }

    fn has_owner(&self) -> bool {
        let mut owner = std::ptr::null_mut();
        let mut defaulted = 0;
        // SAFETY: the descriptor is valid while `self` lives.
        unsafe { GetSecurityDescriptorOwner(self.0, &mut owner, &mut defaulted) };
        !owner.is_null()
    }

    /// Sets this owner (if any) and list on an open object, and only on it:
    /// unlike the "named" calls, nothing is handed down to what is inside.
    fn set_on(&self, file: &File) -> io::Result<()> {
        let mut what = DACL_SECURITY_INFORMATION;
        if self.has_owner() {
            what |= OWNER_SECURITY_INFORMATION;
        }
        // SAFETY: open handle and valid descriptor.
        if unsafe { SetKernelObjectSecurity(handle(file), what, self.0) } == 0 {
            Err(io::Error::last_os_error())
        } else {
            Ok(())
        }
    }
}

impl Drop for Descriptor {
    fn drop(&mut self) {
        // SAFETY: allocated by the conversion above, freed once.
        unsafe { LocalFree(self.0 as _) };
    }
}

/// Makes sure `path` is a real folder that only trusted accounts may
/// write: created with the list `sddl` if it is missing, taken over with
/// it if somebody else made it or may change it.
pub fn lock_folder(path: &Path, sddl: &str, guard: &Guard) -> Result<(), ReadError> {
    let sd = Descriptor::new(sddl).map_err(ReadError::Io)?;
    let name = wide(path);
    let attributes = sd.attributes();
    // SAFETY: valid path and attributes; failure is handled below.
    if unsafe { CreateDirectoryW(name.as_ptr(), &attributes) } != 0 {
        return verify_folder(path, guard);
    }
    let e = io::Error::last_os_error();
    if e.kind() != io::ErrorKind::AlreadyExists {
        return Err(ReadError::Io(e));
    }
    match verify_folder(path, guard) {
        Err(ReadError::Untrusted(Untrusted::Owner | Untrusted::Writable)) => {}
        other => return other,
    }
    // From here on the handle, not the path: it cannot be swapped.
    let folder = open(path, READ_CONTROL | WRITE_DAC | WRITE_OWNER).map_err(ReadError::Io)?;
    if is_link(&folder).map_err(ReadError::Io)? {
        return Err(ReadError::Untrusted(Untrusted::Link));
    }
    sd.set_on(&folder).map_err(ReadError::Io)?;
    verify(&folder, guard)
}

/// Writes `path` through a new file next to it that has its final owner
/// and access list from the moment it exists, then renames it over the old
/// one (the rename keeps the new file's list).
pub fn write_locked(path: &Path, text: &str, sddl: &str) -> io::Result<()> {
    let sd = Descriptor::new(sddl)?;
    let tmp = path.with_extension("toml.new");
    match std::fs::remove_file(&tmp) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
        _ => {}
    }
    let name = wide(&tmp);
    let attributes = sd.attributes();
    // SAFETY: valid path and attributes; `File` owns the handle.
    let mut file = unsafe {
        let h = CreateFileW(
            name.as_ptr(),
            FILE_GENERIC_WRITE,
            0,
            &attributes,
            CREATE_NEW,
            FILE_ATTRIBUTE_NORMAL,
            std::ptr::null_mut(),
        );
        if h == INVALID_HANDLE_VALUE {
            return Err(io::Error::last_os_error());
        }
        File::from_raw_handle(h as _)
    };
    let written = file
        .write_all(text.as_bytes())
        .and_then(|()| file.sync_all());
    drop(file);
    written
        .and_then(|()| std::fs::rename(&tmp, path))
        .inspect_err(|_| {
            let _ = std::fs::remove_file(&tmp);
        })
}

#[cfg(test)]
pub(in crate::files) mod tests {
    use super::super::{ADMINISTRATORS, SYSTEM};
    use super::*;
    use crate::files::system::own_sid;

    /// A guard for this test run, and its account.
    pub(in crate::files) fn test_guard() -> (Guard, String) {
        let me = own_sid().unwrap();
        (Guard::also_trusting(&me), me)
    }

    /// Changes a folder's list, as a careless `icacls` would.
    pub(in crate::files) fn set_list(path: &Path, sddl: &str) {
        let file = open(path, READ_CONTROL | WRITE_DAC).unwrap();
        Descriptor::new(sddl).unwrap().set_on(&file).unwrap();
    }

    fn open_to_users(me: &str) -> String {
        format!("D:P(A;OICI;FA;;;{me})(A;OICI;FA;;;BU)")
    }

    #[test]
    fn a_file_a_normal_user_made_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shares.toml");
        assert!(matches!(read_trusted(&path, &Guard::system()), Ok(None)));
        std::fs::write(&path, "x = 1").unwrap();
        let owner = security_of(&path).unwrap().owner;
        if owner == ADMINISTRATORS {
            eprintln!("SKIPPED: the tests run as administrator");
            return;
        }
        assert_eq!(owner, own_sid().unwrap());
        assert!(matches!(
            read_trusted(&path, &Guard::system()),
            Err(ReadError::Untrusted(Untrusted::Owner))
        ));
        assert!(matches!(
            verify_folder(dir.path(), &Guard::system()),
            Err(ReadError::Untrusted(_))
        ));
    }

    #[test]
    fn new_files_keep_their_own_list_whatever_the_folder_hands_down() {
        let dir = tempfile::tempdir().unwrap();
        let (guard, me) = test_guard();
        let path = dir.path().join("shares.toml");
        set_list(dir.path(), &open_to_users(&me));
        // An older file that everybody may write, and a leftover.
        std::fs::write(&path, "old").unwrap();
        std::fs::write(path.with_extension("toml.new"), "leftover").unwrap();
        assert!(matches!(
            read_trusted(&path, &guard),
            Err(ReadError::Untrusted(Untrusted::Writable))
        ));

        write_locked(&path, "new = 1", &guard.file_sddl(&[])).unwrap();
        assert_eq!(
            read_trusted(&path, &guard).unwrap().as_deref(),
            Some("new = 1")
        );
        let list = security_of(&path).unwrap().dacl.unwrap();
        let sids: Vec<&str> = list.iter().map(|a| a.sid.as_str()).collect();
        assert_eq!(sids, [SYSTEM, ADMINISTRATORS, me.as_str()]);
        assert!(!path.with_extension("toml.new").exists());

        // What a plain write and rename leaves there is refused: this is
        // why `nexus_files::shares_file::save` is not used for this file.
        let config = nexus_core::files::SharesConfig::default();
        nexus_files::shares_file::save(&path, &config).unwrap();
        assert!(matches!(
            read_trusted(&path, &guard),
            Err(ReadError::Untrusted(Untrusted::Writable))
        ));
    }

    #[test]
    fn an_open_folder_is_locked_and_its_files_left_alone() {
        let dir = tempfile::tempdir().unwrap();
        let (guard, me) = test_guard();
        let agent = dir.path().join("Agent");
        // Missing: created locked.
        lock_folder(&agent, guard.folder_sddl(), &guard).unwrap();
        verify_folder(&agent, &guard).unwrap();
        // Opened up, as folders under %ProgramData% are.
        set_list(&agent, &open_to_users(&me));
        let file = agent.join("device.toml");
        std::fs::write(&file, "x").unwrap();
        let before = security_of(&file).unwrap();
        assert!(matches!(
            verify_folder(&agent, &guard),
            Err(ReadError::Untrusted(Untrusted::Writable))
        ));
        lock_folder(&agent, guard.folder_sddl(), &guard).unwrap();
        verify_folder(&agent, &guard).unwrap();
        assert_eq!(security_of(&file).unwrap(), before, "files keep theirs");
        // New files get the locked list.
        let new = agent.join("config.toml");
        std::fs::write(&new, "x").unwrap();
        assert_eq!(check(&security_of(&new).unwrap(), &guard.trusted), Ok(()));
    }

    #[test]
    fn links_are_never_followed() {
        let dir = tempfile::tempdir().unwrap();
        let (guard, _) = test_guard();
        let real = dir.path().join("real");
        std::fs::create_dir(&real).unwrap();
        let link = dir.path().join("Agent");
        crate::files::system::tests::junction(&link, &real);
        assert!(matches!(
            lock_folder(&link, guard.folder_sddl(), &guard),
            Err(ReadError::Untrusted(Untrusted::Link))
        ));
        assert!(matches!(
            read_trusted(&link, &guard),
            Err(ReadError::Untrusted(Untrusted::Link))
        ));
    }

    #[test]
    fn the_real_lists_parse() {
        let g = Guard::system();
        for sddl in [
            g.folder_sddl(),
            g.private_sddl(),
            &g.file_sddl(&["S-1-5-21-1-2-3-1001".into()]),
        ] {
            assert!(Descriptor::new(sddl).unwrap().has_owner(), "{sddl}");
        }
    }
}
