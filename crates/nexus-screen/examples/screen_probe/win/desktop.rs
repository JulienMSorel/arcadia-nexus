//! Following the desktop that has the keyboard: the normal one
//! ("Default") or the secure one ("Winlogon": UAC prompts, lock screen).

use windows::core::Result;
use windows::Win32::Foundation::{GENERIC_ALL, HANDLE};
use windows::Win32::System::StationsAndDesktops::{
    CloseDesktop, GetUserObjectInformationW, OpenInputDesktop, SetThreadDesktop,
    DESKTOP_ACCESS_FLAGS, DESKTOP_CONTROL_FLAGS, HDESK, UOI_NAME,
};

struct Desktop(HDESK);

impl Desktop {
    /// The desktop that has the keyboard now.
    fn with_input() -> Result<Desktop> {
        unsafe {
            OpenInputDesktop(
                DESKTOP_CONTROL_FLAGS(0),
                false,
                DESKTOP_ACCESS_FLAGS(GENERIC_ALL.0),
            )
            .map(Desktop)
        }
    }

    fn name(&self) -> String {
        let mut buffer = [0u16; 64];
        let read = unsafe {
            GetUserObjectInformationW(
                HANDLE(self.0 .0),
                UOI_NAME,
                Some(buffer.as_mut_ptr().cast()),
                size_of_val(&buffer) as u32,
                None,
            )
        };
        let end = buffer.iter().position(|&c| c == 0).unwrap_or(0);
        match read {
            Ok(()) => String::from_utf16_lossy(&buffer[..end]),
            Err(_) => String::new(),
        }
    }
}

impl Drop for Desktop {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseDesktop(self.0);
        }
    }
}

/// Keeps the current thread on the desktop that has the keyboard. The
/// thread must not own windows.
#[derive(Default)]
pub struct Follower {
    current: Option<(Desktop, String)>,
}

impl Follower {
    /// Moves the thread when needed; says whether it moved.
    pub fn follow(&mut self) -> Result<bool> {
        let desktop = Desktop::with_input()?;
        let name = desktop.name();
        if self.name() == Some(&name) {
            return Ok(false);
        }
        unsafe { SetThreadDesktop(desktop.0)? };
        // The old one closes only now that the thread has left it.
        self.current = Some((desktop, name));
        Ok(true)
    }

    pub fn name(&self) -> Option<&str> {
        self.current.as_ref().map(|(_, name)| name.as_str())
    }
}

/// Whether the desktop that has the keyboard now is another one than the
/// normal one. `None`: Windows does not let us look.
pub fn input_is_secure() -> Option<bool> {
    let name = Desktop::with_input().ok()?.name();
    (!name.is_empty()).then_some(name != "Default")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::win::capture::{Capture, Screen};
    use windows::core::w;
    use windows::Win32::System::StationsAndDesktops::CreateDesktopW;

    /// A thread that already captures can move to another desktop. Needs a
    /// screen, so it is not part of the normal tests:
    /// `cargo test -p nexus-screen --example screen_probe -- --ignored`.
    /// The other desktop is empty, never shown and goes away by itself.
    #[test]
    #[ignore]
    fn a_capturing_thread_can_change_desktop() {
        let screen = Screen::main().unwrap();
        let mut capture = Capture::new(&screen);
        capture
            .first_picture(std::time::Duration::from_secs(5))
            .unwrap();
        unsafe {
            let other = CreateDesktopW(
                w!("ArcadiaNexusScreenProbeTest"),
                None,
                None,
                DESKTOP_CONTROL_FLAGS(0),
                GENERIC_ALL.0,
                None,
            )
            .unwrap();
            SetThreadDesktop(other).unwrap();
            // And back, the way the probe does it.
            let mut follower = Follower::default();
            assert!(follower.follow().unwrap());
            assert_eq!(follower.name(), Some("Default"));
            CloseDesktop(other).unwrap();
        }
    }
}
