//! Small Win32 pieces of the window: one window per user session, and
//! closing the console window Explorer opens for a console program.

use windows_sys::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, HANDLE};
use windows_sys::Win32::System::Console::{FreeConsole, GetConsoleProcessList};
use windows_sys::Win32::System::Threading::{
    CreateEventW, CreateMutexW, OpenEventW, SetEvent, WaitForSingleObject, EVENT_MODIFY_STATE,
    INFINITE,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{AllowSetForegroundWindow, ASFW_ANY};

const MUTEX_NAME: &str = "Local\\ArcadiaNexusWindow";
const SHOW_EVENT_NAME: &str = "Local\\ArcadiaNexusShowWindow";

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(std::iter::once(0)).collect()
}

/// When this process is the only one on its console (started by a double
/// click, not from a terminal), let the console window go away.
pub fn detach_own_console() {
    let mut ids = [0u32; 4];
    // SAFETY: the buffer and its length match.
    let count = unsafe { GetConsoleProcessList(ids.as_mut_ptr(), ids.len() as u32) };
    if count == 1 {
        // SAFETY: no arguments; detaching from our own console is harmless.
        unsafe { FreeConsole() };
    }
}

/// Held while this process owns the window; other starts signal it.
pub struct SingleInstance {
    mutex: HANDLE,
    event: HANDLE,
}

// The handles are plain kernel handles, usable from any thread.
unsafe impl Send for SingleInstance {}

impl SingleInstance {
    /// `None` when another window is already running in this session.
    pub fn acquire() -> Option<SingleInstance> {
        let name = wide(MUTEX_NAME);
        // SAFETY: valid null-terminated name, default security.
        let mutex = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
        // SAFETY: reads the calling thread's last error.
        let existed = unsafe { GetLastError() } == ERROR_ALREADY_EXISTS;
        if mutex.is_null() || existed {
            if !mutex.is_null() {
                // SAFETY: the handle was just opened by us.
                unsafe { CloseHandle(mutex) };
            }
            return None;
        }
        let event_name = wide(SHOW_EVENT_NAME);
        // SAFETY: auto-reset event, not signalled, valid name.
        let event = unsafe { CreateEventW(std::ptr::null(), 0, 0, event_name.as_ptr()) };
        Some(SingleInstance { mutex, event })
    }

    /// Asks the running window to come to the front.
    pub fn show_existing() {
        let name = wide(SHOW_EVENT_NAME);
        // SAFETY: valid name; the handle is closed below.
        unsafe {
            let event = OpenEventW(EVENT_MODIFY_STATE, 0, name.as_ptr());
            if !event.is_null() {
                AllowSetForegroundWindow(ASFW_ANY);
                SetEvent(event);
                CloseHandle(event);
            }
        }
    }

    /// Calls `show` (on a background thread) every time another start asks
    /// for the window. Keeps the instance for the life of the process.
    pub fn listen(self, show: Box<dyn Fn() + Send + 'static>) {
        if self.event.is_null() {
            return;
        }
        std::thread::spawn(move || {
            let instance = self;
            loop {
                // SAFETY: the event handle stays open while `instance` lives.
                let r = unsafe { WaitForSingleObject(instance.event, INFINITE) };
                if r != 0 {
                    return;
                }
                show();
            }
        });
    }
}

impl Drop for SingleInstance {
    fn drop(&mut self) {
        // SAFETY: both handles were opened by `acquire`.
        unsafe {
            if !self.event.is_null() {
                CloseHandle(self.event);
            }
            CloseHandle(self.mutex);
        }
    }
}
