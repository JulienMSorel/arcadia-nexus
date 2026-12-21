//! The screens, drawn to match the mockups: title bar, navigation with the
//! status band, the devices list and its detail panel, Settings and the
//! "coming in phase N" panels. Layout is fixed pixel geometry taken from
//! the mockups (see `theme::layout` and `theme::size`); texts come from
//! `view` and the i18n files.

use std::time::Duration;

use eframe::egui::{
    self, Align, CornerRadius, CursorIcon, FontId, Layout, Pos2, Rect, ResizeDirection, ScrollArea,
    Sense, Stroke, StrokeKind, Ui, UiBuilder, Vec2, ViewportCommand,
};

use super::paint::{self, c};
use super::{App, Screen};
use crate::i18n::Lang;
use crate::icons::Icon;
use crate::theme::{layout, size, Theme, ThemeId};
use crate::view::{self, AgentState, DeviceRow, Dot};

/// How long the "Copied" note stays.
const TOAST_FOR: Duration = Duration::from_millis(2500);

/// A command shown in running text stays on one line.
fn unbroken(command: &str) -> String {
    command.replace(' ', "\u{a0}")
}

/// egui's own widgets (scroll bars, tooltips, text selection) in the
/// theme's colours and the mockups' type sizes.
pub fn style(style: &mut egui::Style, theme: &Theme) {
    use egui::TextStyle;
    style.text_styles = [
        (TextStyle::Heading, paint::title(size::H1)),
        (TextStyle::Body, paint::body(size::BODY)),
        (TextStyle::Button, paint::strong(size::BODY)),
        (TextStyle::Small, paint::body(size::SMALL)),
        (TextStyle::Monospace, FontId::monospace(13.0)),
    ]
    .into();
    style.spacing.item_spacing = Vec2::new(8.0, 8.0);
    let v = &mut style.visuals;
    v.dark_mode = theme.dark;
    v.override_text_color = Some(c(theme.text));
    v.panel_fill = c(theme.bg);
    v.window_fill = c(theme.surface);
    v.window_stroke = Stroke::new(1.0, c(theme.border));
    v.window_corner_radius = paint::radius(theme);
    v.menu_corner_radius = paint::radius(theme);
    v.extreme_bg_color = c(theme.surface);
    v.faint_bg_color = c(theme.surface);
    v.hyperlink_color = c(theme.accent_text);
    v.selection.bg_fill = c(theme.accent).gamma_multiply(0.35);
    v.selection.stroke = Stroke::new(1.0, c(theme.text));
    let r = paint::radius(theme);
    let w = &mut v.widgets;
    w.noninteractive.bg_fill = c(theme.surface);
    w.noninteractive.weak_bg_fill = c(theme.surface);
    w.noninteractive.bg_stroke = Stroke::new(1.0, c(theme.border));
    w.noninteractive.fg_stroke = Stroke::new(1.0, c(theme.text));
    for (wv, fill, fg) in [
        (&mut w.inactive, theme.border, theme.text_muted),
        (&mut w.hovered, theme.text_muted, theme.text),
        (&mut w.active, theme.accent, theme.text),
        (&mut w.open, theme.raised, theme.text),
    ] {
        wv.bg_fill = c(fill);
        wv.weak_bg_fill = c(theme.raised);
        wv.fg_stroke = Stroke::new(1.0, c(fg));
        wv.bg_stroke = Stroke::new(1.0, c(theme.border));
        wv.corner_radius = r;
    }
}

/// The whole window.
pub fn window(app: &mut App, ui: &mut Ui) {
    let theme = app.theme;
    let full = ui.ctx().content_rect();
    let painter = ui.painter().clone();
    painter.rect_filled(full, CornerRadius::ZERO, c(theme.bg));

    let bar = Rect::from_min_size(full.min, Vec2::new(full.width(), layout::TITLE_BAR_H));
    title_bar(app, ui, bar);

    let body = Rect::from_min_max(Pos2::new(full.min.x, bar.max.y), full.max);
    if super::guest::shown(app) {
        // A guest's device: the simple Minecraft view only, no nav (P2-06).
        super::guest::view(app, ui, body);
        toast(app, ui, full);
        border_and_edges(app, ui, full);
        return;
    }
    let nav_rect = Rect::from_min_size(body.min, Vec2::new(layout::NAV_W, body.height()));
    nav(app, ui, nav_rect);

    let main = Rect::from_min_max(Pos2::new(nav_rect.max.x, body.min.y), body.max);
    match app.screen {
        Screen::Devices => devices(app, ui, main),
        Screen::Settings => settings(app, ui, main),
        Screen::Invites => super::invites::screen(app, ui, main),
        Screen::Minecraft => super::minecraft::screen(app, ui, main),
        Screen::Files => super::files::screen(app, ui, main),
        other => coming_soon(app, ui, main, other),
    }

    toast(app, ui, full);
    border_and_edges(app, ui, full);
}

/// The 1 px window border and the resize edges (not when maximized).
fn border_and_edges(app: &App, ui: &mut Ui, full: Rect) {
    let maximized = ui.ctx().input(|i| i.viewport().maximized.unwrap_or(false));
    if !maximized {
        ui.painter().rect_stroke(
            full,
            CornerRadius::ZERO,
            Stroke::new(1.0, c(app.theme.border)),
            StrokeKind::Inside,
        );
        resize_edges(ui, full);
    }
}

/// A child `Ui` limited to `rect`, laid out top-down.
pub(super) fn child(ui: &mut Ui, rect: Rect, salt: &str) -> Ui {
    ui.new_child(
        UiBuilder::new()
            .id_salt(salt)
            .max_rect(rect)
            .layout(Layout::top_down(Align::Min)),
    )
}

// --- Title bar -------------------------------------------------------------

#[derive(Clone, Copy)]
enum Caption {
    Minimize,
    Maximize,
    Close,
}

fn title_bar(app: &mut App, ui: &mut Ui, bar: Rect) {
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

    // The mark and the name.
    let mark = Rect::from_center_size(
        Pos2::new(bar.min.x + 14.0 + 8.0, bar.center().y),
        Vec2::splat(16.0),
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

    // Caption buttons, 46 px each, at the right (the guest's simple view
    // has no maximize, as in its mockup).
    let guest = super::guest::shown(app);
    let buttons: &[Caption] = if guest {
        &[Caption::Minimize, Caption::Close]
    } else {
        &[Caption::Minimize, Caption::Maximize, Caption::Close]
    };
    let n = buttons.len();
    let drag = Rect::from_min_max(bar.min, Pos2::new(bar.max.x - 46.0 * n as f32, bar.max.y));
    let response = ui.interact(
        drag,
        ui.scope_id().with("title-drag"),
        Sense::click_and_drag(),
    );
    let ctx = ui.ctx().clone();
    let maximized = ctx.input(|i| i.viewport().maximized.unwrap_or(false));
    if response.double_clicked() && !guest {
        ctx.send_viewport_cmd(ViewportCommand::Maximized(!maximized));
    } else if response.drag_started() {
        ctx.send_viewport_cmd(ViewportCommand::StartDrag);
    }

    for (k, which) in buttons.iter().copied().enumerate() {
        let x = bar.max.x - 46.0 * (n - k) as f32;
        let rect = Rect::from_min_max(
            Pos2::new(x, bar.min.y),
            Pos2::new(x + 46.0, bar.max.y - 1.0),
        );
        let key = match which {
            Caption::Minimize => "app.window.minimize",
            Caption::Maximize if maximized => "app.window.restore",
            Caption::Maximize => "app.window.maximize",
            Caption::Close => "app.window.close",
        };
        let hint = app.t(key);
        let r = ui
            .interact(rect, ui.scope_id().with(("caption", k)), Sense::click())
            .on_hover_text(hint);
        let mut fg = c(theme.text_muted);
        if r.hovered() {
            let fill = match which {
                Caption::Close => egui::Color32::from_rgb(0xc4, 0x2b, 0x1c),
                _ => c(theme.raised),
            };
            painter.rect_filled(rect, CornerRadius::ZERO, fill);
            fg = match which {
                Caption::Close => egui::Color32::WHITE,
                _ => c(theme.text),
            };
        }
        caption_glyph(&painter, which, rect.center(), maximized, fg);
        if r.clicked() {
            match which {
                Caption::Minimize => ctx.send_viewport_cmd(ViewportCommand::Minimized(true)),
                Caption::Maximize => ctx.send_viewport_cmd(ViewportCommand::Maximized(!maximized)),
                Caption::Close => app.hide(&ctx),
            }
        }
    }
}

fn caption_glyph(
    painter: &egui::Painter,
    which: Caption,
    at: Pos2,
    maximized: bool,
    fg: egui::Color32,
) {
    let stroke = Stroke::new(1.0, fg);
    match which {
        Caption::Minimize => {
            painter.hline(at.x - 5.0..=at.x + 5.0, at.y + 0.5, stroke);
        }
        Caption::Maximize if maximized => {
            let back = Rect::from_center_size(at + Vec2::new(1.5, -1.5), Vec2::splat(8.0));
            let front = Rect::from_center_size(at + Vec2::new(-1.0, 1.0), Vec2::splat(8.0));
            painter.rect_stroke(back, CornerRadius::same(1), stroke, StrokeKind::Middle);
            painter.rect_filled(front, CornerRadius::same(1), egui::Color32::TRANSPARENT);
            painter.rect_stroke(front, CornerRadius::same(1), stroke, StrokeKind::Middle);
        }
        Caption::Maximize => {
            let r = Rect::from_center_size(at, Vec2::splat(10.0));
            painter.rect_stroke(r, CornerRadius::same(1), stroke, StrokeKind::Middle);
        }
        Caption::Close => {
            let d = 5.0;
            painter.line_segment([at + Vec2::new(-d, -d), at + Vec2::new(d, d)], stroke);
            painter.line_segment([at + Vec2::new(-d, d), at + Vec2::new(d, -d)], stroke);
        }
    }
}

/// Thin invisible borders to resize the undecorated window.
fn resize_edges(ui: &mut Ui, full: Rect) {
    let e = 5.0;
    let (x0, y0, x1, y1) = (full.min.x, full.min.y, full.max.x, full.max.y);
    let zones = [
        (
            Rect::from_min_max(Pos2::new(x0 + e, y0), Pos2::new(x1 - e, y0 + e)),
            ResizeDirection::North,
            CursorIcon::ResizeVertical,
        ),
        (
            Rect::from_min_max(Pos2::new(x0 + e, y1 - e), Pos2::new(x1 - e, y1)),
            ResizeDirection::South,
            CursorIcon::ResizeVertical,
        ),
        (
            Rect::from_min_max(Pos2::new(x0, y0 + e), Pos2::new(x0 + e, y1 - e)),
            ResizeDirection::West,
            CursorIcon::ResizeHorizontal,
        ),
        (
            Rect::from_min_max(Pos2::new(x1 - e, y0 + e), Pos2::new(x1, y1 - e)),
            ResizeDirection::East,
            CursorIcon::ResizeHorizontal,
        ),
        (
            Rect::from_min_max(Pos2::new(x0, y0), Pos2::new(x0 + e, y0 + e)),
            ResizeDirection::NorthWest,
            CursorIcon::ResizeNwSe,
        ),
        (
            Rect::from_min_max(Pos2::new(x1 - e, y1 - e), Pos2::new(x1, y1)),
            ResizeDirection::SouthEast,
            CursorIcon::ResizeNwSe,
        ),
        (
            Rect::from_min_max(Pos2::new(x1 - e, y0), Pos2::new(x1, y0 + e)),
            ResizeDirection::NorthEast,
            CursorIcon::ResizeNeSw,
        ),
        (
            Rect::from_min_max(Pos2::new(x0, y1 - e), Pos2::new(x0 + e, y1)),
            ResizeDirection::SouthWest,
            CursorIcon::ResizeNeSw,
        ),
    ];
    for (k, (rect, dir, cursor)) in zones.into_iter().enumerate() {
        let r = ui
            .interact(rect, ui.scope_id().with(("resize", k)), Sense::drag())
            .on_hover_cursor(cursor);
        if r.drag_started() {
            ui.ctx()
                .send_viewport_cmd(ViewportCommand::BeginResize(dir));
        }
    }
}

// --- Navigation and status band ------------------------------------------

fn nav(app: &mut App, ui: &mut Ui, rect: Rect) {
    let theme = app.theme;
    let painter = ui.painter().clone();
    painter.rect_filled(rect, CornerRadius::ZERO, c(theme.nav));
    paint::vline(
        &painter,
        rect.max.x,
        rect.min.y,
        rect.max.y,
        c(theme.border),
    );

    let inner = Rect::from_min_max(
        rect.min + Vec2::new(10.0, 16.0),
        rect.max - Vec2::new(11.0, 16.0),
    );
    // Brand.
    let brand = paint::spaced(
        &painter,
        &app.t("app.title"),
        paint::title(theme.brand_size),
        c(theme.accent_text),
        theme.title_spacing_em,
    );
    let brand_h = brand.size().y;
    painter.galley(
        inner.min + Vec2::new(12.0, 2.0),
        brand,
        c(theme.accent_text),
    );
    let mut y = inner.min.y + 2.0 + brand_h + 14.0;

    // Items: 9 px padding around a 14 px line (about 18 px), 2 px apart.
    let item_h = 36.0;
    for screen in Screen::ALL {
        // Invites, Minecraft and Files: owner devices only.
        let owners = matches!(screen, Screen::Invites | Screen::Minecraft | Screen::Files);
        if owners && !super::invites::visible(app) {
            continue;
        }
        let r = Rect::from_min_size(Pos2::new(inner.min.x, y), Vec2::new(inner.width(), item_h));
        let response = ui
            .interact(
                r,
                ui.scope_id().with(("nav", screen.label_key())),
                Sense::click(),
            )
            .on_hover_cursor(CursorIcon::PointingHand);
        let active = app.screen == screen;
        let fg = if active {
            painter.rect_filled(r, paint::radius(&theme), c(theme.selected));
            let bar = Rect::from_min_size(r.min, Vec2::new(3.0, r.height()));
            let rr = theme.radius;
            painter.rect_filled(
                bar,
                CornerRadius {
                    nw: rr,
                    sw: rr,
                    ne: 0,
                    se: 0,
                },
                c(theme.accent),
            );
            c(theme.text)
        } else if response.hovered() {
            painter.rect_filled(r, paint::radius(&theme), c(theme.raised));
            c(theme.text)
        } else {
            c(theme.text_muted)
        };
        let icon = Rect::from_center_size(
            Pos2::new(r.min.x + 12.0 + 9.0, r.center().y),
            Vec2::splat(18.0),
        );
        paint::icon(&painter, screen.icon(), icon, fg);
        let font = if active {
            paint::strong(size::BODY)
        } else {
            paint::body(size::BODY)
        };
        let label = paint::line(
            &painter,
            &app.t(screen.label_key()),
            font,
            fg,
            r.max.x - icon.max.x - 18.0,
        );
        paint::galley_mid(&painter, label, icon.max.x + 10.0, r.center().y, fg);
        if response.clicked() {
            app.screen = screen;
        }
        y += item_h + 2.0;
    }

    // The status band at the bottom.
    let band = view::band(&app.texts, app.status.as_ref(), app.now());
    let w = inner.width();
    let text_w = w - 24.0;
    let title_g = paint::wrapped(
        &painter,
        &band.title,
        paint::strong(size::SMALL),
        c(theme.text),
        text_w - 16.0,
    );
    let lines: Vec<_> = band
        .lines
        .iter()
        .map(|l| {
            paint::wrapped(
                &painter,
                l,
                paint::body(size::SMALL),
                c(theme.text_muted),
                text_w,
            )
        })
        .collect();
    let mut h = 24.0 + title_g.size().y;
    for g in &lines {
        h += 4.0 + g.size().y;
    }
    let card = Rect::from_min_size(Pos2::new(inner.min.x, inner.max.y - h), Vec2::new(w, h));
    if card.min.y > y + 8.0 {
        painter.rect(
            card,
            paint::radius(&theme),
            c(theme.surface),
            Stroke::new(1.0, c(theme.border)),
            StrokeKind::Inside,
        );
        let mut ty = card.min.y + 12.0;
        let title_h = title_g.size().y;
        paint::dot(
            &painter,
            Pos2::new(card.min.x + 12.0 + 4.5, ty + title_h.min(16.0) / 2.0),
            paint::dot_colour(&theme, band.dot),
        );
        painter.galley(
            Pos2::new(card.min.x + 12.0 + 16.0, ty),
            title_g,
            c(theme.text),
        );
        ty += title_h;
        for g in lines {
            ty += 4.0;
            let gh = g.size().y;
            painter.galley(Pos2::new(card.min.x + 12.0, ty), g, c(theme.text_muted));
            ty += gh;
        }
    }
}

// --- Devices ---------------------------------------------------------------

/// The screen title (H1) in the theme's title font.
pub(super) fn heading(
    app: &App,
    painter: &egui::Painter,
    text: &str,
    left: f32,
    mid_y: f32,
) -> Rect {
    let theme = &app.theme;
    let g = paint::spaced(
        painter,
        text,
        paint::title(size::H1),
        c(theme.text),
        theme.title_spacing_em,
    );
    paint::galley_mid(painter, g, left, mid_y, c(theme.text))
}

fn devices(app: &mut App, ui: &mut Ui, main: Rect) {
    let theme = app.theme;
    let now = app.now();
    let painter = ui.painter().clone();
    let list = Rect::from_min_size(main.min, Vec2::new(layout::LIST_W, main.height()));
    paint::vline(
        &painter,
        list.max.x,
        list.min.y,
        list.max.y,
        c(theme.border),
    );
    let detail_rect = Rect::from_min_max(Pos2::new(list.max.x, main.min.y), main.max);

    // Header: title and "Invite".
    let inner = Rect::from_min_max(
        list.min + Vec2::new(18.0, 20.0),
        list.max - Vec2::new(18.0, 20.0),
    );
    let head = Rect::from_min_size(inner.min, Vec2::new(inner.width(), layout::BUTTON_H));
    heading(
        app,
        &painter,
        &app.t("devices.title"),
        head.min.x,
        head.center().y,
    );
    // "Invite" only where invites can be made: owner devices.
    if super::invites::visible(app) {
        let invite = app.t("devices.invite");
        let bw = paint::button_width(ui, &invite, true);
        let brect = Rect::from_min_size(
            Pos2::new(head.max.x - bw, head.min.y),
            Vec2::new(bw, layout::BUTTON_H),
        );
        let r = ui
            .interact(brect, ui.scope_id().with("invite"), Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand);
        paint::paint_button(ui, &theme, brect, &r, &invite, Some(Icon::UserPlus), true);
        if r.clicked() {
            app.screen = Screen::Invites;
        }
    }

    let rest = Rect::from_min_max(
        Pos2::new(inner.min.x, head.max.y + 16.0),
        Pos2::new(inner.max.x, list.max.y),
    );
    let state = view::agent_state(app.status.as_ref(), now);
    let Some(status) = app.status.clone() else {
        let mut cui = child(ui, rest, "no-status");
        notice(
            app,
            &mut cui,
            Dot::Offline,
            &app.t("devices.empty.no_status.title"),
            &app.texts.tf(
                "devices.empty.no_status.body",
                &[("command", &unbroken(view::INSTALL_COMMAND))],
            ),
        );
        let mut dui = child(
            ui,
            detail_rect.shrink2(Vec2::new(22.0, 20.0)),
            "detail-empty",
        );
        muted(app, &mut dui, &app.t("devices.select"));
        return;
    };

    let groups = view::device_groups(&status, now);
    let me = status.this_device.as_ref().map(|d| d.device_id);
    let rows: Vec<&DeviceRow> = groups.iter().flat_map(|g| g.rows.iter()).collect();
    if !rows.iter().any(|r| Some(r.virtual_ip) == app.selected) {
        app.selected = rows
            .iter()
            .find(|r| !r.is_this())
            .or(rows.first())
            .map(|r| r.virtual_ip);
    }

    let mut lui = child(ui, rest, "device-list");
    ScrollArea::vertical()
        .id_salt("devices-scroll")
        .auto_shrink([false, false])
        .show(&mut lui, |ui| {
            ui.spacing_mut().item_spacing = Vec2::new(0.0, 10.0);
            if state == AgentState::Stale {
                let when = view::since(&app.texts, status.updated, now);
                let body = app.texts.tf(
                    "devices.empty.stale.body",
                    &[("when", &when), ("command", &unbroken(view::START_COMMAND))],
                );
                notice(app, ui, Dot::Warn, &app.t("app.band.agent_stopped"), &body);
            }
            for (k, group) in groups.iter().enumerate() {
                if k > 0 {
                    ui.add_space(6.0);
                }
                let g = paint::line(
                    ui.painter(),
                    &app.t(group.group.title_key()),
                    paint::strong(size::SMALL),
                    c(theme.text_muted),
                    ui.available_width(),
                );
                let (r, _) = ui.allocate_exact_size(
                    Vec2::new(ui.available_width(), g.size().y),
                    Sense::hover(),
                );
                ui.painter().galley(r.min, g, c(theme.text_muted));
                for row in &group.rows {
                    if device_row(app, ui, &status, row, me, now) {
                        app.selected = Some(row.virtual_ip);
                    }
                }
            }
            if rows.iter().all(|r| r.is_this()) {
                let text = app.t("devices.empty.no_peers");
                muted(app, ui, &text);
            }
        });

    let selected = rows
        .iter()
        .find(|r| Some(r.virtual_ip) == app.selected)
        .map(|r| (*r).clone());
    let dinner = Rect::from_min_max(
        detail_rect.min + Vec2::new(22.0, 20.0),
        detail_rect.max - Vec2::new(22.0, 20.0),
    );
    match selected {
        Some(row) => detail(app, ui, dinner, &row, me, now),
        None => {
            let mut dui = child(ui, dinner, "detail-empty");
            muted(app, &mut dui, &app.t("devices.select"));
        }
    }
}

/// Muted text that wraps.
pub(super) fn muted(app: &App, ui: &mut Ui, text: &str) {
    let g = paint::wrapped(
        ui.painter(),
        text,
        paint::body(size::DETAIL),
        c(app.theme.text_muted),
        ui.available_width(),
    );
    let (r, _) = ui.allocate_exact_size(g.size(), Sense::hover());
    ui.painter().galley(r.min, g, c(app.theme.text_muted));
}

/// A card with a dot, a title and wrapped text (empty states).
pub(super) fn notice(app: &App, ui: &mut Ui, dot: Dot, title: &str, body: &str) {
    let theme = &app.theme;
    let w = ui.available_width();
    let painter = ui.painter().clone();
    let tg = paint::wrapped(
        &painter,
        title,
        paint::strong(size::BODY),
        c(theme.text),
        w - 32.0 - 16.0,
    );
    let bg = paint::wrapped(
        &painter,
        body,
        paint::body(size::DETAIL),
        c(theme.text_muted),
        w - 32.0,
    );
    let h = 14.0 + tg.size().y + 6.0 + bg.size().y + 14.0;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, h), Sense::hover());
    painter.rect(
        rect,
        paint::radius(theme),
        c(theme.surface),
        Stroke::new(1.0, c(theme.border)),
        StrokeKind::Inside,
    );
    let mut y = rect.min.y + 14.0;
    paint::dot(
        &painter,
        Pos2::new(rect.min.x + 16.0 + 4.5, y + 9.0),
        paint::dot_colour(theme, dot),
    );
    let th = tg.size().y;
    painter.galley(Pos2::new(rect.min.x + 16.0 + 16.0, y), tg, c(theme.text));
    y += th + 6.0;
    painter.galley(Pos2::new(rect.min.x + 16.0, y), bg, c(theme.text_muted));
}

/// One 62 px row of the list; returns true when clicked.
fn device_row(
    app: &App,
    ui: &mut Ui,
    status: &crate::status::StatusFile,
    row: &DeviceRow,
    me: Option<nexus_core::device::DeviceId>,
    now: u64,
) -> bool {
    let theme = &app.theme;
    let w = ui.available_width();
    let h = 12.0 * 2.0 + layout::ROW_ICON + 2.0;
    let (rect, response) = ui.allocate_exact_size(Vec2::new(w, h), Sense::click());
    let response = response.on_hover_cursor(CursorIcon::PointingHand);
    let selected = app.selected == Some(row.virtual_ip);
    let (fill, border) = if selected {
        (theme.selected, theme.accent)
    } else if response.hovered() {
        (theme.raised, theme.border)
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

    let icon_box = Rect::from_min_size(
        Pos2::new(rect.min.x + 14.0, rect.center().y - layout::ROW_ICON / 2.0),
        Vec2::splat(layout::ROW_ICON),
    );
    painter.rect_filled(icon_box, paint::radius(theme), c(theme.raised));
    paint::icon(
        painter,
        Icon::Monitor,
        Rect::from_center_size(icon_box.center(), Vec2::splat(18.0)),
        c(theme.text_muted),
    );

    // State at the right.
    let (dot, state) = view::row_state(&app.texts, row, status, now);
    let sg = painter.layout_no_wrap(state, paint::body(size::SMALL), c(theme.text_muted));
    let sx = rect.max.x - 14.0 - sg.size().x;
    paint::galley_mid(painter, sg, sx, rect.center().y, c(theme.text_muted));
    let dot_x = sx - 6.0 - 4.5;
    paint::dot(
        painter,
        Pos2::new(dot_x, rect.center().y),
        paint::dot_colour(theme, dot),
    );

    // Name and subtitle.
    let tx = icon_box.max.x + 12.0;
    let tw = (dot_x - 4.5 - 12.0 - tx).max(20.0);
    let name = paint::line(
        painter,
        &row.name,
        paint::strong(size::BODY),
        c(theme.text),
        tw,
    );
    let sub = paint::line(
        painter,
        &view::row_subtitle(&app.texts, row, me),
        paint::body(size::SMALL),
        c(theme.text_muted),
        tw,
    );
    let total = name.size().y + 2.0 + sub.size().y;
    let top = rect.center().y - total / 2.0;
    let nh = name.size().y;
    painter.galley(Pos2::new(tx, top), name, c(theme.text));
    painter.galley(Pos2::new(tx, top + nh + 2.0), sub, c(theme.text_muted));

    if response.has_focus() {
        painter.rect_stroke(
            rect.expand(2.0),
            paint::radius(theme),
            Stroke::new(2.0, c(theme.accent)),
            StrokeKind::Outside,
        );
    }
    response.clicked()
}

fn detail(
    app: &mut App,
    ui: &mut Ui,
    rect: Rect,
    row: &DeviceRow,
    me: Option<nexus_core::device::DeviceId>,
    now: u64,
) {
    let theme = app.theme;
    let painter = ui.painter().clone();

    // Header: tinted icon, name, state.
    let icon_box = Rect::from_min_size(rect.min, Vec2::splat(layout::DETAIL_ICON));
    painter.rect_filled(icon_box, paint::radius(&theme), c(theme.tint()));
    paint::icon(
        &painter,
        Icon::Monitor,
        Rect::from_center_size(icon_box.center(), Vec2::splat(26.0)),
        c(theme.accent),
    );
    let tx = icon_box.max.x + 14.0;
    let tw = rect.max.x - tx;
    let name = paint::line(
        &painter,
        &row.name,
        paint::strong(size::H2),
        c(theme.text),
        tw,
    );
    let nh = name.size().y;
    painter.galley(Pos2::new(tx, rect.min.y), name, c(theme.text));
    let (dot, sub) = view::detail_subtitle(&app.texts, row, now);
    let sg = paint::line(
        &painter,
        &sub,
        paint::body(size::DETAIL),
        c(theme.text_muted),
        tw - 16.0,
    );
    let sy = rect.min.y + nh + 3.0 + sg.size().y / 2.0;
    paint::dot(
        &painter,
        Pos2::new(tx + 4.5, sy),
        paint::dot_colour(&theme, dot),
    );
    paint::galley_mid(&painter, sg, tx + 16.0, sy, c(theme.text_muted));

    // Buttons.
    let mut y = rect.min.y + layout::DETAIL_ICON.max(nh + 3.0 + 18.0) + 14.0;
    let mut x = rect.min.x;
    let mut buttons: Vec<(String, Option<Icon>, bool, u8)> = Vec::new();
    if !row.is_this() {
        buttons.push((app.t("devices.browse_files"), Some(Icon::Folder), true, 0));
        buttons.push((app.t("devices.view_screen"), Some(Icon::Screen), false, 1));
    }
    buttons.push((app.t("devices.copy_ip"), None, row.is_this(), 2));
    for (text, icon, primary, action) in buttons {
        let w = paint::button_width(ui, &text, icon.is_some());
        if x + w > rect.max.x && x > rect.min.x {
            x = rect.min.x;
            y += layout::BUTTON_H + 8.0;
        }
        let br = Rect::from_min_size(Pos2::new(x, y), Vec2::new(w, layout::BUTTON_H));
        let r = ui
            .interact(
                br,
                ui.scope_id().with(("detail-button", action)),
                Sense::click(),
            )
            .on_hover_cursor(CursorIcon::PointingHand);
        paint::paint_button(ui, &theme, br, &r, &text, icon, primary);
        if r.clicked() {
            match action {
                0 => app.screen = Screen::Files,
                1 => app.screen = Screen::Remote,
                _ => {
                    let ip = row.virtual_ip.to_string();
                    ui.ctx().copy_text(ip.clone());
                    let note = app.texts.tf("devices.copied", &[("ip", &ip)]);
                    app.toast(note);
                }
            }
        }
        x += w + 8.0;
    }
    y += layout::BUTTON_H + 14.0;

    // Two cards side by side (one above the other when narrow).
    let connection: Vec<(String, String, bool)> = view::connection_fields(&app.texts, row);
    let device: Vec<(String, String, bool)> = view::device_fields(&app.texts, row, me, now)
        .into_iter()
        .map(|(a, b)| (a, b, false))
        .collect();
    let mut cards = vec![(app.t("devices.card.device"), device)];
    if !row.is_this() {
        cards.insert(0, (app.t("devices.card.connection"), connection));
    }
    let two = rect.width() >= 520.0 && cards.len() == 2;
    let cw = if two {
        (rect.width() - 12.0) / 2.0
    } else {
        rect.width()
    };
    let heights: Vec<f32> = cards.iter().map(|(_, f)| card_height(f.len())).collect();
    let row_h = heights.iter().cloned().fold(0.0, f32::max);
    let mut cx = rect.min.x;
    for (k, (title, fields)) in cards.iter().enumerate() {
        let h = if two { row_h } else { heights[k] };
        let r = Rect::from_min_size(Pos2::new(cx, y), Vec2::new(cw, h));
        card(&theme, &painter, r, title, fields);
        if two {
            cx += cw + 12.0;
        } else {
            y += h + 12.0;
        }
    }
}

const CARD_FIELD_H: f32 = 8.0 * 2.0 + 17.0 + 1.0;

fn card_height(fields: usize) -> f32 {
    14.0 + 17.0 + 6.0 + fields as f32 * CARD_FIELD_H + 14.0 - 8.0
}

/// A card with a title and label/value lines, as in the mockups.
fn card(
    theme: &Theme,
    painter: &egui::Painter,
    rect: Rect,
    title: &str,
    fields: &[(String, String, bool)],
) {
    painter.rect(
        rect,
        paint::radius(theme),
        c(theme.surface),
        Stroke::new(1.0, c(theme.border)),
        StrokeKind::Inside,
    );
    let x0 = rect.min.x + 16.0;
    let x1 = rect.max.x - 16.0;
    let tg = paint::line(
        painter,
        title,
        paint::strong(size::CARD_TITLE),
        c(theme.text_muted),
        x1 - x0,
    );
    painter.galley(Pos2::new(x0, rect.min.y + 14.0), tg, c(theme.text_muted));
    let mut y = rect.min.y + 14.0 + 17.0 + 6.0;
    for (label, value, ok) in fields {
        paint::hline(painter, x0, x1, y, c(theme.border));
        let mid = y + 1.0 + 8.0 + 8.5;
        let colour = if *ok { c(theme.ok) } else { c(theme.text) };
        let vg = painter.layout_no_wrap(value.clone(), paint::body(size::DETAIL), colour);
        let vw = vg.size().x.min((x1 - x0) * 0.62);
        let vg = if vg.size().x > vw {
            paint::line(painter, value, paint::body(size::DETAIL), colour, vw)
        } else {
            vg
        };
        let vx = x1 - vg.size().x;
        paint::galley_mid(painter, vg, vx, mid, colour);
        let lg = paint::line(
            painter,
            label,
            paint::body(size::DETAIL),
            c(theme.text_muted),
            (vx - 12.0 - x0).max(10.0),
        );
        paint::galley_mid(painter, lg, x0, mid, c(theme.text_muted));
        y += CARD_FIELD_H;
    }
}

// --- Settings ----------------------------------------------------------------

pub(super) fn settings(app: &mut App, ui: &mut Ui, main: Rect) {
    let inner = Rect::from_min_max(
        main.min + Vec2::new(22.0, 20.0),
        main.max - Vec2::new(22.0, 0.0),
    );
    let head = Rect::from_min_size(inner.min, Vec2::new(inner.width(), layout::BUTTON_H));
    let painter = ui.painter().clone();
    heading(
        app,
        &painter,
        &app.t("settings.title"),
        head.min.x,
        head.center().y,
    );
    let rest = Rect::from_min_max(Pos2::new(inner.min.x, head.max.y + 16.0), inner.max);
    let mut sui = child(ui, rest, "settings");
    ScrollArea::vertical()
        .id_salt("settings-scroll")
        .auto_shrink([false, false])
        .show(&mut sui, |ui| {
            ui.spacing_mut().item_spacing = Vec2::new(0.0, 10.0);
            let width = ui.available_width().min(900.0);
            section(
                app,
                ui,
                &app.t("settings.theme"),
                &app.t("settings.theme.hint"),
                width,
            );
            theme_cards(app, ui, width);
            ui.add_space(12.0);
            section(app, ui, &app.t("settings.language"), "", width);
            language_options(app, ui);
            ui.add_space(12.0);
            section(app, ui, &app.t("settings.about"), "", width);
            let about = [
                app.texts.tf(
                    "settings.about.version",
                    &[("version", env!("CARGO_PKG_VERSION"))],
                ),
                app.texts.tf(
                    "settings.about.data_dir",
                    &[("path", &app.data.path.display().to_string())],
                ),
                app.texts.tf(
                    "settings.about.prefs",
                    &[("path", &app.prefs.path.display().to_string())],
                ),
                app.t("settings.about.fonts"),
                match crate::install::WINTUN {
                    Some(dll) => app
                        .texts
                        .tf("settings.about.wintun", &[("sha256", dll.sha256)]),
                    None => app.t("settings.about.wintun_none"),
                },
            ];
            for line in about {
                let g = paint::wrapped(
                    ui.painter(),
                    &line,
                    paint::body(size::DETAIL),
                    c(app.theme.text_muted),
                    width,
                );
                let (r, _) = ui.allocate_exact_size(g.size(), Sense::hover());
                ui.painter().galley(r.min, g, c(app.theme.text_muted));
            }
            if let Some(err) = app.save_error.clone() {
                ui.add_space(4.0);
                notice(app, ui, Dot::Warn, &app.t("settings.title"), &err);
            }
            ui.add_space(12.0);
            super::uninstall::section(app, ui, width);
            ui.add_space(20.0);
        });
}

/// A section title (15 px semibold) and an optional muted hint.
fn section(app: &App, ui: &mut Ui, title: &str, hint: &str, width: f32) {
    let theme = &app.theme;
    let g = paint::line(
        ui.painter(),
        title,
        paint::strong(size::STATUS),
        c(theme.text),
        width,
    );
    let (r, _) = ui.allocate_exact_size(Vec2::new(width, g.size().y), Sense::hover());
    ui.painter().galley(r.min, g, c(theme.text));
    if !hint.is_empty() {
        let g = paint::wrapped(
            ui.painter(),
            hint,
            paint::body(size::DETAIL),
            c(theme.text_muted),
            width,
        );
        let (r, _) = ui.allocate_exact_size(Vec2::new(width, g.size().y), Sense::hover());
        ui.painter().galley(r.min, g, c(theme.text_muted));
    }
}

fn theme_cards(app: &mut App, ui: &mut Ui, width: f32) {
    let current = app.theme;
    let n = ThemeId::ALL.len() as f32;
    let cw = ((width - 12.0 * (n - 1.0)) / n).max(160.0);
    let texts: Vec<(ThemeId, String, String)> = ThemeId::ALL
        .iter()
        .map(|id| (*id, app.t(id.name_key()), app.t(id.description_key())))
        .collect();
    let painter = ui.painter().clone();
    let descs: Vec<_> = texts
        .iter()
        .map(|(_, _, d)| {
            paint::wrapped(
                &painter,
                d,
                paint::body(size::SMALL),
                c(current.text_muted),
                cw - 32.0,
            )
        })
        .collect();
    let desc_h = descs.iter().map(|g| g.size().y).fold(0.0, f32::max);
    let swatch_h = 64.0;
    let h = 14.0 + swatch_h + 12.0 + 18.0 + 4.0 + desc_h + 14.0;
    let (area, _) = ui.allocate_exact_size(Vec2::new(width, h), Sense::hover());
    let mut picked = None;
    for (k, ((id, name, _), desc)) in texts.into_iter().zip(descs).enumerate() {
        let r = Rect::from_min_size(
            area.min + Vec2::new(k as f32 * (cw + 12.0), 0.0),
            Vec2::new(cw, h),
        );
        let response = ui
            .interact(
                r,
                ui.scope_id().with(("theme-card", id.id())),
                Sense::click(),
            )
            .on_hover_cursor(CursorIcon::PointingHand);
        let active = current.id == id;
        let fill = if active {
            current.selected
        } else if response.hovered() {
            current.raised
        } else {
            current.surface
        };
        let (bw, border) = if active {
            (2.0, current.accent)
        } else {
            (1.0, current.border)
        };
        painter.rect(
            r,
            paint::radius(&current),
            c(fill),
            Stroke::new(bw, c(border)),
            StrokeKind::Inside,
        );

        // A small picture of the theme: its background, nav and accent.
        let t = id.theme();
        let sw = Rect::from_min_size(
            r.min + Vec2::new(16.0, 14.0),
            Vec2::new(cw - 32.0, swatch_h),
        );
        let rad = CornerRadius::same(t.radius.min(6));
        painter.rect(
            sw,
            rad,
            c(t.bg),
            Stroke::new(1.0, c(t.border)),
            StrokeKind::Inside,
        );
        let nav = Rect::from_min_max(
            sw.min + Vec2::splat(1.0),
            Pos2::new(sw.min.x + sw.width() * 0.3, sw.max.y - 1.0),
        );
        painter.rect_filled(nav, CornerRadius::ZERO, c(t.nav));
        let item = Rect::from_min_size(
            nav.min + Vec2::new(6.0, 10.0),
            Vec2::new(nav.width() - 12.0, 8.0),
        );
        painter.rect_filled(item, CornerRadius::same(2), c(t.selected));
        painter.rect_filled(
            Rect::from_min_size(item.min, Vec2::new(2.0, 8.0)),
            CornerRadius::ZERO,
            c(t.accent),
        );
        for j in 0..2 {
            let row = Rect::from_min_size(
                Pos2::new(nav.max.x + 8.0, sw.min.y + 10.0 + j as f32 * 20.0),
                Vec2::new(sw.max.x - nav.max.x - 16.0, 14.0),
            );
            painter.rect(
                row,
                CornerRadius::same(2),
                c(t.surface),
                Stroke::new(1.0, c(t.border)),
                StrokeKind::Inside,
            );
            paint::dot(
                &painter,
                Pos2::new(row.max.x - 8.0, row.center().y),
                c(t.ok),
            );
        }
        let btn = Rect::from_min_size(
            Pos2::new(sw.max.x - 34.0, sw.max.y - 14.0),
            Vec2::new(26.0, 8.0),
        );
        painter.rect_filled(btn, CornerRadius::same(2), c(t.button));

        let mut y = sw.max.y + 12.0;
        if active {
            paint::dot(
                &painter,
                Pos2::new(r.min.x + 16.0 + 4.5, y + 9.0),
                c(current.accent),
            );
        }
        let nx = r.min.x + 16.0 + if active { 16.0 } else { 0.0 };
        let ng = paint::line(
            &painter,
            &name,
            paint::strong(size::BODY),
            c(current.text),
            r.max.x - 16.0 - nx,
        );
        painter.galley(Pos2::new(nx, y), ng, c(current.text));
        y += 18.0 + 4.0;
        painter.galley(Pos2::new(r.min.x + 16.0, y), desc, c(current.text_muted));
        if response.clicked() && !active {
            picked = Some(id);
        }
    }
    if let Some(id) = picked {
        let ctx = ui.ctx().clone();
        app.set_theme(&ctx, id);
    }
}

fn language_options(app: &mut App, ui: &mut Ui) {
    let theme = app.theme;
    let current = match app.config.language.as_str() {
        "en" => Some(Lang::En),
        "es" => Some(Lang::Es),
        _ => None,
    };
    let options = [
        (None, app.t("settings.language.system")),
        (Some(Lang::En), app.t("settings.language.en")),
        (Some(Lang::Es), app.t("settings.language.es")),
    ];
    let mut picked = None;
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing = Vec2::new(8.0, 0.0);
        for (lang, text) in options {
            let r = paint::button(ui, &theme, &text, None, lang == current);
            if r.clicked() && lang != current {
                picked = Some(lang);
            }
        }
    });
    if let Some(lang) = picked {
        app.set_language(lang);
    }
}

// --- Coming soon -------------------------------------------------------------

fn coming_soon(app: &mut App, ui: &mut Ui, main: Rect, screen: Screen) {
    let theme = app.theme;
    let Some((phase, key)) = screen.coming() else {
        return;
    };
    let inner = Rect::from_min_max(
        main.min + Vec2::new(22.0, 20.0),
        main.max - Vec2::new(22.0, 20.0),
    );
    let painter = ui.painter().clone();
    let head = Rect::from_min_size(inner.min, Vec2::new(inner.width(), layout::BUTTON_H));
    heading(
        app,
        &painter,
        &app.t(screen.label_key()),
        head.min.x,
        head.center().y,
    );

    let w = inner.width().min(640.0);
    let tx = 16.0 + layout::DETAIL_ICON + 14.0;
    let text_w = w - tx - 16.0;
    let title = paint::wrapped(
        &painter,
        &app.texts
            .tf("app.coming_soon", &[("phase", &phase.to_string())]),
        paint::strong(size::STATUS),
        c(theme.text),
        text_w,
    );
    let body = paint::wrapped(
        &painter,
        &app.t(key),
        paint::body(size::DETAIL),
        c(theme.text_muted),
        text_w,
    );
    let text_h = title.size().y + 6.0 + body.size().y;
    let h = 18.0 + text_h.max(layout::DETAIL_ICON) + 18.0;
    let card = Rect::from_min_size(Pos2::new(inner.min.x, head.max.y + 16.0), Vec2::new(w, h));
    painter.rect(
        card,
        paint::radius(&theme),
        c(theme.surface),
        Stroke::new(1.0, c(theme.border)),
        StrokeKind::Inside,
    );
    let icon_box = Rect::from_min_size(
        card.min + Vec2::new(16.0, 18.0),
        Vec2::splat(layout::DETAIL_ICON),
    );
    painter.rect_filled(icon_box, paint::radius(&theme), c(theme.tint()));
    paint::icon(
        &painter,
        screen.icon(),
        Rect::from_center_size(icon_box.center(), Vec2::splat(26.0)),
        c(theme.accent),
    );
    let mut y = card.min.y + 18.0;
    let x = card.min.x + tx;
    let th = title.size().y;
    painter.galley(Pos2::new(x, y), title, c(theme.text));
    y += th + 6.0;
    painter.galley(Pos2::new(x, y), body, c(theme.text_muted));
}

// --- Toast -------------------------------------------------------------------

pub(super) fn toast(app: &mut App, ui: &mut Ui, full: Rect) {
    let Some((text, at)) = app.toast.clone() else {
        return;
    };
    let age = at.elapsed();
    if age >= TOAST_FOR {
        app.toast = None;
        return;
    }
    let theme = &app.theme;
    let painter = ui.painter().clone();
    let g = painter.layout_no_wrap(text, paint::strong(size::DETAIL), c(theme.text));
    let size = g.size() + Vec2::new(32.0, 20.0);
    let rect = Rect::from_center_size(
        Pos2::new(full.center().x, full.max.y - 28.0 - size.y / 2.0),
        size,
    );
    painter.rect(
        rect,
        paint::radius(theme),
        c(theme.raised),
        Stroke::new(1.0, c(theme.border)),
        StrokeKind::Inside,
    );
    paint::galley_mid(
        &painter,
        g,
        rect.min.x + 16.0,
        rect.center().y,
        c(theme.text),
    );
    ui.ctx()
        .request_repaint_after(TOAST_FOR.saturating_sub(age));
}
