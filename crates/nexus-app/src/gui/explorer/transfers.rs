//! The transfers, under the folder: how far each one is and what can be
//! done with it.

use eframe::egui::{Color32, CornerRadius, Pos2, Rect, ScrollArea, Sense, Ui, Vec2};

use super::{link_right, Button, Cx, State, SMALL_BUTTON_H};
use crate::files::explorer::names;
use crate::files::explorer::queue::{line, order, Item, Mark};
use crate::gui::paint::{self, c};
use crate::gui::screens::child;
use crate::icons::Icon;
use crate::theme::size;

const ROW_H: f32 = 42.0;
/// In a narrow window the details go under the name.
const TALL_ROW_H: f32 = 60.0;
const NARROW: f32 = 600.0;
const HEAD_H: f32 = 40.0;
/// So many rows are on the screen; the others are scrolled to. The half
/// one says that there are more.
const AT_MOST: f32 = 3.5;
const AT_MOST_TALL: f32 = 2.5;

fn row_height(width: f32) -> (f32, f32) {
    if width < NARROW {
        (TALL_ROW_H, AT_MOST_TALL)
    } else {
        (ROW_H, AT_MOST)
    }
}

/// The height of the panel; 0 without transfers.
pub fn height(s: &State, width: f32) -> f32 {
    let (row_h, at_most) = row_height(width);
    match s.ex.queue.items().len() {
        0 => 0.0,
        n => HEAD_H + row_h * (n as f32).min(at_most) + 10.0,
    }
}

pub fn panel(s: &mut State, cx: &Cx, ui: &mut Ui, area: Rect) {
    let theme = &cx.theme;
    let painter = ui.painter().clone();
    painter.rect_filled(area, CornerRadius::ZERO, c(theme.nav));
    paint::hline(
        &painter,
        area.min.x,
        area.max.x,
        area.min.y,
        c(theme.border),
    );
    let mid = area.min.y + 22.0;
    let mut right = area.max.x - 20.0;
    if s.ex.queue.items().iter().any(|i| i.is_over()) {
        let label = cx.t("files.transfers.clear");
        let at = Pos2::new(right, mid);
        let (x, clicked) = link_right(cx, ui, at, &label, "clear", theme.accent_text);
        right = x - 16.0;
        if clicked {
            s.ex.queue.remove_finished();
        }
    }
    let x = area.min.x + 20.0;
    let words = cx.t("files.transfers.title");
    let g = paint::line(&painter, &words, paint::strong(13.0), c(theme.text), 200.0);
    let x = paint::galley_mid(&painter, g, x, mid, c(theme.text)).max.x + 10.0;
    let muted = c(theme.text_muted);
    let words = cx.t("files.transfers.hint");
    let g = paint::line(&painter, &words, paint::body(size::SMALL), muted, right - x);
    paint::galley_mid(&painter, g, x, mid, muted);

    let list = Rect::from_min_max(
        Pos2::new(area.min.x + 20.0, area.min.y + HEAD_H),
        area.max - Vec2::new(8.0, 6.0),
    );
    let mut inner = child(ui, list, "explorer-transfers");
    inner.spacing_mut().item_spacing.y = 0.0;
    let items = s.ex.queue.items();
    let order = order(items);
    let mut act = None;
    let (row_h, _) = row_height(area.width());
    ScrollArea::vertical()
        .id_salt("explorer-transfers")
        .auto_shrink([false, false])
        .show_rows(&mut inner, row_h, order.len(), |ui, range| {
            for n in &order[range] {
                let item = &items[*n];
                act = row(cx, ui, item, row_h).map(|a| (item.view.id, a)).or(act);
            }
        });
    if let Some((id, act)) = act {
        s.ex.queue.act(id, act);
    }
}

fn row(
    cx: &Cx,
    ui: &mut Ui,
    item: &Item,
    row_h: f32,
) -> Option<crate::files::explorer::queue::Act> {
    let theme = &cx.theme;
    let line = line(cx.t, item, cx.now);
    let whole = Vec2::new(ui.available_width() - 12.0, row_h);
    let (rect, _) = ui.allocate_exact_size(whole, Sense::hover());
    let mid = rect.center().y;
    let painter = ui.painter().clone();
    let (icon, colour) = match line.mark {
        Mark::Down => (Icon::ArrowDown, theme.accent),
        Mark::Up => (Icon::ArrowUp, theme.accent),
        Mark::Done => (Icon::Check, theme.ok),
        Mark::Problem => (Icon::Alert, theme.warn),
    };
    let at = Pos2::new(rect.min.x + 8.0, mid);
    let at = Rect::from_center_size(at, Vec2::splat(16.0));
    paint::icon(&painter, icon, at, c(colour));

    let mut clicked = None;
    let mut x = rect.max.x;
    for act in line.acts.iter().rev() {
        let label = cx.t(act.key());
        let button = Button::new(&label);
        let w = button.width(ui);
        let min = Pos2::new(x - w, mid - SMALL_BUTTON_H / 2.0);
        let at = Rect::from_min_size(min, Vec2::new(w, SMALL_BUTTON_H));
        // Told apart by what they do: another button may come to the same
        // place while the mouse is on it.
        if button.clicked(cx, ui, at, (item.view.id, act.key())) {
            clicked = Some(*act);
        }
        x -= w + 6.0;
    }
    let muted = c(theme.text_muted);
    if let Some(side) = &line.side {
        let font = paint::body(size::SMALL);
        let g = paint::line(&painter, side, font, muted, 160.0);
        x -= g.size().x + 6.0;
        paint::galley_mid(&painter, g, x, mid, muted);
    }

    let left = rect.min.x + 28.0;
    let room = (x - 12.0 - left).max(60.0);
    let tall = row_h > ROW_H;
    let y = match (tall, line.progress.is_some()) {
        (true, true) => mid - 16.0,
        (true, false) => mid - 9.0,
        (false, true) => mid - 6.0,
        (false, false) => mid,
    };
    let font = paint::strong(size::DETAIL);
    let lay = |s: &str| painter.layout_no_wrap(s.to_string(), font.clone(), c(theme.text));
    // The name gets at most 45 % of the line when there is much to say.
    let detail = painter.layout_no_wrap(
        line.detail.clone(),
        paint::body(size::DETAIL),
        Color32::WHITE,
    );
    let for_name = if tall {
        room
    } else {
        (room - 8.0 - detail.size().x).max(room * 0.45)
    };
    let name = names::elide(&line.name, |s| lay(s).size().x <= for_name);
    let end = paint::galley_mid(&painter, lay(&name), left, y, c(theme.text));
    let (from, y) = if tall {
        (left, y + 18.0)
    } else {
        (end.max.x + 8.0, y)
    };
    let font = paint::body(size::DETAIL);
    let g = paint::line(&painter, &line.detail, font, muted, left + room - from);
    let cut = g.elided;
    let at = paint::galley_mid(&painter, g, from, y, muted);
    if cut {
        let id = ui.scope_id().with(("transfer-detail", item.view.id));
        ui.interact(at, id, Sense::hover())
            .on_hover_text(&line.detail);
    }
    if let Some(part) = line.progress {
        let min = Pos2::new(left, mid + if tall { 16.0 } else { 8.0 });
        let bar = Rect::from_min_size(min, Vec2::new(room, 6.0));
        let round = CornerRadius::same(3);
        painter.rect_filled(bar, round, c(theme.raised));
        let done = Vec2::new(room * part, 6.0);
        painter.rect_filled(Rect::from_min_size(bar.min, done), round, c(theme.accent));
    }
    clicked
}
