//! The guest's simple view (P2-06, mockup `Invitado.dc.html`): on a guest
//! device the window shows only this, with no navigation. One card per
//! server the guest may reach (status, players, MOTD, version, the address
//! to copy, who is playing), "Cómo entrar", the note that nothing else is
//! reachable, and small "Ajustes" and "Salir de la red" links. Leaving
//! reuses the P2-05 uninstall (with the network identity deleted); a copy
//! that is not the installed one only explains how.

use eframe::egui::{
    self, CursorIcon, FontId, Id, Pos2, Rect, ScrollArea, Sense, Stroke, StrokeKind, TextFormat,
    Ui, Vec2,
};
use nexus_core::device::Role;

use super::invites;
use super::paint::{self, c};
use super::screens::{child, notice};
use super::uninstall::Phase;
use super::App;
use crate::icons::Icon;
use crate::minecraft_view::{self as model, Probe, Target};
use crate::theme::{layout, size, Theme};
use crate::view::{self, AgentState, Dot};

/// The guest view's own state.
#[derive(Debug, Default)]
pub struct Guest {
    /// "Ajustes" is open (with a link back).
    settings: bool,
    /// The "Salir de la red" confirmation is open.
    leaving: bool,
}

/// Is the window the guest's simple view? Only on a guest device.
pub fn shown(app: &App) -> bool {
    model::guest_view_only(invites::file_role(app), invites::live_role(app))
}

/// The servers the guest may reach: from `status.json` (each peer's
/// `reach`, refreshed by the agent at every sync), else from the
/// coordinator's last answer.
pub fn targets(app: &App) -> Vec<Target> {
    if matches!(invites::file_role(app), Some(Role::Guest { .. })) {
        if let Some(status) = &app.status {
            return model::guest_targets_from_status(status);
        }
    }
    invites::snapshot(app)
        .map(|s| model::guest_targets_from_peers(&s.peers))
        .unwrap_or_default()
}

const PAD_X: f32 = 32.0;
const RIGHT_W: f32 = 300.0;
const ADDRESS_H: f32 = 48.0;
const CHIP_H: f32 = 30.0;

pub fn view(app: &mut App, ui: &mut Ui, body: Rect) {
    if app.guest.settings {
        settings(app, ui, body);
        return;
    }
    let targets = targets(app);
    let owner = model::network_name(&targets);
    let header_bottom = header(app, ui, body, owner.as_deref());

    let grid = Rect::from_min_max(
        Pos2::new(body.min.x + PAD_X, header_bottom + 18.0),
        Pos2::new(body.max.x - PAD_X, body.max.y - 28.0),
    );
    let right = Rect::from_min_max(Pos2::new(grid.max.x - RIGHT_W, grid.min.y), grid.max);
    let left = Rect::from_min_max(grid.min, Pos2::new(right.min.x - 20.0, grid.max.y));

    let probes: Vec<Probe> = targets.iter().map(|t| app.minecraft.probe(t)).collect();
    let mut lui = child(ui, left, "guest-cards");
    ScrollArea::vertical()
        .id_salt("guest-cards-scroll")
        .auto_shrink([false, false])
        .show(&mut lui, |ui| {
            ui.spacing_mut().item_spacing = Vec2::new(0.0, 16.0);
            if targets.is_empty() {
                notice(
                    app,
                    ui,
                    Dot::Offline,
                    &app.t("minecraft.guest.none.title"),
                    &app.t("minecraft.guest.none.body"),
                );
            }
            for (k, (target, probe)) in targets.iter().zip(&probes).enumerate() {
                server_card(app, ui, k, target, probe);
            }
        });

    // The version to name in "Cómo entrar": the first server that answers.
    let version = probes
        .iter()
        .find_map(Probe::online)
        .map(|r| model::version_text(&app.texts, &r.status));
    let mut rui = child(ui, right, "guest-side");
    ScrollArea::vertical()
        .id_salt("guest-side-scroll")
        .auto_shrink([false, false])
        .show(&mut rui, |ui| {
            ui.spacing_mut().item_spacing = Vec2::new(0.0, 16.0);
            how_to_card(app, ui, version.as_deref());
            if !targets.is_empty() {
                reach_note(app, ui, &targets, owner.as_deref());
            }
        });

    leave_modal(app, ui, owner.as_deref());
}

/// "● Conectado a la red de ArcadiaPC · acceso de persona invitada ...
/// Ajustes  Salir de la red". Returns the row's bottom.
fn header(app: &mut App, ui: &mut Ui, body: Rect, owner: Option<&str>) -> f32 {
    let theme = app.theme;
    let painter = ui.painter().clone();
    let x0 = body.min.x + PAD_X;
    let x1 = body.max.x - PAD_X;
    let mid = body.min.y + 18.0 + 10.0;

    // The links at the right, "Salir de la red" last.
    let leave = app.t("minecraft.guest.leave");
    let settings = app.t("minecraft.guest.settings");
    let lw = painter
        .layout_no_wrap(leave.clone(), paint::body(13.0), c(theme.danger))
        .size()
        .x;
    let sw = painter
        .layout_no_wrap(settings.clone(), paint::body(13.0), c(theme.text_muted))
        .size()
        .x;
    let leave_x = x1 - lw;
    let settings_x = leave_x - 16.0 - sw;
    let (_, open_settings) = paint::link(
        ui,
        Pos2::new(settings_x, mid),
        &settings,
        13.0,
        c(theme.text_muted),
        "guest-settings",
    );
    let (_, open_leave) = paint::link(
        ui,
        Pos2::new(leave_x, mid),
        &leave,
        13.0,
        c(theme.danger),
        "guest-leave",
    );

    // The dot and the line.
    let now = app.now();
    let band = view::band(&app.texts, app.status.as_ref(), now);
    let running = view::agent_state(app.status.as_ref(), now) == AgentState::Running;
    let runs = if running {
        model::guest_network_runs(&app.texts, owner)
    } else {
        vec![(band.title.clone(), false)]
    };
    let dot = if running { band.dot } else { Dot::Offline };
    paint::dot(
        &painter,
        Pos2::new(x0 + 4.5, mid),
        paint::dot_colour(&theme, dot),
    );
    let text_x = x0 + 9.0 + 12.0;
    let g = paint::rich(
        &painter,
        &runs,
        size::BODY,
        c(theme.text_muted),
        c(theme.text),
        (settings_x - 16.0 - text_x).max(40.0),
    );
    let gh = g.size().y;
    paint::galley_mid(&painter, g, text_x, mid, c(theme.text_muted));

    if open_settings {
        app.guest.settings = true;
    }
    if open_leave {
        app.guest.leaving = true;
    }
    mid + gh.max(20.0) / 2.0
}

/// One wrapped paragraph for a card.
fn para(
    painter: &egui::Painter,
    text: &str,
    font: FontId,
    colour: egui::Color32,
    w: f32,
) -> std::sync::Arc<egui::Galley> {
    paint::wrapped(painter, text, font, colour, w)
}

/// "Servidor de Minecraft": the card of one server.
fn server_card(app: &mut App, ui: &mut Ui, k: usize, target: &Target, probe: &Probe) {
    let theme = app.theme;
    let w = ui.available_width();
    let inner = w - 48.0;
    let painter = ui.painter().clone();
    let t = &app.texts;
    let gap = 16.0;

    // The head: icon tile, title, status line.
    let title = paint::spaced(
        &painter,
        &t.t("minecraft.server"),
        paint::title(size::H2),
        c(theme.text),
        theme.title_spacing_em,
    );
    let (dot, status_text, status_colour) = match probe {
        Probe::Online(reply) => (
            Dot::Ok,
            model::online_line(t, reply.status.players.as_ref()),
            theme.ok,
        ),
        Probe::Checking => (Dot::Offline, t.t("minecraft.checking"), theme.text_muted),
        Probe::Offline(_) => (Dot::Offline, t.t("minecraft.offline"), theme.text_muted),
    };
    let status_g = paint::line(
        &painter,
        &status_text,
        paint::body(size::BODY),
        c(status_colour),
        inner - 52.0 - 14.0 - 15.0,
    );
    let head_h = 52.0_f32.max(title.size().y + 3.0 + status_g.size().y);

    // The middle: MOTD and version, or why it is offline.
    let mut blocks: Vec<(std::sync::Arc<egui::Galley>, egui::Color32, bool)> = Vec::new();
    let mut playing = None;
    match probe {
        Probe::Online(reply) => {
            if let Some(motd) = model::motd_text(&reply.status.motd) {
                let mut format = TextFormat::simple(paint::body(size::BODY), c(theme.text_muted));
                format.italics = true;
                let mut job = egui::text::LayoutJob::single_section(motd, format);
                job.wrap.max_width = inner - 28.0;
                blocks.push((painter.layout_job(job), c(theme.text_muted), true));
            }
            let version = model::version_text(t, &reply.status);
            let runs = model::runs(&t.t("minecraft.version.line"), &[("version", &version)]);
            blocks.push((
                paint::rich(
                    &painter,
                    &runs,
                    13.0,
                    c(theme.text_muted),
                    c(theme.text),
                    inner,
                ),
                c(theme.text_muted),
                false,
            ));
            playing = Some(model::playing(t, reply.status.players.as_ref()));
        }
        Probe::Offline(reason) => {
            let text = format!(
                "{} {}",
                model::offline_text(t, *reason),
                t.t("minecraft.offline.hint")
            );
            blocks.push((
                para(
                    &painter,
                    &text,
                    paint::body(size::DETAIL),
                    c(theme.text_muted),
                    inner,
                ),
                c(theme.text_muted),
                false,
            ));
        }
        Probe::Checking => {}
    }

    // The address.
    let address = target.address();
    let address_label = paint::line(
        &painter,
        &t.t("minecraft.address"),
        paint::strong(13.0),
        c(theme.text_muted),
        inner,
    );
    let copy = t.t("minecraft.copy_address");
    let copy_w = paint::button_width(ui, &copy, false) + 8.0;

    // "Jugando ahora".
    let playing_label = paint::line(
        &painter,
        &t.t("minecraft.playing"),
        paint::strong(13.0),
        c(theme.text_muted),
        inner,
    );
    let (chips, note) = match &playing {
        Some(p) => (p.chips.clone(), p.note.clone()),
        None => (Vec::new(), None),
    };
    let widths: Vec<f32> = chips
        .iter()
        .map(|s| paint::chip_width(&painter, s))
        .collect();
    let (spots, chips_h) = paint::flow(&widths, inner, CHIP_H, 8.0);
    let note_g = note.map(|n| para(&painter, &n, paint::body(13.0), c(theme.text_muted), inner));

    let check = t.t("minecraft.check_now");
    let offline = matches!(probe, Probe::Offline(_));

    // Heights.
    let mut h = 24.0 + head_h;
    for (g, _, boxed) in &blocks {
        h += gap + g.size().y + if *boxed { 20.0 } else { 0.0 };
    }
    h += gap + address_label.size().y + 8.0 + ADDRESS_H;
    if playing.is_some() {
        h += gap + playing_label.size().y + 8.0;
        h += if chips.is_empty() { 0.0 } else { chips_h };
        if let Some(g) = &note_g {
            h += if chips.is_empty() { 0.0 } else { 8.0 } + g.size().y;
        }
    }
    if offline {
        h += gap + layout::BUTTON_H;
    }
    h += 24.0;

    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, h), Sense::hover());
    painter.rect(
        rect,
        egui::CornerRadius::same(theme.radius.saturating_add(4)),
        c(theme.surface),
        Stroke::new(1.0, c(theme.border)),
        StrokeKind::Inside,
    );
    let x0 = rect.min.x + 24.0;
    let x1 = rect.max.x - 24.0;
    let mut y = rect.min.y + 24.0;

    // Head.
    let tile = Rect::from_min_size(Pos2::new(x0, y + (head_h - 52.0) / 2.0), Vec2::splat(52.0));
    painter.rect_filled(
        tile,
        egui::CornerRadius::same(theme.radius.saturating_add(2)),
        c(theme.raised),
    );
    paint::icon(
        &painter,
        Icon::Cube,
        Rect::from_center_size(tile.center(), Vec2::splat(28.0)),
        c(theme.accent),
    );
    let tx = tile.max.x + 14.0;
    let text_h = title.size().y + 3.0 + status_g.size().y;
    let ty = y + (head_h - text_h) / 2.0;
    let title_h = title.size().y;
    painter.galley(Pos2::new(tx, ty), title, c(theme.text));
    let sy = ty + title_h + 3.0 + status_g.size().y / 2.0;
    paint::dot(
        &painter,
        Pos2::new(tx + 4.0, sy),
        paint::dot_colour(&theme, dot),
    );
    paint::galley_mid(&painter, status_g, tx + 15.0, sy, c(status_colour));
    y += head_h;

    // Middle blocks.
    for (g, colour, boxed) in blocks {
        y += gap;
        let gh = g.size().y;
        if boxed {
            let r = Rect::from_min_size(Pos2::new(x0, y), Vec2::new(inner, gh + 20.0));
            painter.rect_filled(r, paint::radius(&theme), c(theme.title_bar));
            painter.galley(Pos2::new(x0 + 14.0, y + 10.0), g, colour);
            y += gh + 20.0;
        } else {
            painter.galley(Pos2::new(x0, y), g, colour);
            y += gh;
        }
    }

    // Address and "Copiar dirección".
    y += gap;
    let lh = address_label.size().y;
    painter.galley(Pos2::new(x0, y), address_label, c(theme.text_muted));
    y += lh + 8.0;
    let field = Rect::from_min_max(
        Pos2::new(x0, y),
        Pos2::new((x1 - copy_w - 10.0).max(x0 + 80.0), y + ADDRESS_H),
    );
    painter.rect(
        field,
        paint::radius(&theme),
        c(theme.title_bar),
        Stroke::new(1.0, c(theme.border)),
        StrokeKind::Inside,
    );
    let g = paint::line(
        &painter,
        &address,
        FontId::monospace(18.0),
        c(theme.text),
        field.width() - 32.0,
    );
    paint::galley_mid(
        &painter,
        g,
        field.min.x + 16.0,
        field.center().y,
        c(theme.text),
    );
    let br = Rect::from_min_size(Pos2::new(x1 - copy_w, y), Vec2::new(copy_w, ADDRESS_H));
    let r = ui
        .interact(br, ui.scope_id().with(("guest-copy", k)), Sense::click())
        .on_hover_cursor(CursorIcon::PointingHand);
    paint::paint_button(ui, &theme, br, &r, &copy, None, true);
    if r.clicked() {
        ui.ctx().copy_text(address.clone());
        let note = app.texts.tf("minecraft.copied", &[("address", &address)]);
        app.toast(note);
    }
    y += ADDRESS_H;

    // Players.
    if playing.is_some() {
        y += gap;
        let ph = playing_label.size().y;
        painter.galley(Pos2::new(x0, y), playing_label, c(theme.text_muted));
        y += ph + 8.0;
        if !chips.is_empty() {
            for ((name, cw), at) in chips.iter().zip(&widths).zip(&spots) {
                let r = Rect::from_min_size(Pos2::new(x0, y) + *at, Vec2::new(*cw, CHIP_H));
                paint::chip(&painter, &theme, r, name);
            }
            y += chips_h;
        }
        if let Some(g) = note_g {
            if !chips.is_empty() {
                y += 8.0;
            }
            painter.galley(Pos2::new(x0, y), g, c(theme.text_muted));
        }
    }

    // "Comprobar ahora" while offline.
    if offline {
        let bw = paint::button_width(ui, &check, false);
        let br = Rect::from_min_size(
            Pos2::new(x0, rect.max.y - 24.0 - layout::BUTTON_H),
            Vec2::new(bw, layout::BUTTON_H),
        );
        let r = ui
            .interact(br, ui.scope_id().with(("guest-check", k)), Sense::click())
            .on_hover_cursor(CursorIcon::PointingHand);
        paint::paint_button(ui, &theme, br, &r, &check, None, false);
        if r.clicked() {
            app.minecraft.check_now();
        }
    }
}

/// "Cómo entrar": three numbered steps.
fn how_to_card(app: &App, ui: &mut Ui, version: Option<&str>) {
    let theme = app.theme;
    let w = ui.available_width();
    let inner = w - 40.0;
    let painter = ui.painter().clone();
    let title = paint::line(
        &painter,
        &app.t("minecraft.how.title"),
        paint::strong(size::STATUS),
        c(theme.text),
        inner,
    );
    let steps: Vec<_> = model::how_to_steps(&app.texts, version)
        .iter()
        .map(|runs| {
            paint::rich(
                &painter,
                runs,
                size::DETAIL,
                c(theme.text_muted),
                c(theme.text),
                inner - 20.0,
            )
        })
        .collect();
    let mut h = 20.0 + title.size().y + 10.0;
    for (k, g) in steps.iter().enumerate() {
        h += g.size().y + if k > 0 { 6.0 } else { 0.0 };
    }
    h += 20.0;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, h), Sense::hover());
    card_frame(&painter, &theme, rect, theme.surface);
    let x0 = rect.min.x + 20.0;
    let mut y = rect.min.y + 20.0;
    let th = title.size().y;
    painter.galley(Pos2::new(x0, y), title, c(theme.text));
    y += th + 10.0;
    for (k, g) in steps.into_iter().enumerate() {
        if k > 0 {
            y += 6.0;
        }
        let n = painter.layout_no_wrap(
            format!("{}.", k + 1),
            paint::body(size::DETAIL),
            c(theme.text_muted),
        );
        painter.galley(Pos2::new(x0, y), n, c(theme.text_muted));
        let gh = g.size().y;
        painter.galley(Pos2::new(x0 + 20.0, y), g, c(theme.text_muted));
        y += gh;
    }
}

/// The padlock note: only these ports, nothing else, your PC stays private.
fn reach_note(app: &App, ui: &mut Ui, targets: &[Target], owner: Option<&str>) {
    let theme = app.theme;
    let w = ui.available_width();
    let painter = ui.painter().clone();
    let text_w = w - 32.0 - 18.0 - 10.0;
    let runs = model::guest_reach_runs(&app.texts, targets, owner);
    let g = paint::rich(
        &painter,
        &runs,
        13.0,
        c(theme.text_muted),
        c(theme.text),
        text_w,
    );
    let h = 14.0 + g.size().y.max(18.0) + 14.0;
    let (rect, _) = ui.allocate_exact_size(Vec2::new(w, h), Sense::hover());
    card_frame(&painter, &theme, rect, theme.note_bg());
    let icon = Rect::from_min_size(rect.min + Vec2::new(16.0, 15.0), Vec2::splat(18.0));
    paint::icon(&painter, Icon::Lock, icon, c(theme.guest));
    painter.galley(
        Pos2::new(icon.max.x + 10.0, rect.min.y + 14.0),
        g,
        c(theme.text_muted),
    );
}

/// A 12 px-rounded card (the guest mockup's cards).
fn card_frame(painter: &egui::Painter, theme: &Theme, rect: Rect, fill: crate::theme::Rgb) {
    painter.rect(
        rect,
        egui::CornerRadius::same(theme.radius.saturating_add(4)),
        c(fill),
        Stroke::new(1.0, c(theme.border)),
        StrokeKind::Inside,
    );
}

/// Settings, with a link back to the server.
fn settings(app: &mut App, ui: &mut Ui, body: Rect) {
    let theme = app.theme;
    let back = app.t("minecraft.guest.back");
    let (_, clicked) = paint::link(
        ui,
        Pos2::new(body.min.x + 22.0, body.min.y + 18.0 + 10.0),
        &back,
        13.0,
        c(theme.accent_text),
        "guest-back",
    );
    if clicked {
        app.guest.settings = false;
    }
    let rest = Rect::from_min_max(Pos2::new(body.min.x, body.min.y + 38.0), body.max);
    super::screens::settings(app, ui, rest);
}

/// "¿Salir de la red de ArcadiaPC?": a confirmation, then the P2-05
/// uninstall with the identity deleted; or, on a copy that is not
/// installed, how to leave.
fn leave_modal(app: &mut App, ui: &mut Ui, owner: Option<&str>) {
    let phase = app.uninstall.phase.clone();
    let running = matches!(phase, Phase::Working | Phase::Done);
    if !app.guest.leaving && !running {
        return;
    }
    let theme = app.theme;
    let installed = app.uninstall.offered();
    let title = match owner {
        Some(name) => app.texts.tf("minecraft.leave.title", &[("owner", name)]),
        None => app.t("minecraft.leave.title_any"),
    };
    let body = app.t(if installed {
        "minecraft.leave.body"
    } else {
        "minecraft.leave.not_installed"
    });
    let ctx = ui.ctx().clone();
    let frame = egui::Frame::NONE
        .fill(c(theme.surface))
        .stroke(Stroke::new(1.0, c(theme.border)))
        .corner_radius(paint::radius(&theme))
        .inner_margin(egui::Margin::same(20));
    let mut go = false;
    let mut close = false;
    let modal = egui::Modal::new(Id::unique("guest-leave"))
        .frame(frame)
        .show(&ctx, |ui| {
            let width = 440.0;
            ui.set_width(width);
            ui.spacing_mut().item_spacing = Vec2::new(8.0, 12.0);
            let painter = ui.painter().clone();
            for (text, font, colour) in [
                (&title, paint::strong(size::STATUS), theme.text),
                (&body, paint::body(size::DETAIL), theme.text_muted),
            ] {
                let g = paint::wrapped(&painter, text, font, c(colour), width);
                let (r, _) = ui.allocate_exact_size(Vec2::new(width, g.size().y), Sense::hover());
                painter.galley(r.min, g, c(colour));
            }
            match &phase {
                Phase::Working | Phase::Done => {
                    let (text, done) = if phase == Phase::Done {
                        (app.t("uninstall.done"), true)
                    } else {
                        (app.t("uninstall.working"), false)
                    };
                    ui.horizontal(|ui| {
                        if done {
                            let (r, _) = ui.allocate_exact_size(Vec2::splat(18.0), Sense::hover());
                            paint::dot(ui.painter(), r.center(), c(theme.ok));
                        } else {
                            ui.add(egui::Spinner::new().size(16.0).color(c(theme.accent)));
                        }
                        ui.label(egui::RichText::new(text).font(paint::body(size::DETAIL)));
                    });
                }
                _ => {
                    if let Phase::Failed(why) = &phase {
                        let g = paint::wrapped(
                            &painter,
                            why,
                            paint::body(size::DETAIL),
                            c(theme.warn),
                            width,
                        );
                        let (r, _) =
                            ui.allocate_exact_size(Vec2::new(width, g.size().y), Sense::hover());
                        painter.galley(r.min, g, c(theme.warn));
                    }
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::new(10.0, 0.0);
                        if installed {
                            close = paint::button(
                                ui,
                                &theme,
                                &app.t("minecraft.leave.cancel"),
                                None,
                                false,
                            )
                            .clicked();
                            go = paint::button(
                                ui,
                                &theme,
                                &app.t("minecraft.leave.confirm"),
                                None,
                                true,
                            )
                            .clicked();
                        } else {
                            close =
                                paint::button(ui, &theme, &app.t("minecraft.leave.ok"), None, true)
                                    .clicked();
                        }
                    });
                }
            }
        });
    if modal.should_close() && !running {
        close = true;
    }
    if go {
        let lang = app.lang();
        let texts = crate::i18n::Texts::new(lang);
        app.uninstall.leave(&ctx, lang, &texts);
    } else if close {
        app.guest.leaving = false;
        if matches!(app.uninstall.phase, Phase::Failed(_)) {
            app.uninstall.phase = Phase::Idle;
        }
    }
}
