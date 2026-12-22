//! A folder: where it is, what can be done, and its entries. Only the
//! rows on the screen are laid out, so 100,000 entries scroll like ten.
//! The whole list is one stop of the Tab key; inside, the arrows move.

use std::path::PathBuf;

use eframe::egui::{
    self, Align2, CornerRadius, CursorIcon, Event, EventFilter, Id, Key, Pos2, Rect, Role,
    ScrollArea, Sense, Shape, Stroke, StrokeKind, Ui, Vec2, WidgetInfo,
};

use super::{chosen, instead, link_right, mode, news, off, Button, Cx, State, BUTTON_H};
use crate::files::explorer::dates;
use crate::files::explorer::listing::{Column, How, Row, Sort, Step};
use crate::files::explorer::names;
use crate::files::explorer::state::{Place, Showing};
use crate::gui::files::{folder_icon, ring, Look};
use crate::gui::paint::{self, c};
use crate::gui::screens::child;
use crate::icons::Icon;
use crate::theme::{size, Theme};
use crate::view::bytes_text;
use nexus_core::files::RelPath;

const ROW_H: f32 = 40.0;
const HEAD_H: f32 = 34.0;
const SIZE_W: f32 = 110.0;
const DATE_W: f32 = 150.0;
const GAP: f32 = 12.0;
const SIDE: f32 = 14.0;
/// The drop zone, when the list needs the room.
const DROP_H: f32 = 44.0;

/// The keyboard's side of the list.
#[derive(Default)]
pub struct Keys {
    /// The list takes the keyboard at the next frame.
    focus: bool,
    /// This position must be on the screen at the next frame.
    reveal: Option<usize>,
    /// Scrolled by, and visible height, at the last frame.
    view: (f32, f32),
}

impl Keys {
    pub fn take_focus(&mut self) {
        self.focus = true;
    }
}

/// The scroll offset that brings row `position` into view, if it is not.
fn reveal(position: usize, row_h: f32, (offset, height): (f32, f32)) -> Option<f32> {
    let top = position as f32 * row_h;
    if top < offset {
        Some(top)
    } else if top + row_h > offset + height {
        Some((top + row_h - height).max(0.0))
    } else {
        None
    }
}

/// Which parts of the path fit in a line: the first `.0`, then "…", then
/// those from `.1` on. The last one is always there.
fn crumbs(widths: &[f32], step: f32, dots: f32, max: f32) -> (usize, usize) {
    let n = widths.len();
    let sum = |parts: &[f32]| parts.iter().map(|w| w + step).sum::<f32>();
    if n == 0 || sum(widths) - step <= max {
        return (n, n);
    }
    for head in (0..=2.min(n - 1)).rev() {
        for tail in head + 1..n {
            if sum(&widths[..head]) + dots + step + sum(&widths[tail..]) - step <= max {
                return (head, tail);
            }
        }
    }
    (0, n - 1)
}

pub fn screen(s: &mut State, cx: &Cx, ui: &mut Ui, area: Rect) {
    let theme = &cx.theme;
    let head = Rect::from_min_max(
        area.min + Vec2::new(20.0, 18.0),
        Pos2::new(area.max.x - 20.0, area.max.y),
    );
    path_line(
        s,
        cx,
        ui,
        Rect::from_min_size(head.min, Vec2::new(head.width(), 22.0)),
    );
    let tools = Rect::from_min_max(head.min + Vec2::new(0.0, 34.0), head.max);
    let tools_h = toolbar(s, cx, ui, tools);
    let mut y = tools.min.y + tools_h + 12.0;
    let below = Rect::from_min_max(Pos2::new(head.min.x, y), head.max);
    y += news(s, cx, ui, below);
    paint::hline(ui.painter(), area.min.x, area.max.x, y, c(theme.border));
    let body = Rect::from_min_max(Pos2::new(area.min.x, y + 1.0), area.max);
    entries(s, cx, ui, body);
    drops(s, cx, ui, body);
}

/// "ArcadiaPC › Proyectos › Arcadia", its mode, and the trash.
fn path_line(s: &mut State, cx: &Cx, ui: &mut Ui, area: Rect) {
    let theme = &cx.theme;
    let Place::Folder { at, path } = s.ex.place().clone() else {
        return;
    };
    let mid = area.center().y;
    let trash = match s.ex.trash_count() {
        Some(n) if n > 0 => cx.tf("files.explore.trash.count", &[("n", &n.to_string())]),
        _ => cx.t("files.explore.trash"),
    };
    let right = Pos2::new(area.max.x, mid);
    let (x, open_trash) = link_right(cx, ui, right, &trash, "trash", theme.accent_text);
    let right = Pos2::new(x - 18.0, mid);
    let label = cx.t("files.explore.refresh");
    let (x, again) = link_right(cx, ui, right, &label, "refresh", theme.accent_text);

    let painter = ui.painter().clone();
    let read_only = s.ex.is_read_only(&at);
    let (_, key, _) = mode(theme, read_only);
    let (fill, fg) = if read_only {
        (theme.raised, theme.text_muted)
    } else {
        (theme.tint(), theme.accent_text)
    };
    let badge = painter.layout_no_wrap(cx.t(key), paint::strong(12.0), c(fg));
    let badge_w = badge.size().x + 18.0;

    // The device, the share, and the folders down to here.
    let mut parts = vec![
        (s.ex.device_name(at.device), Some(Place::Device(at.device))),
        (
            names::show(&s.ex.share_name(&at)),
            Some(Place::Folder {
                at: at.clone(),
                path: RelPath::root(),
            }),
        ),
    ];
    let mut walked = RelPath::root();
    for part in path.parts() {
        walked = walked.join(part).unwrap_or(walked);
        let place = Place::Folder {
            at: at.clone(),
            path: walked.clone(),
        };
        parts.push((names::show(part), Some(place)));
    }
    let last = parts.len() - 1;
    parts[last].1 = None;

    let font = |n: usize| {
        if n == last {
            paint::strong(15.0)
        } else {
            paint::body(15.0)
        }
    };
    let measure = |text: &str, n: usize| {
        let g = painter.layout_no_wrap(text.to_string(), font(n), c(theme.text));
        g.size().x
    };
    let max = (x - 16.0 - badge_w - 14.0 - area.min.x).max(60.0);
    let widths: Vec<f32> = parts
        .iter()
        .enumerate()
        .map(|(n, (name, _))| measure(name, n))
        .collect();
    let step = measure("›", 0) + 16.0;
    let dots = measure("…", 0);
    let (head, tail) = crumbs(&widths, step, dots, max);
    let mut go = None;
    let mut x = area.min.x;
    let muted = c(theme.text_muted);
    let arrow = |x: &mut f32| {
        let g = painter.layout_no_wrap("›".into(), paint::body(15.0), muted);
        paint::galley_mid(&painter, g, *x + 8.0, mid, muted);
        *x += step;
    };
    let mut cut = false;
    for (n, (name, place)) in parts.into_iter().enumerate() {
        if n >= head && n < tail {
            if !cut {
                cut = true;
                let g = painter.layout_no_wrap("…".into(), paint::body(15.0), muted);
                paint::galley_mid(&painter, g, x, mid, muted);
                x += dots;
                arrow(&mut x);
            }
            continue;
        }
        let room = (area.min.x + max - x).max(40.0);
        let name = names::elide(&name, |t| measure(t, n) <= room);
        let Some(place) = place else {
            let g = painter.layout_no_wrap(name, font(n), c(theme.text));
            x = paint::galley_mid(&painter, g, x, mid, c(theme.text)).max.x;
            break;
        };
        let g = painter.layout_no_wrap(name.clone(), font(n), muted);
        let rect = Align2::LEFT_CENTER.anchor_size(Pos2::new(x, mid), g.size());
        let r = ui
            .interact(
                rect.expand2(Vec2::new(3.0, 4.0)),
                ui.scope_id().with(("explorer-crumb", n)),
                Sense::click(),
            )
            .on_hover_cursor(CursorIcon::PointingHand);
        r.widget_info(|| WidgetInfo::labeled(Role::Link, true, &name));
        let colour = if r.hovered() { c(theme.text) } else { muted };
        painter.galley_with_override_text_color(rect.min, g, colour);
        ring(ui, theme, &r, rect.expand(2.0));
        if r.clicked() {
            go = Some(place);
        }
        x = rect.max.x;
        arrow(&mut x);
    }
    let pill = Rect::from_min_size(Pos2::new(x + 16.0, mid - 11.0), Vec2::new(badge_w, 22.0));
    painter.rect_filled(pill, CornerRadius::same(11), c(fill));
    paint::galley_mid(&painter, badge, pill.min.x + 9.0, mid, c(fg));

    if open_trash {
        go = Some(Place::Trash(at));
    }
    if again {
        s.ex.refresh();
    }
    if let Some(place) = go {
        s.ex.go(place);
    }
}

/// The buttons; their height.
fn toolbar(s: &mut State, cx: &Cx, ui: &mut Ui, area: Rect) -> f32 {
    let can = s.ex.actions();
    let keys = [
        "files.explore.upload",
        "files.explore.new_folder",
        "files.explore.download",
        "files.explore.rename",
        "files.explore.move",
        "files.explore.delete",
    ];
    let labels = keys.map(|k| cx.t(k));
    let why = [
        can.upload,
        can.new_folder,
        can.download,
        can.rename,
        can.move_to,
        can.delete,
    ];
    let look = [
        Look::Primary,
        Look::Plain,
        Look::Plain,
        Look::Plain,
        Look::Plain,
        Look::Danger,
    ];
    let icons = [
        Some(Icon::ArrowUp),
        Some(Icon::FolderPlus),
        Some(Icon::ArrowDown),
        None,
        None,
        None,
    ];
    let buttons: Vec<Button> = (0..keys.len())
        .map(|n| Button {
            label: &labels[n],
            icon: icons[n],
            look: look[n],
            off: off(cx, why[n]),
        })
        .collect();
    let widths: Vec<f32> = buttons.iter().map(|b| b.width(ui)).collect();
    let (at, h) = paint::flow(&widths, area.width(), BUTTON_H, 8.0);
    let mut clicked = None;
    for (n, button) in buttons.iter().enumerate() {
        let rect = Rect::from_min_size(area.min + at[n], Vec2::new(widths[n], BUTTON_H));
        let r = button.put(cx, ui, rect, ("tool", n));
        if n == 0 && button.off.is_none() {
            upload_menu(s, cx, &r);
        } else if r.clicked() && button.off.is_none() {
            clicked = Some(n);
        }
    }
    match clicked {
        Some(1) => s.ex.ask_new_folder(),
        Some(2) => s.ex.pick_download(cx.t("files.pick.download")),
        Some(3) => s.ex.ask_rename(),
        Some(4) => s.ex.ask_move(),
        Some(5) => s.ex.ask_delete(),
        _ => {}
    }
    h
}

/// Windows has one dialog for files and another one for a folder.
fn upload_menu(s: &mut State, cx: &Cx, button: &egui::Response) {
    let folder = here(s);
    egui::Popup::menu(button).show(|ui| {
        for (key, title, is_folder) in [
            ("files.explore.upload.files", "files.pick.files", false),
            ("files.explore.upload.folder", "files.pick.folder", true),
        ] {
            let item = ui.add_sized([170.0, 32.0], egui::Button::new(cx.t(key)));
            ring(ui, &cx.theme, &item, item.rect);
            if item.clicked() {
                let title = cx.tf(title, &[("folder", &folder)]);
                s.ex.pick_upload(title, is_folder);
                ui.close();
            }
        }
    });
}

/// The name of the folder on the screen.
fn here(s: &State) -> String {
    match s.ex.place() {
        Place::Folder { at, path } => {
            let share = s.ex.share_name(at);
            names::short(path.name().unwrap_or(&share), 40)
        }
        _ => String::new(),
    }
}

// ----------------------------------------------------------- the entries

/// Where the columns are.
struct Columns {
    name: f32,
    name_w: f32,
    size: f32,
    date: f32,
}

fn columns(area: Rect) -> Columns {
    let date = area.max.x - SIDE - DATE_W;
    let size = date - GAP - SIZE_W;
    let name = area.min.x + SIDE;
    Columns {
        name,
        name_w: size - GAP - name,
        size,
        date,
    }
}

fn entries(s: &mut State, cx: &Cx, ui: &mut Ui, area: Rect) {
    let theme = &cx.theme;
    let showing = s.ex.showing();
    if !matches!(showing, Showing::Content | Showing::Empty) {
        let at = Rect::from_min_max(area.min + Vec2::new(20.0, 16.0), area.max);
        instead(s, cx, ui, at);
        return;
    }
    let head = Rect::from_min_size(area.min, Vec2::new(area.width(), HEAD_H));
    if let Some(sort) = header(cx, ui, head, s.ex.sort()) {
        s.ex.set_sort(sort);
    }
    let area = Rect::from_min_max(Pos2::new(area.min.x, head.max.y), area.max);
    let count = s.ex.listing.value.as_ref().map_or(0, |l| l.len());
    let wanted = count as f32 * ROW_H;
    // In a very low window the drop zone makes room first.
    let least = (area.height() - DROP_H - 20.0).max(ROW_H * 1.5);
    let list_h = wanted.min(least).min(area.height().max(0.0));
    let list = Rect::from_min_size(area.min, Vec2::new(area.width(), list_h));
    if count > 0 {
        rows(s, cx, ui, list);
    }
    let zone = Rect::from_min_max(
        Pos2::new(area.min.x + 20.0, list.min.y + list_h + 10.0),
        area.max - Vec2::new(20.0, 10.0),
    );
    if showing == Showing::Empty {
        // The card, and the drop zone under it.
        let mut at = zone;
        at.max.y = (at.min.y + 96.0).min(zone.max.y);
        instead(s, cx, ui, at);
        let rest = Rect::from_min_max(Pos2::new(zone.min.x, at.max.y), zone.max);
        drop_zone(s, cx, ui, rest);
    } else {
        drop_zone(s, cx, ui, zone);
    }
    let painter = ui.painter();
    paint::hline(
        painter,
        area.min.x,
        area.max.x,
        area.min.y - 1.0,
        c(theme.raised),
    );
}

/// "Nombre / Tamaño / Modificado"; the new order, if one was clicked.
fn header(cx: &Cx, ui: &Ui, area: Rect, sort: Sort) -> Option<Sort> {
    let theme = &cx.theme;
    let at = columns(area);
    let mut clicked = None;
    for (column, key, x, w) in [
        (
            Column::Name,
            "files.explore.column.name",
            at.name,
            at.name_w,
        ),
        (Column::Size, "files.explore.column.size", at.size, SIZE_W),
        (
            Column::Modified,
            "files.explore.column.modified",
            at.date,
            DATE_W,
        ),
    ] {
        let rect = Rect::from_min_size(Pos2::new(x, area.min.y), Vec2::new(w, area.height()));
        let label = cx.t(key);
        let r = ui
            .interact(
                rect,
                ui.scope_id().with(("explorer-sort", key)),
                Sense::click(),
            )
            .on_hover_cursor(CursorIcon::PointingHand);
        let active = sort.by == column;
        r.widget_info(|| WidgetInfo::selected(Role::ColumnHeader, true, active, &label));
        let colour = c(if active || r.hovered() {
            theme.text
        } else {
            theme.text_muted
        });
        let painter = ui.painter();
        let g = paint::line(
            painter,
            &label,
            paint::strong(size::SMALL),
            colour,
            w - 16.0,
        );
        let end = paint::galley_mid(painter, g, x, area.center().y, colour)
            .max
            .x;
        if active {
            // A small arrow: up for A to Z, down for Z to A.
            let (cx, cy) = (end + 9.0, area.center().y);
            let d = if sort.descending { 1.0 } else { -1.0 };
            let points = vec![
                Pos2::new(cx - 3.5, cy - 2.0 * d),
                Pos2::new(cx + 3.5, cy - 2.0 * d),
                Pos2::new(cx, cy + 2.5 * d),
            ];
            painter.add(Shape::convex_polygon(points, colour, Stroke::NONE));
        }
        let shown = Rect::from_min_max(
            Pos2::new(x - 4.0, area.min.y + 5.0),
            Pos2::new(end + 18.0, area.max.y - 5.0),
        );
        ring(ui, theme, &r, shown);
        if r.clicked() {
            clicked = Some(sort.clicked(column));
        }
    }
    clicked
}

/// What the person did to the list.
enum Did {
    Choose(usize, How),
    Open(usize),
}

fn rows(s: &mut State, cx: &Cx, ui: &mut Ui, area: Rect) {
    let theme = &cx.theme;
    let id = Id::unique("explorer-list");
    let focus = ui.interact(area, id, Sense::focusable_noninteractive());
    focus.widget_info(|| WidgetInfo::labeled(Role::ListBox, true, here(s)));
    if std::mem::take(&mut s.list.focus) {
        focus.request_focus();
    }
    // Under a question the keys are for the question.
    let free = s.ex.dialog.is_none()
        && s.ex.queue.question().is_none()
        && matches!(s.quit, super::quit::Quit::No);
    if focus.has_focus() && free {
        let filter = EventFilter {
            vertical_arrows: true,
            escape: true,
            ..EventFilter::default()
        };
        ui.memory_mut(|m| m.set_focus_lock_filter(id, filter));
        if !keys(s, ui) {
            // It went to another folder.
            return;
        }
    }
    let place = format!("{:?}", s.ex.place());
    let Some(listing) = &s.ex.listing.value else {
        return;
    };
    let mut scroll = ScrollArea::vertical()
        .id_salt(("explorer-rows", place))
        .auto_shrink([false, false]);
    if let Some(position) = s.list.reveal.take() {
        let view = (s.list.view.0, area.height());
        if let Some(offset) = reveal(position, ROW_H, view) {
            scroll = scroll.vertical_scroll_offset(offset);
        }
    }
    let mut did = None;
    let mut inner = child(ui, area, "explorer-rows");
    inner.set_clip_rect(area.intersect(ui.clip_rect()));
    inner.spacing_mut().item_spacing = Vec2::ZERO;
    let out = scroll.show_rows(&mut inner, ROW_H, listing.len(), |ui, range| {
        for position in range {
            let Some(row) = listing.row(position) else {
                continue;
            };
            let size = Vec2::new(ui.available_width(), ROW_H);
            let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
            // A click, but no stop of the Tab key.
            let r = ui.interact(rect, id.with(position), Sense::CLICK);
            let selected = listing.is_selected(position);
            r.widget_info(|| WidgetInfo::selected(Role::ListBoxOption, true, selected, &row.shown));
            let cursor = focus.has_focus() && listing.is_cursor(position);
            paint_row(cx, ui, rect, row, selected, r.hovered(), cursor);
            if r.double_clicked() {
                did = Some(Did::Open(position));
            } else if r.clicked() {
                let held = ui.input(|i| i.modifiers);
                let how = if held.shift {
                    How::Range
                } else if held.command {
                    How::Toggle
                } else {
                    How::One
                };
                did = Some(Did::Choose(position, how));
            }
        }
    });
    s.list.view = (out.state.clamped_offset().y, area.height());
    if focus.has_focus() {
        let line = Stroke::new(2.0, c(theme.accent));
        let round = CornerRadius::ZERO;
        ui.painter()
            .rect_stroke(area, round, line, StrokeKind::Inside);
    }
    match did {
        None => {}
        Some(Did::Choose(position, how)) => {
            focus.request_focus();
            if let Some(listing) = &mut s.ex.listing.value {
                listing.choose(position, how);
            }
        }
        Some(Did::Open(position)) => {
            focus.request_focus();
            open(s, position);
        }
    }
}

/// Goes into a folder. A file is never opened from here: it is on the
/// other device, and what it does when run is not known.
fn open(s: &mut State, position: usize) {
    let listing = s.ex.listing.value.as_ref();
    let folder = listing
        .and_then(|l| l.row(position))
        .filter(|r| r.is_dir())
        .map(|r| r.name.clone());
    if let Some(name) = folder {
        s.list.view = (0.0, 0.0);
        s.list.focus = true;
        s.ex.enter(&name);
    }
}

/// The keys of the list; false when it is not the same list any more.
fn keys(s: &mut State, ui: &Ui) -> bool {
    let page = ((s.list.view.1 / ROW_H) as isize - 1).max(1);
    let events = ui.input(|i| i.events.clone());
    for event in events {
        let Event::Key {
            key,
            pressed: true,
            modifiers,
            ..
        } = event
        else {
            continue;
        };
        let step = match key {
            Key::ArrowDown => Some(Step::By(1)),
            Key::ArrowUp => Some(Step::By(-1)),
            Key::PageDown => Some(Step::By(page)),
            Key::PageUp => Some(Step::By(-page)),
            Key::Home => Some(Step::First),
            Key::End => Some(Step::Last),
            _ => None,
        };
        let Some(listing) = &mut s.ex.listing.value else {
            return false;
        };
        if let Some(step) = step {
            s.list.reveal = listing.step(step, modifiers.shift).or(s.list.reveal);
            continue;
        }
        match key {
            Key::A if modifiers.command => listing.select_all(),
            Key::Escape => listing.clear_selection(),
            Key::Enter => {
                let folder = listing.at_cursor().filter(|r| r.is_dir());
                if let Some(name) = folder.map(|r| r.name.clone()) {
                    s.list.focus = true;
                    s.ex.enter(&name);
                    return false;
                }
            }
            Key::Backspace => {
                s.list.focus = true;
                s.ex.up();
                return false;
            }
            Key::Delete => s.ex.ask_delete(),
            Key::F2 => s.ex.ask_rename(),
            Key::F5 => s.ex.refresh(),
            _ => {}
        }
    }
    true
}

fn paint_row(cx: &Cx, ui: &Ui, rect: Rect, row: &Row, selected: bool, hovered: bool, cursor: bool) {
    let theme = &cx.theme;
    let painter = ui.painter();
    if selected {
        chosen(cx, painter, rect, CornerRadius::ZERO);
    } else if hovered {
        painter.rect_filled(rect, CornerRadius::ZERO, c(theme.surface));
    }
    let (x0, x1, y) = (rect.min.x, rect.max.x, rect.max.y - 1.0);
    paint::hline(painter, x0, x1, y, c(theme.raised));
    let at = columns(rect);
    let mid = rect.center().y;
    let icon = Pos2::new(at.name + 8.5, mid);
    let icon = Rect::from_center_size(icon, Vec2::splat(17.0));
    entry_icon(painter, theme, icon, row, selected);
    let (font, colour) = match (selected, row.hidden) {
        (true, _) => (paint::strong(size::BODY), c(theme.text)),
        (false, true) => (paint::body(size::BODY), c(theme.text_muted)),
        (false, false) => (paint::body(size::BODY), c(theme.text)),
    };
    let room = at.name_w - 26.0;
    let lay = |s: &str| painter.layout_no_wrap(s.to_string(), font.clone(), colour);
    // The middle is cut, never the extension.
    let name = names::elide(&row.shown, |s| lay(s).size().x <= room);
    paint::galley_mid(painter, lay(&name), at.name + 26.0, mid, colour);
    let second = c(if selected {
        theme.text
    } else {
        theme.text_muted
    });
    let amount = if row.is_dir() {
        "—".to_string()
    } else {
        bytes_text(cx.t, row.size)
    };
    let when = dates::when(cx.t, row.modified, cx.now, dates::local_time);
    for (text, x, w) in [(amount, at.size, SIZE_W), (when, at.date, DATE_W)] {
        let g = paint::line(painter, &text, paint::body(size::BODY), second, w);
        paint::galley_mid(painter, g, x, mid, second);
    }
    if cursor {
        let line = Stroke::new(1.0, c(theme.accent));
        let inside = rect.shrink2(Vec2::new(4.0, 3.0));
        painter.rect_stroke(inside, paint::radius(theme), line, StrokeKind::Inside);
    }
}

fn entry_icon(painter: &egui::Painter, theme: &Theme, at: Rect, row: &Row, selected: bool) {
    let which = match names::look(&row.name, row.kind) {
        names::Look::Folder => return folder_icon(painter, theme, at),
        names::Look::Video => Icon::FileVideo,
        names::Look::Text => Icon::FileText,
        names::Look::Other => Icon::File,
    };
    let colour = if selected {
        theme.accent
    } else {
        theme.text_muted
    };
    paint::icon(painter, which, at, c(colour));
}

// ------------------------------------------------------------- dropping

fn dashed(ui: &Ui, rect: Rect, stroke: Stroke) {
    let corners = [
        rect.left_top(),
        rect.right_top(),
        rect.right_bottom(),
        rect.left_bottom(),
        rect.left_top(),
    ];
    ui.painter()
        .extend(Shape::dashed_line(&corners, stroke, 5.0, 4.0));
}

/// "Arrastra archivos aquí…", or why nothing can be put here.
fn drop_zone(s: &State, cx: &Cx, ui: &Ui, area: Rect) {
    let theme = &cx.theme;
    let Some(at) = s.ex.current() else {
        return;
    };
    if area.height() < 20.0 {
        return;
    }
    let words = if s.ex.is_read_only(at) {
        let device = s.ex.device_name(at.device);
        cx.tf("files.explore.read_only", &[("device", &device)])
    } else {
        dashed(ui, area, Stroke::new(1.5, c(theme.border)));
        cx.tf("files.explore.drop", &[("folder", &here(s))])
    };
    let muted = c(theme.text_muted);
    let g = paint::wrapped(
        ui.painter(),
        &words,
        paint::body(13.0),
        muted,
        area.width() - 24.0,
    );
    let min = if s.ex.is_read_only(at) {
        area.min
    } else {
        area.center() - g.size() / 2.0
    };
    ui.painter().galley(min, g, muted);
}

/// Files dragged from Windows. Where the mouse is meanwhile is not known,
/// so the whole folder is the target, and it says so.
fn drops(s: &mut State, cx: &Cx, ui: &Ui, area: Rect) {
    let theme = &cx.theme;
    let (over, dropped) = ui.input(|i| {
        let dropped: Vec<PathBuf> = i
            .raw
            .dropped_files
            .iter()
            .map(|f| f.path().to_path_buf())
            .filter(|p| p.is_absolute())
            .collect();
        (!i.raw.hovered_files.is_empty(), dropped)
    });
    if !dropped.is_empty() {
        s.ex.drop_files(cx.t, dropped);
    } else if over && s.ex.dialog.is_none() {
        let words = match s.ex.actions().upload {
            None => cx.tf("files.explore.drop.now", &[("folder", &here(s))]),
            Some(why) => cx.t(why.key()),
        };
        let painter = ui.painter();
        let round = paint::radius(theme);
        let rect = area.shrink(8.0);
        painter.rect_filled(rect, round, c(theme.surface));
        dashed(ui, rect, Stroke::new(2.0, c(theme.accent)));
        let font = paint::strong(size::STATUS);
        let room = rect.width() - 40.0;
        let g = paint::wrapped(painter, &words, font, c(theme.text), room);
        painter.galley(rect.center() - g.size() / 2.0, g, c(theme.text));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_keyboard_brings_its_row_into_view() {
        // 10 rows of 40 fit.
        assert_eq!(reveal(5, 40.0, (0.0, 400.0)), None);
        assert_eq!(reveal(9, 40.0, (0.0, 400.0)), None);
        assert_eq!(reveal(10, 40.0, (0.0, 400.0)), Some(40.0));
        assert_eq!(reveal(2, 40.0, (400.0, 400.0)), Some(80.0));
        assert_eq!(reveal(99_999, 40.0, (0.0, 400.0)), Some(3_999_600.0));
        assert_eq!(reveal(0, 40.0, (0.0, 20.0)), Some(20.0));
    }

    #[test]
    fn a_long_path_loses_its_middle() {
        let w = [50.0; 6];
        assert_eq!(crumbs(&w, 10.0, 10.0, 350.0), (6, 6));
        assert_eq!(crumbs(&w, 10.0, 10.0, 349.0), (2, 3));
        assert_eq!(crumbs(&w, 10.0, 10.0, 250.0), (2, 4));
        assert_eq!(crumbs(&w, 10.0, 10.0, 190.0), (2, 5));
        assert_eq!(crumbs(&w, 10.0, 10.0, 130.0), (1, 5));
        assert_eq!(crumbs(&w, 10.0, 10.0, 10.0), (0, 5));
        assert_eq!(crumbs(&[], 10.0, 10.0, 10.0), (0, 0));
    }
}
