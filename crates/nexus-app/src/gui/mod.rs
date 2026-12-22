//! The window (eframe/egui): title bar, navigation with the status band,
//! the devices list with its detail panel, Minecraft and Invites (owner
//! devices only, [`minecraft`], [`invites`]), Files (owner devices only,
//! [`files`], [`explorer`]), Settings, and "coming in
//! phase N" panels for the rest. A guest's device shows only the simple
//! Minecraft view ([`guest`], P2-06).
//! It reads `status.json` every two seconds and never writes the agent's
//! files; theme and language go to the user's own settings file
//! ([`crate::store::Prefs`]). The Invites screen talks to the coordinator
//! from a background thread ([`crate::invite_worker`]).
//!
//! Closing the window hides it; the tray icon brings it back or closes it
//! for good (the service keeps the network running either way).

mod explorer;
mod files;
mod guest;
mod invites;
pub mod join;
mod minecraft;
mod paint;
mod screens;
mod uninstall;

use std::net::Ipv4Addr;
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};

use eframe::egui::{self, IconData, ViewportBuilder, ViewportCommand};
use nexus_core::config::Config;

use crate::fonts;
use crate::i18n::{self, Lang, Texts};
use crate::icons::{self, Icon};
use crate::status::StatusFile;
use crate::store::{unix_now, DataDir, Prefs};
use crate::theme::{layout, Theme, ThemeId};
use crate::view;

/// How often the window reads `status.json` again.
const STATUS_EVERY: Duration = Duration::from_secs(2);

/// A function that calls its argument whenever another start of the app
/// asks for the window (see `platform::SingleInstance`).
pub type ShowSignal = Box<dyn FnOnce(Box<dyn Fn() + Send + 'static>)>;

pub struct Options {
    pub data: DataDir,
    pub prefs: Prefs,
    pub config: Config,
    pub lang_flag: Option<Lang>,
    pub lang_var: Option<String>,
    pub locale: Option<String>,
    pub show_signal: Option<ShowSignal>,
}

/// The screens of the left navigation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    Devices,
    Minecraft,
    Files,
    Remote,
    Invites,
    Settings,
}

impl Screen {
    pub const ALL: [Screen; 6] = [
        Screen::Devices,
        Screen::Minecraft,
        Screen::Files,
        Screen::Remote,
        Screen::Invites,
        Screen::Settings,
    ];

    pub fn label_key(self) -> &'static str {
        match self {
            Screen::Devices => "nav.devices",
            Screen::Minecraft => "nav.minecraft",
            Screen::Files => "nav.files",
            Screen::Remote => "nav.screen",
            Screen::Invites => "nav.invites",
            Screen::Settings => "nav.settings",
        }
    }

    pub fn icon(self) -> Icon {
        match self {
            Screen::Devices => Icon::Monitor,
            Screen::Minecraft => Icon::Minecraft,
            Screen::Files => Icon::Folder,
            Screen::Remote => Icon::Screen,
            Screen::Invites => Icon::UserPlus,
            Screen::Settings => Icon::Gear,
        }
    }

    /// The phase that brings a screen that is not built yet, and the i18n
    /// key of what it will do.
    pub fn coming(self) -> Option<(u8, &'static str)> {
        match self {
            Screen::Remote => Some((4, "app.coming_soon.screen")),
            Screen::Devices
            | Screen::Minecraft
            | Screen::Files
            | Screen::Invites
            | Screen::Settings => None,
        }
    }
}

/// Messages from other threads (tray, second start).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Wake {
    Show,
    Quit,
}

/// The window's state.
pub struct App {
    data: DataDir,
    prefs: Prefs,
    config: Config,
    lang_flag: Option<Lang>,
    lang_var: Option<String>,
    locale: Option<String>,

    theme: Theme,
    texts: Texts,
    screen: Screen,
    selected: Option<Ipv4Addr>,
    status: Option<StatusFile>,
    status_read: Option<Instant>,
    /// When the window was last unhidden (to bring it to the front).
    toast: Option<(String, Instant)>,
    save_error: Option<String>,
    wake: Receiver<Wake>,
    #[cfg(windows)]
    tray: Option<crate::tray::Tray>,
    tray_line: String,
    /// "Uninstall" in Settings (P2-05).
    uninstall: uninstall::Uninstall,
    invites: invites::Invites,
    /// The Files screen (P3-03).
    files: files::Files,
    /// Its explorer, with the transfers (P3-04). They live as long as the
    /// app: neither another screen nor hiding the window stops them.
    explorer: explorer::State,
    /// The Minecraft screens' server status (P2-06).
    minecraft: minecraft::Minecraft,
    /// The guest's simple view: Settings open, the leave confirmation.
    guest: guest::Guest,
    /// False while the window is hidden in the tray.
    shown: bool,
}

pub fn app_icon(theme: &Theme) -> IconData {
    let size = 64;
    let a = theme.accent;
    IconData {
        rgba: icons::rgba(Icon::Nexus, size, (a.r(), a.g(), a.b()), 1.1),
        width: size,
        height: size,
    }
}

/// Opens the window; returns when it is closed for good.
pub fn run(mut options: Options) -> Result<(), String> {
    let theme = ThemeId::from_config(&options.config.theme).theme();
    // A guest's device opens at the size of its simple view (P2-06).
    let guest = options
        .data
        .load_status()
        .ok()
        .flatten()
        .and_then(|s| s.this_device.and_then(|d| d.role))
        .is_some_and(|role| crate::minecraft_view::guest_view_only(Some(&role), None));
    let (size, min) = if guest {
        ([layout::GUEST_W, layout::GUEST_H], [760.0, 520.0])
    } else {
        ([layout::WINDOW_W, layout::WINDOW_H], [940.0, 600.0])
    };
    let viewport = ViewportBuilder::default()
        .with_title("Arcadia Nexus")
        .with_app_id("ArcadiaNexus")
        .with_inner_size(size)
        .with_min_inner_size(min)
        .with_decorations(false)
        .with_icon(app_icon(&theme));
    let native = eframe::NativeOptions {
        viewport,
        renderer: eframe::Renderer::Glow,
        centered: true,
        ..eframe::NativeOptions::default()
    };
    let show_signal = options.show_signal.take();
    eframe::run_native(
        "Arcadia Nexus",
        native,
        Box::new(move |cc| {
            let (tx, rx) = channel();
            if let Some(listen) = show_signal {
                let tx = tx.clone();
                let ctx = cc.egui_ctx.clone();
                listen(Box::new(move || {
                    let _ = tx.send(Wake::Show);
                    ctx.request_repaint();
                }));
            }
            Ok(Box::new(App::new(&cc.egui_ctx, options, tx, rx)))
        }),
    )
    .map_err(|e| e.to_string())
}

impl App {
    fn new(ctx: &egui::Context, options: Options, tx: Sender<Wake>, rx: Receiver<Wake>) -> App {
        let lang = i18n::pick_with_config(
            options.lang_flag,
            options.lang_var.as_deref(),
            &options.config.language,
            options.locale.as_deref(),
        );
        let theme = ThemeId::from_config(&options.config.theme).theme();
        let invites = invites::Invites::new(options.data.clone(), ctx.clone());
        let minecraft = minecraft::Minecraft::new(ctx.clone());
        let files = files::Files::new(&options.data, ctx.clone());
        let explorer = {
            let ctx = ctx.clone();
            explorer::State::new(std::sync::Arc::new(move || ctx.request_repaint()))
        };
        let mut app = App {
            data: options.data,
            prefs: options.prefs,
            config: options.config,
            lang_flag: options.lang_flag,
            lang_var: options.lang_var,
            locale: options.locale,
            theme,
            texts: Texts::new(lang),
            screen: Screen::Devices,
            selected: None,
            status: None,
            status_read: None,
            toast: None,
            save_error: None,
            wake: rx,
            #[cfg(windows)]
            tray: None,
            tray_line: String::new(),
            uninstall: uninstall::Uninstall::new(),
            invites,
            files,
            explorer,
            minecraft,
            guest: guest::Guest::default(),
            shown: true,
        };
        app.apply_theme(ctx);
        app.read_status();
        app.tray_line = view::tray_status(&app.texts, app.status.as_ref(), unix_now());
        #[cfg(windows)]
        {
            let ctx = ctx.clone();
            let a = theme.accent;
            app.tray = crate::tray::Tray::new(
                &app.texts,
                &app.tray_line,
                (a.r(), a.g(), a.b()),
                move |action| {
                    let _ = tx.send(match action {
                        crate::tray::TrayAction::Open => Wake::Show,
                        crate::tray::TrayAction::Quit => Wake::Quit,
                    });
                    ctx.request_repaint();
                },
            )
            .ok();
        }
        #[cfg(not(windows))]
        drop(tx);
        app
    }

    fn apply_theme(&self, ctx: &egui::Context) {
        let (defs, _missing) = fonts::for_theme(&self.theme);
        ctx.set_fonts(defs);
        let theme = self.theme;
        ctx.set_theme(if theme.dark {
            egui::Theme::Dark
        } else {
            egui::Theme::Light
        });
        ctx.all_styles_mut(|style| screens::style(style, &theme));
    }

    fn read_status(&mut self) {
        // Half written or unreadable: keep what we had, retry soon.
        if let Ok(status) = self.data.load_status() {
            self.status = status;
        }
        self.status_read = Some(Instant::now());
    }

    fn set_theme(&mut self, ctx: &egui::Context, id: ThemeId) {
        self.theme = id.theme();
        self.config.theme = id.id().to_string();
        self.apply_theme(ctx);
        let a = self.theme.accent;
        ctx.send_viewport_cmd(ViewportCommand::Icon(Some(app_icon(&self.theme).into())));
        #[cfg(windows)]
        if let Some(tray) = &self.tray {
            tray.set_colour((a.r(), a.g(), a.b()));
        }
        #[cfg(not(windows))]
        let _ = a;
        self.save_prefs();
    }

    /// `None` follows Windows.
    fn set_language(&mut self, lang: Option<Lang>) {
        self.config.language = lang.map(|l| l.code().to_string()).unwrap_or_default();
        let chosen = i18n::pick_with_config(
            self.lang_flag,
            self.lang_var.as_deref(),
            &self.config.language,
            self.locale.as_deref(),
        );
        self.texts = Texts::new(chosen);
        self.save_prefs();
    }

    fn save_prefs(&mut self) {
        self.save_error = self.prefs.save(&self.config).err().map(|e| {
            self.texts.tf(
                "settings.save_failed",
                &[
                    ("path", &e.path.display().to_string()),
                    ("detail", &e.detail),
                ],
            )
        });
    }

    fn hide(&mut self, ctx: &egui::Context) {
        self.shown = false;
        ctx.send_viewport_cmd(ViewportCommand::Visible(false));
    }

    fn show(&mut self, ctx: &egui::Context) {
        self.shown = true;
        ctx.send_viewport_cmd(ViewportCommand::Visible(true));
        ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
        ctx.send_viewport_cmd(ViewportCommand::Focus);
    }

    /// The next step of closing the app ([`explorer::quit`]).
    fn quit(&mut self, ctx: &egui::Context, next: explorer::quit::Next) {
        use explorer::quit::Next;
        match next {
            Next::Stay => {}
            Next::Show => self.show(ctx),
            Next::Hide => {
                // The window and the tray icon leave at once; the process
                // follows when the transfers have ended.
                #[cfg(windows)]
                drop(self.tray.take());
                self.hide(ctx);
            }
            Next::Exit => std::process::exit(0),
        }
        explorer::quit::repaint(&self.explorer, ctx);
    }
}

impl eframe::App for App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        while let Ok(wake) = self.wake.try_recv() {
            match wake {
                // Not while it is closing for good.
                Wake::Show if self.explorer.quit.is_ending() => {}
                Wake::Show => self.show(ctx),
                Wake::Quit => {
                    let next = explorer::quit::ask(&mut self.explorer);
                    self.quit(ctx, next);
                }
            }
        }
        if ctx.input(|i| i.viewport().close_requested()) {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.hide(ctx);
        }
        if self.uninstall.poll(ctx, &self.texts) {
            // Uninstalled: exit, so the exe can be deleted.
            let next = explorer::quit::end(&mut self.explorer);
            self.quit(ctx, next);
        }
        if self.status_read.is_none_or(|t| t.elapsed() >= STATUS_EVERY) {
            self.read_status();
            self.tray_line = view::tray_status(&self.texts, self.status.as_ref(), unix_now());
        }
        invites::tick(self);
        files::tick(self);
        let minimized = ctx.input(|i| i.viewport().minimized.unwrap_or(false));
        explorer::tick(self, self.shown && !minimized);
        let next = explorer::quit::poll(&mut self.explorer);
        self.quit(ctx, next);
        minecraft::tick(self, self.shown && !minimized);
        #[cfg(windows)]
        if let Some(tray) = &self.tray {
            tray.update(&self.texts, &self.tray_line);
        }
        // Relative times move and the file changes: look again soon, also
        // while hidden (for the tray line).
        ctx.request_repaint_after(Duration::from_secs(1));
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        screens::window(self, ui);
        let cx = explorer::Cx {
            theme: self.theme,
            t: &self.texts,
            now: unix_now(),
        };
        let next = explorer::quit::show(&mut self.explorer, &cx, ui);
        self.quit(&ui.ctx().clone(), next);
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        paint::c(self.theme.bg).to_normalized_gamma_f32()
    }
}

/// Small helpers the screens use on the app state.
impl App {
    fn now(&self) -> u64 {
        unix_now()
    }

    /// The language in use (for the elevated steps' texts).
    fn lang(&self) -> Lang {
        i18n::pick_with_config(
            self.lang_flag,
            self.lang_var.as_deref(),
            &self.config.language,
            self.locale.as_deref(),
        )
    }

    fn t(&self, key: &str) -> String {
        self.texts.t(key)
    }

    fn toast(&mut self, text: String) {
        self.toast = Some((text, Instant::now()));
    }
}
