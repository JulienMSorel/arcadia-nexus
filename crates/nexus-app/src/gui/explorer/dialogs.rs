//! The questions of the explorer, over the window. The first button is
//! always the one that changes nothing, and it has the keyboard.

use std::time::{Duration, Instant};

use eframe::egui::{
    self, Color32, Frame, Id, Key, Margin, Pos2, Rect, Role, ScrollArea, Sense, Stroke, StrokeKind,
    Ui, Vec2, WidgetInfo,
};

use super::{buttons_right, tree_row, Button, Cx, State};
use crate::files::explorer::names;
use crate::files::explorer::queue::{question_texts, Choice};
use crate::files::explorer::state::Dialog;
use crate::files::explorer::texts;
use crate::gui::files::{name_field, ring, text, Look};
use crate::gui::paint::{self, c};
use crate::i18n::Texts;
use crate::icons::Icon;
use crate::theme::size;
use nexus_files::transfer::TransferId;

/// "Replace" cannot be clicked before this: the question comes up by
/// itself, maybe right under a click meant for something else.
const REPLACE_AFTER: Duration = Duration::from_millis(600);

/// A new dialog takes the keyboard in its first frames: in the very
/// first one egui only measures it, and forgets who has the keyboard.
pub(super) const FRESH: u8 = 2;

/// Windows' own limit for a name.
const NAME_LIMIT: usize = 255;

#[derive(Default)]
pub struct Dialogs {
    /// The dialog that was drawn last; a new one takes the keyboard.
    open: Option<String>,
    /// How often it was drawn.
    drawn: u8,
    /// Which question about an existing file is open, and since when.
    conflict: Option<(TransferId, Instant)>,
    /// "Same answer for the others".
    all: bool,
}

/// A window over the window; true when it should close (Esc, or a click
/// beside it).
pub(super) fn modal(cx: &Cx, ui: &Ui, id: Id, width: f32, add: impl FnOnce(&mut Ui)) -> bool {
    let theme = &cx.theme;
    let frame = Frame::NONE
        .fill(c(theme.surface))
        .stroke(Stroke::new(1.0, c(theme.border)))
        .corner_radius(paint::radius(theme))
        .inner_margin(Margin::same(20));
    let response = egui::Modal::new(id)
        .frame(frame)
        .backdrop_color(Color32::from_black_alpha(140))
        .show(ui.ctx(), |ui| {
            let room = ui.ctx().content_rect().width() - 80.0;
            ui.set_width(width.min(room));
            ui.spacing_mut().item_spacing.y = 10.0;
            add(ui);
        });
    response.should_close()
}

pub(super) fn title(cx: &Cx, ui: &mut Ui, s: &str) {
    text(ui, s, paint::strong(17.0), c(cx.theme.text));
}

pub(super) fn paragraph(cx: &Cx, ui: &mut Ui, s: &str) {
    text(ui, s, paint::body(size::BODY), c(cx.theme.text_muted));
}

/// The buttons at the bottom. `first`: this dialog has just opened ([`FRESH`]), so
/// the first button takes the keyboard.
pub(super) fn answers(
    cx: &Cx,
    ui: &mut Ui,
    salt: &str,
    buttons: &[Button],
    first: bool,
) -> Option<usize> {
    ui.add_space(4.0);
    if first {
        let id = (salt, 0usize);
        let id = ui.scope_id().with(("explorer-button", id));
        ui.memory_mut(|m| m.request_focus(id));
    }
    buttons_right(cx, ui, salt, buttons)
}

/// The open question, if any.
pub(super) fn show(s: &mut State, cx: &Cx, ui: &mut Ui) {
    if !matches!(s.quit, super::quit::Quit::No) {
        return;
    }
    let name = match &s.ex.dialog {
        Some(Dialog::NewFolder { .. }) => "new-folder".to_string(),
        Some(Dialog::Rename { .. }) => "rename".into(),
        Some(Dialog::Delete(_)) => "delete".into(),
        Some(Dialog::MoveTo { .. }) => "move".into(),
        Some(Dialog::Purge { .. }) => "purge".into(),
        Some(Dialog::RestoreAs(r)) => format!("restore {} {}", r.item.id, r.to),
        None => return conflict(s, cx, ui),
    };
    s.dialogs.conflict = None;
    if s.dialogs.open.as_ref() != Some(&name) {
        s.dialogs.open = Some(name);
        s.dialogs.drawn = 0;
    }
    let first = s.dialogs.drawn < FRESH;
    s.dialogs.drawn = s.dialogs.drawn.saturating_add(1);
    let answer = match &s.ex.dialog {
        Some(Dialog::NewFolder { .. } | Dialog::Rename { .. }) => ask_name(s, cx, ui, first),
        Some(Dialog::MoveTo { .. }) => ask_place(s, cx, ui, first),
        _ => ask_plain(s, cx, ui, first),
    };
    match answer {
        Some(true) => s.ex.accept(cx.t),
        Some(false) => s.ex.close_dialog(),
        None => {}
    }
    if s.ex.dialog.is_none() {
        s.dialogs.open = None;
        s.list.take_focus();
    }
}

/// "Cancel" or "yes".
fn two(
    cx: &Cx,
    ui: &mut Ui,
    salt: &str,
    yes: &str,
    look: Look,
    off: Option<String>,
    first: bool,
) -> Option<bool> {
    let cancel = cx.t("files.cancel");
    let buttons = [Button::new(&cancel), Button::new(yes).look(look).off(off)];
    answers(cx, ui, salt, &buttons, first).map(|n| n == 1)
}

fn ask_plain(s: &State, cx: &Cx, ui: &Ui, first: bool) -> Option<bool> {
    let theme = &cx.theme;
    let mut answer = None;
    let closed = modal(cx, ui, Id::unique("explorer-ask"), 500.0, |ui| {
        let (yes, look) = match &s.ex.dialog {
            Some(Dialog::Delete(chosen)) => {
                let trail = s.ex.trail(&chosen.at, &chosen.folder);
                let device = s.ex.device_name(chosen.at.device);
                let (head, runs) = texts::delete_question(cx.t, &chosen.items, &trail, &device);
                title(cx, ui, &head);
                let w = ui.available_width();
                let (muted, strong) = (c(theme.text_muted), c(theme.text));
                let g = paint::rich(ui.painter(), &runs, size::BODY, muted, strong, w);
                let (r, _) = ui.allocate_exact_size(g.size(), Sense::hover());
                ui.painter().galley(r.min, g, muted);
                (cx.t("files.delete.confirm"), Look::DangerFill)
            }
            Some(Dialog::Purge { item, count, .. }) => {
                let [head, body, yes] = texts::purge_question(cx.t, item.as_ref(), *count);
                title(cx, ui, &head);
                paragraph(cx, ui, &body);
                (yes, Look::DangerFill)
            }
            Some(Dialog::RestoreAs(r)) => {
                let (old, new) = restore_names(cx.t, s, r);
                title(cx, ui, &old);
                paragraph(cx, ui, &new);
                (cx.t("files.restore.confirm"), Look::Primary)
            }
            _ => return,
        };
        answer = two(cx, ui, "ask", &yes, look, None, first);
    });
    answer.or(closed.then_some(false))
}

fn restore_names(
    t: &Texts,
    s: &State,
    r: &crate::files::explorer::state::RestoreAs,
) -> (String, String) {
    let old = r.item.path.rsplit('/').next().unwrap_or_default();
    let place = s.ex.trail(&r.at, &r.to.parent().unwrap_or_default());
    let new = names::short(r.to.name().unwrap_or_default(), 60);
    (
        t.tf("files.restore.title", &[("name", &names::short(old, 60))]),
        t.tf(
            "files.restore.body",
            &[("place", &names::short(&place, 60)), ("new", &new)],
        ),
    )
}

fn ask_name(s: &mut State, cx: &Cx, ui: &Ui, first: bool) -> Option<bool> {
    let theme = &cx.theme;
    let problem = s.ex.dialog_problem(cx.t);
    let (head, label, yes) = match &s.ex.dialog {
        Some(Dialog::Rename { old, .. }) => (
            cx.tf("files.rename.title", &[("name", &names::short(old, 60))]),
            cx.t("files.rename.name"),
            cx.t("files.rename.confirm"),
        ),
        Some(Dialog::NewFolder { at, folder, .. }) => {
            let place = names::short(&s.ex.trail(at, folder), 60);
            (
                cx.tf("files.new_folder.title", &[("place", &place)]),
                cx.t("files.new_folder.name"),
                cx.t("files.new_folder.confirm"),
            )
        }
        _ => return None,
    };
    let Some(
        Dialog::NewFolder {
            name, error, call, ..
        }
        | Dialog::Rename {
            name, error, call, ..
        },
    ) = &mut s.ex.dialog
    else {
        return None;
    };
    let busy = call.is_some();
    let mut answer = None;
    let closed = modal(cx, ui, Id::unique("explorer-name"), 440.0, |ui| {
        title(cx, ui, &head);
        text(ui, &label, paint::strong(13.0), c(theme.text_muted));
        let field = name_field(ui, theme, "explorer-name", name, NAME_LIMIT, !busy);
        if first {
            field.request_focus();
        }
        if field.changed() {
            *error = None;
        }
        let enter = field.lost_focus() && ui.input(|i| i.key_pressed(Key::Enter));
        // An empty name is no mistake yet, only a reason to wait.
        let told = error
            .clone()
            .or(problem.clone().filter(|_| !name.is_empty()));
        if let Some(told) = told {
            text(ui, &told, paint::body(size::SMALL), c(theme.text));
        }
        let (label, off) = if busy {
            let wait = cx.t("files.dialog.working");
            (wait.clone(), Some(wait))
        } else {
            (yes, problem.clone())
        };
        answer = two(cx, ui, "name", &label, Look::Primary, off.clone(), false);
        if enter {
            if off.is_none() {
                answer = Some(true);
            } else {
                field.request_focus();
            }
        }
    });
    answer.or(closed.then_some(false))
}

fn ask_place(s: &mut State, cx: &Cx, ui: &Ui, first: bool) -> Option<bool> {
    const ROW_H: f32 = 32.0;
    let theme = &cx.theme;
    let problem = s.ex.dialog_problem(cx.t);
    let mut look = None;
    let mut answer = None;
    let closed = {
        let Some(Dialog::MoveTo {
            chosen,
            path,
            folders,
        }) = &s.ex.dialog
        else {
            return None;
        };
        let share = names::short(&s.ex.share_name(&chosen.at), 40);
        let trail = s.ex.trail(&chosen.at, path);
        modal(cx, ui, Id::unique("explorer-move"), 480.0, |ui| {
            let items = texts::items(cx.t, chosen.items.len());
            title(cx, ui, &cx.tf("files.move.title", &[("items", &items)]));
            paragraph(cx, ui, &cx.tf("files.move.where", &[("share", &share)]));
            text(ui, &trail, paint::strong(size::BODY), c(theme.text));
            if let Some(up) = path.parent() {
                let label = cx.t("files.move.up");
                let b = Button::new(&label).icon(Icon::ArrowUp);
                let size = Vec2::new(b.width(ui), 32.0);
                let (r, _) = ui.allocate_exact_size(size, Sense::hover());
                if b.clicked(cx, ui, r, "move-up") {
                    look = Some(up);
                }
            }
            let note = match (&folders.error, &folders.value) {
                (Some(e), _) => Some(texts::client_error(cx.t, e)),
                (None, None) => Some(cx.t("files.explore.loading")),
                (None, Some(f)) if f.is_empty() => Some(cx.t("files.move.none")),
                _ => None,
            };
            if let Some(note) = note {
                text(ui, &note, paint::body(size::DETAIL), c(theme.text_muted));
            } else if let Some(list) = &folders.value {
                ui.spacing_mut().item_spacing.y = 0.0;
                ScrollArea::vertical()
                    .id_salt(("explorer-move", path.to_string()))
                    .max_height(220.0)
                    .auto_shrink([false, true])
                    .show_rows(ui, ROW_H, list.len(), |ui, range| {
                        for name in &list[range] {
                            let shown = names::show(name);
                            let (rect, r) = tree_row(ui, ROW_H, ("move", name), &shown);
                            let painter = ui.painter();
                            if r.hovered() {
                                painter.rect_filled(rect, paint::radius(theme), c(theme.raised));
                            }
                            let at = Pos2::new(rect.min.x + 18.0, rect.center().y);
                            let at = Rect::from_center_size(at, Vec2::splat(17.0));
                            crate::gui::files::folder_icon(painter, theme, at);
                            let g = paint::line(
                                painter,
                                &shown,
                                paint::body(size::BODY),
                                c(theme.text),
                                rect.width() - 44.0,
                            );
                            let x = rect.min.x + 36.0;
                            paint::galley_mid(painter, g, x, rect.center().y, c(theme.text));
                            ring(ui, theme, &r, rect.shrink(2.0));
                            if r.clicked() {
                                look = path.join(name).ok();
                            }
                        }
                    });
                ui.spacing_mut().item_spacing.y = 10.0;
            }
            if let Some(why) = &problem {
                text(ui, why, paint::body(size::SMALL), c(theme.text_muted));
            }
            let off = problem.clone().or_else(|| {
                folders
                    .value
                    .is_none()
                    .then(|| cx.t("files.explore.loading"))
            });
            let yes = cx.t("files.move.confirm");
            answer = two(cx, ui, "move", &yes, Look::Primary, off, first);
        })
    };
    if let Some(path) = look {
        s.ex.move_look(path);
    }
    answer.or(closed.then_some(false))
}

/// "It already exists": the only place where "replace" can be answered.
fn conflict(s: &mut State, cx: &Cx, ui: &mut Ui) {
    let Some(q) = s.ex.queue.question() else {
        if s.dialogs.conflict.take().is_some() {
            s.list.take_focus();
        }
        s.dialogs.open = None;
        return;
    };
    let id = q.item.view.id;
    if s.dialogs.conflict.map(|(open, _)| open) != Some(id) {
        s.dialogs.conflict = Some((id, Instant::now()));
        s.dialogs.all = false;
        s.dialogs.drawn = 0;
    }
    let first = s.dialogs.drawn < FRESH;
    s.dialogs.drawn = s.dialogs.drawn.saturating_add(1);
    let ready = s
        .dialogs
        .conflict
        .is_some_and(|(_, since)| since.elapsed() >= REPLACE_AFTER);
    if !ready {
        ui.ctx().request_repaint_after(REPLACE_AFTER);
    }
    let (head, body) = question_texts(cx.t, &q);
    let mut all = s.dialogs.all;
    let mut answer = None;
    let closed = modal(cx, ui, Id::unique("explorer-exists"), 540.0, |ui| {
        title(cx, ui, &head);
        paragraph(cx, ui, &body);
        if !q.others.is_empty() {
            let n = q.others.len().to_string();
            check(cx, ui, &cx.tf("files.exists.all", &[("n", &n)]), &mut all);
        }
        let keys = [
            "files.exists.later",
            "files.exists.skip",
            "files.exists.keep_both",
            "files.exists.replace",
        ];
        let labels = keys.map(|k| cx.t(k));
        let mut buttons: Vec<Button> = labels[..3].iter().map(|l| Button::new(l)).collect();
        if q.can_replace {
            let off = (!ready).then(String::new);
            buttons.push(Button::new(&labels[3]).look(Look::DangerFill).off(off));
        }
        answer = answers(cx, ui, "exists", &buttons, first);
    });
    s.dialogs.all = all;
    match answer {
        Some(1) => s.ex.answer_conflict(Choice::Skip, all),
        Some(2) => s.ex.answer_conflict(Choice::KeepBoth, all),
        Some(3) if ready => s.ex.answer_conflict(Choice::Replace, all),
        Some(0) => s.ex.conflict_later(),
        _ if closed => s.ex.conflict_later(),
        _ => {}
    }
}

/// A box to tick.
fn check(cx: &Cx, ui: &mut Ui, label: &str, on: &mut bool) {
    let theme = &cx.theme;
    let w = ui.available_width();
    let font = paint::body(size::DETAIL);
    let g = paint::wrapped(ui.painter(), label, font, c(theme.text), w - 28.0);
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, g.size().y.max(20.0)), Sense::hover());
    let id = ui.scope_id().with("explorer-check");
    let r = ui
        .interact(rect, id, Sense::click())
        .on_hover_cursor(egui::CursorIcon::PointingHand);
    if r.clicked() {
        *on = !*on;
    }
    let state = *on;
    r.widget_info(|| WidgetInfo::selected(Role::CheckBox, true, state, label));
    let painter = ui.painter();
    let at = Pos2::new(rect.min.x + 9.0, rect.center().y);
    let square = Rect::from_center_size(at, Vec2::splat(18.0));
    let (fill, border) = if *on {
        (theme.button, theme.button)
    } else {
        (theme.title_bar, theme.text_muted)
    };
    let line = Stroke::new(1.0, c(border));
    let round = egui::CornerRadius::same(theme.radius.min(4));
    painter.rect(square, round, c(fill), line, StrokeKind::Inside);
    if *on {
        paint::icon(painter, Icon::Check, square.shrink(1.0), c(theme.on_button));
    }
    let y = rect.center().y;
    paint::galley_mid(painter, g, rect.min.x + 28.0, y, c(theme.text));
    ring(ui, theme, &r, rect);
}
