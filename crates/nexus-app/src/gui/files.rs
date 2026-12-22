//! "Archivos" (owner devices only), drawn to match the mockup
//! `Carpetas.dc.html`: the tabs "Explorar" (P3-04, [`super::explorer`])
//! and "Este equipo comparte": the shared folders with their mode,
//! "Cambiar" and "Dejar de compartir", and the form to share a folder.
//!
//! Every change goes through the elevated helper ([`crate::files`]), so
//! Windows asks for permission; the window itself never writes the list.
//! What the texts say is decided in [`crate::files::view`].

use std::sync::Arc;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, text::LayoutJob, Align, Color32, CornerRadius, CursorIcon, FontId, Margin, Pos2, Rect,
    Response, ScrollArea, Sense, Stroke, StrokeKind, Ui, Vec2,
};

use super::join::{field_frame, focus_ring};
use super::paint::{self, c};
use super::screens::{child, heading, muted, notice};
use super::{explorer, App, Screen};
use crate::files::helper::{Change, Outcome};
use crate::files::view::{self as model, Edit, Form, Row, RowState, Said};
use crate::files::worker::{Answer, Ended, Local, Worker};
use crate::i18n::Texts;
use crate::icons::Icon;
use crate::store::DataDir;
use crate::theme::{size, Rgb, Theme};
use crate::view::{agent_state, AgentState, Dot};

/// How often the list is read again while the screen is open.
const READ_EVERY: Duration = Duration::from_secs(2);
const TABS_W: f32 = 340.0;
const TABS_H: f32 = 38.0;
/// In the explorer's narrow column a tab's name takes two lines.
const TREE_TABS_H: f32 = 50.0;
const FORM_W: f32 = 390.0;
const ROW_BUTTON_H: f32 = 36.0;
const FIELD_H: f32 = 40.0;
const SHARE_H: f32 = 42.0;
/// The name of a share, with room to see that it is too long.
const NAME_LIMIT: usize = crate::files::policy::MAX_NAME_CHARS + 8;
/// Narrower than this, the form goes under the list.
const TWO_COLUMNS: f32 = 800.0;
/// The least room for a share's name and folder next to its badge; with
/// less, the badge goes under the folder.
const ROW_TEXT_MIN: f32 = 170.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Tab {
    Explore,
    Shares,
}

/// The screen's state.
pub struct Files {
    tab: Tab,
    worker: Worker,
    local: Option<Local>,
    form: Form,
    /// "Cambiar" is open on this share.
    edit: Option<Edit>,
    /// "Dejar de compartir" waits for an answer on this share.
    stopping: Option<String>,
    /// The change Windows is asking about.
    busy: Option<Change>,
    /// Why the last change was not made.
    error: Option<(Change, String)>,
    picking: bool,
    checking: bool,
    last_read: Option<Instant>,
}

impl Files {
    pub fn new(data: &DataDir, ctx: egui::Context) -> Files {
        Files {
            tab: Tab::Explore,
            worker: Worker::start(data.path.clone(), Arc::new(move || ctx.request_repaint())),
            local: None,
            form: Form::default(),
            edit: None,
            stopping: None,
            busy: None,
            error: None,
            picking: false,
            checking: false,
            last_read: None,
        }
    }

    fn check_folder(&mut self) {
        let path = self.form.path.trim();
        if path.is_empty() {
            self.form.checked = None;
        } else {
            self.worker.check(path);
            self.checking = true;
        }
    }

    fn send(&mut self, change: Change) {
        if self.busy.is_none() {
            self.error = None;
            self.busy = Some(change.clone());
            self.worker.change(change);
        }
    }

    fn working_on(&self, id: &str) -> bool {
        match &self.busy {
            Some(Change::Set { id: x, .. } | Change::Remove { id: x }) => x == id,
            _ => false,
        }
    }

    /// Takes an answer; the note to show, if any.
    fn apply(&mut self, t: &Texts, answer: Answer) -> Option<String> {
        match answer {
            Answer::List(local) => self.local = Some(local),
            Answer::Checked { path, result } => {
                self.checking = false;
                self.form.checked = Some((path, result));
            }
            Answer::Picked(folder) => {
                self.picking = false;
                if let Some(folder) = folder {
                    self.form.set_path(&folder.to_string_lossy());
                    self.check_folder();
                }
            }
            Answer::Changed { change, ended } => {
                self.busy = None;
                self.last_read = None;
                if ended == Ended::Finished(Outcome::Done) {
                    match &change {
                        Change::Add { .. } => self.form = Form::default(),
                        Change::Set { .. } => self.edit = None,
                        Change::Remove { .. } => self.stopping = None,
                        Change::Repair => {}
                    }
                }
                match model::said(t, &change, &ended) {
                    Said::Note(text) => return Some(text),
                    Said::Error(text) => self.error = Some((change, text)),
                }
            }
        }
        None
    }
}

/// Every frame: takes the worker's answers, and reads the list again
/// while the screen is open.
pub fn tick(app: &mut App) {
    for answer in app.files.worker.poll() {
        if let Some(note) = app.files.apply(&app.texts, answer) {
            app.toast(note);
            // The service looks twice a second: show its answer soon.
            app.status_read = None;
        }
    }
    if app.screen != Screen::Files {
        return;
    }
    if !super::invites::visible(app) {
        app.screen = Screen::Devices;
        return;
    }
    let files = &mut app.files;
    if files.last_read.is_none_or(|t| t.elapsed() >= READ_EVERY) {
        files.last_read = Some(Instant::now());
        files.worker.read();
        if !files.checking {
            files.check_folder();
        }
    }
}

// --------------------------------------------------------------- drawing

pub fn screen(app: &mut App, ui: &mut Ui, main: Rect) {
    let theme = app.theme;
    let inner = Rect::from_min_max(
        main.min + Vec2::new(24.0, 20.0),
        main.max - Vec2::new(24.0, 0.0),
    );
    let painter = ui.painter().clone();
    if app.files.tab == Tab::Explore {
        explore(app, ui, main);
        return;
    }
    let head = Rect::from_min_size(inner.min, Vec2::new(inner.width(), TABS_H));
    let title = heading(
        app,
        &painter,
        &app.t("nav.files"),
        head.min.x,
        head.center().y,
    );
    let strip = Rect::from_min_size(
        Pos2::new(title.max.x + 16.0, head.min.y),
        Vec2::new(TABS_W.min(head.max.x - title.max.x - 16.0), TABS_H),
    );
    if let Some(tab) = tabs(ui, &theme, &app.texts, app.files.tab, strip) {
        app.files.tab = tab;
    }
    let below = Rect::from_min_max(Pos2::new(inner.min.x, head.max.y + 14.0), inner.max);
    shares(app, ui, below);
}

/// "Explorar": the explorer, with the title and the tabs over the devices.
fn explore(app: &mut App, ui: &mut Ui, main: Rect) {
    let theme = app.theme;
    let left = Rect::from_min_size(main.min, Vec2::new(explorer::TREE_W, main.height()));
    let right = Rect::from_min_max(Pos2::new(left.max.x, main.min.y), main.max);
    let (tree, clicked) = tree_head(ui, &theme, &app.texts, Tab::Explore, left);
    if let Some(tab) = clicked {
        app.files.tab = tab;
    }
    let cx = explorer::Cx {
        theme,
        t: &app.texts,
        now: app.now(),
    };
    explorer::draw(&mut app.explorer, &cx, ui, tree, right);
}

/// The title and the tabs in the explorer's left column, as in the mockup
/// `Explorador.dc.html`; the room left under them, and the clicked tab.
pub(super) fn tree_head(
    ui: &mut Ui,
    theme: &Theme,
    t: &Texts,
    open: Tab,
    left: Rect,
) -> (Rect, Option<Tab>) {
    let painter = ui.painter().clone();
    let line = c(theme.border);
    paint::vline(&painter, left.max.x, left.min.y, left.max.y, line);
    let font = paint::title(size::H1);
    let em = theme.title_spacing_em;
    let g = paint::spaced(&painter, &t.t("nav.files"), font, c(theme.text), em);
    let (x, y) = (left.min.x + 20.0, left.min.y + 37.0);
    paint::galley_mid(&painter, g, x, y, c(theme.text));
    let strip = Rect::from_min_size(
        left.min + Vec2::new(14.0, 64.0),
        Vec2::new(left.width() - 28.0, TREE_TABS_H),
    );
    let clicked = tabs(ui, theme, t, open, strip);
    let tree = Rect::from_min_max(
        Pos2::new(strip.min.x, strip.max.y + 14.0),
        left.max - Vec2::splat(14.0),
    );
    (tree, clicked)
}

/// Can the person see the explorer now?
pub fn explorer_open(app: &App) -> bool {
    app.screen == Screen::Files && app.files.tab == Tab::Explore
}

/// The two tabs; the one that was clicked.
fn tabs(ui: &mut Ui, theme: &Theme, t: &Texts, open: Tab, strip: Rect) -> Option<Tab> {
    let mut clicked = None;
    let painter = ui.painter().clone();
    let round = |px: u8| CornerRadius::same(px.min(theme.radius + 1));
    painter.rect(
        strip,
        round(9),
        c(theme.title_bar),
        Stroke::new(1.0, c(theme.border)),
        StrokeKind::Inside,
    );
    let w = (strip.width() - 10.0) / 2.0;
    let options = [
        (Tab::Explore, "files.tab.explore"),
        (Tab::Shares, "files.tab.shares"),
    ];
    for (k, (tab, key)) in options.into_iter().enumerate() {
        let r = Rect::from_min_size(
            strip.min + Vec2::new(3.0 + k as f32 * (w + 4.0), 3.0),
            Vec2::new(w, strip.height() - 6.0),
        );
        let response = ui
            .interact(r, ui.scope_id().with(("files-tab", k)), Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand);
        let active = open == tab;
        if active {
            // Claro's raised and title bar colours are nearly the same.
            let fill = if theme.dark {
                theme.raised
            } else {
                theme.surface
            };
            painter.rect_filled(r, round(6), c(fill));
        }
        let (font, colour) = if active {
            (paint::strong(13.0), c(theme.text))
        } else if response.hovered() {
            (paint::body(13.0), c(theme.text))
        } else {
            (paint::body(13.0), c(theme.text_muted))
        };
        let mut job = LayoutJob::simple(t.t(key), font, colour, w - 12.0);
        job.halign = Align::Center;
        let g = painter.layout_job(job);
        let top = r.center().y - g.size().y / 2.0;
        painter.galley(Pos2::new(r.center().x, top), g, colour);
        ring(ui, theme, &response, r);
        if response.clicked() {
            clicked = Some(tab);
        }
    }
    clicked
}

/// What the person asked for in this frame.
enum Act {
    Edit(Edit),
    CloseEdit,
    AskStop(String),
    CloseStop,
    Send(Change),
}

fn shares(app: &mut App, ui: &mut Ui, area: Rect) {
    let agent = agent_state(app.status.as_ref(), app.now());
    let state = app.status.as_ref().and_then(|s| s.files.clone());
    let rows = model::rows(app.files.local.as_ref(), state.as_ref());

    let mut top = child(ui, area, "files-banner");
    let banner_h = banner(app, &mut top, agent, &rows);
    let area = Rect::from_min_max(
        Pos2::new(area.min.x, area.min.y + banner_h + 14.0),
        area.max,
    );

    if area.width() >= TWO_COLUMNS {
        let split = area.max.x - FORM_W;
        let left = Rect::from_min_max(area.min, Pos2::new(split - 20.0, area.max.y));
        let right = Rect::from_min_max(Pos2::new(split, area.min.y), area.max);
        column(ui, left, "files-list", |ui| list(app, ui, agent, &rows));
        column(ui, right, "files-form", |ui| form(app, ui));
    } else {
        column(ui, area, "files-all", |ui| {
            list(app, ui, agent, &rows);
            ui.add_space(6.0);
            form(app, ui);
        });
    }
}

/// A scrolling column.
fn column(ui: &mut Ui, rect: Rect, salt: &str, add: impl FnOnce(&mut Ui)) {
    let mut ui = child(ui, rect, salt);
    ScrollArea::vertical()
        .id_salt(salt)
        .auto_shrink([false, false])
        .show(&mut ui, |ui| {
            ui.spacing_mut().item_spacing = Vec2::new(0.0, 10.0);
            add(ui);
            ui.add_space(20.0);
        });
}

/// "ArcadiaPC comparte 3 carpetas · solo tus equipos las ven..."; its
/// height.
fn banner(app: &App, ui: &mut Ui, agent: AgentState, rows: &[Row]) -> f32 {
    let theme = &app.theme;
    let device = app
        .status
        .as_ref()
        .and_then(|s| s.this_device.as_ref())
        .map(|d| d.name.clone())
        .unwrap_or_default();
    let state = app.status.as_ref().and_then(|s| s.files.as_ref());
    let b = model::banner(&app.texts, &device, agent, state, rows);
    let painter = ui.painter().clone();
    let w = ui.available_width();
    let g = paint::rich(
        &painter,
        &b.runs,
        size::DETAIL,
        c(theme.text_muted),
        c(theme.text),
        w - 28.0 - 19.0,
    );
    let h = g.size().y + 20.0;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, h), Sense::hover());
    card(&painter, theme, rect, theme.border);
    let first = g.rows.first().map_or(h, |r| r.height());
    paint::dot(
        &painter,
        Pos2::new(rect.min.x + 14.0 + 4.5, rect.min.y + 10.0 + first / 2.0),
        paint::dot_colour(theme, b.dot),
    );
    painter.galley(rect.min + Vec2::new(14.0 + 19.0, 10.0), g, c(theme.text));
    h
}

fn card(painter: &egui::Painter, theme: &Theme, rect: Rect, border: Rgb) {
    painter.rect(
        rect,
        paint::radius(theme),
        c(theme.surface),
        Stroke::new(1.0, c(border)),
        StrokeKind::Inside,
    );
}

/// The keyboard focus ring.
pub(super) fn ring(ui: &Ui, theme: &Theme, response: &Response, rect: Rect) {
    if response.has_focus() {
        ui.painter().rect_stroke(
            rect.expand(2.0),
            paint::radius(theme),
            Stroke::new(2.0, c(theme.accent)),
            StrokeKind::Outside,
        );
    }
}

/// Text that wraps, in the column.
pub(super) fn text(ui: &mut Ui, s: &str, font: FontId, colour: Color32) {
    let g = paint::wrapped(ui.painter(), s, font, colour, ui.available_width());
    let (r, _) = ui.allocate_exact_size(g.size(), Sense::hover());
    ui.painter().galley(r.min, g, colour);
}

fn small(app: &App, ui: &mut Ui, s: &str) {
    text(ui, s, paint::body(size::SMALL), c(app.theme.text_muted));
}

/// A problem under a field: a dot and the sentence.
fn field_note(app: &App, ui: &mut Ui, s: &str) {
    let theme = &app.theme;
    let w = ui.available_width();
    let g = paint::wrapped(
        ui.painter(),
        s,
        paint::body(size::SMALL),
        c(theme.text),
        w - 16.0,
    );
    let first = g.rows.first().map_or(16.0, |r| r.height());
    let (r, _) = ui.allocate_exact_size(Vec2::new(w, g.size().y), Sense::hover());
    paint::dot(
        ui.painter(),
        r.min + Vec2::new(4.5, first / 2.0),
        paint::dot_colour(theme, Dot::Warn),
    );
    ui.painter()
        .galley(r.min + Vec2::new(16.0, 0.0), g, c(theme.text));
}

/// How a button of this screen looks.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Look {
    /// Raised, with a border.
    Plain,
    /// The same with the danger colours.
    Danger,
    /// Filled with the danger colour: the "yes" of a question.
    DangerFill,
    /// The accent fill.
    Primary,
}

impl Look {
    /// Fill, border and text.
    pub(super) fn colours(self, theme: &Theme, enabled: bool) -> (Rgb, Rgb, Rgb) {
        match self {
            // Off: the plain look with muted text.
            _ if !enabled => (theme.raised, theme.border, theme.text_muted),
            Look::Plain => (theme.raised, theme.border, theme.text),
            Look::Danger => (theme.raised, theme.danger_border, theme.danger),
            Look::DangerFill => (theme.danger_fill(), theme.danger_border, theme.text),
            Look::Primary => (theme.button, theme.button, theme.on_button),
        }
    }
}

pub(super) fn button_width(ui: &Ui, s: &str) -> f32 {
    let g = ui
        .painter()
        .layout_no_wrap(s.to_string(), paint::strong(size::DETAIL), Color32::WHITE);
    (g.size().x + 24.0 + 2.0).ceil()
}

/// A button filling `rect`; true when clicked (and enabled).
fn button(
    ui: &Ui,
    theme: &Theme,
    rect: Rect,
    salt: impl std::hash::Hash + std::fmt::Debug,
    s: &str,
    look: Look,
    enabled: bool,
) -> bool {
    let sense = if enabled {
        Sense::click()
    } else {
        Sense::hover()
    };
    let mut r = ui.interact(rect, ui.scope_id().with(salt), sense);
    if enabled {
        r = r.on_hover_cursor(CursorIcon::PointingHand);
    }
    let (fill, border, fg) = look.colours(theme, enabled);
    let fill = if enabled && r.hovered() {
        c(fill).gamma_multiply(if theme.dark { 0.88 } else { 0.94 })
    } else {
        c(fill)
    };
    let painter = ui.painter();
    painter.rect(
        rect,
        paint::radius(theme),
        fill,
        Stroke::new(1.0, c(border)),
        StrokeKind::Inside,
    );
    let g = paint::line(
        painter,
        s,
        paint::strong(size::DETAIL),
        c(fg),
        rect.width() - 8.0,
    );
    let x = rect.center().x - g.size().x / 2.0;
    paint::galley_mid(painter, g, x, rect.center().y, c(fg));
    ring(ui, theme, &r, rect);
    enabled && r.clicked()
}

/// Two buttons in a line (or one under the other when they do not fit);
/// which one was clicked.
fn two_buttons(
    ui: &mut Ui,
    theme: &Theme,
    salt: &str,
    first: (&str, Look, bool),
    second: (&str, bool),
) -> Option<bool> {
    let w = ui.available_width();
    let (aw, bw) = (button_width(ui, first.0), button_width(ui, second.0));
    let stacked = aw + 8.0 + bw > w;
    let h = if stacked {
        ROW_BUTTON_H * 2.0 + 8.0
    } else {
        ROW_BUTTON_H
    };
    let (area, _) = ui.allocate_exact_size(Vec2::new(w, h), Sense::hover());
    let a = Rect::from_min_size(area.min, Vec2::new(aw.min(w), ROW_BUTTON_H));
    let at = if stacked {
        Pos2::new(a.min.x, a.max.y + 8.0)
    } else {
        Pos2::new(a.max.x + 8.0, a.min.y)
    };
    let b = Rect::from_min_size(at, Vec2::new(bw.min(w), ROW_BUTTON_H));
    let yes = button(ui, theme, a, (salt, "yes"), first.0, first.1, first.2);
    let no = button(ui, theme, b, (salt, "no"), second.0, Look::Plain, second.1);
    if yes {
        Some(true)
    } else if no {
        Some(false)
    } else {
        None
    }
}

// --------------------------------------------------------------- the list

fn list(app: &mut App, ui: &mut Ui, agent: AgentState, rows: &[Row]) {
    let theme = app.theme;
    text(
        ui,
        &app.t("files.list"),
        paint::strong(size::SMALL),
        c(theme.text_muted),
    );
    let state = app.status.as_ref().and_then(|s| s.files.clone());
    let mut act = None;
    let idle = app.files.busy.is_none();
    for n in model::notices(&app.texts, app.files.local.as_ref(), state.as_ref()) {
        notice(app, ui, Dot::Warn, &n.title, &n.body);
        if n.repair {
            let working = app.files.busy == Some(Change::Repair);
            let label = app.t(if working {
                "files.row.working"
            } else {
                "files.list.repair"
            });
            let bw = button_width(ui, &label);
            let (r, _) = ui.allocate_exact_size(Vec2::new(bw, ROW_BUTTON_H), Sense::hover());
            if button(ui, &theme, r, "files-repair", &label, Look::Plain, idle) {
                act = Some(Act::Send(Change::Repair));
            }
            small(app, ui, &app.t("files.form.uac"));
        }
    }
    if let Some((change, why)) = &app.files.error {
        if !matches!(change, Change::Add { .. }) {
            notice(app, ui, Dot::Warn, &app.t("files.error.title"), why);
        }
    }
    let known = model::known_shares(app.files.local.as_ref(), state.as_ref());
    let enabled = idle && model::can_change(app.files.local.as_ref(), state.as_ref());
    for row in rows {
        let asked = if app.files.stopping.as_deref() == Some(&row.id) {
            stop_card(app, ui, row, enabled)
        } else if let Some(edit) = app.files.edit.clone().filter(|e| e.id == row.id) {
            edit_card(app, ui, row, rows, edit, &known, enabled)
        } else {
            share_row(app, ui, row, agent == AgentState::Running, enabled)
        };
        act = asked.or(act);
    }
    if rows.is_empty() {
        muted(app, ui, &app.t("files.list.empty"));
    } else {
        if rows.iter().any(|r| r.path.is_none()) {
            small(app, ui, &app.t("files.list.hidden"));
        }
        small(app, ui, &app.t("files.list.note"));
    }

    let files = &mut app.files;
    match act {
        None => {}
        Some(Act::Edit(edit)) => {
            files.stopping = None;
            files.edit = Some(edit);
        }
        Some(Act::CloseEdit) => files.edit = None,
        Some(Act::AskStop(id)) => {
            files.edit = None;
            files.stopping = Some(id);
        }
        Some(Act::CloseStop) => files.stopping = None,
        Some(Act::Send(change)) => files.send(change),
    }
}

/// The folder icon with its light fill.
pub(super) fn folder_icon(painter: &egui::Painter, theme: &Theme, rect: Rect) {
    let s = rect.width() / 24.0;
    let body = Rect::from_min_max(
        rect.min + Vec2::new(3.0, 7.0) * s,
        rect.min + Vec2::new(21.0, 19.0) * s,
    );
    painter.rect_filled(
        body,
        CornerRadius::same(2),
        c(theme.accent).gamma_multiply(0.25),
    );
    paint::icon(painter, Icon::Folder, rect, c(theme.accent));
}

/// "Solo lectura" with a lock, or "Lectura y escritura" with a pencil.
fn badge(app: &App, ui: &Ui, read_only: bool) -> (Icon, Arc<egui::Galley>, Color32) {
    let theme = &app.theme;
    let (which, key, font, colour) = if read_only {
        (
            Icon::Lock,
            "files.mode.read_only",
            paint::body(size::SMALL),
            c(theme.text_muted),
        )
    } else {
        (
            Icon::Pencil,
            "files.mode.read_write",
            paint::strong(size::SMALL),
            c(theme.accent_text),
        )
    };
    let g = ui.painter().layout_no_wrap(app.t(key), font, colour);
    (which, g, colour)
}

fn paint_badge(ui: &Ui, badge: (Icon, Arc<egui::Galley>, Color32), x: f32, mid: f32) {
    let (which, g, colour) = badge;
    let icon = Rect::from_center_size(Pos2::new(x + 6.5, mid), Vec2::splat(13.0));
    paint::icon(ui.painter(), which, icon, colour);
    paint::galley_mid(ui.painter(), g, x + 19.0, mid, colour);
}

fn share_row(app: &App, ui: &mut Ui, row: &Row, service_runs: bool, enabled: bool) -> Option<Act> {
    let theme = app.theme;
    let w = ui.available_width();
    let change = app.t("files.row.change");
    let stop = app.t("files.row.stop");
    let (cw, sw) = (button_width(ui, &change), button_width(ui, &stop));
    let mark = badge(app, ui, row.read_only);
    let mark_w = 19.0 + mark.1.size().x;
    // Icon, texts, badge, two buttons, 12 px apart (8 between buttons).
    let text_x = 14.0 + 22.0 + 12.0;
    let after_text = 12.0 + cw + 8.0 + sw + 14.0;
    let beside = w - text_x - after_text - 12.0 - mark_w >= ROW_TEXT_MIN;
    let text_w = (w - text_x - after_text - if beside { 12.0 + mark_w } else { 0.0 }).max(40.0);

    let painter = ui.painter().clone();
    let name = paint::line(
        &painter,
        &row.name,
        paint::strong(size::BODY),
        c(theme.text),
        text_w,
    );
    let path = row.path.as_deref().map(|p| {
        paint::line(
            &painter,
            p,
            paint::body(size::SMALL),
            c(theme.text_muted),
            text_w,
        )
    });
    let note = model::row_note(&app.texts, row, service_runs).map(|n| {
        paint::wrapped(
            &painter,
            &n,
            paint::body(size::SMALL),
            c(theme.text),
            w - text_x - 14.0 - 16.0,
        )
    });
    let mut text_h = name.size().y;
    if let Some(p) = &path {
        text_h += 2.0 + p.size().y;
    }
    if !beside {
        text_h += 4.0 + mark.1.size().y;
    }
    let main_h = text_h.max(ROW_BUTTON_H);
    let note_h = note.as_ref().map_or(0.0, |n| 8.0 + n.size().y);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, 24.0 + main_h + note_h), Sense::hover());
    card(&painter, &theme, rect, theme.border);

    let mid = rect.min.y + 12.0 + main_h / 2.0;
    folder_icon(
        &painter,
        &theme,
        Rect::from_center_size(Pos2::new(rect.min.x + 14.0 + 11.0, mid), Vec2::splat(22.0)),
    );
    let x = rect.min.x + text_x;
    let mut y = mid - text_h / 2.0;
    let nh = name.size().y;
    painter.galley(Pos2::new(x, y), name, c(theme.text));
    y += nh;
    if let Some(p) = path {
        let r = Rect::from_min_size(Pos2::new(x, y + 2.0), p.size());
        if p.elided {
            // The whole path while pointing at it.
            ui.interact(
                r,
                ui.scope_id().with(("files-path", &row.id)),
                Sense::hover(),
            )
            .on_hover_text(row.path.clone().unwrap_or_default());
        }
        painter.galley(r.min, p, c(theme.text_muted));
        y = r.max.y;
    }
    let stop_rect = Rect::from_min_size(
        Pos2::new(rect.max.x - 14.0 - sw, mid - ROW_BUTTON_H / 2.0),
        Vec2::new(sw, ROW_BUTTON_H),
    );
    let change_rect = Rect::from_min_size(
        Pos2::new(stop_rect.min.x - 8.0 - cw, stop_rect.min.y),
        Vec2::new(cw, ROW_BUTTON_H),
    );
    if beside {
        paint_badge(ui, mark, change_rect.min.x - 12.0 - mark_w, mid);
    } else {
        let h = mark.1.size().y;
        paint_badge(ui, mark, x, y + 4.0 + h / 2.0);
    }
    if let Some(n) = note {
        let at = Pos2::new(x, rect.min.y + 12.0 + main_h + 8.0);
        let dot = match row.state {
            RowState::Refused(_) => Dot::Warn,
            _ => Dot::Offline,
        };
        paint::dot(
            &painter,
            at + Vec2::new(4.5, 8.0),
            paint::dot_colour(&theme, dot),
        );
        painter.galley(at + Vec2::new(16.0, 0.0), n, c(theme.text));
    }

    let salt = |what: &'static str| (what, row.id.clone());
    if button(
        ui,
        &theme,
        change_rect,
        salt("files-change"),
        &change,
        Look::Plain,
        enabled,
    ) {
        return Some(Act::Edit(Edit::new(row)));
    }
    if button(
        ui,
        &theme,
        stop_rect,
        salt("files-stop"),
        &stop,
        Look::Danger,
        enabled,
    ) {
        return Some(Act::AskStop(row.id.clone()));
    }
    None
}

/// A card with room for text and buttons, in the list.
pub(super) fn framed<R>(
    ui: &mut Ui,
    theme: &Theme,
    border: Rgb,
    pad: i8,
    add: impl FnOnce(&mut Ui) -> R,
) -> R {
    egui::Frame::NONE
        .fill(c(theme.surface))
        .stroke(Stroke::new(1.0, c(border)))
        .corner_radius(paint::radius(theme))
        .inner_margin(Margin::same(pad))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.spacing_mut().item_spacing = Vec2::new(0.0, 8.0);
            add(ui)
        })
        .inner
}

fn stop_card(app: &App, ui: &mut Ui, row: &Row, enabled: bool) -> Option<Act> {
    let theme = app.theme;
    let working = app.files.working_on(&row.id);
    framed(ui, &theme, theme.danger, 14, |ui| {
        text(
            ui,
            &app.texts.tf("files.stop.title", &[("name", &row.name)]),
            paint::strong(size::BODY),
            c(theme.text),
        );
        small(app, ui, &app.t("files.stop.body"));
        let yes = app.t(if working {
            "files.row.working"
        } else {
            "files.stop.confirm"
        });
        let clicked = two_buttons(
            ui,
            &theme,
            "files-stop-card",
            (&yes, Look::Danger, enabled),
            (&app.t("files.cancel"), !working),
        );
        small(app, ui, &app.t("files.form.uac"));
        clicked.map(|yes| {
            if yes {
                Act::Send(Change::Remove { id: row.id.clone() })
            } else {
                Act::CloseStop
            }
        })
    })
}

fn edit_card(
    app: &App,
    ui: &mut Ui,
    row: &Row,
    rows: &[Row],
    mut edit: Edit,
    known: &[nexus_core::files::Share],
    enabled: bool,
) -> Option<Act> {
    let theme = app.theme;
    let working = app.files.working_on(&row.id);
    let before = edit.clone();
    let border = if edit.asking {
        theme.danger
    } else {
        theme.accent
    };
    let act = framed(ui, &theme, border, 14, |ui| {
        if edit.asking {
            return ask_open(app, ui, row, rows, &mut edit, enabled, working);
        }
        label(app, ui, &app.t("files.edit.name"));
        name_field(
            ui,
            &theme,
            "files-edit-name",
            &mut edit.name,
            NAME_LIMIT,
            !working,
        );
        let (problem, ready) = edit.check(&app.texts, row, known);
        if let Some(p) = problem {
            field_note(app, ui, &p);
        }
        if let Some(path) = &row.path {
            small(app, ui, path);
        }
        mode_cards(app, ui, "files-edit-mode", &mut edit.read_only, !working);
        let yes = app.t(if working {
            "files.row.working"
        } else {
            "files.edit.save"
        });
        let clicked = two_buttons(
            ui,
            &theme,
            "files-edit-card",
            (&yes, Look::Primary, enabled && ready),
            (&app.t("files.cancel"), !working),
        );
        small(app, ui, &app.t("files.form.uac"));
        match clicked {
            Some(true) if edit.opens(row) => {
                edit.asking = true;
                None
            }
            Some(true) => Some(Act::Send(edit.change())),
            Some(false) => Some(Act::CloseEdit),
            None => None,
        }
    });
    if act.is_none() && edit != before {
        return Some(Act::Edit(edit));
    }
    act
}

/// "¿Dejar que tus equipos cambien «Fotos»?": read-only to read-write.
fn ask_open(
    app: &App,
    ui: &mut Ui,
    row: &Row,
    rows: &[Row],
    edit: &mut Edit,
    enabled: bool,
    working: bool,
) -> Option<Act> {
    let theme = app.theme;
    text(
        ui,
        &app.texts.tf("files.open.title", &[("name", &edit.name)]),
        paint::strong(size::BODY),
        c(theme.text),
    );
    small(app, ui, &app.t("files.open.body"));
    let inside = model::shares_inside(row, rows);
    if !inside.is_empty() {
        let names = crate::invites_view::join_names(&app.texts, &inside);
        small(
            app,
            ui,
            &app.texts.tf("files.open.inside", &[("names", &names)]),
        );
    }
    let yes = app.t(if working {
        "files.row.working"
    } else {
        "files.open.confirm"
    });
    let clicked = two_buttons(
        ui,
        &theme,
        "files-open-card",
        (&yes, Look::Danger, enabled),
        (&app.t("files.cancel"), !working),
    );
    small(app, ui, &app.t("files.form.uac"));
    match clicked {
        Some(true) => Some(Act::Send(edit.change())),
        Some(false) => {
            edit.asking = false;
            edit.read_only = true;
            None
        }
        None => None,
    }
}

// --------------------------------------------------------------- the form

fn label(app: &App, ui: &mut Ui, s: &str) {
    text(ui, s, paint::strong(13.0), c(app.theme.text_muted));
}

pub(super) fn name_field(
    ui: &mut Ui,
    theme: &Theme,
    salt: &str,
    value: &mut String,
    limit: usize,
    enabled: bool,
) -> Response {
    let w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, FIELD_H), Sense::hover());
    let edit = egui::TextEdit::singleline(value)
        .id_salt(salt)
        .font(paint::body(size::BODY))
        .frame(field_frame(
            theme,
            c(theme.border),
            Margin::symmetric(12, 11),
        ))
        .desired_width(w)
        .char_limit(limit)
        .interactive(enabled);
    let r = ui.put(rect, edit);
    focus_ring(ui, theme, &r);
    r
}

/// "Solo lectura · recomendado" and "Lectura y escritura".
fn mode_cards(app: &App, ui: &mut Ui, salt: &str, read_only: &mut bool, enabled: bool) {
    let theme = app.theme;
    let painter = ui.painter().clone();
    let w = ui.available_width();
    let text_x = 12.0 + 16.0 + 10.0;
    for (mode, title, hint) in [
        (true, "files.mode.read_only", "files.mode.read_only.hint"),
        (false, "files.mode.read_write", "files.mode.read_write.hint"),
    ] {
        let title = painter.layout_no_wrap(app.t(title), paint::strong(size::BODY), c(theme.text));
        let hint = paint::wrapped(
            &painter,
            &app.t(hint),
            paint::body(size::SMALL),
            c(theme.text_muted),
            w - text_x - 12.0,
        );
        let h = 11.0 + title.size().y + 2.0 + hint.size().y + 11.0;
        let (rect, _) = ui.allocate_exact_size(Vec2::new(w, h), Sense::hover());
        let sense = if enabled {
            Sense::click()
        } else {
            Sense::hover()
        };
        let mut r = ui.interact(rect, ui.scope_id().with((salt, mode)), sense);
        if enabled {
            r = r.on_hover_cursor(CursorIcon::PointingHand);
        }
        let chosen = *read_only == mode;
        let fill = if chosen {
            theme.selected
        } else if enabled && r.hovered() {
            theme.raised
        } else {
            theme.surface
        };
        painter.rect(
            rect,
            paint::radius(&theme),
            c(fill),
            Stroke::new(1.0, c(if chosen { theme.accent } else { theme.border })),
            StrokeKind::Inside,
        );
        let centre = rect.min + Vec2::new(12.0 + 8.0, 11.0 + 1.0 + 8.0);
        let dot = if chosen {
            theme.accent
        } else {
            theme.text_muted
        };
        painter.circle_stroke(centre, 7.0, Stroke::new(2.0, c(dot)));
        if chosen {
            painter.circle_filled(centre, 4.0, c(dot));
        }
        let at = rect.min + Vec2::new(text_x, 11.0);
        let (tw, th) = (title.size().x, title.size().y);
        painter.galley(at, title, c(theme.text));
        if mode {
            let tag = painter.layout_no_wrap(
                app.t("files.mode.recommended"),
                paint::strong(12.0),
                c(theme.accent_text),
            );
            paint::galley_mid(
                &painter,
                tag,
                at.x + tw + 6.0,
                at.y + th / 2.0,
                c(theme.accent_text),
            );
        }
        painter.galley(at + Vec2::new(0.0, th + 2.0), hint, c(theme.text_muted));
        ring(ui, &theme, &r, rect);
        if r.clicked() {
            *read_only = mode;
        }
    }
}

fn form(app: &mut App, ui: &mut Ui) {
    let theme = app.theme;
    let state = app.status.as_ref().and_then(|s| s.files.clone());
    let known = model::known_shares(app.files.local.as_ref(), state.as_ref());
    let view = model::form_view(&app.texts, &app.files.form, &known);
    let working = matches!(app.files.busy, Some(Change::Add { .. }));
    let enabled =
        app.files.busy.is_none() && model::can_change(app.files.local.as_ref(), state.as_ref());
    framed(ui, &theme, theme.border, 18, |ui| {
        ui.spacing_mut().item_spacing.y = 6.0;
        text(
            ui,
            &app.t("files.form.title"),
            paint::strong(16.0),
            c(theme.text),
        );
        ui.add_space(4.0);
        folder_field(app, ui, !working);
        if let Some(e) = &view.folder_error {
            field_note(app, ui, e);
        } else if let Some(s) = &view.folder_warning {
            field_note(app, ui, s);
        }
        ui.add_space(6.0);

        label(app, ui, &app.t("files.form.name"));
        let mut name = app.files.form.name.clone();
        let field = name_field(
            ui,
            &theme,
            "files-form-name",
            &mut name,
            NAME_LIMIT,
            !working,
        );
        if field.changed() {
            app.files.form.set_name(&name);
        }
        if let Some(e) = &view.name_error {
            field_note(app, ui, e);
        }
        ui.add_space(6.0);

        let mut read_only = app.files.form.read_only;
        mode_cards(app, ui, "files-form-mode", &mut read_only, !working);
        app.files.form.read_only = read_only;
        ui.add_space(6.0);

        small(app, ui, &model::viewers(&app.texts, app.status.as_ref()));
        ui.add_space(4.0);
        let share = app.t(if working {
            "files.row.working"
        } else {
            "files.form.share"
        });
        let w = ui.available_width();
        let (rect, _) = ui.allocate_exact_size(Vec2::new(w, SHARE_H), Sense::hover());
        let ready = enabled && view.ready;
        if button(
            ui,
            &theme,
            rect,
            "files-share",
            &share,
            Look::Primary,
            ready,
        ) {
            let change = app.files.form.change();
            app.files.send(change);
        }
        small(app, ui, &app.t("files.form.uac"));
    });
    if let Some((Change::Add { .. }, why)) = &app.files.error {
        notice(app, ui, Dot::Warn, &app.t("files.error.title"), why);
    }
}

/// The folder: typed, or chosen with Windows' picker.
fn folder_field(app: &mut App, ui: &mut Ui, enabled: bool) {
    let theme = app.theme;
    label(app, ui, &app.t("files.form.folder"));
    let choose = app.t("files.form.choose");
    let w = ui.available_width();
    let bw = button_width(ui, &choose);
    let (area, _) = ui.allocate_exact_size(Vec2::new(w, FIELD_H), Sense::hover());
    let field = Rect::from_min_size(area.min, Vec2::new(w - bw - 8.0, FIELD_H));
    let mut path = app.files.form.path.clone();
    let hint = egui::RichText::new(app.t("files.form.folder.hint")).color(c(theme.text_muted));
    let edit = egui::TextEdit::singleline(&mut path)
        .id_salt("files-form-path")
        .font(paint::body(size::DETAIL))
        .hint_text(hint)
        .frame(field_frame(
            &theme,
            c(theme.border),
            Margin::symmetric(12, 11),
        ))
        .desired_width(field.width())
        .interactive(enabled);
    let r = ui.put(field, edit);
    focus_ring(ui, &theme, &r);
    if r.changed() {
        app.files.form.set_path(&path);
        app.files.check_folder();
    }
    let at = Rect::from_min_max(Pos2::new(area.max.x - bw, area.min.y), area.max);
    let free = enabled && !app.files.picking;
    if button(ui, &theme, at, "files-choose", &choose, Look::Plain, free) {
        app.files.picking = true;
        app.files.worker.pick(app.t("files.form.title"));
    }
}
