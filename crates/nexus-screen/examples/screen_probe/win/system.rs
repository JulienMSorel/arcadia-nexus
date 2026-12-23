//! Facts about this Windows, this process and its session.

use windows::core::{w, PCWSTR, PWSTR};
use windows::Win32::Foundation::{CloseHandle, HANDLE};
use windows::Win32::Globalization::GetUserDefaultUILanguage;
use windows::Win32::Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY};
use windows::Win32::System::Registry::{
    RegGetValueW, HKEY_LOCAL_MACHINE, RRF_RT_REG_DWORD, RRF_RT_REG_SZ,
};
use windows::Win32::System::RemoteDesktop::{
    ProcessIdToSessionId, WTSFreeMemory, WTSGetActiveConsoleSessionId, WTSQuerySessionInformationW,
    WTSSessionInfoEx, WTSINFOEXW, WTS_SESSIONSTATE_LOCK,
};
use windows::Win32::System::Threading::{GetCurrentProcess, GetCurrentProcessId, OpenProcessToken};
use windows::Win32::UI::HiDpi::{
    SetProcessDpiAwarenessContext, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2,
};

use crate::facts::Facts;
use crate::report::windows_name;

/// Without this Windows would lie about positions on scaled screens.
pub fn see_real_pixels() {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
}

pub fn ui_language() -> u16 {
    unsafe { GetUserDefaultUILanguage() }
}

pub fn is_elevated() -> bool {
    unsafe {
        let mut token = HANDLE::default();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut size = 0;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            Some((&raw mut elevation).cast()),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut size,
        )
        .is_ok();
        let _ = CloseHandle(token);
        ok && elevation.TokenIsElevated != 0
    }
}

/// The session this process is in.
pub fn own_session() -> u32 {
    let mut session = u32::MAX;
    unsafe {
        let _ = ProcessIdToSessionId(GetCurrentProcessId(), &mut session);
    }
    session
}

/// The session on the physical screen.
pub fn console_session() -> u32 {
    unsafe { WTSGetActiveConsoleSessionId() }
}

/// Whether this session is locked, as Windows itself reports it. `None`
/// when it does not say: then nothing may be typed anywhere.
pub fn session_locked() -> Option<bool> {
    unsafe {
        let mut data = PWSTR::null();
        let mut size = 0;
        WTSQuerySessionInformationW(None, own_session(), WTSSessionInfoEx, &mut data, &mut size)
            .ok()?;
        let info = data.0.cast::<WTSINFOEXW>();
        let flags = (size as usize >= size_of::<WTSINFOEXW>() && (*info).Level == 1)
            .then(|| (*info).Data.WTSInfoExLevel1.SessionFlags);
        WTSFreeMemory(data.0.cast());
        match flags? as u32 {
            WTS_SESSIONSTATE_LOCK => Some(true),
            1 => Some(false), // WTS_SESSIONSTATE_UNLOCK
            _ => None,
        }
    }
}

fn number(key: PCWSTR, name: PCWSTR) -> Option<u32> {
    let mut value = 0u32;
    let mut size = 4;
    unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key,
            name,
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut value).cast()),
            Some(&mut size),
        )
        .is_ok()
        .then_some(value)
    }
}

fn text(key: PCWSTR, name: PCWSTR) -> String {
    let mut buffer = [0u16; 128];
    let mut size = size_of_val(&buffer) as u32;
    let read = unsafe {
        RegGetValueW(
            HKEY_LOCAL_MACHINE,
            key,
            name,
            RRF_RT_REG_SZ,
            None,
            Some(buffer.as_mut_ptr().cast()),
            Some(&mut size),
        )
    };
    if read.is_err() {
        return String::new();
    }
    let end = buffer.iter().position(|&c| c == 0).unwrap_or(0);
    String::from_utf16_lossy(&buffer[..end])
}

/// Windows edition and build, and how UAC asks.
pub fn describe(facts: &mut Facts) {
    let current = w!("SOFTWARE\\Microsoft\\Windows NT\\CurrentVersion");
    let build = text(current, w!("CurrentBuildNumber")).parse().unwrap_or(0);
    facts.set(
        "windows",
        windows_name(
            &text(current, w!("EditionID")),
            &text(current, w!("DisplayVersion")),
            build,
            number(current, w!("UBR")).unwrap_or(0),
        ),
    );
    let policies = w!("SOFTWARE\\Microsoft\\Windows\\CurrentVersion\\Policies\\System");
    // Both are on when Windows does not store them.
    let on = |name| number(policies, name) != Some(0);
    // 0: administrators are never asked at all.
    let asks = number(policies, w!("ConsentPromptBehaviorAdmin")) != Some(0);
    facts.answer(
        "uac.secure_desktop",
        on(w!("EnableLUA")) && on(w!("PromptOnSecureDesktop")) && asks,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every step depends on this answer. Needs an unlocked session on the
    /// PC's own screen, so it is not part of the normal tests.
    #[test]
    #[ignore]
    fn windows_says_that_the_session_is_not_locked() {
        assert_eq!(session_locked(), Some(false));
        assert_eq!(super::super::desktop::input_is_secure(), Some(false));
        assert_eq!(own_session(), console_session());
    }
}
