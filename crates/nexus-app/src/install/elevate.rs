//! The Win32 calls of the installer: start a program elevated
//! (`ShellExecuteExW` with the `runas` verb, which shows the one
//! administrator prompt) and wait for it, and mark a file or an empty
//! folder for deletion at the next restart (`MoveFileExW`).

use std::os::windows::ffi::OsStrExt;
use std::path::Path;

use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_CANCELLED};
use windows_sys::Win32::Storage::FileSystem::{MoveFileExW, MOVEFILE_DELAY_UNTIL_REBOOT};
use windows_sys::Win32::System::Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE};
use windows_sys::Win32::UI::Shell::{
    ShellExecuteExW, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW,
};

use super::Elevated;

fn wide(text: &std::ffi::OsStr) -> Vec<u16> {
    text.encode_wide().chain(std::iter::once(0)).collect()
}

/// Starts `exe` with `parameters` elevated, hidden, and waits until it
/// exits. Blocks: call it from a background thread.
pub fn run_as_admin(exe: &Path, parameters: &str) -> Elevated {
    let verb = wide("runas".as_ref());
    let file = wide(exe.as_os_str());
    let params = wide(parameters.as_ref());
    // SAFETY: an all-zero SHELLEXECUTEINFOW is its documented empty value.
    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC;
    info.lpVerb = verb.as_ptr();
    info.lpFile = file.as_ptr();
    info.lpParameters = params.as_ptr();
    info.nShow = 0; // SW_HIDE: the step's console stays out of sight.

    // SAFETY: `info` and the strings it points to live through the call.
    let ok = unsafe { ShellExecuteExW(&mut info) };
    if ok == 0 {
        // SAFETY: reads the calling thread's last error.
        let code = unsafe { GetLastError() };
        return if code == ERROR_CANCELLED {
            Elevated::Refused
        } else {
            Elevated::NotStarted(std::io::Error::from_raw_os_error(code as i32).to_string())
        };
    }
    if info.hProcess.is_null() {
        return Elevated::NotStarted("no process handle".into());
    }
    let mut exit = 1u32;
    // SAFETY: the handle comes from ShellExecuteExW and is closed once.
    unsafe {
        WaitForSingleObject(info.hProcess, INFINITE);
        if GetExitCodeProcess(info.hProcess, &mut exit) == 0 {
            exit = 1;
        }
        CloseHandle(info.hProcess);
    }
    Elevated::Exited(exit)
}

/// Deletes `path` (a file, or a folder that is empty by then) at the next
/// restart. Needs administrator rights.
pub fn delete_at_restart(path: &Path) -> std::io::Result<()> {
    let p = wide(path.as_os_str());
    // SAFETY: valid null-terminated path; a null target means "delete".
    let ok = unsafe { MoveFileExW(p.as_ptr(), std::ptr::null(), MOVEFILE_DELAY_UNTIL_REBOOT) };
    if ok == 0 {
        Err(std::io::Error::last_os_error())
    } else {
        Ok(())
    }
}
