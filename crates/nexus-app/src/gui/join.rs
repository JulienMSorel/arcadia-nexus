//! The "Join a network" window (mockup `Unirme.dc.html`, 560 x 660, P2-05):
//! what a friend sees when the downloaded `ArcadiaNexus.exe` starts on a PC
//! without a device. The code field is checked as it is typed
//! ([`install::code_state`]); "Join and install" asks Windows once for
//! administrator rights and shows the elevated step's progress, or why it
//! failed, with "Try again". The same window offers to install again
//! (joined, nothing installed) or to update an older installed copy.
//!
//! The code lives only in the text field and, for a moment, in the
//! handover file (see [`install`]); it is never shown elsewhere, printed
//! or logged.

use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};

use eframe::egui::{
    self, text::LayoutJob, Align, Color32, CornerRadius, CursorIcon, FontId, Margin, Pos2, Rect,
    Response, Sense, Shape, Stroke, StrokeKind, TextFormat, Ui, Vec2, ViewportBuilder,
    ViewportCommand,
};

use super::paint::{self, c};
use crate::i18n::{Lang, Texts};
use crate::icons::Icon;
use crate::install::{
    self, exec, CodeState, Elevated, FailKind, Failure, Handover, Internal, Stage,
};
use crate::theme::{size, Theme, ThemeId};
use crate::view::Dot;

pub const WINDOW_W: f32 = 560.0;
pub const WINDOW_H: f32 = 660.0;
/// Mockup: 28 px top and bottom, 36 px sides, 18 px between blocks.
const PAD_Y: f32 = 28.0;
const PAD_X: f32 = 36.0;
const GAP: f32 = 18.0;
const FIELD_H: f32 = 44.0;
const BUTTON_H: f32 = 44.0;

/// What the window is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    /// Paste a code, name this PC, install.
    Join,
    /// Joined already, nothing installed (an uninstall kept the data).
    Reinstall,
    /// An older copy is installed.
    Update { installed: String },
}

pub struct Options {
    pub mode: Mode,
    pub lang: Lang,
    pub theme: ThemeId,
    pub computer_name: Option<String>,
}

/// Where the window is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    /// The form, with the last failure if any.
    Form { failure: Option<Failure> },
    /// The elevated step runs.
    Working(Stage),
    /// Installed: the app starts and this window closes.
    Done,
}

/// Whether the primary button may be pressed.
pub fn can_submit(mode: &Mode, phase: &Phase, code: &CodeState, name: &str) -> bool {
    if !matches!(phase, Phase::Form { .. }) {
        return false;
    }
    match mode {
        Mode::Join => matches!(code, CodeState::Valid { .. }) && install::name_ok(name),
        Mode::Reinstall | Mode::Update { .. } => true,
    }
}

/// The two button labels (secondary, primary).
pub fn button_keys(mode: &Mode, phase: &Phase) -> (&'static str, &'static str) {
    let failed = matches!(phase, Phase::Form { failure: Some(f) } if f.kind.retry_helps());
    let primary = match mode {
        Mode::Join if failed => "join.retry",
        Mode::Join => "join.install",
        Mode::Reinstall => "join.reinstall.install",
        Mode::Update { .. } => "join.update.install",
    };
    let secondary = match mode {
        Mode::Join => "join.cancel",
        Mode::Reinstall => "join.reinstall.later",
        Mode::Update { .. } => "join.update.open",
    };
    (secondary, primary)
}

/// The line under the code field: a dot colour and its text.
pub fn code_line(t: &Texts, state: &CodeState) -> Option<(Dot, String)> {
    match state {
        CodeState::Empty => None,
        CodeState::Valid { host } => Some((Dot::Ok, t.tf("join.code.valid", &[("host", host)]))),
        CodeState::Invalid(problem) => Some((Dot::Warn, t.t(problem.key()))),
    }
}

/// The line under the name field.
pub fn name_line(t: &Texts, name: &str) -> (bool, String) {
    if install::name_ok(name) {
        (true, t.t("join.name.hint"))
    } else {
        (false, t.t("join.name.invalid"))
    }
}

/// The failure's sentence (with its detail where the text has room).
pub fn failure_text(t: &Texts, f: &Failure) -> String {
    t.tf(f.kind.key(), &[("detail", &f.detail)])
}

/// Opens the window; returns when it is closed.
pub fn run(options: Options) -> Result<(), String> {
    let theme = options.theme.theme();
    let viewport = ViewportBuilder::default()
        .with_title("Arcadia Nexus")
        .with_app_id("ArcadiaNexusJoin")
        .with_inner_size([WINDOW_W, WINDOW_H])
        .with_resizable(false)
        .with_decorations(false)
        .with_icon(super::app_icon(&theme));
    let native = eframe::NativeOptions {
        viewport,
        renderer: eframe::Renderer::Glow,
        centered: true,
        ..eframe::NativeOptions::default()
    };
    eframe::run_native(
        "Arcadia Nexus",
        native,
        Box::new(move |cc| Ok(Box::new(JoinApp::new(&cc.egui_ctx, options)))),
    )
    .map_err(|e| e.to_string())
}

struct Running {
    internal: Internal,
    ended: Receiver<Elevated>,
}

struct JoinApp {
    theme: Theme,
    texts: Texts,
    lang: Lang,
    mode: Mode,
    code: String,
    name: String,
    phase: Phase,
    running: Option<Running>,
    close_at: Option<Instant>,
}

impl JoinApp {
    fn new(ctx: &egui::Context, options: Options) -> JoinApp {
        let theme = options.theme.theme();
        let (defs, _missing) = crate::fonts::for_theme(&theme);
        ctx.set_fonts(defs);
        ctx.set_theme(if theme.dark {
            egui::Theme::Dark
        } else {
            egui::Theme::Light
        });
        ctx.all_styles_mut(|style| super::screens::style(style, &theme));
        JoinApp {
            theme,
            texts: Texts::new(options.lang),
            lang: options.lang,
            mode: options.mode,
            code: String::new(),
            name: install::default_name(options.computer_name.as_deref()),
            phase: Phase::Form { failure: None },
            running: None,
            close_at: None,
        }
    }

    fn t(&self, key: &str) -> String {
        self.texts.t(key)
    }

    /// "Join and install" / "Install" / "Update".
    fn start(&mut self, ctx: &egui::Context) {
        if !exec::wintun_available() {
            self.phase = Phase::Form {
                failure: Some(Failure {
                    kind: FailKind::NoWintun,
                    detail: String::new(),
                }),
            };
            return;
        }
        let handover = (self.mode == Mode::Join).then(|| Handover {
            code: self.code.clone(),
            name: self.name.trim().to_string(),
        });
        let internal = match exec::prepare_install(handover.as_ref(), self.lang) {
            Ok(i) => i,
            Err(detail) => {
                self.phase = Phase::Form {
                    failure: Some(Failure {
                        kind: FailKind::Other,
                        detail,
                    }),
                };
                return;
            }
        };
        let (tx, rx) = channel();
        let job = internal.clone();
        let ctx = ctx.clone();
        std::thread::spawn(move || {
            let _ = tx.send(exec::run_elevated(&job));
            ctx.request_repaint();
        });
        self.running = Some(Running {
            internal,
            ended: rx,
        });
        self.phase = Phase::Working(Stage::Starting);
    }

    /// Follows the elevated step through its result file.
    fn poll(&mut self) {
        let Some(running) = &self.running else {
            return;
        };
        let last = exec::read_progress(&running.internal);
        let Ok(ended) = running.ended.try_recv() else {
            if let Some(p) = last {
                self.phase = Phase::Working(p.stage);
            }
            return;
        };
        let running = self.running.take().expect("checked above");
        exec::finish(&running.internal);
        match install::outcome(&ended, last.as_ref()) {
            Ok(()) => {
                if let Some(paths) = exec::this_pc_paths() {
                    let _ = exec::launch(&paths.exe, &[]);
                }
                self.phase = Phase::Done;
                self.close_at = Some(Instant::now() + Duration::from_millis(1500));
            }
            Err(failure) => {
                self.phase = Phase::Form {
                    failure: Some(failure),
                }
            }
        }
    }

    /// "Cancel" / "Open without installing" / "Open the installed app".
    fn secondary(&mut self, ctx: &egui::Context) {
        match &self.mode {
            Mode::Join => {}
            Mode::Reinstall => {
                if let Ok(exe) = std::env::current_exe() {
                    let _ = exec::launch(&exe, &["window"]);
                }
            }
            Mode::Update { .. } => {
                if let Some(paths) = exec::this_pc_paths() {
                    let _ = exec::launch(&paths.exe, &[]);
                }
            }
        }
        ctx.send_viewport_cmd(ViewportCommand::Close);
    }
}

impl eframe::App for JoinApp {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        self.poll();
        let working = matches!(self.phase, Phase::Working(_));
        if ctx.input(|i| i.viewport().close_requested()) && working {
            // The elevated step is running: wait for its result.
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
        }
        if self.close_at.is_some_and(|at| Instant::now() >= at) {
            ctx.send_viewport_cmd(ViewportCommand::Close);
        }
        if working || self.close_at.is_some() {
            ctx.request_repaint_after(Duration::from_millis(250));
        }
    }

    fn ui(&mut self, ui: &mut Ui, _frame: &mut eframe::Frame) {
        window(self, ui);
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        c(self.theme.bg).to_normalized_gamma_f32()
    }
}

// ------------------------------------------------------------------ drawing

fn window(app: &mut JoinApp, ui: &mut Ui) {
    let theme = app.theme;
    let full = ui.ctx().content_rect();
    let painter = ui.painter().clone();
    painter.rect_filled(full, CornerRadius::ZERO, c(theme.bg));
    let bar = Rect::from_min_size(full.min, Vec2::new(full.width(), 36.0));
    title_bar(app, ui, bar);

    let content = Rect::from_min_max(
        Pos2::new(full.min.x + PAD_X, bar.max.y + PAD_Y),
        Pos2::new(full.max.x - PAD_X, full.max.y - PAD_Y),
    );
    let w = content.width();
    let cx = content.center().x;
    let mut y = content.min.y;

    // Header: the mark on its tint, the title, the subtitle.
    let tile = Rect::from_center_size(Pos2::new(cx, y + 28.0), Vec2::splat(56.0));
    painter.rect_filled(tile, CornerRadius::same(12), c(theme.tint()));
    paint::icon(
        &painter,
        Icon::Nexus,
        Rect::from_center_size(tile.center(), Vec2::splat(30.0)),
        c(theme.accent),
    );
    y = tile.max.y + 8.0 + 4.0;
    let title_key = match app.mode {
        Mode::Join => "join.title",
        Mode::Reinstall => "join.reinstall.title",
        Mode::Update { .. } => "join.update.title",
    };
    let title = paint::spaced(
        &painter,
        &app.t(title_key),
        paint::title(24.0),
        c(theme.text),
        theme.title_spacing_em,
    );
    let th = title.size().y;
    painter.galley(
        Pos2::new(cx - title.size().x / 2.0, y),
        title,
        c(theme.text),
    );
    y += th + 8.0;
    let subtitle = subtitle_job(app, w);
    let sub = painter.layout_job(subtitle);
    let sh = sub.size().y;
    painter.galley(Pos2::new(cx, y), sub, c(theme.text_muted));
    y += sh + GAP;

    let working = !matches!(app.phase, Phase::Form { .. });
    let code_state = install::code_state(&app.code);
    if app.mode == Mode::Join {
        y = code_field(app, ui, &code_state, content.min.x, y, w, working);
        y = name_field(app, ui, content.min.x, y, w, working);
    }

    // The note, or the progress, or what went wrong.
    let buttons_y = content.max.y - BUTTON_H;
    let card = Rect::from_min_max(
        Pos2::new(content.min.x, y),
        Pos2::new(content.max.x, buttons_y - GAP),
    );
    status_card(app, ui, card);

    // Buttons, right-aligned.
    let (secondary_key, primary_key) = button_keys(&app.mode, &app.phase);
    let primary_text = app.t(primary_key);
    let secondary_text = app.t(secondary_key);
    let pw = paint::button_width(ui, &primary_text, false) + 6.0;
    let sw = paint::button_width(ui, &secondary_text, false) + 4.0;
    let prect = Rect::from_min_size(
        Pos2::new(content.max.x - pw, buttons_y),
        Vec2::new(pw, BUTTON_H),
    );
    let srect = Rect::from_min_size(
        Pos2::new(prect.min.x - 10.0 - sw, buttons_y),
        Vec2::new(sw, BUTTON_H),
    );
    let ctx = ui.ctx().clone();
    if button(app, ui, srect, &secondary_text, false, !working).clicked() {
        app.secondary(&ctx);
    }
    let enabled = can_submit(&app.mode, &app.phase, &code_state, &app.name);
    if button(app, ui, prect, &primary_text, true, enabled).clicked() {
        app.start(&ctx);
    }

    painter.rect_stroke(
        full,
        CornerRadius::ZERO,
        Stroke::new(1.0, c(theme.border)),
        StrokeKind::Inside,
    );
}

fn title_bar(app: &mut JoinApp, ui: &mut Ui, bar: Rect) {
    let theme = app.theme;
    let painter = ui.painter().clone();
    painter.rect_filled(bar, CornerRadius::ZERO, c(theme.title_bar));
    paint::hline(
        &painter,
        bar.min.x,
        bar.max.x,
        bar.max.y - 1.0,
        c(theme.border),
    );
    let mark = Rect::from_center_size(
        Pos2::new(bar.min.x + 14.0 + 9.0, bar.center().y),
        Vec2::splat(18.0),
    );
    paint::icon(&painter, Icon::Nexus, mark, c(theme.accent));
    let name = painter.layout_no_wrap(
        app.t("app.title"),
        paint::strong(size::TITLE_BAR),
        c(theme.text),
    );
    paint::galley_mid(
        &painter,
        name,
        mark.max.x + 10.0,
        bar.center().y,
        c(theme.text),
    );

    let close = Rect::from_min_max(
        Pos2::new(bar.max.x - 46.0, bar.min.y),
        Pos2::new(bar.max.x, bar.max.y - 1.0),
    );
    let drag = Rect::from_min_max(bar.min, Pos2::new(close.min.x, bar.max.y));
    let response = ui.interact(
        drag,
        ui.scope_id().with("join-drag"),
        Sense::click_and_drag(),
    );
    if response.drag_started() {
        ui.ctx().send_viewport_cmd(ViewportCommand::StartDrag);
    }
    let r = ui
        .interact(close, ui.scope_id().with("join-close"), Sense::click())
        .on_hover_text(app.t("join.close"));
    let mut fg = c(theme.text_muted);
    if r.hovered() {
        painter.rect_filled(
            close,
            CornerRadius::ZERO,
            Color32::from_rgb(0xc4, 0x2b, 0x1c),
        );
        fg = Color32::WHITE;
    }
    let at = close.center();
    let d = 5.0;
    let stroke = Stroke::new(1.0, fg);
    painter.line_segment([at + Vec2::new(-d, -d), at + Vec2::new(d, d)], stroke);
    painter.line_segment([at + Vec2::new(-d, d), at + Vec2::new(d, -d)], stroke);
    if r.clicked() {
        ui.ctx().send_viewport_cmd(ViewportCommand::Close);
    }
}

/// "Paste the code you were sent. It starts with **nexus1:**", centred; or
/// the reinstall/update sentence.
fn subtitle_job(app: &JoinApp, width: f32) -> LayoutJob {
    let theme = &app.theme;
    let muted = TextFormat::simple(paint::body(size::BODY), c(theme.text_muted));
    let mut job = LayoutJob::default();
    match &app.mode {
        Mode::Join => {
            job.append(&app.t("join.subtitle"), 0.0, muted);
            job.append(
                nexus_core::invite::PREFIX,
                4.0,
                TextFormat::simple(paint::strong(size::BODY), c(theme.text)),
            );
        }
        Mode::Reinstall => job.append(&app.t("join.reinstall.body"), 0.0, muted),
        Mode::Update { installed } => job.append(
            &app.texts.tf(
                "join.update.body",
                &[("installed", installed), ("version", nexus_core::version())],
            ),
            0.0,
            muted,
        ),
    }
    job.wrap.max_width = width;
    job.halign = Align::Center;
    job
}

/// A 13 px semibold muted label; returns its bottom.
fn label(app: &JoinApp, ui: &Ui, text: &str, x: f32, y: f32, w: f32) -> f32 {
    let g = paint::line(
        ui.painter(),
        text,
        paint::strong(13.0),
        c(app.theme.text_muted),
        w,
    );
    let h = g.size().y;
    ui.painter()
        .galley(Pos2::new(x, y), g, c(app.theme.text_muted));
    y + h
}

/// The frame of a text field: the darkest fill, a 1 px border in `border`.
pub(super) fn field_frame(theme: &Theme, border: Color32, margin: Margin) -> egui::Frame {
    egui::Frame::NONE
        .fill(c(theme.title_bar))
        .stroke(Stroke::new(1.0, border))
        .corner_radius(paint::radius(theme))
        .inner_margin(margin)
}

pub(super) fn focus_ring(ui: &Ui, theme: &Theme, response: &Response) {
    if response.has_focus() {
        ui.painter().rect_stroke(
            response.rect.expand(2.0),
            paint::radius(theme),
            Stroke::new(2.0, c(theme.accent)),
            StrokeKind::Outside,
        );
    }
}

fn code_field(
    app: &mut JoinApp,
    ui: &mut Ui,
    state: &CodeState,
    x: f32,
    y: f32,
    w: f32,
    locked: bool,
) -> f32 {
    let theme = app.theme;
    let mut y = label(app, ui, &app.t("join.code.label"), x, y, w) + 6.0;
    let border = match state {
        CodeState::Empty => c(theme.border),
        CodeState::Valid { .. } => c(theme.ok),
        CodeState::Invalid(_) => c(theme.warn),
    };
    // Three rows of 13 px monospace at 1.5 line height, 12 px padding.
    let rect = Rect::from_min_size(Pos2::new(x, y), Vec2::new(w, 3.0 * 19.5 + 24.0));
    let edit = egui::TextEdit::multiline(&mut app.code)
        .id_salt("invite-code")
        .font(FontId::monospace(13.0))
        .frame(field_frame(&theme, border, Margin::symmetric(14, 12)))
        .desired_rows(3)
        .desired_width(w)
        .interactive(!locked);
    let response = ui.put(rect, edit);
    focus_ring(ui, &theme, &response);
    y = rect.max.y + 6.0;
    let line_h = 18.0;
    let mut bottom = y + line_h;
    if let Some((dot, text)) = code_line(&app.texts, state) {
        let colour = paint::dot_colour(&theme, dot);
        let text_colour = match dot {
            Dot::Ok => c(theme.ok),
            _ => c(theme.text),
        };
        paint::dot(ui.painter(), Pos2::new(x + 4.5, y + line_h / 2.0), colour);
        // Up to two lines: the problems are full sentences.
        let mut job =
            LayoutJob::single_section(text, TextFormat::simple(paint::body(13.0), text_colour));
        job.wrap.max_width = w - 16.0;
        job.wrap.max_rows = 2;
        job.wrap.overflow_character = Some('…');
        let g = ui.painter().layout_job(job);
        let gh = g.size().y;
        let top = y + (line_h - gh.min(line_h)) / 2.0;
        ui.painter()
            .galley(Pos2::new(x + 16.0, top), g, text_colour);
        bottom = bottom.max(top + gh);
    }
    bottom + GAP
}

fn name_field(app: &mut JoinApp, ui: &mut Ui, x: f32, y: f32, w: f32, locked: bool) -> f32 {
    let theme = app.theme;
    let mut y = label(app, ui, &app.t("join.name.label"), x, y, w) + 6.0;
    let (ok, hint) = name_line(&app.texts, &app.name);
    let border = if ok { c(theme.border) } else { c(theme.warn) };
    let rect = Rect::from_min_size(Pos2::new(x, y), Vec2::new(w, FIELD_H));
    let edit = egui::TextEdit::singleline(&mut app.name)
        .id_salt("device-name")
        .font(paint::body(size::BODY))
        .frame(field_frame(&theme, border, Margin::symmetric(14, 13)))
        .desired_width(w)
        .char_limit(crate::cli::MAX_NAME_CHARS + 8)
        .interactive(!locked);
    let response = ui.put(rect, edit);
    focus_ring(ui, &theme, &response);
    y = rect.max.y + 6.0;
    let colour = if ok {
        c(theme.text_muted)
    } else {
        c(theme.text)
    };
    let g = paint::line(ui.painter(), &hint, paint::body(size::SMALL), colour, w);
    let h = g.size().y;
    ui.painter().galley(Pos2::new(x, y), g, colour);
    y + h + GAP
}

/// The shield of the mockup's note (`M12 3l8 3v6c0 4.5-3.4 8.3-8 9-4.6-.7-8-4.5-8-9V6z`),
/// its curves as short lines.
fn shield(painter: &egui::Painter, rect: Rect, colour: Color32) {
    let s = rect.width() / 24.0;
    let pts = [
        (12.0, 3.0),
        (20.0, 6.0),
        (20.0, 12.0),
        (19.4, 15.0),
        (17.6, 17.7),
        (15.1, 19.8),
        (12.0, 21.0),
        (8.9, 19.8),
        (6.4, 17.7),
        (4.6, 15.0),
        (4.0, 12.0),
        (4.0, 6.0),
    ];
    let points = pts
        .iter()
        .map(|(x, y)| rect.min + Vec2::new(*x, *y) * s)
        .collect();
    painter.add(Shape::closed_line(
        points,
        Stroke::new((1.8 * s).max(1.0), colour),
    ));
}

/// The note card: the administrator/SmartScreen note while filling in, the
/// progress while working, or the failure.
fn status_card(app: &JoinApp, ui: &mut Ui, space: Rect) {
    let theme = app.theme;
    let painter = ui.painter().clone();
    let inner_w = space.width() - 28.0 - 28.0;
    let muted = TextFormat::simple(paint::body(13.0), c(theme.text_muted));
    let strong = TextFormat::simple(paint::body(13.0), c(theme.text));

    enum Lead {
        Shield,
        Dot(Dot),
        Spinner,
    }
    let (lead, job) = match &app.phase {
        Phase::Form { failure: None } => {
            let template = app.t("join.note");
            let path = app.t("join.note.smartscreen");
            let (before, after) = template.split_once("{path}").unwrap_or((&template, ""));
            let mut job = LayoutJob::default();
            job.append(before, 0.0, muted.clone());
            job.append(&path, 0.0, strong.clone());
            job.append(after, 0.0, muted.clone());
            (Lead::Shield, job)
        }
        Phase::Form {
            failure: Some(failure),
        } => {
            let mut job = LayoutJob::default();
            job.append(
                &app.t("join.error.title"),
                0.0,
                TextFormat::simple(paint::strong(size::BODY), c(theme.text)),
            );
            job.append("\n", 0.0, muted.clone());
            job.append(&failure_text(&app.texts, failure), 0.0, muted.clone());
            (Lead::Dot(Dot::Warn), job)
        }
        Phase::Working(stage) => {
            let mut job = LayoutJob::default();
            job.append(&app.t(stage.key()), 0.0, strong.clone());
            (Lead::Spinner, job)
        }
        Phase::Done => {
            let mut job = LayoutJob::default();
            job.append(&app.t(Stage::Done.key()), 0.0, strong.clone());
            (Lead::Dot(Dot::Ok), job)
        }
    };
    let mut job = job;
    job.wrap.max_width = inner_w.max(1.0);
    // Never past the buttons: long details end in "…" and show in full on
    // hover.
    let full_text = job.text.clone();
    let line = painter
        .layout_no_wrap("Ág".into(), paint::strong(size::BODY), Color32::WHITE)
        .size()
        .y
        .max(1.0);
    job.wrap.max_rows = (((space.height() - 24.0) / line).floor() as usize).max(1);
    job.wrap.overflow_character = Some('…');
    let galley = painter.layout_job(job);
    let cut = galley.elided;
    let h = (galley.size().y + 24.0).min(space.height()).max(0.0);
    let card = Rect::from_min_size(space.min, Vec2::new(space.width(), h));
    if cut {
        ui.interact(card, ui.scope_id().with("join-card"), Sense::hover())
            .on_hover_text(full_text);
    }
    painter.rect(
        card,
        paint::radius(&theme),
        c(theme.surface),
        Stroke::new(1.0, c(theme.border)),
        StrokeKind::Inside,
    );
    let lead_rect = Rect::from_min_size(card.min + Vec2::new(14.0, 13.0), Vec2::splat(18.0));
    match lead {
        Lead::Shield => shield(&painter, lead_rect, c(theme.accent)),
        Lead::Dot(dot) => paint::dot(&painter, lead_rect.center(), paint::dot_colour(&theme, dot)),
        Lead::Spinner => {
            ui.put(
                lead_rect,
                egui::Spinner::new().size(16.0).color(c(theme.accent)),
            );
        }
    }
    painter.galley(
        card.min + Vec2::new(14.0 + 18.0 + 10.0, 12.0),
        galley,
        c(theme.text_muted),
    );
}

/// A 44 px button of the mockup; disabled buttons are faded and inert.
fn button(
    app: &JoinApp,
    ui: &mut Ui,
    rect: Rect,
    text: &str,
    primary: bool,
    enabled: bool,
) -> Response {
    let theme = &app.theme;
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let response = ui.interact(rect, ui.scope_id().with(("join-button", text)), sense);
    let response = if enabled {
        response.on_hover_cursor(CursorIcon::PointingHand)
    } else {
        response
    };
    let (fill, border, fg) = if primary {
        (c(theme.button), c(theme.button), c(theme.on_button))
    } else {
        (c(theme.raised), c(theme.border), c(theme.text))
    };
    let fade = |col: Color32| {
        if enabled {
            col
        } else {
            col.gamma_multiply(0.45)
        }
    };
    let fill = if enabled && response.hovered() {
        fill.gamma_multiply(if theme.dark { 0.88 } else { 0.94 })
    } else {
        fade(fill)
    };
    let painter = ui.painter();
    painter.rect(
        rect,
        paint::radius(theme),
        fill,
        Stroke::new(1.0, fade(border)),
        StrokeKind::Inside,
    );
    let g = painter.layout_no_wrap(text.to_string(), paint::strong(size::BODY), fade(fg));
    let x = rect.center().x - g.size().x / 2.0;
    paint::galley_mid(painter, g, x, rect.center().y, fade(fg));
    if response.has_focus() {
        painter.rect_stroke(
            rect.expand(2.0),
            paint::radius(theme),
            Stroke::new(2.0, c(theme.accent)),
            StrokeKind::Outside,
        );
    }
    response
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::install::{code_state, CodeProblem};
    use nexus_core::invite::InviteCode;

    const FP: &str = "abababababababababababababababababababababababababababababababab";
    const TOKEN: &str = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";

    fn code() -> String {
        InviteCode::new("example.duckdns.org:8443", FP, TOKEN)
            .unwrap()
            .encode()
    }

    #[test]
    fn the_button_needs_a_valid_code_and_name() {
        let form = Phase::Form { failure: None };
        let valid = code_state(&code());
        assert!(can_submit(&Mode::Join, &form, &valid, "PC de Pablo"));
        assert!(!can_submit(&Mode::Join, &form, &valid, "  "));
        assert!(!can_submit(&Mode::Join, &form, &valid, &"x".repeat(65)));
        assert!(!can_submit(&Mode::Join, &form, &CodeState::Empty, "PC"));
        assert!(!can_submit(
            &Mode::Join,
            &form,
            &CodeState::Invalid(CodeProblem::CutOff),
            "PC"
        ));
        assert!(!can_submit(
            &Mode::Join,
            &Phase::Working(Stage::Joining),
            &valid,
            "PC"
        ));
        assert!(!can_submit(&Mode::Join, &Phase::Done, &valid, "PC"));
        // After a failure the same code may be tried again.
        let failed = Phase::Form {
            failure: Some(Failure {
                kind: FailKind::Unreachable,
                detail: String::new(),
            }),
        };
        assert!(can_submit(&Mode::Join, &failed, &valid, "PC"));
        // Reinstall and update need no code.
        assert!(can_submit(&Mode::Reinstall, &form, &CodeState::Empty, ""));
        let update = Mode::Update {
            installed: "0.1.0".into(),
        };
        assert!(can_submit(&update, &form, &CodeState::Empty, ""));
    }

    #[test]
    fn buttons_follow_the_mode_and_a_failure() {
        let form = Phase::Form { failure: None };
        assert_eq!(
            button_keys(&Mode::Join, &form),
            ("join.cancel", "join.install")
        );
        let failed = Phase::Form {
            failure: Some(Failure {
                kind: FailKind::Uac,
                detail: String::new(),
            }),
        };
        assert_eq!(
            button_keys(&Mode::Join, &failed),
            ("join.cancel", "join.retry")
        );
        // An expired invite needs a new code: no "Try again".
        let expired = Phase::Form {
            failure: Some(Failure {
                kind: FailKind::InviteExpired,
                detail: String::new(),
            }),
        };
        assert_eq!(
            button_keys(&Mode::Join, &expired),
            ("join.cancel", "join.install")
        );
        assert_eq!(
            button_keys(&Mode::Reinstall, &form),
            ("join.reinstall.later", "join.reinstall.install")
        );
        assert_eq!(
            button_keys(
                &Mode::Update {
                    installed: "0.1.0".into()
                },
                &form
            ),
            ("join.update.open", "join.update.install")
        );
    }

    #[test]
    fn lines_under_the_fields_in_both_languages() {
        let es = Texts::new(Lang::Es);
        assert_eq!(code_line(&es, &CodeState::Empty), None);
        assert_eq!(
            code_line(&es, &code_state(&code())),
            Some((
                Dot::Ok,
                "Código válido · red en example.duckdns.org".to_string()
            ))
        );
        let en = Texts::new(Lang::En);
        let (dot, text) = code_line(&en, &code_state("hello")).unwrap();
        assert_eq!(dot, Dot::Warn);
        assert!(text.contains("nexus1:"), "{text}");
        // The line never contains the code itself.
        for state in [code_state(&code()), code_state(&code()[..60])] {
            let (_, text) = code_line(&en, &state).unwrap();
            assert!(!text.contains(&code()[7..30]), "{text}");
        }
        assert_eq!(
            name_line(&es, "PC de Pablo"),
            (true, "Así te verá quien te invitó.".into())
        );
        assert!(!name_line(&en, "").0);
    }

    #[test]
    fn failures_read_as_sentences() {
        let en = Texts::new(Lang::En);
        for kind in [
            FailKind::Uac,
            FailKind::NoWintun,
            FailKind::InviteUsed,
            FailKind::InviteExpired,
            FailKind::InviteRevoked,
            FailKind::InviteUnknown,
            FailKind::Unreachable,
            FailKind::WrongCertificate,
            FailKind::NameRefused,
            FailKind::Other,
        ] {
            let text = failure_text(
                &en,
                &Failure {
                    kind,
                    detail: "DETAIL".into(),
                },
            );
            assert!(!text.starts_with("join."), "{kind:?} has no text");
            assert!(!text.contains('{'), "{text}");
        }
        let es = Texts::new(Lang::Es);
        let uac = failure_text(
            &es,
            &Failure {
                kind: FailKind::Uac,
                detail: String::new(),
            },
        );
        assert!(uac.contains("administrador"), "{uac}");
    }
}
