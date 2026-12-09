//! "Uninstall" in Settings (P2-05): only in the copy installed in Program
//! Files. A confirmation with "Also delete this computer's network
//! identity" (off by default), then one administrator prompt for
//! `uninstall-elevated` (see [`crate::install`]). When it is done the window
//! closes, so the last file can be deleted.

use std::sync::mpsc::{channel, Receiver};
use std::time::{Duration, Instant};

use eframe::egui::{self, Pos2, Rect, Sense, Stroke, Ui, Vec2};

use super::paint::{self, c};
use super::App;
use crate::install::{self, exec, Elevated, FailKind, Internal};
use crate::theme::size;
use crate::view::Dot;

/// Where the uninstall is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Phase {
    Idle,
    /// The confirmation is open.
    Confirm,
    Working,
    /// The sentence to show.
    Failed(String),
    Done,
}

pub struct Uninstall {
    /// This is the installed copy (else the section only says where it is).
    offered: bool,
    pub phase: Phase,
    delete_data: bool,
    running: Option<(Internal, Receiver<Elevated>)>,
    quit_at: Option<Instant>,
}

impl Uninstall {
    pub fn new() -> Uninstall {
        let exe = std::env::current_exe().ok().map(|e| exec::canonical(&e));
        let installed = exec::this_pc_paths().map(|p| exec::canonical(&p.exe));
        Uninstall {
            offered: install::uninstall_offered(exe.as_deref(), installed.as_deref()),
            phase: Phase::Idle,
            delete_data: false,
            running: None,
            quit_at: None,
        }
    }

    /// Follows the elevated step; true when the window should close now.
    pub fn poll(&mut self, ctx: &egui::Context, texts: &crate::i18n::Texts) -> bool {
        if let Some((internal, rx)) = &self.running {
            match rx.try_recv() {
                Ok(ended) => {
                    let last = exec::read_progress(internal);
                    exec::finish(internal);
                    self.phase = match install::outcome(&ended, last.as_ref()) {
                        Ok(()) => {
                            self.quit_at = Some(Instant::now() + Duration::from_secs(4));
                            Phase::Done
                        }
                        Err(f) if f.kind == FailKind::Uac => {
                            Phase::Failed(texts.t("uninstall.uac"))
                        }
                        Err(f) => {
                            Phase::Failed(texts.tf("uninstall.failed", &[("detail", &f.detail)]))
                        }
                    };
                    self.running = None;
                }
                Err(_) => ctx.request_repaint_after(Duration::from_millis(250)),
            }
        }
        if let Some(at) = self.quit_at {
            if Instant::now() >= at {
                return true;
            }
            ctx.request_repaint_after(Duration::from_millis(250));
        }
        false
    }

    /// Is this the installed copy (the one that can uninstall itself)?
    pub fn offered(&self) -> bool {
        self.offered
    }

    /// The guest's "Salir de la red" (P2-06): the same uninstall, with the
    /// device's network identity deleted too.
    pub fn leave(
        &mut self,
        ctx: &egui::Context,
        lang: crate::i18n::Lang,
        texts: &crate::i18n::Texts,
    ) {
        if self.offered && matches!(self.phase, Phase::Idle | Phase::Failed(_)) {
            self.delete_data = true;
            self.start(ctx, lang, texts);
        }
    }

    fn start(&mut self, ctx: &egui::Context, lang: crate::i18n::Lang, texts: &crate::i18n::Texts) {
        match exec::prepare_uninstall(self.delete_data, lang) {
            Ok(internal) => {
                let (tx, rx) = channel();
                let job = internal.clone();
                let ctx = ctx.clone();
                std::thread::spawn(move || {
                    let _ = tx.send(exec::run_elevated(&job));
                    ctx.request_repaint();
                });
                self.running = Some((internal, rx));
                self.phase = Phase::Working;
            }
            Err(detail) => {
                self.phase = Phase::Failed(texts.tf("uninstall.failed", &[("detail", &detail)]))
            }
        }
    }
}

/// Wrapped text in `colour`.
fn text(ui: &mut Ui, s: &str, font: egui::FontId, colour: egui::Color32, width: f32) {
    let g = paint::wrapped(ui.painter(), s, font, colour, width);
    let (r, _) = ui.allocate_exact_size(Vec2::new(width, g.size().y), Sense::hover());
    ui.painter().galley(r.min, g, colour);
}

/// A dot and a sentence (working, failed, done).
fn status(app: &App, ui: &mut Ui, dot: Option<Dot>, s: &str, width: f32) {
    let theme = &app.theme;
    let g = paint::wrapped(
        ui.painter(),
        s,
        paint::body(size::DETAIL),
        c(theme.text),
        width - 26.0,
    );
    let (r, _) = ui.allocate_exact_size(Vec2::new(width, g.size().y.max(18.0)), Sense::hover());
    let lead = Rect::from_min_size(r.min, Vec2::splat(18.0));
    match dot {
        Some(d) => paint::dot(ui.painter(), lead.center(), paint::dot_colour(theme, d)),
        None => {
            ui.put(lead, egui::Spinner::new().size(14.0).color(c(theme.accent)));
        }
    }
    ui.painter()
        .galley(Pos2::new(r.min.x + 26.0, r.min.y), g, c(theme.text));
}

/// The Settings section.
pub fn section(app: &mut App, ui: &mut Ui, width: f32) {
    let theme = app.theme;
    let title = app.t("uninstall.title");
    let g = paint::line(
        ui.painter(),
        &title,
        paint::strong(size::STATUS),
        c(theme.text),
        width,
    );
    let (r, _) = ui.allocate_exact_size(Vec2::new(width, g.size().y), Sense::hover());
    ui.painter().galley(r.min, g, c(theme.text));

    if !app.uninstall.offered {
        let where_ = exec::this_pc_paths()
            .map(|p| p.exe.display().to_string())
            .unwrap_or_default();
        let s = app
            .texts
            .tf("uninstall.not_installed", &[("path", &where_)]);
        text(
            ui,
            &s,
            paint::body(size::DETAIL),
            c(theme.text_muted),
            width,
        );
        return;
    }
    let hint = app.t("uninstall.hint");
    text(
        ui,
        &hint,
        paint::body(size::DETAIL),
        c(theme.text_muted),
        width,
    );

    let ctx = ui.ctx().clone();
    match app.uninstall.phase.clone() {
        Phase::Idle | Phase::Failed(_) => {
            if let Phase::Failed(why) = &app.uninstall.phase.clone() {
                status(app, ui, Some(Dot::Warn), why, width);
            }
            let label = app.t("uninstall.button");
            if paint::button(ui, &theme, &label, None, false).clicked() {
                app.uninstall.phase = Phase::Confirm;
            }
        }
        Phase::Confirm => confirm(app, ui, &ctx, width),
        Phase::Working => {
            let s = app.t("uninstall.working");
            status(app, ui, None, &s, width);
        }
        Phase::Done => {
            let s = app.t("uninstall.done");
            status(app, ui, Some(Dot::Ok), &s, width);
        }
    }
}

fn confirm(app: &mut App, ui: &mut Ui, ctx: &egui::Context, width: f32) {
    let theme = app.theme;
    let w = width.min(640.0);
    let inner = w - 32.0;
    let frame = egui::Frame::NONE
        .fill(c(theme.surface))
        .stroke(Stroke::new(1.0, c(theme.border)))
        .corner_radius(paint::radius(&theme))
        .inner_margin(egui::Margin::same(16));
    let title = app.t("uninstall.confirm.title");
    let body = app.t("uninstall.confirm.body");
    let label = app.t("uninstall.delete_data");
    let cancel_text = app.t("uninstall.cancel");
    let go_text = app.t("uninstall.confirm");
    let mut delete_data = app.uninstall.delete_data;
    let mut go = false;
    let mut cancel = false;
    frame.show(ui, |ui| {
        ui.set_width(inner);
        ui.spacing_mut().item_spacing = Vec2::new(8.0, 10.0);
        text(ui, &title, paint::strong(size::BODY), c(theme.text), inner);
        text(
            ui,
            &body,
            paint::body(size::DETAIL),
            c(theme.text_muted),
            inner,
        );
        ui.scope(|ui| {
            ui.set_max_width(inner);
            ui.checkbox(
                &mut delete_data,
                egui::RichText::new(label)
                    .font(paint::body(size::DETAIL))
                    .color(c(theme.text)),
            );
        });
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing = Vec2::new(10.0, 0.0);
            cancel = paint::button(ui, &theme, &cancel_text, None, false).clicked();
            go = paint::button(ui, &theme, &go_text, None, true).clicked();
        });
    });
    app.uninstall.delete_data = delete_data;
    if cancel {
        app.uninstall.phase = Phase::Idle;
        app.uninstall.delete_data = false;
    } else if go {
        let lang = crate::i18n::pick_with_config(
            app.lang_flag,
            app.lang_var.as_deref(),
            &app.config.language,
            app.locale.as_deref(),
        );
        app.uninstall.start(ctx, lang, &app.texts);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_section_starts_idle_and_keeps_data_by_default() {
        let u = Uninstall::new();
        assert_eq!(u.phase, Phase::Idle);
        assert!(!u.delete_data, "deleting the device data is opt-in");
        // The test binary is not the installed exe.
        assert!(!u.offered);
    }
}
