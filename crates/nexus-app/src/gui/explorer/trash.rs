//! The trash of a share: what was deleted from it, "Restaurar", and
//! deleting for good after a question.

use eframe::egui::{Pos2, Rect, ScrollArea, Sense, Stroke, StrokeKind, Ui, Vec2};

use super::{instead, link_right, news, off, Button, Cx, State, BUTTON_H};
use crate::files::explorer::names;
use crate::files::explorer::state::{Place, Showing};
use crate::files::explorer::texts;
use crate::gui::files::Look;
use crate::gui::paint::{self, c};
use crate::gui::screens::child;
use crate::theme::size;

const ROW_H: f32 = 60.0;
/// In a narrow window the details take two lines.
const TALL_ROW_H: f32 = 78.0;
const NARROW: f32 = 560.0;

pub fn screen(s: &mut State, cx: &Cx, ui: &mut Ui, area: Rect) {
    let theme = &cx.theme;
    let Some(at) = s.ex.current().cloned() else {
        return;
    };
    let area = Rect::from_min_max(
        area.min + Vec2::new(20.0, 18.0),
        area.max - Vec2::new(20.0, 14.0),
    );
    // Title, where it is, and the way back.
    let mid = area.min.y + 12.0;
    let right = Pos2::new(area.max.x, mid);
    let back = cx.t("files.trash.back");
    let (x, go_back) = link_right(cx, ui, right, &back, "trash-back", theme.accent_text);
    let right = Pos2::new(x - 18.0, mid);
    let label = cx.t("files.explore.refresh");
    let (x, again) = link_right(cx, ui, right, &label, "trash-refresh", theme.accent_text);
    let painter = ui.painter().clone();
    let share = names::short(&s.ex.share_name(&at), 40);
    let head = cx.tf("files.trash.title", &[("share", &share)]);
    let room = (x - 16.0 - area.min.x).max(80.0);
    let g = paint::line(&painter, &head, paint::title(18.0), c(theme.text), room);
    paint::galley_mid(&painter, g, area.min.x, mid, c(theme.text));
    let device = s.ex.device_name(at.device);
    let sub = cx.tf("files.trash.subtitle", &[("device", &device)]);
    let font = paint::body(size::SMALL);
    let muted = c(theme.text_muted);
    let g = paint::line(&painter, &sub, font.clone(), muted, area.width());
    paint::galley_mid(&painter, g, area.min.x, mid + 24.0, muted);

    let locked = s.ex.trash_locked();
    let mut y = mid + 46.0;
    let below = Rect::from_min_max(Pos2::new(area.min.x, y), area.max);
    y += news(s, cx, ui, below);

    // The note and "Vaciar papelera", at the bottom.
    let label = cx.t("files.trash.empty");
    let empty = Button::new(&label).look(Look::Danger).off(off(cx, locked));
    let bw = empty.width(ui);
    let note = match locked {
        Some(_) if s.ex.is_read_only(&at) => {
            cx.tf("files.explore.read_only", &[("device", &device)])
        }
        _ => cx.t("files.trash.note"),
    };
    let g = paint::wrapped(&painter, &note, font, muted, area.width() - bw - 16.0);
    let foot_h = g.size().y.max(BUTTON_H);
    let foot = area.max.y - foot_h / 2.0;
    paint::galley_mid(&painter, g, area.min.x, foot, muted);
    let list = Rect::from_min_max(
        Pos2::new(area.min.x, y),
        Pos2::new(area.max.x, area.max.y - foot_h - 10.0),
    );
    if s.ex.showing() == Showing::Content {
        let min = Pos2::new(area.max.x - bw, foot - BUTTON_H / 2.0);
        let rect = Rect::from_min_size(min, Vec2::new(bw, BUTTON_H));
        if empty.clicked(cx, ui, rect, "trash-empty") {
            s.ex.ask_purge(None);
        }
        items(s, cx, ui, list);
    } else {
        instead(s, cx, ui, list);
    }
    if again {
        s.ex.refresh();
    }
    if go_back {
        s.ex.go(Place::Folder {
            at,
            path: Default::default(),
        });
    }
}

fn items(s: &mut State, cx: &Cx, ui: &mut Ui, area: Rect) {
    let theme = &cx.theme;
    let share = s.ex.current().map(|at| s.ex.share_name(at));
    let share = share.unwrap_or_default();
    let locked = off(cx, s.ex.trash_locked());
    let (restore, purge) = (cx.t("files.trash.restore"), cx.t("files.trash.purge"));
    let working = cx.t("files.work.restoring");
    let mut asked = None;
    let tall = area.width() < NARROW;
    let row_h = if tall { TALL_ROW_H } else { ROW_H };
    let Some(list) = &s.ex.trash.value else {
        return;
    };
    let mut inner = child(ui, area, "explorer-trash");
    inner.set_clip_rect(area.expand(3.0).intersect(ui.clip_rect()));
    inner.spacing_mut().item_spacing.y = 10.0;
    ScrollArea::vertical()
        .id_salt("explorer-trash")
        .auto_shrink([false, false])
        .show_rows(&mut inner, row_h, list.len(), |ui, range| {
            for item in &list[range] {
                let size = Vec2::new(ui.available_width(), row_h);
                let (rect, _) = ui.allocate_exact_size(size, Sense::hover());
                let painter = ui.painter();
                painter.rect(
                    rect,
                    paint::radius(theme),
                    c(theme.surface),
                    Stroke::new(1.0, c(theme.border)),
                    StrokeKind::Inside,
                );
                let busy = s.ex.is_restoring(&item.id).then(|| working.clone());
                let why = locked.clone().or(busy);
                let buttons = [
                    Button::new(&purge).look(Look::Danger).off(why.clone()),
                    Button::new(&restore).off(why),
                ];
                let mut x = rect.max.x - 14.0;
                for (n, button) in buttons.iter().enumerate() {
                    let w = button.width(ui);
                    let min = Pos2::new(x - w, rect.center().y - BUTTON_H / 2.0);
                    let at = Rect::from_min_size(min, Vec2::new(w, BUTTON_H));
                    if button.clicked(cx, ui, at, ("trash", &item.id, n)) {
                        asked = Some((n == 1, item.clone()));
                    }
                    x -= w + 8.0;
                }
                let (name, detail) = texts::trash_row(cx.t, item, &share, cx.now);
                let left = rect.min.x + 14.0;
                let room = (x - 4.0 - left).max(40.0);
                let font = paint::strong(size::BODY);
                let lay =
                    |s: &str| painter.layout_no_wrap(s.to_string(), font.clone(), c(theme.text));
                let name = names::elide(&name, |s| lay(s).size().x <= room);
                let mid = rect.center().y;
                let up = if tall { 20.0 } else { 10.0 };
                paint::galley_mid(painter, lay(&name), left, mid - up, c(theme.text));
                let muted = c(theme.text_muted);
                let small = paint::body(size::SMALL);
                let g = if tall {
                    paint::wrapped(painter, &detail, small, muted, room)
                } else {
                    paint::line(painter, &detail, small, muted, room)
                };
                paint::galley_mid(painter, g, left, mid + 10.0, muted);
            }
        });
    match asked {
        Some((true, item)) => s.ex.restore(item),
        Some((false, item)) => s.ex.ask_purge(Some(item)),
        None => {}
    }
}
