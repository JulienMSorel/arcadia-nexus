//! What the checks need to know from Windows: this PC's known folders,
//! the facts about a path, whether this process is elevated and which data
//! folder the service uses. Known folders come from the system's own
//! registry, never from environment variables: any user can change those
//! for the processes they start, the elevated helper included.

use std::path::{Path, PathBuf};

use super::policy::{self, Facts, KnownFolders, Refusal};

/// Checks a folder against the policy with the real facts of this PC.
/// Refuses a network path by its text alone, before touching it.
pub fn check_folder(path: &str, known: &KnownFolders) -> Result<PathBuf, Refusal> {
    policy::check_text(path)?;
    policy::check_folder(path, &facts(Path::new(path)), known)
}

/// What the disk says about `path`.
pub fn facts(path: &Path) -> Facts {
    let remote = is_remote(path);
    if remote {
        return Facts {
            remote,
            ..Facts::default()
        };
    }
    // `is_symlink` is true for symbolic links, junctions and mount points,
    // and false for OneDrive's own markers on ordinary folders.
    let through_link = path
        .ancestors()
        .any(|p| std::fs::symlink_metadata(p).is_ok_and(|m| m.file_type().is_symlink()));
    let canonical = std::fs::canonicalize(path).ok();
    let is_dir = canonical
        .as_deref()
        .is_some_and(|p| std::fs::metadata(p).is_ok_and(|m| m.is_dir()));
    Facts {
        canonical,
        is_dir,
        through_link,
        remote,
    }
}

/// The app's own folders under `%ProgramData%` and `%ProgramFiles%`, the
/// running exe's folder and the agent's data folder.
fn app_folders(program_data: &Path, program_files: &[PathBuf], data: &Path) -> Vec<PathBuf> {
    let own = crate::install::APP_DIR;
    let mut dirs = vec![data.to_path_buf(), program_data.join(own)];
    dirs.extend(program_files.iter().map(|p| p.join(own)));
    dirs.extend(
        std::env::current_exe()
            .ok()
            .and_then(|e| e.parent().map(Path::to_path_buf)),
    );
    dirs
}

/// This PC's folders that must never be shared. `None` when Windows does
/// not say (then nothing may be shared).
pub fn known_folders(data: &Path) -> Option<KnownFolders> {
    let mut known = imp::known_folders()?;
    known.app = app_folders(&known.program_data, &known.program_files, data);
    // The resolved form as well, for folders reached through a link.
    let resolve = |list: &mut Vec<PathBuf>| {
        let real: Vec<PathBuf> = list
            .iter()
            .filter_map(|p| std::fs::canonicalize(p).ok())
            .map(|p| policy::plain(&p))
            .filter(|p| !list.contains(p))
            .collect();
        list.extend(real);
    };
    resolve(&mut known.app);
    resolve(&mut known.profiles);
    Some(known)
}

/// The Windows folder, from the system and not from a variable.
pub fn windows_dir() -> Option<PathBuf> {
    imp::known_folders().map(|k| k.windows)
}

/// The agent data folder the registered service uses, or the default one.
/// The elevated helper asks here and never takes a folder from the window.
pub fn service_data_dir() -> Option<PathBuf> {
    let program_data = imp::known_folders()?.program_data;
    Some(
        imp::registered_data_dir()
            .unwrap_or_else(|| crate::cli::default_data_dir(Some(&program_data), None)),
    )
}

#[cfg(all(windows, test))]
pub use imp::own_sid;
pub use imp::{is_elevated, is_remote};

#[cfg(windows)]
mod imp {
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Path, PathBuf};

    use windows_sys::core::GUID;
    use windows_sys::Win32::Foundation::{CloseHandle, LocalFree, ERROR_SUCCESS, HANDLE};
    use windows_sys::Win32::Security::{
        GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
    };
    use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegEnumKeyExW, RegGetValueW, RegOpenKeyExW, HKEY, HKEY_LOCAL_MACHINE,
        KEY_READ, RRF_RT_REG_EXPAND_SZ, RRF_RT_REG_SZ,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    use windows_sys::Win32::UI::Shell::{
        CommandLineToArgvW, FOLDERID_ProgramData, FOLDERID_ProgramFiles, FOLDERID_ProgramFilesX86,
        FOLDERID_UserProfiles, FOLDERID_Windows, SHGetKnownFolderPath, KF_FLAG_DONT_VERIFY,
    };

    use super::KnownFolders;

    /// `DRIVE_REMOTE`.
    const DRIVE_REMOTE: u32 = 4;
    const PROFILE_LIST: &str = "SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion\\ProfileList";

    fn wide(text: &std::ffi::OsStr) -> Vec<u16> {
        text.encode_wide().chain([0]).collect()
    }

    /// # Safety
    /// `text` must point to NUL-terminated UTF-16.
    unsafe fn from_wide(text: *const u16) -> String {
        let mut len = 0;
        while *text.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(text, len))
    }

    fn known_folder(id: &GUID) -> Option<PathBuf> {
        let mut text = std::ptr::null_mut();
        // SAFETY: valid id; the text is freed after it is copied, also on
        // failure, as documented.
        unsafe {
            let hr = SHGetKnownFolderPath(
                id,
                KF_FLAG_DONT_VERIFY as u32,
                std::ptr::null_mut(),
                &mut text,
            );
            let path = (hr >= 0 && !text.is_null()).then(|| PathBuf::from(from_wide(text)));
            CoTaskMemFree(text as _);
            path.filter(|p| p.is_absolute())
        }
    }

    pub fn known_folders() -> Option<KnownFolders> {
        let mut program_files = vec![known_folder(&FOLDERID_ProgramFiles)?];
        program_files.extend(known_folder(&FOLDERID_ProgramFilesX86));
        program_files.dedup();
        Some(KnownFolders {
            windows: known_folder(&FOLDERID_Windows)?,
            program_files,
            program_data: known_folder(&FOLDERID_ProgramData)?,
            users: known_folder(&FOLDERID_UserProfiles)?,
            profiles: profiles(),
            app: Vec::new(),
        })
    }

    /// Every user's profile folder, from the machine's `ProfileList`.
    fn profiles() -> Vec<PathBuf> {
        let list = wide(PROFILE_LIST.as_ref());
        let value = wide("ProfileImagePath".as_ref());
        let mut found = Vec::new();
        // SAFETY: valid names and buffers with their sizes; the key is
        // closed once.
        unsafe {
            let mut key: HKEY = std::ptr::null_mut();
            if RegOpenKeyExW(HKEY_LOCAL_MACHINE, list.as_ptr(), 0, KEY_READ, &mut key)
                != ERROR_SUCCESS
            {
                return found;
            }
            for i in 0.. {
                let mut name = [0u16; 256];
                let mut len = name.len() as u32;
                if RegEnumKeyExW(
                    key,
                    i,
                    name.as_mut_ptr(),
                    &mut len,
                    std::ptr::null(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                    std::ptr::null_mut(),
                ) != ERROR_SUCCESS
                {
                    break;
                }
                let mut path = [0u16; 1024];
                let mut bytes = std::mem::size_of_val(&path) as u32;
                // Expands %SystemDrive% and the like.
                if RegGetValueW(
                    key,
                    name.as_ptr(),
                    value.as_ptr(),
                    RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ,
                    std::ptr::null_mut(),
                    path.as_mut_ptr().cast(),
                    &mut bytes,
                ) == ERROR_SUCCESS
                {
                    found.push(PathBuf::from(from_wide(path.as_ptr())));
                }
            }
            RegCloseKey(key);
        }
        found.retain(|p| p.is_absolute());
        found
    }

    /// Is the path's drive a mapped network drive?
    pub fn is_remote(path: &Path) -> bool {
        let text = path.to_string_lossy();
        let text = text.strip_prefix("\\\\?\\").unwrap_or(&text);
        let mut chars = text.chars();
        let (Some(drive), Some(':')) = (chars.next(), chars.next()) else {
            return false;
        };
        let root = wide(format!("{drive}:\\").as_ref());
        // SAFETY: valid NUL-terminated root path.
        unsafe { GetDriveTypeW(root.as_ptr()) == DRIVE_REMOTE }
    }

    fn token() -> Option<HANDLE> {
        let mut token: HANDLE = std::ptr::null_mut();
        // SAFETY: the pseudo handle is always valid.
        let ok = unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) };
        (ok != 0).then_some(token)
    }

    /// Does this process have its administrator rights?
    pub fn is_elevated() -> bool {
        let Some(token) = token() else {
            return false;
        };
        let mut info = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let mut len = 0;
        // SAFETY: the buffer is the structure asked for; the token is
        // closed once.
        unsafe {
            let ok = GetTokenInformation(
                token,
                TokenElevation,
                (&mut info as *mut TOKEN_ELEVATION).cast(),
                std::mem::size_of::<TOKEN_ELEVATION>() as u32,
                &mut len,
            );
            CloseHandle(token);
            ok != 0 && info.TokenIsElevated != 0
        }
    }

    /// The `--data-dir` in the service's registered command line.
    pub fn registered_data_dir() -> Option<PathBuf> {
        use windows_service::service::ServiceAccess;
        use windows_service::service_manager::{ServiceManager, ServiceManagerAccess};
        let manager =
            ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT).ok()?;
        let service = manager
            .open_service(crate::service::SERVICE_NAME, ServiceAccess::QUERY_CONFIG)
            .ok()?;
        let config = service.query_config().ok()?;
        data_dir_in(config.executable_path.as_os_str())
    }

    /// The data folder in a service command line.
    pub(super) fn data_dir_in(command_line: &std::ffi::OsStr) -> Option<PathBuf> {
        let text = wide(command_line);
        let mut count = 0;
        // SAFETY: valid text; the list has `count` texts and is freed once.
        let args: Vec<String> = unsafe {
            let list = CommandLineToArgvW(text.as_ptr(), &mut count);
            if list.is_null() {
                return None;
            }
            let args = (0..count as usize)
                .map(|i| from_wide(*list.add(i)))
                .collect();
            LocalFree(list as _);
            args
        };
        match crate::cli::parse(args.get(1..)?) {
            Ok(crate::cli::Command::Service { common, .. }) => {
                common.data_dir.filter(|p| p.is_absolute())
            }
            _ => None,
        }
    }

    /// The account this process runs as.
    #[cfg(test)]
    pub fn own_sid() -> std::io::Result<String> {
        use windows_sys::Win32::Security::{TokenUser, TOKEN_USER};
        let token = token().ok_or_else(std::io::Error::last_os_error)?;
        // Aligned for TOKEN_USER, and large enough for any SID.
        let mut buf = [0u64; 32];
        let mut len = 0;
        // SAFETY: the buffer and its size match; the token is closed once.
        unsafe {
            let ok = GetTokenInformation(
                token,
                TokenUser,
                buf.as_mut_ptr().cast(),
                std::mem::size_of_val(&buf) as u32,
                &mut len,
            );
            let e = std::io::Error::last_os_error();
            CloseHandle(token);
            if ok == 0 {
                return Err(e);
            }
            let user = buf.as_ptr() as *const TOKEN_USER;
            Ok(crate::files::acl::disk::sid_text((*user).User.Sid))
        }
    }
}

#[cfg(not(windows))]
mod imp {
    use std::path::{Path, PathBuf};

    use super::KnownFolders;

    pub fn known_folders() -> Option<KnownFolders> {
        None
    }
    pub fn is_remote(_: &Path) -> bool {
        false
    }
    pub fn is_elevated() -> bool {
        false
    }
    pub fn registered_data_dir() -> Option<PathBuf> {
        None
    }
}

#[cfg(all(windows, test))]
pub(crate) mod tests {
    use super::*;

    /// Makes `link` a junction to `target` (needs no rights).
    pub(crate) fn junction(link: &Path, target: &Path) {
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .output()
            .unwrap();
        assert!(made.status.success());
    }

    #[test]
    fn this_pc_answers() {
        let data = Path::new("C:\\ProgramData\\Arcadia Nexus\\Agent");
        let known = known_folders(data).expect("Windows says its folders");
        assert!(known.windows.join("System32").is_dir());
        assert!(!known.profiles.is_empty());
        for (path, why) in [
            (known.windows.clone(), Refusal::Windows),
            (known.windows.join("System32"), Refusal::Windows),
            (known.program_files[0].clone(), Refusal::ProgramFiles),
            (known.program_data.clone(), Refusal::ProgramData),
            (known.users.clone(), Refusal::Profile),
        ] {
            assert_eq!(
                check_folder(&path.display().to_string(), &known),
                Err(why),
                "{}",
                path.display()
            );
        }
        let exe_dir = std::env::current_exe().unwrap();
        let exe_dir = exe_dir.parent().unwrap().display().to_string();
        assert_eq!(check_folder(&exe_dir, &known), Err(Refusal::App));
    }

    #[test]
    fn folders_on_disk() {
        let dir = tempfile::tempdir().unwrap();
        let root = policy::plain(&std::fs::canonicalize(dir.path()).unwrap());
        // Not this PC's real profile rules: the temp folder is in AppData.
        let known = policy::tests::pc();
        let real = root.join("Fotos");
        std::fs::create_dir(&real).unwrap();
        std::fs::write(root.join("a.txt"), "x").unwrap();
        let link = root.join("Enlace");
        junction(&link, &real);
        std::fs::create_dir(real.join("2024")).unwrap();

        let f = facts(&real);
        assert!(f.is_dir && !f.through_link && !f.remote);
        let check = |p: PathBuf| policy::check_folder(&p.display().to_string(), &facts(&p), &known);
        // (The test profile list does not include this account's AppData,
        // but `C:\Users\<any>\AppData` is refused all the same.)
        if !root
            .to_string_lossy()
            .to_lowercase()
            .contains("\\appdata\\")
        {
            assert_eq!(check(real.clone()), Ok(real.clone()));
        }
        assert_eq!(check(link.clone()), Err(Refusal::Link));
        assert_eq!(check(link.join("2024")), Err(Refusal::Link));
        assert_eq!(check(root.join("a.txt")), Err(Refusal::NotAFolder));
        assert_eq!(check(root.join("nada")), Err(Refusal::Missing));
        std::fs::remove_dir_all(&real).unwrap();
        assert_eq!(check(link), Err(Refusal::Link), "a dangling link too");
    }

    #[test]
    fn the_data_folder_comes_from_the_service_command_line() {
        let dir = |s: &str| imp::data_dir_in(s.as_ref());
        assert_eq!(
            dir("\"C:\\Program Files\\Arcadia Nexus\\ArcadiaNexus.exe\" service run"),
            None
        );
        assert_eq!(
            dir("D:\\Nexus\\ArcadiaNexus.exe service run --data-dir \"D:\\Nexus data\" --lang es"),
            Some(PathBuf::from("D:\\Nexus data"))
        );
        assert_eq!(dir("D:\\x.exe service run --data-dir relative"), None);
        assert_eq!(dir("D:\\x.exe"), None);
    }
}
