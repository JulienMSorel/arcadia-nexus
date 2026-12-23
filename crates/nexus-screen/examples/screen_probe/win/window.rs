//! The probe's own small window: the only thing it clicks and types into
//! on the normal desktop. Its bars move all the time, so there is always
//! something new to capture.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
use std::sync::mpsc;
use std::thread::JoinHandle;
use std::time::Duration;

use windows::core::{w, Result};
use windows::Win32::Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows::Win32::Graphics::Dwm::DwmFlush;
use windows::Win32::Graphics::Gdi::{
    BeginPaint, CreateSolidBrush, DeleteObject, EndPaint, FillRect, InvalidateRect, PAINTSTRUCT,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Input::KeyboardAndMouse::SetFocus;
use windows::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW, GetClientRect, PeekMessageW,
    RegisterClassW, TranslateMessage, MSG, PM_REMOVE, WM_CHAR, WM_CLOSE, WM_ERASEBKGND,
    WM_LBUTTONDOWN, WM_PAINT, WNDCLASSW, WS_CAPTION, WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_POPUP,
    WS_VISIBLE,
};

static CLICKS: AtomicU32 = AtomicU32::new(0);
static ONES: AtomicU32 = AtomicU32::new(0);
static TICK: AtomicU32 = AtomicU32::new(0);
static CLOSE: AtomicBool = AtomicBool::new(false);

pub const AREA: RECT = RECT {
    left: 60,
    top: 60,
    right: 60 + 480,
    bottom: 60 + 300,
};

pub struct Window {
    pub handle: isize,
    thread: Option<JoinHandle<()>>,
}

impl Window {
    /// Opens the window on a thread of its own.
    pub fn open() -> Option<Window> {
        CLICKS.store(0, SeqCst);
        ONES.store(0, SeqCst);
        CLOSE.store(false, SeqCst);
        let (tell, told) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            let window = unsafe { create() };
            let _ = tell.send(window.as_ref().map_or(0, |w| w.0 as isize));
            if let Ok(window) = window {
                unsafe { live(window) };
            }
        });
        let handle = told.recv_timeout(Duration::from_secs(5)).unwrap_or(0);
        (handle != 0).then_some(Window {
            handle,
            thread: Some(thread),
        })
    }

    /// Clicks received.
    pub fn clicks(&self) -> u32 {
        CLICKS.load(SeqCst)
    }

    /// How many times "1" was typed into it.
    pub fn ones(&self) -> u32 {
        ONES.load(SeqCst)
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        CLOSE.store(true, SeqCst);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

unsafe fn create() -> Result<HWND> {
    let module = GetModuleHandleW(None)?.into();
    let class = WNDCLASSW {
        lpfnWndProc: Some(procedure),
        hInstance: module,
        lpszClassName: w!("ArcadiaNexusScreenProbe"),
        ..Default::default()
    };
    // Fails the second time, when the class is already there: fine.
    RegisterClassW(&class);
    CreateWindowExW(
        WS_EX_TOPMOST | WS_EX_TOOLWINDOW,
        class.lpszClassName,
        w!("Arcadia Nexus: screen probe"),
        WS_POPUP | WS_CAPTION | WS_VISIBLE,
        AREA.left,
        AREA.top,
        AREA.right - AREA.left,
        AREA.bottom - AREA.top,
        None,
        None,
        Some(module),
        None,
    )
}

unsafe fn live(window: HWND) {
    while !CLOSE.load(SeqCst) {
        let mut message = MSG::default();
        while PeekMessageW(&mut message, None, 0, 0, PM_REMOVE).as_bool() {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
        TICK.fetch_add(1, SeqCst);
        let _ = InvalidateRect(Some(window), None, false);
        // Waits for the next picture of the screen.
        if DwmFlush().is_err() {
            std::thread::sleep(Duration::from_millis(15));
        }
    }
    let _ = DestroyWindow(window);
}

unsafe extern "system" fn procedure(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_LBUTTONDOWN => {
            CLICKS.fetch_add(1, SeqCst);
            let _ = SetFocus(Some(window));
        }
        WM_CHAR if wparam.0 == '1' as usize => {
            ONES.fetch_add(1, SeqCst);
        }
        // Closed only by the probe.
        WM_CLOSE => {}
        WM_ERASEBKGND => return LRESULT(1),
        WM_PAINT => paint(window),
        _ => return DefWindowProcW(window, message, wparam, lparam),
    }
    LRESULT(0)
}

unsafe fn paint(window: HWND) {
    let mut ps = PAINTSTRUCT::default();
    let dc = BeginPaint(window, &mut ps);
    let mut area = RECT::default();
    let _ = GetClientRect(window, &mut area);
    let tick = TICK.load(SeqCst) as i32;
    // Gold bars on dark that move to the right.
    let bar = 40;
    let mut x = area.left - bar * 2 + (tick * 4) % (bar * 2);
    let mut gold = false;
    while x < area.right {
        let brush = CreateSolidBrush(COLORREF(if gold { 0x37AFD4 } else { 0x1E1A16 }));
        let part = RECT {
            left: x,
            right: x + bar,
            ..area
        };
        FillRect(dc, &part, brush);
        let _ = DeleteObject(brush.into());
        x += bar;
        gold = !gold;
    }
    let _ = EndPaint(window, &ps);
}
