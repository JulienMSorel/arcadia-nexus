//! Windows' folder and file pickers (`IFileOpenDialog`). Each has its own message loop
//! and blocks until it is closed, so it runs on a thread of its own.

use std::path::PathBuf;

use windows::core::HSTRING;
use windows::Win32::Foundation::HWND;
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_INPROC_SERVER,
    COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
};
use windows::Win32::UI::Shell::{
    FileOpenDialog, IFileOpenDialog, FOS_ALLOWMULTISELECT, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM,
    FOS_NOCHANGEDIR, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, SIGDN_FILESYSPATH,
};
use windows_sys::Win32::System::Threading::GetCurrentProcessId;
use windows_sys::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};

/// This app's window, when it is in front: the dialog opens on top of it
/// and keeps it from being clicked meanwhile.
pub fn own_window() -> Option<isize> {
    // SAFETY: plain queries; the pointer is a valid u32.
    unsafe {
        let window = GetForegroundWindow();
        let mut pid = 0;
        GetWindowThreadProcessId(window, &mut pid);
        (!window.is_null() && pid == GetCurrentProcessId()).then_some(window as isize)
    }
}

/// Asks for a folder; `Ok(None)` when the person closes the dialog. Blocks.
pub fn pick_folder(title: &str, owner: Option<isize>) -> Result<Option<PathBuf>, String> {
    // SAFETY: COM is initialised for this thread and released at the end,
    // after the interfaces are dropped.
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE)
            .ok()
            .map_err(|e| e.message())?;
        let picked = show(title, owner);
        CoUninitialize();
        picked.map_err(|e| e.message())
    }
}

/// # Safety
/// COM must be initialised on this thread.
unsafe fn show(title: &str, owner: Option<isize>) -> windows::core::Result<Option<PathBuf>> {
    let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
    let options = dialog.GetOptions()?;
    dialog.SetOptions(
        options | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST | FOS_NOCHANGEDIR,
    )?;
    dialog.SetTitle(&HSTRING::from(title))?;
    if dialog.Show(owner.map(|w| HWND(w as *mut _))).is_err() {
        // Closed without choosing (or it could not open: the field can
        // still be typed in).
        return Ok(None);
    }
    let text = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
    let path = text.to_string().map(PathBuf::from).ok();
    CoTaskMemFree(Some(text.0 as *const _));
    Ok(path)
}

/// Asks for one or more files; none when the person closes the dialog.
/// Blocks.
pub fn pick_files(title: &str, owner: Option<isize>) -> Result<Vec<PathBuf>, String> {
    // SAFETY: as in [`pick_folder`].
    unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE)
            .ok()
            .map_err(|e| e.message())?;
        let picked = show_files(title, owner);
        CoUninitialize();
        picked.map_err(|e| e.message())
    }
}

/// # Safety
/// COM must be initialised on this thread.
unsafe fn show_files(title: &str, owner: Option<isize>) -> windows::core::Result<Vec<PathBuf>> {
    let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
    let options = dialog.GetOptions()?;
    dialog.SetOptions(
        options | FOS_ALLOWMULTISELECT | FOS_FORCEFILESYSTEM | FOS_FILEMUSTEXIST | FOS_NOCHANGEDIR,
    )?;
    dialog.SetTitle(&HSTRING::from(title))?;
    if dialog.Show(owner.map(|w| HWND(w as *mut _))).is_err() {
        return Ok(Vec::new());
    }
    let items = dialog.GetResults()?;
    let mut paths = Vec::new();
    for n in 0..items.GetCount()? {
        let text = items.GetItemAt(n)?.GetDisplayName(SIGDN_FILESYSPATH)?;
        paths.extend(text.to_string().map(PathBuf::from).ok());
        CoTaskMemFree(Some(text.0 as *const _));
    }
    Ok(paths)
}
