//! "Archivos › Explorar" (P3-04), drawn to match the mockups
//! `Explorador.dc.html` and `Papelera.dc.html`: the owner's devices and
//! their shares at the left; at the right the folder ([`list`]) or the
//! trash ([`trash`]) and the transfers ([`transfers`]); questions on top
//! ([`dialogs`], [`quit`]).
//!
//! What is shown and what happens is decided in
//! [`crate::files::explorer`]. Everything here takes a [`Cx`] instead of
//! the app, so the tests can draw it without a window.

mod dialogs;
mod list;
pub mod quit;
#[cfg(test)]
mod tests;
mod transfers;
mod trash;

use std::sync::Arc;

use eframe::egui::{
    self, CornerRadius, CursorIcon, Pos2, Rect, Response, Role, ScrollArea, Sense, Stroke,
    StrokeKind, Ui, Vec2, WidgetInfo,
};

use super::files::{ring, text, Look};
use super::paint::{self, c};
use super::screens::child;
use super::App;
use crate::files::explorer::devices::{network, peer_note, Peer};
use crate::files::explorer::listing::Why;
use crate::files::explorer::names;
use crate::files::explorer::state::{Explorer, Place, ShareRef, Showing};
use crate::files::explorer::texts;
use crate::i18n::Texts;
use crate::icons::Icon;
use crate::theme::{size, Rgb, Theme};
use crate::view::Dot;

/// The left column, with the title, the tabs and the devices.
pub const TREE_W: f32 = 250.0;
const BUTTON_H: f32 = 36.0;
/// Buttons inside a transfer's row.
const SMALL_BUTTON_H: f32 = 30.0;

/// What drawing needs besides the explorer.
#[derive(Clone, Copy)]
pub struct Cx<'a> {
    pub theme: Theme,
    pub t: &'a Texts,
    pub now: u64,
}

impl Cx<'_> {
    fn t(&self, key: &str) -> String {
        self.t.t(key)
    }

    fn tf(&self, key: &str, args: &[(&str, &str)]) -> String {
        self.t.tf(key, args)
    }
}

/// The explorer and what only the window needs to know about it.
pub struct State {
    pub ex: Explorer,
    pub quit: quit::Quit,
    dialogs: dialogs::Dialogs,
    list: list::Keys,
}

impl State {
    pub fn new(wake: Arc<dyn Fn() + Send + Sync>) -> State {
        State {
            ex: Explorer::new(wake),
            quit: quit::Quit::default(),
            dialogs: dialogs::Dialogs::default(),
            list: list::Keys::default(),
        }
    }
}

/// Every frame, also while the window is hidden: the transfers go on.
/// `open`: the person can see the explorer.
pub fn tick(app: &mut App, open: bool) {
    let now = app.now();
    if super::guest::shown(app) {
        app.explorer.ex.close();
        return;
    }
    let owner = super::invites::visible(app);
    let network = network(app.status.as_ref(), owner, now);
    let open = open && super::files::explorer_open(app);
    for note in app.explorer.ex.tick(&app.texts, network, open, now) {
        app.toast(note);
    }
}

/// The devices (under the tabs) and the right side.
pub fn draw(s: &mut State, cx: &Cx, ui: &mut Ui, left: Rect, right: Rect) {
    tree(s, cx, ui, left);
    main(s, cx, ui, right);
    dialogs::show(s, cx, ui);
}

// --------------------------------------------------------------- widgets

/// A button of the explorer. One that cannot be used says why when the
/// mouse is on it.
struct Button<'a> {
    label: &'a str,
    icon: Option<Icon>,
    look: Look,
    /// Why it cannot be used.
    off: Option<String>,
}

impl<'a> Button<'a> {
    fn new(label: &'a str) -> Self {
        Button {
            label,
            icon: None,
            look: Look::Plain,
            off: None,
        }
    }

    fn icon(mut self, icon: Icon) -> Self {
        self.icon = Some(icon);
        self
    }

    fn look(mut self, look: Look) -> Self {
        self.look = look;
        self
    }

    fn off(mut self, why: Option<String>) -> Self {
        self.off = why;
        self
    }

    fn width(&self, ui: &Ui) -> f32 {
        let icon = if self.icon.is_some() { 23.0 } else { 0.0 };
        super::files::button_width(ui, self.label) + icon
    }

    fn put(
        &self,
        cx: &Cx,
        ui: &Ui,
        rect: Rect,
        salt: impl std::hash::Hash + std::fmt::Debug,
    ) -> Response {
        let theme = &cx.theme;
        let on = self.off.is_none();
        let sense = if on { Sense::click() } else { Sense::hover() };
        let id = ui.scope_id().with(("explorer-button", salt));
        let mut r = ui.interact(rect, id, sense);
        r.widget_info(|| WidgetInfo::labeled(Role::Button, on, self.label));
        r = match &self.off {
            None => r.on_hover_cursor(CursorIcon::PointingHand),
            Some(why) => r.on_hover_text(why),
        };
        let (fill, border, fg) = self.look.colours(theme, on);
        let fill = if on && r.hovered() {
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
        let icon_w = if self.icon.is_some() { 23.0 } else { 0.0 };
        let font = paint::strong(size::DETAIL);
        let g = paint::line(
            painter,
            self.label,
            font,
            c(fg),
            rect.width() - 8.0 - icon_w,
        );
        let x = rect.center().x - (g.size().x + icon_w) / 2.0;
        if let Some(which) = self.icon {
            let at = Pos2::new(x + 8.0, rect.center().y);
            let at = Rect::from_center_size(at, Vec2::splat(16.0));
            paint::icon(painter, which, at, c(fg));
        }
        paint::galley_mid(painter, g, x + icon_w, rect.center().y, c(fg));
        ring(ui, theme, &r, rect);
        r
    }

    fn clicked(
        &self,
        cx: &Cx,
        ui: &Ui,
        rect: Rect,
        salt: impl std::hash::Hash + std::fmt::Debug,
    ) -> bool {
        self.put(cx, ui, rect, salt).clicked() && self.off.is_none()
    }
}

/// An underlined link whose right end is at `right`; its left end and
/// whether it was clicked.
fn link_right(cx: &Cx, ui: &Ui, right: Pos2, label: &str, salt: &str, colour: Rgb) -> (f32, bool) {
    let painter = ui.painter();
    let g = painter.layout_no_wrap(label.to_string(), paint::body(13.0), c(colour));
    let rect = Rect::from_min_size(
        Pos2::new(right.x - g.size().x, right.y - g.size().y / 2.0),
        g.size(),
    );
    let id = ui.scope_id().with(("explorer-link", salt));
    let r = ui
        .interact(rect.expand2(Vec2::new(4.0, 5.0)), id, Sense::click())
        .on_hover_cursor(CursorIcon::PointingHand);
    r.widget_info(|| WidgetInfo::labeled(Role::Link, true, label));
    painter.galley(rect.min, g, c(colour));
    if r.hovered() || r.has_focus() {
        let line = Stroke::new(1.0, c(colour));
        painter.hline(rect.x_range(), rect.max.y + 1.0, line);
    }
    ring(ui, &cx.theme, &r, rect.expand(3.0));
    (rect.min.x, r.clicked())
}

/// A card with a dot, a title and a text; its button, if clicked.
fn card(cx: &Cx, ui: &mut Ui, dot: Dot, title: &str, body: &str, button: Option<&str>) -> bool {
    let theme = &cx.theme;
    let mut clicked = false;
    super::files::framed(ui, theme, theme.border, 16, |ui| {
        ui.spacing_mut().item_spacing.y = 6.0;
        let w = ui.available_width();
        let painter = ui.painter().clone();
        let font = paint::strong(size::BODY);
        let g = paint::wrapped(&painter, title, font, c(theme.text), w - 18.0);
        let first = g.rows.first().map_or(16.0, |r| r.height());
        let (r, _) = ui.allocate_exact_size(Vec2::new(w, g.size().y), Sense::hover());
        let at = r.min + Vec2::new(4.5, first / 2.0);
        paint::dot(&painter, at, paint::dot_colour(theme, dot));
        painter.galley(r.min + Vec2::new(18.0, 0.0), g, c(theme.text));
        text(ui, body, paint::body(size::DETAIL), c(theme.text_muted));
        if let Some(label) = button {
            ui.add_space(6.0);
            let b = Button::new(label);
            let size = Vec2::new(b.width(ui), BUTTON_H);
            let (r, _) = ui.allocate_exact_size(size, Sense::hover());
            clicked = b.clicked(cx, ui, r, ("card", title));
        }
    });
    clicked
}

fn off(cx: &Cx, why: Option<Why>) -> Option<String> {
    why.map(|w| cx.t(w.key()))
}

/// The accent bar and the fill of what is chosen.
fn chosen(cx: &Cx, painter: &egui::Painter, rect: Rect, round: CornerRadius) {
    painter.rect_filled(rect, round, c(cx.theme.raised));
    let bar = Rect::from_min_size(rect.min, Vec2::new(3.0, rect.height()));
    painter.rect_filled(bar, CornerRadius::same(1), c(cx.theme.accent));
}

/// Several lines at the bottom right, buttons from right to left; the
/// number of the one that was clicked.
fn buttons_right(cx: &Cx, ui: &mut Ui, salt: &str, buttons: &[Button]) -> Option<usize> {
    let w = ui.available_width();
    let widths: Vec<f32> = buttons.iter().map(|b| b.width(ui).min(w)).collect();
    let (at, h) = paint::flow(&widths, w, BUTTON_H, 10.0);
    let (area, _) = ui.allocate_exact_size(Vec2::new(w, h), Sense::hover());
    // All in one line: at the right. Otherwise from the left.
    let one = h <= BUTTON_H;
    let used = widths.iter().sum::<f32>() + 10.0 * (widths.len().max(1) - 1) as f32;
    let shift = if one { w - used } else { 0.0 };
    let mut clicked = None;
    for (n, button) in buttons.iter().enumerate() {
        let min = area.min + at[n] + Vec2::new(shift, 0.0);
        let rect = Rect::from_min_size(min, Vec2::new(widths[n], BUTTON_H));
        if button.clicked(cx, ui, rect, (salt, n)) {
            clicked = Some(n);
        }
    }
    clicked
}

// ----------------------------------------------------------- the devices

fn tree(s: &mut State, cx: &Cx, ui: &mut Ui, area: Rect) {
    let theme = &cx.theme;
    let legend_h = 46.0;
    let list = Rect::from_min_max(area.min, area.max - Vec2::new(0.0, legend_h + 8.0));
    let mut go = None;
    let mut inner = child(ui, list, "explorer-tree");
    ScrollArea::vertical()
        .id_salt("explorer-tree")
        .auto_shrink([false, false])
        .show(&mut inner, |ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            let peers = s.ex.network().map(|n| n.peers.clone()).unwrap_or_default();
            for (n, peer) in peers.iter().enumerate() {
                if n > 0 {
                    ui.add_space(8.0);
                }
                go = device(s, cx, ui, peer).or(go.take());
            }
        });
    if let Some(place) = go {
        s.ex.go(place);
    }
    let painter = ui.painter();
    for (n, read_only) in [true, false].into_iter().enumerate() {
        let y = area.max.y - legend_h + 10.0 + n as f32 * 22.0;
        let (icon, key, colour) = mode(theme, read_only);
        let at = Rect::from_center_size(Pos2::new(area.min.x + 12.5, y), Vec2::splat(13.0));
        paint::icon(painter, icon, at, c(colour));
        let font = paint::body(size::SMALL);
        let g = paint::line(painter, &cx.t(key), font, c(theme.text_muted), 190.0);
        paint::galley_mid(painter, g, area.min.x + 26.0, y, c(theme.text_muted));
    }
}

/// A share's mode: its icon, its words, the icon's colour.
fn mode(theme: &Theme, read_only: bool) -> (Icon, &'static str, Rgb) {
    if read_only {
        (Icon::Lock, "files.mode.read_only", theme.text_muted)
    } else {
        (Icon::Pencil, "files.mode.read_write", theme.accent)
    }
}

/// A row of the tree that can be clicked and focused.
fn tree_row(
    ui: &mut Ui,
    h: f32,
    salt: impl std::hash::Hash + std::fmt::Debug,
    label: &str,
) -> (Rect, Response) {
    let w = ui.available_width();
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, h), Sense::hover());
    let id = egui::Id::unique("explorer-tree").with(salt);
    let r = ui
        .interact(rect, id, Sense::click())
        .on_hover_cursor(CursorIcon::PointingHand);
    r.widget_info(|| WidgetInfo::labeled(Role::TreeItem, true, label));
    if r.gained_focus() {
        r.scroll_to_me(None);
    }
    (rect, r)
}

fn device(s: &State, cx: &Cx, ui: &mut Ui, peer: &Peer) -> Option<Place> {
    let theme = &cx.theme;
    let mut go = None;
    let name = names::show(&peer.name);
    let (rect, r) = tree_row(ui, 30.0, ("device", peer.id.0), &name);
    let painter = ui.painter().clone();
    if *s.ex.place() == Place::Device(peer.id) {
        chosen(cx, &painter, rect, paint::radius(theme));
    } else if r.hovered() {
        painter.rect_filled(rect, paint::radius(theme), c(theme.raised));
    }
    let mid = rect.center().y;
    let (dot, note) = peer_note(cx.t, peer, cx.now);
    let at = Pos2::new(rect.min.x + 12.0, mid);
    painter.circle_filled(at, 4.0, paint::dot_colour(theme, dot));
    let small = paint::body(12.0);
    let g = paint::line(&painter, &note, small.clone(), c(theme.text_muted), 110.0);
    let note_x = rect.max.x - 8.0 - g.size().x;
    paint::galley_mid(&painter, g, note_x, mid, c(theme.text_muted));
    let room = note_x - rect.min.x - 32.0;
    let g = paint::line(&painter, &name, paint::strong(13.0), c(theme.text), room);
    paint::galley_mid(&painter, g, rect.min.x + 24.0, mid, c(theme.text));
    ring(ui, theme, &r, rect.shrink(2.0));
    if r.clicked() {
        go = Some(Place::Device(peer.id));
    }

    let load = s.ex.shares(peer.id);
    let shares = load.and_then(|l| l.value.as_deref()).unwrap_or_default();
    // What there is instead of shares.
    let instead = match load {
        Some(l) if l.error.is_some() && peer.online && shares.is_empty() => {
            Some("files.explore.shares.failed")
        }
        Some(l) if l.value.is_some() && shares.is_empty() => Some("files.explore.shares.none"),
        Some(l) if l.is_busy() && shares.is_empty() => Some("files.explore.loading"),
        _ => None,
    };
    if let Some(key) = instead {
        let size = Vec2::new(ui.available_width(), 24.0);
        let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
        let room = rect.width() - 32.0;
        let g = paint::line(&painter, &cx.t(key), small, c(theme.text_muted), room);
        let x = rect.min.x + 24.0;
        paint::galley_mid(&painter, g, x, rect.center().y, c(theme.text_muted));
    }
    for share in shares {
        let at = ShareRef {
            device: peer.id,
            share: share.id.clone(),
        };
        let shown = names::show(&share.name);
        let (rect, r) = tree_row(ui, 34.0, ("share", peer.id.0, &share.id), &shown);
        let here = s.ex.current() == Some(&at);
        if here {
            chosen(cx, &painter, rect, CornerRadius::same(theme.radius.min(7)));
        } else if r.hovered() {
            painter.rect_filled(rect, paint::radius(theme), c(theme.raised));
        }
        let mid = rect.center().y;
        let (icon, _, colour) = mode(theme, share.read_only);
        let icon_at = Pos2::new(rect.min.x + 31.5, mid);
        let icon_at = Rect::from_center_size(icon_at, Vec2::splat(15.0));
        paint::icon(&painter, icon, icon_at, c(colour));
        let (font, colour) = match (here, peer.online) {
            (true, _) => (paint::strong(size::DETAIL), c(theme.text)),
            (false, true) => (paint::body(size::DETAIL), c(theme.text)),
            (false, false) => (paint::body(size::DETAIL), c(theme.text_muted)),
        };
        let g = paint::line(&painter, &shown, font, colour, rect.width() - 56.0);
        paint::galley_mid(&painter, g, rect.min.x + 47.0, mid, colour);
        ring(ui, theme, &r, rect.shrink(2.0));
        if r.clicked() {
            go = Some(Place::Folder {
                at,
                path: Default::default(),
            });
        }
    }
    go
}

// -------------------------------------------------------- the right side

fn main(s: &mut State, cx: &Cx, ui: &mut Ui, area: Rect) {
    let panel_h = transfers::height(s, area.width()).min(area.height() / 2.0);
    let split = area.max.y - panel_h;
    let above = Rect::from_min_max(area.min, Pos2::new(area.max.x, split));
    if panel_h > 0.0 {
        let panel = Rect::from_min_max(Pos2::new(area.min.x, split), area.max);
        transfers::panel(s, cx, ui, panel);
    }
    // Whatever is up there never runs into the transfers.
    let ui = &mut child(ui, above, "explorer-main");
    ui.set_clip_rect(above.intersect(ui.clip_rect()));
    match s.ex.place() {
        Place::Trash(_) => trash::screen(s, cx, ui, above),
        Place::Folder { .. } => list::screen(s, cx, ui, above),
        _ => {
            let body = Rect::from_min_max(above.min + Vec2::new(20.0, 20.0), above.max);
            instead(s, cx, ui, body);
        }
    }
}

/// The card that stands where there is no list.
fn instead(s: &mut State, cx: &Cx, ui: &mut Ui, area: Rect) {
    let device = s.ex.place().device();
    let name = device.map(|d| s.ex.device_name(d)).unwrap_or_default();
    let with = |key: &str| cx.tf(key, &[("device", &name)]);
    let retry = cx.t("files.explore.retry");
    let (dot, title, body, button) = match s.ex.showing() {
        Showing::Content => return,
        Showing::Loading => {
            let font = paint::body(size::BODY);
            let mut ui = child(ui, area, "explorer-loading");
            let words = cx.t("files.explore.loading");
            text(&mut ui, &words, font, c(cx.theme.text_muted));
            return;
        }
        Showing::NoNetwork => (
            Dot::Warn,
            cx.t("files.explore.no_network.title"),
            cx.t("files.explore.no_network.body"),
            None,
        ),
        Showing::NoDevices => (
            Dot::Offline,
            cx.t("files.explore.no_devices.title"),
            cx.t("files.explore.no_devices.body"),
            None,
        ),
        Showing::Choose => (
            Dot::Ok,
            cx.t("files.explore.choose.title"),
            cx.t("files.explore.choose.body"),
            None,
        ),
        Showing::NoShares => (
            Dot::Offline,
            with("files.explore.no_shares.title"),
            cx.t("files.explore.no_shares.body"),
            Some(retry),
        ),
        Showing::Offline => (
            Dot::Offline,
            with("files.explore.offline.title"),
            cx.t("files.explore.offline.body"),
            Some(retry),
        ),
        Showing::Failed(e) => {
            let (title, body) = texts::cannot_show(cx.t, &e, &name);
            (Dot::Warn, title, body, Some(retry))
        }
        Showing::Empty => {
            let (title, body) = match s.ex.place() {
                Place::Trash(_) => ("files.trash.nothing.title", "files.trash.nothing.body"),
                Place::Folder { at, .. } if s.ex.is_read_only(at) => {
                    ("files.explore.empty.title", "files.explore.empty.read_only")
                }
                _ => ("files.explore.empty.title", "files.explore.empty.body"),
            };
            (Dot::Offline, cx.t(title), cx.t(body), None)
        }
    };
    let area = Rect::from_min_max(area.min, Pos2::new(area.max.x - 20.0, area.max.y));
    let mut ui = child(ui, area, "explorer-instead");
    ui.set_max_width(area.width().min(560.0));
    if card(cx, &mut ui, dot, &title, &body, button.as_deref()) {
        s.ex.refresh();
    }
}

/// The last failure and the changes being made, over the list; the
/// height they take.
fn news(s: &mut State, cx: &Cx, ui: &mut Ui, area: Rect) -> f32 {
    let theme = &cx.theme;
    let mut ui = child(ui, area, "explorer-news");
    let top = ui.cursor().min.y;
    ui.spacing_mut().item_spacing.y = 6.0;
    if let Some((title, body)) = s.ex.problem.clone() {
        let close = cx.t("files.explore.close");
        let button = Button::new(&close);
        let bw = button.width(&ui);
        let mut clicked = false;
        super::files::framed(&mut ui, theme, theme.border, 12, |ui| {
            // The button beside the text: the list needs the height.
            let painter = ui.painter().clone();
            let room = ui.available_width() - 18.0 - bw - 14.0;
            let font = paint::strong(size::BODY);
            let head = paint::wrapped(&painter, &title, font, c(theme.text), room);
            let font = paint::body(size::DETAIL);
            let muted = c(theme.text_muted);
            let body = paint::wrapped(&painter, &body, font, muted, room);
            let first = head.rows.first().map_or(16.0, |r| r.height());
            let head_h = head.size().y + 3.0;
            let h = (head_h + body.size().y).max(BUTTON_H);
            let whole = Vec2::new(ui.available_width(), h);
            let (r, _) = ui.allocate_exact_size(whole, Sense::hover());
            let at = r.min + Vec2::new(4.5, first / 2.0);
            paint::dot(&painter, at, paint::dot_colour(theme, Dot::Warn));
            painter.galley(r.min + Vec2::new(18.0, 0.0), head, c(theme.text));
            painter.galley(r.min + Vec2::new(18.0, head_h), body, muted);
            let min = Pos2::new(r.max.x - bw, r.center().y - BUTTON_H / 2.0);
            let at = Rect::from_min_size(min, Vec2::new(bw, BUTTON_H));
            clicked = button.clicked(cx, ui, at, "problem-close");
        });
        if clicked {
            s.ex.problem = None;
        }
    }
    for line in s.ex.working(cx.t) {
        text(
            &mut ui,
            &line,
            paint::body(size::SMALL),
            c(theme.text_muted),
        );
    }
    let used = ui.cursor().min.y - top;
    if used > 0.5 {
        used + 6.0
    } else {
        0.0
    }
}
