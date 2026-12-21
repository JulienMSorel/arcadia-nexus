//! The Invites screen (P2-04, mockup `Invitaciones.dc.html`), owner
//! devices only: "Pendientes" and "Personas invitadas" in the middle
//! column, "Nueva invitación" on the right. Texts and decisions come from
//! [`crate::invites_view`]; the coordinator calls run on the
//! [`crate::invite_worker`] thread, so a frame never waits for the network.
//!
//! A new invite's code lives only in [`Invites::created`] and on screen:
//! it is never logged, written or shown again.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, text::LayoutJob, Align, Color32, CornerRadius, CursorIcon, FontId, Key, Label, Layout,
    Pos2, Rect, Response, ScrollArea, Sense, Stroke, StrokeKind, TextEdit, TextFormat, Ui,
    UiBuilder, Vec2,
};
use nexus_core::device::{DeviceId, Role};

use super::paint::{self, c};
use super::screens::{child, heading, muted, notice};
use super::{App, Screen};
use crate::icons::Icon;
use crate::invite_worker::{Created, Job, JobKind, Outcome, Worker};
use crate::invites_view::{
    self as model, Audience, Form, GuestDraft, GuestPort, GuestRow, PendingRow, PortConfirm,
    Problem, Snapshot, Without,
};
use crate::store::{unix_now, DataDir};
use crate::theme::{layout, size, Theme};
use crate::view::Dot;

/// The lists are fetched again this often while the screen is open.
const REFRESH_EVERY: Duration = Duration::from_secs(30);
/// "Revocar", "Quitar", "Cancelar": 36 px high (mockup).
const SMALL_BUTTON_H: f32 = 36.0;
/// Port chips and the "+ Otro puerto" line.
const CHIP_H: f32 = 30.0;
const LINE_H: f32 = 32.0;
const GAP: f32 = 8.0;
/// Width of the "+ Otro puerto" field.
const DRAFT_W: f32 = 84.0;
/// A list row with a title, a subtitle and a small button.
const ROW_H: f32 = 12.0 * 2.0 + SMALL_BUTTON_H;

/// A failure to show: what went wrong and the coordinator's address.
type Failure = (Problem, String);

/// The screen's state, kept by the app.
pub struct Invites {
    worker: Worker,
    /// Jobs sent and not answered with `Done` yet, in order (the worker
    /// runs them one after the other).
    in_flight: VecDeque<Job>,
    snapshot: Option<Snapshot>,
    unavailable: Option<model::Unavailable>,
    list_error: Option<Failure>,
    action_error: Option<Failure>,
    create_error: Option<Failure>,
    /// The invite just made, with its code: shown once, here only.
    created: Option<Created>,
    form: Form,
    /// "Quitar" was clicked on this guest.
    confirm_remove: Option<DeviceId>,
    /// One of a guest's port chips was clicked.
    confirm_port: Option<PortConfirm>,
    /// "+ Otro puerto" is open on a guest's row.
    guest_draft: Option<GuestDraft>,
    focus_guest_draft: bool,
    focus_draft: bool,
    last_refresh: Option<Instant>,
    was_open: bool,
    probed: bool,
}

impl Invites {
    pub fn new(data: DataDir, ctx: egui::Context) -> Invites {
        Invites {
            worker: Worker::start(data, Box::new(move || ctx.request_repaint())),
            in_flight: VecDeque::new(),
            snapshot: None,
            unavailable: None,
            list_error: None,
            action_error: None,
            create_error: None,
            created: None,
            form: Form::default(),
            confirm_remove: None,
            confirm_port: None,
            guest_draft: None,
            focus_guest_draft: false,
            focus_draft: false,
            last_refresh: None,
            was_open: false,
            probed: false,
        }
    }

    fn send(&mut self, job: Job) {
        self.worker.send(job.clone());
        self.in_flight.push_back(job);
    }

    fn busy(&self, job: &Job) -> bool {
        self.in_flight.contains(job)
    }

    fn creating(&self) -> bool {
        self.in_flight.iter().any(|j| j.kind() == JobKind::Create)
    }

    fn me(&self) -> Option<DeviceId> {
        self.snapshot.as_ref().map(|s| s.peers.me.device_id)
    }

    /// This device's role as the coordinator last said it.
    fn live_role(&self) -> Option<&Role> {
        self.snapshot.as_ref().map(|s| &s.peers.me.role)
    }

    fn apply(&mut self, outcome: Outcome, now: u64) {
        match outcome {
            Outcome::Unavailable(u) => self.unavailable = Some(u),
            Outcome::Loaded(snap) => {
                self.unavailable = None;
                self.list_error = None;
                self.form
                    .sync_devices(&snap.owners(), Some(snap.peers.me.device_id));
                // The code is of no use once its invite is used, revoked or
                // expired.
                if let Some(c) = &self.created {
                    if snap.is_pending(c.id, now) == Some(false) {
                        self.created = None;
                    }
                }
                if let Some(id) = self.confirm_remove {
                    if !snap.peers.peers.iter().any(|p| p.device.device_id == id) {
                        self.confirm_remove = None;
                    }
                }
                self.confirm_port = self
                    .confirm_port
                    .filter(|p| snap.guest_access(p.at.guest).is_some_and(|a| p.holds(a)));
                self.guest_draft = self.guest_draft.take().filter(|d| {
                    snap.guest_access(d.guest).is_some()
                        && snap.owners().iter().any(|(id, _)| *id == d.device)
                });
                self.snapshot = Some(snap);
            }
            Outcome::Created(created) => {
                self.create_error = None;
                self.created = Some(created);
            }
            Outcome::Revoked(id) => {
                self.action_error = None;
                if self.created.as_ref().is_some_and(|c| c.id == id) {
                    self.created = None;
                }
            }
            Outcome::Removed(id) => {
                self.action_error = None;
                if self.confirm_remove == Some(id) {
                    self.confirm_remove = None;
                }
            }
            Outcome::PortsChanged(at) => {
                self.action_error = None;
                if self.confirm_port.is_some_and(|p| p.at == at) {
                    self.confirm_port = None;
                }
            }
            Outcome::Failed {
                kind,
                problem,
                address,
            } => {
                let failure = Some((problem, address));
                match kind {
                    JobKind::Refresh => self.list_error = failure,
                    JobKind::Create => self.create_error = failure,
                    JobKind::Revoke | JobKind::Remove | JobKind::Ports => {
                        self.action_error = failure;
                    }
                }
            }
            Outcome::Done(_) => {
                self.in_flight.pop_front();
            }
        }
    }

    /// "Nueva": a fresh form; the code on screen goes away.
    fn start_over(&mut self) {
        self.created = None;
        self.create_error = None;
        let me = self.me();
        self.form.reset(me);
    }
}

fn status_role(app: &App) -> Option<&Role> {
    app.status
        .as_ref()
        .and_then(|s| s.this_device.as_ref())
        .and_then(|d| d.role.as_ref())
}

/// Does the nav show "Invitaciones"? Only on owner devices.
pub fn visible(app: &App) -> bool {
    model::nav_visible(status_role(app), app.invites.live_role())
}

// ------------------------------------------- for the Minecraft screens

/// This device's role in `status.json`.
pub(super) fn file_role(app: &App) -> Option<&Role> {
    status_role(app)
}

/// This device's role as the coordinator last said it.
pub(super) fn live_role(app: &App) -> Option<&Role> {
    app.invites.live_role()
}

/// The coordinator's last answer (peers with their roles).
pub(super) fn snapshot(app: &App) -> Option<&Snapshot> {
    app.invites.snapshot.as_ref()
}

/// Is guest `id` being removed right now?
pub(super) fn removing(app: &App, id: DeviceId) -> bool {
    app.invites.busy(&Job::Remove(id))
}

/// Removes guest `id` from the network (`DELETE /v1/devices/{id}`), as
/// "Quitar" in the Invites screen does.
pub(super) fn remove(app: &mut App, id: DeviceId) {
    app.invites.action_error = None;
    app.invites.send(Job::Remove(id));
}

/// Is this port being taken away from its guest right now?
pub(super) fn removing_port(app: &App, at: GuestPort) -> bool {
    app.invites.busy(&Job::RemovePort(at))
}

/// Takes one port away from a guest; its other ports stay.
pub(super) fn remove_port(app: &mut App, at: GuestPort) {
    app.invites.action_error = None;
    app.invites.send(Job::RemovePort(at));
}

/// Why the last revoke, remove or port change failed, as a notice.
pub(super) fn action_failure(app: &App, ui: &mut Ui) {
    if let Some(failure) = app.invites.action_error.clone() {
        failure_notice(app, ui, &failure);
    }
}

/// "Invitar a jugar": the Invites screen with a fresh form for a friend
/// with Minecraft on `device` (the one hosting the server).
pub(super) fn minecraft_preset(app: &mut App, device: Option<DeviceId>) {
    let inv = &mut app.invites;
    inv.created = None;
    inv.create_error = None;
    let me = inv.me();
    inv.form.reset(device.or(me));
    app.screen = Screen::Invites;
}

/// Every frame: takes the worker's answers and asks for fresh lists when
/// the screen opens and every 30 s while it is open. When `status.json`
/// does not say this device's role, asks the coordinator once, so an
/// owner device still gets the nav item.
pub fn tick(app: &mut App) {
    let now = unix_now();
    for outcome in app.invites.worker.poll() {
        app.invites.apply(outcome, now);
    }
    let open = app.screen == Screen::Invites;
    // The owner's Minecraft screen lists who has access from the same
    // answers (P2-06).
    let lists_shown = open || app.screen == Screen::Minecraft;
    let role_unknown = status_role(app).is_none();
    let inv = &mut app.invites;
    let due = inv
        .last_refresh
        .is_none_or(|t| t.elapsed() >= REFRESH_EVERY);
    let wanted = (lists_shown && (!inv.was_open || due)) || (!inv.probed && role_unknown);
    // Every job ends with fresh lists, so never stack refreshes.
    if wanted && inv.in_flight.is_empty() {
        inv.probed = true;
        inv.last_refresh = Some(Instant::now());
        inv.send(Job::Refresh);
    }
    inv.was_open = lists_shown;
    if open && !visible(app) {
        app.screen = Screen::Devices;
    }
}

// --------------------------------------------------------------- drawing

pub fn screen(app: &mut App, ui: &mut Ui, main: Rect) {
    let theme = app.theme;
    let painter = ui.painter().clone();
    let list = Rect::from_min_size(main.min, Vec2::new(layout::LIST_W, main.height()));
    paint::vline(
        &painter,
        list.max.x,
        list.min.y,
        list.max.y,
        c(theme.border),
    );
    lists_column(app, ui, list);
    let right = Rect::from_min_max(Pos2::new(list.max.x, main.min.y), main.max);
    form_column(app, ui, right);
}

/// A small semibold muted heading ("Pendientes").
fn group_heading(app: &App, ui: &mut Ui, text: &str) {
    let colour = c(app.theme.text_muted);
    let g = paint::line(
        ui.painter(),
        text,
        paint::strong(size::SMALL),
        colour,
        ui.available_width(),
    );
    let (r, _) =
        ui.allocate_exact_size(Vec2::new(ui.available_width(), g.size().y), Sense::hover());
    ui.painter().galley(r.min, g, colour);
}

fn failure_notice(app: &App, ui: &mut Ui, failure: &Failure) {
    let (problem, address) = failure;
    notice(
        app,
        ui,
        Dot::Warn,
        &app.t("invites.error.title"),
        &problem.text(&app.texts, address),
    );
}

fn lists_column(app: &mut App, ui: &mut Ui, list: Rect) {
    let theme = app.theme;
    let now = app.now();
    let painter = ui.painter().clone();
    let inner = Rect::from_min_max(
        list.min + Vec2::new(18.0, 20.0),
        list.max - Vec2::new(18.0, 0.0),
    );

    // Header: title and "Nueva".
    let head = Rect::from_min_size(inner.min, Vec2::new(inner.width(), layout::BUTTON_H));
    heading(
        app,
        &painter,
        &app.t("invites.title"),
        head.min.x,
        head.center().y,
    );
    if app.invites.unavailable.is_none() {
        let text = app.t("invites.new");
        let bw = paint::button_width(ui, &text, true);
        let brect = Rect::from_min_size(
            Pos2::new(head.max.x - bw, head.min.y),
            Vec2::new(bw, layout::BUTTON_H),
        );
        let r = ui
            .interact(brect, ui.scope_id().with("invites-new"), Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand);
        paint::paint_button(ui, &theme, brect, &r, &text, Some(Icon::Plus), true);
        if r.clicked() {
            app.invites.start_over();
        }
    }

    let rest = Rect::from_min_max(Pos2::new(inner.min.x, head.max.y + 16.0), inner.max);
    let mut lui = child(ui, rest, "invites-lists");
    ScrollArea::vertical()
        .id_salt("invites-lists-scroll")
        .auto_shrink([false, false])
        .show(&mut lui, |ui| {
            ui.spacing_mut().item_spacing = Vec2::new(0.0, 10.0);
            if let Some(u) = app.invites.unavailable.clone() {
                let (title, body) = u.texts(&app.texts);
                notice(app, ui, Dot::Warn, &title, &body);
                return;
            }
            for failure in [&app.invites.list_error, &app.invites.action_error]
                .into_iter()
                .flatten()
            {
                failure_notice(app, ui, failure);
            }
            let Some(snap) = app.invites.snapshot.clone() else {
                muted(app, ui, &app.t("invites.loading"));
                return;
            };

            group_heading(app, ui, &app.t("invites.pending"));
            let fresh = app.invites.created.as_ref().map(|c| c.id);
            let pending = model::pending_rows(&app.texts, &snap, now, fresh);
            if pending.is_empty() {
                muted(app, ui, &app.t("invites.pending.empty"));
            }
            for row in &pending {
                pending_row(app, ui, row);
            }

            ui.add_space(6.0);
            group_heading(app, ui, &app.t("invites.guests"));
            let guests = model::guest_rows(&app.texts, &snap, app.invites.guest_draft.as_ref());
            if guests.is_empty() {
                muted(app, ui, &app.t("invites.guests.empty"));
            }
            for row in &guests {
                if app.invites.confirm_remove == Some(row.id) {
                    confirm_row(app, ui, row);
                } else if !confirm_port_row(app, ui, &snap, row) {
                    guest_row(app, ui, &snap, row);
                }
            }
            let note = paint::wrapped(
                ui.painter(),
                &app.t("invites.remove.note"),
                paint::body(size::SMALL),
                c(theme.text_muted),
                ui.available_width() - 4.0,
            );
            let (r, _) = ui.allocate_exact_size(
                Vec2::new(ui.available_width(), note.size().y + 6.0),
                Sense::hover(),
            );
            ui.painter()
                .galley(r.min + Vec2::new(2.0, 6.0), note, c(theme.text_muted));
            ui.add_space(20.0);
        });
}

/// What a small button looks like.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Small {
    /// "Revocar", "Quitar": danger text and border.
    Danger,
    /// "Cancelar": text colour and border.
    Neutral,
    /// "+ Otro puerto", "Añadir": accent text, no border.
    Link,
}

fn small_font(kind: Small) -> FontId {
    match kind {
        Small::Link => paint::body(13.0),
        _ => paint::strong(13.0),
    }
}

pub(super) fn small_width(ui: &Ui, text: &str, kind: Small) -> f32 {
    let g = ui
        .painter()
        .layout_no_wrap(text.to_string(), small_font(kind), Color32::WHITE);
    g.size().x + 20.0 + 2.0
}

fn paint_small(
    ui: &Ui,
    theme: &Theme,
    rect: Rect,
    response: &Response,
    text: &str,
    kind: Small,
    enabled: bool,
) {
    let painter = ui.painter();
    let (fg, border) = match kind {
        Small::Danger => (theme.danger, Some(theme.danger_border)),
        Small::Neutral => (theme.text, Some(theme.border)),
        Small::Link => (theme.accent_text, None),
    };
    if enabled && response.hovered() {
        painter.rect_filled(rect, paint::radius(theme), c(theme.raised));
    }
    if let Some(b) = border {
        painter.rect_stroke(
            rect,
            paint::radius(theme),
            Stroke::new(1.0, c(b)),
            StrokeKind::Inside,
        );
    }
    let colour = if enabled {
        c(fg)
    } else {
        c(fg).gamma_multiply(0.6)
    };
    let g = painter.layout_no_wrap(text.to_string(), small_font(kind), colour);
    let x = rect.center().x - g.size().x / 2.0;
    paint::galley_mid(painter, g, x, rect.center().y, colour);
    if response.has_focus() {
        painter.rect_stroke(
            rect.expand(2.0),
            paint::radius(theme),
            Stroke::new(2.0, c(theme.accent)),
            StrokeKind::Outside,
        );
    }
}

/// A small button at `rect`; true when clicked (and enabled).
pub(super) fn small_button(
    ui: &Ui,
    theme: &Theme,
    rect: Rect,
    salt: impl std::hash::Hash + std::fmt::Debug,
    text: &str,
    kind: Small,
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
    paint_small(ui, theme, rect, &r, text, kind, enabled);
    enabled && r.clicked()
}

/// A row's title and subtitle, centred on `rect` at the left; `right` is
/// the width kept free at the right.
fn row_texts(
    painter: &egui::Painter,
    theme: &Theme,
    rect: Rect,
    title: &str,
    subtitle: &str,
    right: f32,
) {
    let tx = rect.min.x + 14.0;
    let tw = (rect.max.x - 14.0 - right - 12.0 - tx).max(20.0);
    let name = paint::line(painter, title, paint::strong(size::BODY), c(theme.text), tw);
    let sub = paint::line(
        painter,
        subtitle,
        paint::body(size::SMALL),
        c(theme.text_muted),
        tw,
    );
    let total = name.size().y + 2.0 + sub.size().y;
    let top = rect.center().y - total / 2.0;
    let nh = name.size().y;
    painter.galley(Pos2::new(tx, top), name, c(theme.text));
    painter.galley(Pos2::new(tx, top + nh + 2.0), sub, c(theme.text_muted));
}

/// A list row's frame with a title and subtitle on the left; `right` is
/// the width kept free at the right. Returns the row rect.
fn row_frame(
    app: &App,
    ui: &mut Ui,
    title: &str,
    subtitle: &str,
    right: f32,
    highlighted: bool,
) -> Rect {
    let theme = &app.theme;
    let w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, ROW_H), Sense::hover());
    let (fill, border) = if highlighted {
        (theme.selected, theme.accent)
    } else {
        (theme.surface, theme.border)
    };
    let painter = ui.painter();
    painter.rect(
        rect,
        paint::radius(theme),
        c(fill),
        Stroke::new(1.0, c(border)),
        StrokeKind::Inside,
    );
    row_texts(painter, theme, rect, title, subtitle, right);
    rect
}

fn pending_row(app: &mut App, ui: &mut Ui, row: &PendingRow) {
    let theme = app.theme;
    let revoking = app.invites.busy(&Job::Revoke(row.id));
    let label = app.t(if revoking {
        "invites.revoking"
    } else {
        "invites.revoke"
    });
    let bw = small_width(ui, &label, Small::Danger);
    let (font, colour) = if row.fresh {
        (paint::strong(size::SMALL), c(theme.accent_text))
    } else {
        (paint::body(size::SMALL), c(theme.text_muted))
    };
    let left = ui.painter().layout_no_wrap(row.left.clone(), font, colour);
    let right = bw + 12.0 + left.size().x;
    let rect = row_frame(app, ui, &row.title, &row.subtitle, right, row.fresh);
    let brect = Rect::from_min_size(
        Pos2::new(
            rect.max.x - 14.0 - bw,
            rect.center().y - SMALL_BUTTON_H / 2.0,
        ),
        Vec2::new(bw, SMALL_BUTTON_H),
    );
    let lx = brect.min.x - 12.0 - left.size().x;
    paint::galley_mid(ui.painter(), left, lx, rect.center().y, colour);
    if small_button(
        ui,
        &theme,
        brect,
        ("revoke", row.id),
        &label,
        Small::Danger,
        !revoking,
    ) {
        app.invites.action_error = None;
        app.invites.send(Job::Revoke(row.id));
    }
}

/// A guest: name, virtual IP and "Quitar" for the whole device, then a
/// line per owner device with a chip per port (a click asks to take that
/// port away) and "+ Otro puerto", as in "Qué puede usar".
fn guest_row(app: &mut App, ui: &mut Ui, snap: &Snapshot, row: &GuestRow) {
    let theme = app.theme;
    let w = ui.available_width();
    let inner_w = w - 28.0;
    let owners = snap.owners();
    let layouts: Vec<DeviceLayout> =
        row.devices
            .iter()
            .map(|d| {
                let adding =
                    app.invites.in_flight.iter().any(
                        |j| matches!(j, Job::AddPort(p) if p.guest == row.id && p.device == d.id),
                    );
                let add = if adding {
                    Add::Working
                } else if owners.iter().any(|(id, _)| *id == d.id) {
                    Add::Offered
                } else {
                    Add::Hidden
                };
                layout_device(app, ui, d, inner_w, add)
            })
            .collect();
    let h = ROW_H + layouts.iter().map(DeviceLayout::block_height).sum::<f32>();
    let (card, _) = ui.allocate_exact_size(Vec2::new(w, h), Sense::hover());
    let painter = ui.painter().clone();
    painter.rect(
        card,
        paint::radius(&theme),
        c(theme.surface),
        Stroke::new(1.0, c(theme.border)),
        StrokeKind::Inside,
    );
    let rect = Rect::from_min_size(card.min, Vec2::new(w, ROW_H));

    let removing = app.invites.busy(&Job::Remove(row.id));
    let label = app.t(if removing {
        "invites.removing"
    } else {
        "invites.remove"
    });
    let bw = small_width(ui, &label, Small::Danger);
    row_texts(&painter, &theme, rect, &row.name, &row.subtitle, bw);
    let brect = Rect::from_min_size(
        Pos2::new(
            rect.max.x - 14.0 - bw,
            rect.center().y - SMALL_BUTTON_H / 2.0,
        ),
        Vec2::new(bw, SMALL_BUTTON_H),
    );
    if small_button(
        ui,
        &theme,
        brect,
        ("remove", row.id.0),
        &label,
        Small::Danger,
        !removing,
    ) {
        app.invites.confirm_remove = Some(row.id);
        app.invites.confirm_port = None;
    }

    let mut y = rect.max.y;
    let mut actions: Vec<(DeviceId, Action)> = Vec::new();
    for (device, l) in row.devices.iter().zip(&layouts) {
        let focus = device.draft.is_some() && std::mem::take(&mut app.invites.focus_guest_draft);
        let lines = Lines {
            salt: row.id.0,
            x0: card.min.x + 14.0,
            x1: card.max.x - 14.0,
            chips: Chips::Remove,
            locked: removing,
            focus,
        };
        for action in device_lines(app, ui, device, l, y, &lines) {
            actions.push((device.id, action));
        }
        y += l.block_height();
    }
    for (device, action) in actions {
        guest_action(app, row, device, action);
    }
}

/// What a click or a key in a guest's device line does.
fn guest_action(app: &mut App, row: &GuestRow, device: DeviceId, action: Action) {
    let inv = &mut app.invites;
    match action {
        Action::Chip(port) => {
            let left = model::without_port(&row.access, device, port);
            inv.confirm_port = Some(PortConfirm {
                at: GuestPort {
                    guest: row.id,
                    device,
                    port,
                },
                last: left == Without::Last,
            });
            inv.confirm_remove = None;
        }
        Action::Open => {
            inv.guest_draft = Some(GuestDraft::new(row.id, device));
            inv.focus_guest_draft = true;
        }
        Action::Typed(text) => {
            if let Some(d) = &mut inv.guest_draft {
                d.text = text;
            }
        }
        Action::Commit => {
            let Some(d) = &mut inv.guest_draft else {
                return;
            };
            match d.port(&row.access) {
                Ok(port) => {
                    inv.guest_draft = None;
                    if let Some(port) = port {
                        inv.action_error = None;
                        inv.send(Job::AddPort(port));
                    }
                }
                Err(e) => {
                    d.error = Some(e);
                    inv.focus_guest_draft = true;
                }
            }
        }
        Action::Cancel => inv.guest_draft = None,
    }
}

/// "¿Quitar a Pablo de tu red?" with "Quitar" and "Cancelar".
fn confirm_row(app: &mut App, ui: &mut Ui, row: &GuestRow) {
    let removing = app.invites.busy(&Job::Remove(row.id));
    let title = app
        .texts
        .tf("invites.remove.confirm", &[("name", &row.name)]);
    let body = app.t("invites.remove.confirm_body");
    let yes = app.t("invites.remove");
    match confirm_card(app, ui, row.id, &title, &body, &yes, removing) {
        Some(true) => remove(app, row.id),
        Some(false) => app.invites.confirm_remove = None,
        None => {}
    }
}

/// "¿Quitar el acceso de Pablo al puerto 25565 en ArcadiaPC?", or, for the
/// last port, the offer to remove the device. False when no port of this
/// guest is being asked about.
fn confirm_port_row(app: &mut App, ui: &mut Ui, snap: &Snapshot, row: &GuestRow) -> bool {
    let Some(confirm) = app.invites.confirm_port.filter(|p| p.at.guest == row.id) else {
        return false;
    };
    let names = snap.names();
    let name = |id: DeviceId| model::device_name(&app.texts, &names, id);
    let Some(ask) = model::port_removal(&app.texts, &row.name, &row.access, confirm.at, &name)
    else {
        return false;
    };
    let (yes, working) = if ask.last {
        ("invites.remove.device", removing(app, row.id))
    } else {
        ("invites.remove", removing_port(app, ask.at))
    };
    let yes = app.t(yes);
    match confirm_card(app, ui, row.id, &ask.title, &ask.body, &yes, working) {
        Some(true) if ask.last => remove(app, row.id),
        Some(true) => remove_port(app, ask.at),
        Some(false) => app.invites.confirm_port = None,
        None => {}
    }
    true
}

/// A confirmation in a guest's row: `yes` (or "Quitando…" while `working`)
/// and "Cancelar". `Some(true)` when `yes` was clicked, `Some(false)` for
/// "Cancelar".
fn confirm_card(
    app: &App,
    ui: &mut Ui,
    guest: DeviceId,
    title: &str,
    body: &str,
    yes: &str,
    working: bool,
) -> Option<bool> {
    let theme = app.theme;
    let w = ui.available_width();
    let painter = ui.painter().clone();
    let title = paint::wrapped(
        &painter,
        title,
        paint::strong(size::BODY),
        c(theme.text),
        w - 28.0,
    );
    let body = paint::wrapped(
        &painter,
        body,
        paint::body(size::SMALL),
        c(theme.text_muted),
        w - 28.0,
    );
    let h = 12.0 + title.size().y + 4.0 + body.size().y + 10.0 + SMALL_BUTTON_H + 12.0;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, h), Sense::hover());
    painter.rect(
        rect,
        paint::radius(&theme),
        c(theme.surface),
        Stroke::new(1.0, c(theme.danger)),
        StrokeKind::Inside,
    );
    let x = rect.min.x + 14.0;
    let mut y = rect.min.y + 12.0;
    let th = title.size().y;
    painter.galley(Pos2::new(x, y), title, c(theme.text));
    y += th + 4.0;
    let bh = body.size().y;
    painter.galley(Pos2::new(x, y), body, c(theme.text_muted));
    y += bh + 10.0;

    let yes = if working {
        app.t("invites.removing")
    } else {
        yes.to_string()
    };
    let no = app.t("invites.cancel");
    let yw = small_width(ui, &yes, Small::Danger);
    let nw = small_width(ui, &no, Small::Neutral);
    let yrect = Rect::from_min_size(Pos2::new(x, y), Vec2::new(yw, SMALL_BUTTON_H));
    let nrect = Rect::from_min_size(
        Pos2::new(yrect.max.x + GAP, y),
        Vec2::new(nw, SMALL_BUTTON_H),
    );
    if small_button(
        ui,
        &theme,
        yrect,
        ("remove-yes", guest.0),
        &yes,
        Small::Danger,
        !working,
    ) {
        return Some(true);
    }
    if small_button(
        ui,
        &theme,
        nrect,
        ("remove-no", guest.0),
        &no,
        Small::Neutral,
        !working,
    ) {
        return Some(false);
    }
    None
}

// ---------------------------------------------------------- the form

fn form_column(app: &mut App, ui: &mut Ui, right: Rect) {
    let inner = Rect::from_min_max(
        right.min + Vec2::new(22.0, 20.0),
        right.max - Vec2::new(22.0, 0.0),
    );
    if app.invites.unavailable.is_some() {
        return;
    }
    let mut fui = child(ui, inner, "invites-form");
    ScrollArea::vertical()
        .id_salt("invites-form-scroll")
        .auto_shrink([false, false])
        .show(&mut fui, |ui| {
            ui.spacing_mut().item_spacing = Vec2::new(0.0, 14.0);
            let theme = app.theme;
            let w = ui.available_width();
            let h2 = paint::line(
                ui.painter(),
                &app.t("invites.form.title"),
                paint::strong(size::H2),
                c(theme.text),
                w,
            );
            let (r, _) = ui.allocate_exact_size(Vec2::new(w, h2.size().y), Sense::hover());
            ui.painter().galley(r.min, h2, c(theme.text));

            if app.invites.snapshot.is_none() {
                muted(app, ui, &app.t("invites.loading"));
                return;
            }
            let locked = app.invites.created.is_some();
            audience_cards(app, ui, locked);
            access_card(app, ui, locked);
            match app.invites.created.clone() {
                Some(created) => code_card(app, ui, &created),
                None => {
                    create_button(app, ui);
                    if let Some(failure) = app.invites.create_error.clone() {
                        failure_notice(app, ui, &failure);
                    }
                }
            }
            ui.add_space(20.0);
        });
}

/// "¿Para quién es?" and the two choices.
fn audience_cards(app: &mut App, ui: &mut Ui, locked: bool) {
    let theme = app.theme;
    let w = ui.available_width();
    let painter = ui.painter().clone();
    let legend = paint::line(
        &painter,
        &app.t("invites.form.who"),
        paint::strong(13.0),
        c(theme.text_muted),
        w,
    );
    let options = [
        (
            Audience::Guest,
            app.t("invites.form.guest"),
            app.t("invites.form.guest.hint"),
        ),
        (
            Audience::Owner,
            app.t("invites.form.owner"),
            app.t("invites.form.owner.hint"),
        ),
    ];
    let cw = ((w - 10.0) / 2.0).max(120.0);
    let text_x = 14.0 + 14.0 + 10.0;
    let text_w = cw - text_x - 14.0;
    let laid: Vec<_> = options
        .iter()
        .map(|(_, title, hint)| {
            (
                paint::line(
                    &painter,
                    title,
                    paint::strong(size::BODY),
                    c(theme.text),
                    text_w,
                ),
                paint::wrapped(
                    &painter,
                    hint,
                    paint::body(size::SMALL),
                    c(theme.text_muted),
                    text_w,
                ),
            )
        })
        .collect();
    let card_h = laid
        .iter()
        .map(|(t, h)| 12.0 + t.size().y + 2.0 + h.size().y + 12.0)
        .fold(0.0, f32::max);
    let lh = legend.size().y;
    let (area, _) = ui.allocate_exact_size(Vec2::new(w, lh + 8.0 + card_h), Sense::hover());
    painter.galley(area.min, legend, c(theme.text_muted));
    let mut picked = None;
    for (k, ((audience, _, _), (title, hint))) in options.iter().zip(laid).enumerate() {
        let r = Rect::from_min_size(
            Pos2::new(area.min.x + k as f32 * (cw + 10.0), area.min.y + lh + 8.0),
            Vec2::new(cw, card_h),
        );
        let sense = if locked {
            Sense::hover()
        } else {
            Sense::click()
        };
        let mut response = ui.interact(r, ui.scope_id().with(("audience", k)), sense);
        if !locked {
            response = response.on_hover_cursor(CursorIcon::PointingHand);
        }
        let chosen = app.invites.form.audience == *audience;
        let fill = if chosen {
            theme.selected
        } else if response.hovered() && !locked {
            theme.raised
        } else {
            theme.surface
        };
        let border = if chosen { theme.accent } else { theme.border };
        painter.rect(
            r,
            paint::radius(&theme),
            c(fill),
            Stroke::new(1.0, c(border)),
            StrokeKind::Inside,
        );
        // The radio button.
        let centre = Pos2::new(r.min.x + 14.0 + 7.0, r.min.y + 12.0 + 2.0 + 7.0);
        let ring = if chosen {
            theme.accent
        } else {
            theme.text_muted
        };
        painter.circle_stroke(centre, 6.5, Stroke::new(1.5, c(ring)));
        if chosen {
            painter.circle_filled(centre, 3.5, c(theme.accent));
        }
        let th = title.size().y;
        painter.galley(
            Pos2::new(r.min.x + text_x, r.min.y + 12.0),
            title,
            c(theme.text),
        );
        painter.galley(
            Pos2::new(r.min.x + text_x, r.min.y + 12.0 + th + 2.0),
            hint,
            c(theme.text_muted),
        );
        if response.has_focus() {
            painter.rect_stroke(
                r.expand(2.0),
                paint::radius(&theme),
                Stroke::new(2.0, c(theme.accent)),
                StrokeKind::Outside,
            );
        }
        if response.clicked() && !chosen {
            picked = Some(*audience);
        }
    }
    if let Some(audience) = picked {
        app.invites.form.audience = audience;
        app.invites.create_error = None;
    }
}

/// One item of a device's line in "Qué puede usar" or a guest's row.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Item {
    Chip(usize),
    /// "sin acceso": a guest with no port on this device.
    NoAccess,
    AddPort,
    Draft,
    Commit,
    Cancel,
}

/// Splits items of `widths` into lines: the first line has `first` px
/// (next to the device name), the others `full`. An item wider than a
/// whole line gets a line of its own.
fn flow_lines(widths: &[f32], first: f32, full: f32, gap: f32) -> Vec<Vec<usize>> {
    let mut lines: Vec<Vec<usize>> = vec![Vec::new()];
    let mut used = 0.0;
    let mut cap = first;
    for (i, w) in widths.iter().copied().enumerate() {
        let empty = lines.last().is_some_and(Vec::is_empty);
        let mut need = if empty { w } else { used + gap + w };
        if need > cap && !(empty && lines.len() > 1) {
            lines.push(Vec::new());
            cap = full;
            need = w;
        }
        if let Some(line) = lines.last_mut() {
            line.push(i);
        }
        used = need;
    }
    lines
}

fn line_width(widths: &[f32], line: &[usize], gap: f32) -> f32 {
    line.iter().map(|&i| widths[i]).sum::<f32>() + gap * line.len().saturating_sub(1) as f32
}

/// "+ Otro puerto" on a device's line.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Add {
    Offered,
    /// "Añadiendo…" while the coordinator is asked.
    Working,
    /// The device is not in the network any more.
    Hidden,
}

/// Geometry of one device in "Qué puede usar" or a guest's row.
struct DeviceLayout {
    items: Vec<Item>,
    widths: Vec<f32>,
    lines: Vec<Vec<usize>>,
    height: f32,
    add: Add,
    error: Option<std::sync::Arc<egui::Galley>>,
}

impl DeviceLayout {
    /// With the line above it and the space around.
    fn block_height(&self) -> f32 {
        1.0 + 8.0 + self.height + 10.0
    }
}

fn add_label(app: &App, add: Add) -> String {
    app.t(if add == Add::Working {
        "invites.adding"
    } else {
        "invites.form.add_port"
    })
}

fn chip_width(ui: &Ui, label: &str) -> f32 {
    let g = ui
        .painter()
        .layout_no_wrap(label.to_string(), paint::body(13.0), Color32::WHITE);
    12.0 + 13.0 + 8.0 + g.size().x + 12.0
}

fn layout_device(
    app: &App,
    ui: &Ui,
    device: &model::DeviceAccess,
    w: f32,
    add: Add,
) -> DeviceLayout {
    let texts = &app.texts;
    let mut items: Vec<Item> = (0..device.chips.len()).map(Item::Chip).collect();
    let mut widths: Vec<f32> = device
        .chips
        .iter()
        .map(|chip| chip_width(ui, &chip.label(texts)))
        .collect();
    if device.chips.is_empty() {
        let g = ui.painter().layout_no_wrap(
            texts.t("devices.access.none"),
            paint::body(13.0),
            Color32::WHITE,
        );
        items.push(Item::NoAccess);
        widths.push(g.size().x);
    }
    if device.draft.is_some() {
        items.extend([Item::Draft, Item::Commit, Item::Cancel]);
        widths.push(DRAFT_W);
        widths.push(small_width(ui, &texts.t("invites.form.add"), Small::Link));
        widths.push(small_width(ui, &texts.t("invites.cancel"), Small::Link));
    } else if add != Add::Hidden {
        items.push(Item::AddPort);
        widths.push(small_width(ui, &add_label(app, add), Small::Link));
    }
    let name_w = ui
        .painter()
        .layout_no_wrap(
            device.name.clone(),
            paint::strong(size::BODY),
            Color32::WHITE,
        )
        .size()
        .x;
    let name_keep = name_w.min(w * 0.45).max(80.0);
    let lines = flow_lines(&widths, w - name_keep - 12.0, w, GAP);
    let n = lines.len() as f32;
    let mut height = n * LINE_H + (n - 1.0) * GAP;
    let error = device.error.map(|e| {
        paint::wrapped(
            ui.painter(),
            &e.text(texts),
            paint::body(size::SMALL),
            c(app.theme.warn),
            w,
        )
    });
    if let Some(g) = &error {
        height += 6.0 + g.size().y;
    }
    DeviceLayout {
        items,
        widths,
        lines,
        height,
        add,
        error,
    }
}

/// A port a guest has: the player chips' pill with an x in the danger
/// colour (a drawn shape, as every icon). As wide as [`chip_width`].
fn paint_port_chip(
    ui: &Ui,
    theme: &Theme,
    rect: Rect,
    response: &Response,
    label: &str,
    enabled: bool,
) {
    let painter = ui.painter();
    let pill = CornerRadius::same((rect.height() / 2.0) as u8);
    let border = if enabled && response.hovered() {
        theme.danger
    } else {
        theme.border
    };
    painter.rect(
        rect,
        pill,
        c(theme.raised),
        Stroke::new(1.0, c(border)),
        StrokeKind::Inside,
    );
    let dim = |colour: Color32| {
        if enabled {
            colour
        } else {
            colour.gamma_multiply(0.6)
        }
    };
    let fg = dim(c(theme.text));
    let g = painter.layout_no_wrap(label.to_string(), paint::body(13.0), fg);
    paint::galley_mid(painter, g, rect.min.x + 12.0, rect.center().y, fg);
    let centre = Pos2::new(rect.max.x - 12.0 - 6.5, rect.center().y);
    let stroke = Stroke::new(1.6, dim(c(theme.danger)));
    for (dx, dy) in [(4.0, 4.0), (4.0, -4.0)] {
        painter.line_segment(
            [centre - Vec2::new(dx, dy), centre + Vec2::new(dx, dy)],
            stroke,
        );
    }
    if response.has_focus() {
        painter.rect_stroke(
            rect.expand(2.0),
            pill,
            Stroke::new(2.0, c(theme.accent)),
            StrokeKind::Outside,
        );
    }
}

fn paint_chip(ui: &Ui, theme: &Theme, rect: Rect, response: &Response, label: &str, on: bool) {
    let painter = ui.painter();
    let (fill, border, fg) = if on {
        (theme.chip_on(), theme.accent, theme.text)
    } else {
        (theme.raised, theme.border, theme.text_muted)
    };
    let border = if response.hovered() && !on {
        theme.text_muted
    } else {
        border
    };
    let pill = CornerRadius::same((rect.height() / 2.0) as u8);
    painter.rect(
        rect,
        pill,
        c(fill),
        Stroke::new(1.0, c(border)),
        StrokeKind::Inside,
    );
    let bx = Rect::from_min_size(
        Pos2::new(rect.min.x + 12.0, rect.center().y - 6.5),
        Vec2::splat(13.0),
    );
    if on {
        painter.rect_filled(bx, CornerRadius::same(3), c(theme.accent));
        let p = |x: f32, y: f32| bx.min + Vec2::new(x, y);
        painter.add(egui::Shape::line(
            vec![p(3.0, 6.8), p(5.5, 9.3), p(10.0, 4.0)],
            Stroke::new(1.8, c(theme.on_button)),
        ));
    } else {
        painter.rect(
            bx,
            CornerRadius::same(3),
            c(theme.bg),
            Stroke::new(1.2, c(theme.text_muted)),
            StrokeKind::Inside,
        );
    }
    let g = painter.layout_no_wrap(label.to_string(), paint::body(13.0), c(fg));
    paint::galley_mid(painter, g, bx.max.x + 8.0, rect.center().y, c(fg));
    if response.has_focus() {
        painter.rect_stroke(
            rect.expand(2.0),
            pill,
            Stroke::new(2.0, c(theme.accent)),
            StrokeKind::Outside,
        );
    }
}

/// What happened in one device's line.
enum Action {
    /// A chip was clicked: this port.
    Chip(u16),
    Open,
    /// The field's new text.
    Typed(String),
    Commit,
    Cancel,
}

/// What a device's chips are for.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Chips {
    /// The new-invite form: on or off.
    Toggle,
    /// A guest's row: a click asks to take the port away.
    Remove,
}

/// Where and how a device's lines are drawn.
struct Lines {
    /// Tells the same device apart in several rows (the guest's id).
    salt: u64,
    x0: f32,
    x1: f32,
    chips: Chips,
    locked: bool,
    /// Give the open field the keyboard.
    focus: bool,
}

/// One device at `y`: a line above, its name at the left and its items at
/// the right, then why a typed port was not added.
/// [`DeviceLayout::block_height`] high.
fn device_lines(
    app: &App,
    ui: &mut Ui,
    device: &model::DeviceAccess,
    l: &DeviceLayout,
    y: f32,
    how: &Lines,
) -> Vec<Action> {
    let theme = app.theme;
    let painter = ui.painter().clone();
    let (x0, x1, locked) = (how.x0, how.x1, how.locked);
    let enter = ui.input(|i| i.key_pressed(Key::Enter));
    let escape = ui.input(|i| i.key_pressed(Key::Escape));
    let mut actions = Vec::new();
    paint::hline(&painter, x0, x1, y, c(theme.border));
    let y = y + 1.0 + 8.0;
    let name = paint::line(
        &painter,
        &device.name,
        paint::strong(size::BODY),
        c(theme.text),
        (x1 - x0) * 0.6,
    );
    paint::galley_mid(&painter, name, x0, y + LINE_H / 2.0, c(theme.text));
    for (n, line) in l.lines.iter().enumerate() {
        let ly = y + n as f32 * (LINE_H + GAP);
        let mut x = x1 - line_width(&l.widths, line, GAP);
        for &i in line {
            let iw = l.widths[i];
            let mid = ly + LINE_H / 2.0;
            let chip_rect =
                Rect::from_min_size(Pos2::new(x, mid - CHIP_H / 2.0), Vec2::new(iw, CHIP_H));
            let line_rect =
                Rect::from_min_size(Pos2::new(x, mid - LINE_H / 2.0), Vec2::new(iw, LINE_H));
            match l.items[i] {
                Item::Chip(k) => {
                    let chip = device.chips[k];
                    let sense = if locked {
                        Sense::hover()
                    } else {
                        Sense::click()
                    };
                    let id = ui
                        .scope_id()
                        .with(("chip", how.salt, device.id.0, chip.port));
                    let mut resp = ui.interact(chip_rect, id, sense);
                    if !locked {
                        resp = resp.on_hover_cursor(CursorIcon::PointingHand);
                    }
                    let label = chip.label(&app.texts);
                    match how.chips {
                        Chips::Toggle => {
                            paint_chip(ui, &theme, chip_rect, &resp, &label, chip.on);
                        }
                        Chips::Remove => {
                            paint_port_chip(ui, &theme, chip_rect, &resp, &label, !locked);
                            resp = resp.on_hover_text(app.texts.tf(
                                "invites.port_remove.hint",
                                &[("port", &chip.port.to_string()), ("device", &device.name)],
                            ));
                        }
                    }
                    if resp.clicked() {
                        actions.push(Action::Chip(chip.port));
                    }
                }
                Item::NoAccess => {
                    let g = painter.layout_no_wrap(
                        app.t("devices.access.none"),
                        paint::body(13.0),
                        c(theme.text_muted),
                    );
                    paint::galley_mid(&painter, g, x, mid, c(theme.text_muted));
                }
                Item::AddPort => {
                    if small_button(
                        ui,
                        &theme,
                        line_rect,
                        ("add-port", how.salt, device.id.0),
                        &add_label(app, l.add),
                        Small::Link,
                        !locked && l.add == Add::Offered,
                    ) {
                        actions.push(Action::Open);
                    }
                }
                Item::Draft => {
                    let mut dui = ui.new_child(
                        UiBuilder::new()
                            .id_salt(("draft", how.salt, device.id.0))
                            .max_rect(chip_rect)
                            .layout(Layout::left_to_right(Align::Center)),
                    );
                    let mut text = device.draft.clone().unwrap_or_default();
                    let edit = TextEdit::singleline(&mut text)
                        .hint_text(app.t("invites.form.port_hint"))
                        .font(paint::body(13.0))
                        .char_limit(6)
                        .desired_width(iw - 12.0);
                    let resp = dui.add(edit);
                    if how.focus {
                        resp.request_focus();
                    }
                    if resp.changed() {
                        actions.push(Action::Typed(text));
                    }
                    if escape && (resp.has_focus() || resp.lost_focus()) {
                        actions.push(Action::Cancel);
                    } else if enter && resp.lost_focus() {
                        actions.push(Action::Commit);
                    }
                }
                Item::Commit | Item::Cancel => {
                    let commit = l.items[i] == Item::Commit;
                    let text = app.t(if commit {
                        "invites.form.add"
                    } else {
                        "invites.cancel"
                    });
                    if small_button(
                        ui,
                        &theme,
                        line_rect,
                        (
                            if commit { "commit" } else { "cancel" },
                            how.salt,
                            device.id.0,
                        ),
                        &text,
                        Small::Link,
                        !locked,
                    ) {
                        actions.push(if commit {
                            Action::Commit
                        } else {
                            Action::Cancel
                        });
                    }
                }
            }
            x += iw + GAP;
        }
    }
    if let Some(g) = &l.error {
        let ey = y + l.height - g.size().y;
        painter.galley(Pos2::new(x0, ey), g.clone(), c(theme.warn));
    }
    actions
}

/// "Qué puede usar": per owner device its port chips, then what the code
/// will allow.
fn access_card(app: &mut App, ui: &mut Ui, locked: bool) {
    let theme = app.theme;
    let w = ui.available_width();
    let inner_w = w - 32.0;
    let painter = ui.painter().clone();
    let title = paint::line(
        &painter,
        &app.t("invites.form.access"),
        paint::strong(13.0),
        c(theme.text_muted),
        inner_w,
    );
    let summary = paint::wrapped(
        &painter,
        &app.invites.form.summary(&app.texts),
        paint::body(size::SMALL),
        c(theme.text_muted),
        inner_w,
    );
    let guest = app.invites.form.audience == Audience::Guest;
    let layouts: Vec<DeviceLayout> = if guest {
        app.invites
            .form
            .devices
            .iter()
            .map(|d| layout_device(app, ui, d, inner_w, Add::Offered))
            .collect()
    } else {
        Vec::new()
    };
    let mut h = 14.0 + title.size().y + 10.0;
    h += layouts.iter().map(DeviceLayout::block_height).sum::<f32>();
    h += summary.size().y + 14.0;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, h), Sense::hover());
    painter.rect(
        rect,
        paint::radius(&theme),
        c(theme.surface),
        Stroke::new(1.0, c(theme.border)),
        StrokeKind::Inside,
    );
    let x0 = rect.min.x + 16.0;
    let x1 = rect.max.x - 16.0;
    let mut y = rect.min.y + 14.0;
    let th = title.size().y;
    painter.galley(Pos2::new(x0, y), title, c(theme.text_muted));
    y += th + 10.0;

    let mut actions: Vec<(DeviceId, Action)> = Vec::new();
    let devices = app.invites.form.devices.clone();
    for (device, l) in devices.iter().zip(&layouts) {
        let focus = device.draft.is_some() && std::mem::take(&mut app.invites.focus_draft);
        let lines = Lines {
            salt: 0,
            x0,
            x1,
            chips: Chips::Toggle,
            locked,
            focus,
        };
        for action in device_lines(app, ui, device, l, y, &lines) {
            actions.push((device.id, action));
        }
        y += l.block_height();
    }
    painter.galley(Pos2::new(x0, y), summary, c(theme.text_muted));

    if locked {
        return;
    }
    for (device, action) in actions {
        let form = &mut app.invites.form;
        match action {
            Action::Chip(port) => form.toggle(device, port),
            Action::Typed(text) => {
                if let Some(d) = form.devices.iter_mut().find(|d| d.id == device) {
                    if d.draft.is_some() {
                        d.draft = Some(text);
                    }
                }
                continue;
            }
            Action::Open => {
                form.open_draft(device);
                app.invites.focus_draft = true;
            }
            Action::Commit => {
                if form.commit_draft(device).is_err() {
                    app.invites.focus_draft = true;
                }
            }
            Action::Cancel => form.close_draft(device),
        }
        app.invites.create_error = None;
    }
}

/// "Crear código".
fn create_button(app: &mut App, ui: &mut Ui) {
    let theme = app.theme;
    let creating = app.invites.creating();
    let role = app.invites.form.role();
    let enabled = role.is_some() && !creating;
    let text = app.t(if creating {
        "invites.form.creating"
    } else {
        "invites.form.create"
    });
    let bw = paint::button_width(ui, &text, false);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(bw, layout::BUTTON_H), Sense::hover());
    if enabled {
        let r = ui
            .interact(rect, ui.scope_id().with("invites-create"), Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand);
        paint::paint_button(ui, &theme, rect, &r, &text, None, true);
        if r.clicked() {
            if let Some(role) = role {
                app.invites.create_error = None;
                app.invites.send(Job::Create(role));
            }
        }
    } else {
        // Off: the secondary look with muted text.
        let painter = ui.painter();
        painter.rect(
            rect,
            paint::radius(&theme),
            c(theme.raised),
            Stroke::new(1.0, c(theme.border)),
            StrokeKind::Inside,
        );
        let g = painter.layout_no_wrap(text, paint::strong(size::BODY), c(theme.text_muted));
        paint::galley_mid(
            painter,
            g,
            rect.min.x + 15.0,
            rect.center().y,
            c(theme.text_muted),
        );
    }
}

/// "Código listo": the code (selectable), "Copiar código" and how to send
/// it.
fn code_card(app: &mut App, ui: &mut Ui, created: &Created) {
    let theme = app.theme;
    let w = ui.available_width();
    let inner_w = w - 32.0;
    let painter = ui.painter().clone();
    let ready = paint::line(
        &painter,
        &app.t("invites.code.ready"),
        paint::strong(size::BODY),
        c(theme.text),
        inner_w * 0.5,
    );
    let terms = paint::line(
        &painter,
        &app.t("invites.code.terms"),
        paint::body(size::SMALL),
        c(theme.text_muted),
        inner_w - ready.size().x - 16.0 - 12.0,
    );
    let copy = app.t("invites.code.copy");
    let bw = paint::button_width(ui, &copy, true);
    let box_w = (inner_w - bw - 10.0).max(120.0);
    let mut job = LayoutJob::single_section(
        created.code.clone(),
        TextFormat::simple(FontId::monospace(13.0), c(theme.text)),
    );
    job.wrap.max_width = box_w - 28.0;
    job.wrap.break_anywhere = true;
    let code = painter.layout_job(job);
    let box_h = (code.size().y + 24.0).max(layout::BUTTON_H);
    let hint = paint::wrapped(
        &painter,
        &app.t(if created.for_owner {
            "invites.code.hint.owner"
        } else {
            "invites.code.hint.guest"
        }),
        paint::body(13.0),
        c(theme.text_muted),
        inner_w,
    );
    let head_h = ready.size().y.max(terms.size().y);
    let h = 14.0 + head_h + 10.0 + box_h + 10.0 + hint.size().y + 14.0;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, h), Sense::hover());
    painter.rect(
        rect,
        paint::radius(&theme),
        c(theme.surface),
        Stroke::new(1.0, c(theme.accent)),
        StrokeKind::Inside,
    );
    let x0 = rect.min.x + 16.0;
    let x1 = rect.max.x - 16.0;
    let mut y = rect.min.y + 14.0;
    let mid = y + head_h / 2.0;
    paint::dot(&painter, Pos2::new(x0 + 4.5, mid), c(theme.ok));
    paint::galley_mid(&painter, ready, x0 + 9.0 + 8.0, mid, c(theme.text));
    let tx = x1 - terms.size().x;
    paint::galley_mid(&painter, terms, tx, mid, c(theme.text_muted));
    y += head_h + 10.0;

    // The code: selectable, on the darkest surface, in a box.
    let code_rect = Rect::from_min_size(Pos2::new(x0, y), Vec2::new(box_w, box_h));
    painter.rect(
        code_rect,
        paint::radius(&theme),
        c(theme.title_bar),
        Stroke::new(1.0, c(theme.border)),
        StrokeKind::Inside,
    );
    let text_rect = code_rect.shrink2(Vec2::new(14.0, 12.0));
    let mut cui = ui.new_child(
        UiBuilder::new()
            .id_salt("invite-code")
            .max_rect(text_rect)
            .layout(Layout::top_down(Align::Min)),
    );
    cui.add(Label::new(code).selectable(true));

    let brect = Rect::from_min_size(Pos2::new(x1 - bw, y), Vec2::new(bw, box_h));
    let r = ui
        .interact(brect, ui.scope_id().with("invite-copy"), Sense::click())
        .on_hover_cursor(CursorIcon::PointingHand);
    paint::paint_button(ui, &theme, brect, &r, &copy, Some(Icon::Copy), true);
    if r.clicked() {
        ui.ctx().copy_text(created.code.clone());
        let note = app.t("invites.code.copied");
        app.toast(note);
    }
    y += box_h + 10.0;
    painter.galley(Pos2::new(x0, y), hint, c(theme.text_muted));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn items_flow_next_to_the_name_then_below() {
        // Everything fits next to the name.
        assert_eq!(
            flow_lines(&[100.0, 80.0], 200.0, 400.0, 8.0),
            vec![vec![0, 1]]
        );
        // The second item goes below, on a full line.
        assert_eq!(
            flow_lines(&[100.0, 80.0, 60.0], 150.0, 400.0, 8.0),
            vec![vec![0], vec![1, 2]]
        );
        // Nothing fits next to the name: the first line stays empty.
        assert_eq!(
            flow_lines(&[300.0, 50.0], 120.0, 400.0, 8.0),
            vec![vec![], vec![0, 1]]
        );
        // An item wider than a full line still gets placed, alone.
        assert_eq!(
            flow_lines(&[500.0, 50.0], 120.0, 400.0, 8.0),
            vec![vec![], vec![0], vec![1]]
        );
        assert_eq!(line_width(&[100.0, 80.0, 60.0], &[1, 2], 8.0), 148.0);
        assert_eq!(line_width(&[100.0], &[], 8.0), 0.0);
    }
}
