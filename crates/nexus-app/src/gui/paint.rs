//! Drawing helpers shared by the screens: colours, fonts, one-line text,
//! the line icons, status dots and the two button styles of the mockups.

use std::sync::Arc;

use eframe::egui::{
    text::LayoutJob, Align2, Color32, CornerRadius, CursorIcon, FontFamily, FontId, Galley,
    Painter, Pos2, Rect, Response, Sense, Shape, Stroke, StrokeKind, TextFormat, Ui, Vec2,
};

use crate::fonts;
use crate::icons::{Icon, Shape as IconShape};
use crate::theme::{layout, size, Rgb, Theme};
use crate::view::{self, Dot};

pub fn c(rgb: Rgb) -> Color32 {
    Color32::from_rgb(rgb.r(), rgb.g(), rgb.b())
}

pub fn body(px: f32) -> FontId {
    FontId::new(px, FontFamily::Proportional)
}

pub fn strong(px: f32) -> FontId {
    FontId::new(px, fonts::strong())
}

pub fn title(px: f32) -> FontId {
    FontId::new(px, fonts::title())
}

pub fn radius(theme: &Theme) -> CornerRadius {
    CornerRadius::same(theme.radius)
}

pub fn dot_colour(theme: &Theme, dot: Dot) -> Color32 {
    c(match dot {
        Dot::Ok => theme.ok,
        Dot::Guest => theme.guest,
        Dot::Offline => theme.offline,
        Dot::Warn => theme.warn,
    })
}

/// One line of text, cut with "…" past `max_width`.
pub fn line(
    painter: &Painter,
    text: &str,
    font: FontId,
    colour: Color32,
    max_width: f32,
) -> Arc<Galley> {
    let mut job = LayoutJob::single_section(text.to_string(), TextFormat::simple(font, colour));
    job.wrap.max_width = max_width.max(1.0);
    job.wrap.max_rows = 1;
    job.wrap.break_anywhere = true;
    job.wrap.overflow_character = Some('…');
    painter.layout_job(job)
}

/// Text that wraps at `max_width` (never between a number and its unit).
pub fn wrapped(
    painter: &Painter,
    text: &str,
    font: FontId,
    colour: Color32,
    max_width: f32,
) -> Arc<Galley> {
    painter.layout(view::keep_units(text), font, colour, max_width.max(1.0))
}

/// A title with the theme's letter spacing (Cinzel's `.06em`).
pub fn spaced(
    painter: &Painter,
    text: &str,
    font: FontId,
    colour: Color32,
    em: f32,
) -> Arc<Galley> {
    let spacing = font.size * em;
    let mut format = TextFormat::simple(font, colour);
    format.extra_letter_spacing = spacing;
    painter.layout_job(LayoutJob::single_section(text.to_string(), format))
}

/// Paints a galley with its left edge at `x`, centred on `y`.
pub fn galley_mid(painter: &Painter, galley: Arc<Galley>, x: f32, y: f32, colour: Color32) -> Rect {
    let rect = Align2::LEFT_CENTER.anchor_size(Pos2::new(x, y), galley.size());
    painter.galley(rect.min, galley, colour);
    rect
}

/// A line icon in `rect` (a square; the mockups use 18 px).
pub fn icon(painter: &Painter, which: Icon, rect: Rect, colour: Color32) {
    let s = rect.width() / 24.0;
    let p = |(x, y): (f32, f32)| rect.min + Vec2::new(x, y) * s;
    let stroke = Stroke::new((which.stroke() * s).max(1.0), colour);
    for shape in which.shapes() {
        match shape {
            IconShape::Circle { c: centre, r } => {
                painter.circle_stroke(p(centre), r * s, stroke);
            }
            IconShape::Line(points) => {
                painter.add(Shape::line(points.into_iter().map(p).collect(), stroke));
            }
            IconShape::Closed(points) => {
                painter.add(Shape::closed_line(
                    points.into_iter().map(p).collect(),
                    stroke,
                ));
            }
            IconShape::RoundRect { min, size, r } => {
                let rect = Rect::from_min_size(p(min), Vec2::new(size.0, size.1) * s);
                painter.rect_stroke(
                    rect,
                    CornerRadius::same((r * s) as u8),
                    stroke,
                    StrokeKind::Middle,
                );
            }
        }
    }
}

/// A status dot (9 px) centred at `centre`.
pub fn dot(painter: &Painter, centre: Pos2, colour: Color32) {
    painter.circle_filled(centre, layout::DOT / 2.0, colour);
}

/// Width of a button with this text (and icon).
pub fn button_width(ui: &Ui, text: &str, with_icon: bool) -> f32 {
    let galley = ui
        .painter()
        .layout_no_wrap(text.to_string(), strong(size::BODY), Color32::WHITE);
    14.0 * 2.0 + galley.size().x + if with_icon { 18.0 + 8.0 } else { 0.0 } + 2.0
}

/// A button of the mockups: 40 px high, 14 px sides, 14 px semibold,
/// optional 18 px icon. `primary` is the accent fill; otherwise the raised
/// fill with a border.
pub fn button(
    ui: &mut Ui,
    theme: &Theme,
    text: &str,
    which: Option<Icon>,
    primary: bool,
) -> Response {
    let width = button_width(ui, text, which.is_some());
    let (rect, response) =
        ui.allocate_exact_size(Vec2::new(width, layout::BUTTON_H), Sense::click());
    paint_button(ui, theme, rect, &response, text, which, primary);
    response.on_hover_cursor(CursorIcon::PointingHand)
}

pub fn paint_button(
    ui: &Ui,
    theme: &Theme,
    rect: Rect,
    response: &Response,
    text: &str,
    which: Option<Icon>,
    primary: bool,
) {
    let painter = ui.painter();
    let (fill, border, fg) = if primary {
        (c(theme.button), c(theme.button), c(theme.on_button))
    } else {
        (c(theme.raised), c(theme.border), c(theme.text))
    };
    let fill = if response.hovered() {
        fill.gamma_multiply(if theme.dark { 0.88 } else { 0.94 })
    } else {
        fill
    };
    painter.rect(
        rect,
        radius(theme),
        fill,
        Stroke::new(1.0, border),
        StrokeKind::Inside,
    );
    let mut x = rect.min.x + 15.0;
    if let Some(which) = which {
        let r = Rect::from_center_size(Pos2::new(x + 9.0, rect.center().y), Vec2::splat(18.0));
        icon(painter, which, r, fg);
        x += 18.0 + 8.0;
    }
    let galley = painter.layout_no_wrap(text.to_string(), strong(size::BODY), fg);
    galley_mid(painter, galley, x, rect.center().y, fg);
    if response.has_focus() {
        painter.rect_stroke(
            rect.expand(2.0),
            radius(theme),
            Stroke::new(2.0, c(theme.accent)),
            StrokeKind::Outside,
        );
    }
}

/// A 1 px horizontal line.
pub fn hline(painter: &Painter, x0: f32, x1: f32, y: f32, colour: Color32) {
    painter.hline(x0..=x1, y + 0.5, Stroke::new(1.0, colour));
}

/// A 1 px vertical line.
pub fn vline(painter: &Painter, x: f32, y0: f32, y1: f32, colour: Color32) {
    painter.vline(x - 0.5, y0..=y1, Stroke::new(1.0, colour));
}
