//! The tray icon (Windows): a click opens the window; the menu has "Open",
//! a status line and "Close the window" (the service keeps the network
//! running). Events go to the window through `on_event`, which also wakes
//! it up (it may be hidden).

use tray_icon::menu::{Menu, MenuEvent, MenuItem, PredefinedMenuItem};
use tray_icon::{
    Icon as TrayImage, MouseButton, MouseButtonState, TrayIcon, TrayIconBuilder, TrayIconEvent,
};

use crate::i18n::Texts;
use crate::icons::{self, Icon};

/// What the tray asks the window to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrayAction {
    Open,
    Quit,
}

/// The icon and the menu items whose text changes.
pub struct Tray {
    icon: TrayIcon,
    open: MenuItem,
    status: MenuItem,
    quit: MenuItem,
}

/// The tray image: the app mark in `rgb`, 32 px.
fn image(rgb: (u8, u8, u8)) -> Result<TrayImage, String> {
    let size = 32;
    TrayImage::from_rgba(icons::rgba(Icon::Nexus, size, rgb, 1.4), size, size)
        .map_err(|e| e.to_string())
}

impl Tray {
    /// Creates the icon. Must run on the thread with the event loop.
    pub fn new(
        t: &Texts,
        status_line: &str,
        rgb: (u8, u8, u8),
        on_event: impl Fn(TrayAction) + Send + Sync + 'static,
    ) -> Result<Tray, String> {
        let open = MenuItem::new(t.t("tray.open"), true, None);
        let status = MenuItem::new(status_line, false, None);
        let quit = MenuItem::new(t.t("tray.quit"), true, None);
        let menu = Menu::new();
        menu.append_items(&[
            &open,
            &PredefinedMenuItem::separator(),
            &status,
            &PredefinedMenuItem::separator(),
            &quit,
        ])
        .map_err(|e| e.to_string())?;
        let icon = TrayIconBuilder::new()
            .with_menu(Box::new(menu))
            .with_tooltip(t.tf("tray.tooltip", &[("status", status_line)]))
            .with_icon(image(rgb)?)
            .build()
            .map_err(|e| e.to_string())?;

        let on_event = std::sync::Arc::new(on_event);
        let (open_id, quit_id) = (open.id().clone(), quit.id().clone());
        let menu_event = on_event.clone();
        MenuEvent::set_event_handler(Some(std::sync::Arc::new(move |e: MenuEvent| {
            if e.id == open_id {
                menu_event(TrayAction::Open);
            } else if e.id == quit_id {
                menu_event(TrayAction::Quit);
            }
        })));
        TrayIconEvent::set_event_handler(Some(move |e: TrayIconEvent| match e {
            TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            }
            | TrayIconEvent::DoubleClick {
                button: MouseButton::Left,
                ..
            } => on_event(TrayAction::Open),
            _ => {}
        }));
        Ok(Tray {
            icon,
            open,
            status,
            quit,
        })
    }

    /// New texts (language change) and status line.
    pub fn update(&self, t: &Texts, status_line: &str) {
        if self.status.text() != status_line {
            self.status.set_text(status_line);
            let _ = self
                .icon
                .set_tooltip(Some(t.tf("tray.tooltip", &[("status", status_line)])));
        }
        let open = t.t("tray.open");
        if self.open.text() != open {
            self.open.set_text(open);
            self.quit.set_text(t.t("tray.quit"));
            let _ = self
                .icon
                .set_tooltip(Some(t.tf("tray.tooltip", &[("status", status_line)])));
        }
    }

    /// Recolours the icon for a theme.
    pub fn set_colour(&self, rgb: (u8, u8, u8)) {
        if let Ok(img) = image(rgb) {
            let _ = self.icon.set_icon(Some(img));
        }
    }
}
