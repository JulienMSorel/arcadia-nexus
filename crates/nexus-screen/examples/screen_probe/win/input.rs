//! Mouse and keyboard. Every action first asks `allowed`, so nothing is
//! sent once the screen is no longer the one the step is about.

use std::time::Duration;

use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::UI::Input::KeyboardAndMouse::{
    MapVirtualKeyW, SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
    KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC, MOUSEEVENTF_ABSOLUTE, MOUSEEVENTF_LEFTDOWN,
    MOUSEEVENTF_LEFTUP, MOUSEEVENTF_MOVE, MOUSEEVENTF_VIRTUALDESK, MOUSEINPUT, MOUSE_EVENT_FLAGS,
    VIRTUAL_KEY,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GetCursorPos, GetForegroundWindow, GetSystemMetrics, WindowFromPoint, SM_CXVIRTUALSCREEN,
    SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
};

use crate::keys::{absolute, Key};

#[derive(Debug, PartialEq, Eq)]
pub enum Refused {
    /// `allowed` said no: nothing was sent.
    NotAllowed,
    /// Windows did not take it; its error number.
    ByWindows(u32),
}

fn send(allowed: &dyn Fn() -> bool, inputs: &[INPUT]) -> Result<(), Refused> {
    if !allowed() {
        return Err(Refused::NotAllowed);
    }
    let sent = unsafe { SendInput(inputs, size_of::<INPUT>() as i32) };
    if sent as usize == inputs.len() {
        Ok(())
    } else {
        let error = windows::core::Error::from_thread();
        Err(Refused::ByWindows(error.code().0 as u32))
    }
}

/// Presses and releases a key in one go, so it can never stay down.
pub fn press(allowed: &dyn Fn() -> bool, key: Key) -> Result<(), Refused> {
    let scan = unsafe { MapVirtualKeyW(key.code().into(), MAPVK_VK_TO_VSC) } as u16;
    let stroke = |flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(key.code()),
                wScan: scan,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    };
    send(
        allowed,
        &[stroke(Default::default()), stroke(KEYEVENTF_KEYUP)],
    )
}

fn mouse(dx: i32, dy: i32, flags: MOUSE_EVENT_FLAGS) -> INPUT {
    INPUT {
        r#type: INPUT_MOUSE,
        Anonymous: INPUT_0 {
            mi: MOUSEINPUT {
                dx,
                dy,
                mouseData: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: 0,
            },
        },
    }
}

/// Moves the mouse to a pixel and says whether it got there.
pub fn move_to(allowed: &dyn Fn() -> bool, x: i32, y: i32) -> Result<bool, Refused> {
    let metric = |i| unsafe { GetSystemMetrics(i) };
    let dx = absolute(x, metric(SM_XVIRTUALSCREEN), metric(SM_CXVIRTUALSCREEN));
    let dy = absolute(y, metric(SM_YVIRTUALSCREEN), metric(SM_CYVIRTUALSCREEN));
    let flags = MOUSEEVENTF_MOVE | MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK;
    send(allowed, &[mouse(dx, dy, flags)])?;
    std::thread::sleep(Duration::from_millis(120));
    Ok(cursor().is_some_and(|p| (p.x - x).abs() <= 1 && (p.y - y).abs() <= 1))
}

pub fn click(allowed: &dyn Fn() -> bool) -> Result<(), Refused> {
    send(
        allowed,
        &[
            mouse(0, 0, MOUSEEVENTF_LEFTDOWN),
            mouse(0, 0, MOUSEEVENTF_LEFTUP),
        ],
    )
}

pub fn cursor() -> Option<POINT> {
    let mut point = POINT::default();
    unsafe { GetCursorPos(&mut point).ok()? };
    Some(point)
}

/// Whether the mouse is over this very window.
pub fn cursor_over(window: HWND) -> bool {
    cursor().is_some_and(|p| unsafe { WindowFromPoint(p) } == window)
}

/// Whether the keyboard goes to this very window.
pub fn keyboard_on(window: HWND) -> bool {
    unsafe { GetForegroundWindow() == window }
}
