//! The owner's Minecraft screen (P2-06, mockup `MinecraftDueno.dc.html`)
//! and the server status both Minecraft screens share. Which device hosts
//! the server, the texts and who has access come from
//! [`crate::minecraft_view`]; the pings run on the [`crate::mc_worker`]
//! thread (every 10 s while a Minecraft screen is visible, at once when it
//! opens, and on "Comprobar ahora"), so a frame never waits for the
//! network. Who has access and "Quitar acceso" (this port on the host only,
//! P3-06) reuse the Invites screen's coordinator worker (P2-04).

use std::collections::BTreeMap;
use std::net::SocketAddrV4;
use std::time::{Duration, Instant};

use eframe::egui::{
    self, text::LayoutJob, CursorIcon, FontId, Pos2, Rect, ScrollArea, Sense, Stroke, StrokeKind,
    TextFormat, Ui, Vec2,
};

use super::invites::{self, Small};
use super::paint::{self, c};
use super::screens::{child, heading, notice};
use super::{App, Screen};
use crate::icons::Icon;
use crate::invites_view::PortConfirm;
use crate::mc_worker::Pinger;
use crate::minecraft_view::{self as model, AccessRow, OwnerState, Probe, Target};
use crate::theme::{layout, size, Theme};
use crate::view::{self, Dot, MINECRAFT_PORT};

/// Servers are asked again this often while a Minecraft screen shows.
const REFRESH_EVERY: Duration = Duration::from_secs(10);
/// "Quitar acceso", "Cancelar": 36 px high (mockup).
const SMALL_BUTTON_H: f32 = 36.0;
/// Player chips.
const CHIP_H: f32 = 28.0;

/// The servers' status, kept by the app.
pub struct Minecraft {
    pinger: Pinger,
    probes: BTreeMap<SocketAddrV4, Probe>,
    /// The addresses of the last round sent.
    asked: Vec<SocketAddrV4>,
    busy: bool,
    last: Option<Instant>,
    was_watching: bool,
    force: bool,
    /// "Quitar acceso" was clicked on this guest's row.
    confirm_remove: Option<PortConfirm>,
    /// The device that answered last: its address stays on screen while
    /// the server is offline.
    last_host: Option<Target>,
}

impl Minecraft {
    pub fn new(ctx: egui::Context) -> Minecraft {
        Minecraft {
            pinger: Pinger::start(Box::new(move || ctx.request_repaint())),
            probes: BTreeMap::new(),
            asked: Vec::new(),
            busy: false,
            last: None,
            was_watching: false,
            force: false,
            confirm_remove: None,
            last_host: None,
        }
    }

    /// What is known about `target`.
    pub fn probe(&self, target: &Target) -> Probe {
        self.probes
            .get(&target.probe_at())
            .cloned()
            .unwrap_or(Probe::Checking)
    }

    /// Ask every visible server again now.
    pub fn check_now(&mut self) {
        self.force = true;
    }
}

/// The servers a visible Minecraft screen shows (none when neither shows).
fn watched(app: &App) -> Vec<Target> {
    if super::guest::shown(app) {
        return super::guest::targets(app);
    }
    match (&app.status, app.screen) {
        (Some(status), Screen::Minecraft) => model::owner_candidates(status),
        _ => Vec::new(),
    }
}

/// Every frame: takes the pinger's answers and sends a new round when a
/// Minecraft screen opens, its servers change, every 10 s, or on demand.
/// Nothing is asked while the window is hidden or minimized.
pub fn tick(app: &mut App, window_shown: bool) {
    let m = &mut app.minecraft;
    for round in m.pinger.poll() {
        for (at, answer) in round {
            let probe = match answer {
                Ok(reply) => Probe::Online(reply),
                Err(reason) => Probe::Offline(reason),
            };
            m.probes.insert(at, probe);
        }
        m.busy = false;
    }
    if app.screen == Screen::Minecraft && !super::guest::shown(app) && !invites::visible(app) {
        app.screen = Screen::Devices;
    }
    let mut round: Vec<SocketAddrV4> = Vec::new();
    if window_shown {
        for at in watched(app).iter().map(Target::probe_at) {
            if !round.contains(&at) {
                round.push(at);
            }
        }
    }
    let m = &mut app.minecraft;
    let watching = !round.is_empty();
    let due = m.force
        || !m.was_watching
        || round != m.asked
        || m.last.is_none_or(|t| t.elapsed() >= REFRESH_EVERY);
    if watching && due && !m.busy {
        m.pinger.send(round.clone());
        m.asked = round;
        m.busy = true;
        m.last = Some(Instant::now());
        m.force = false;
    }
    m.was_watching = watching;
}

// --------------------------------------------------------------- drawing

/// A small semibold muted heading ("Jugando ahora").
fn card_heading(
    painter: &egui::Painter,
    theme: &Theme,
    text: &str,
    w: f32,
) -> std::sync::Arc<egui::Galley> {
    paint::line(painter, text, paint::strong(13.0), c(theme.text_muted), w)
}

pub fn screen(app: &mut App, ui: &mut Ui, main: Rect) {
    let theme = app.theme;
    let inner = Rect::from_min_max(
        main.min + Vec2::new(26.0, 20.0),
        main.max - Vec2::new(26.0, 0.0),
    );
    let painter = ui.painter().clone();
    let head = Rect::from_min_size(inner.min, Vec2::new(inner.width(), layout::BUTTON_H));
    heading(
        app,
        &painter,
        &app.t("nav.minecraft"),
        head.min.x,
        head.center().y,
    );

    let candidates = app
        .status
        .as_ref()
        .map(model::owner_candidates)
        .unwrap_or_default();
    let probes: Vec<Probe> = candidates.iter().map(|t| app.minecraft.probe(t)).collect();
    let state = model::owner_state(&probes);
    if let OwnerState::Online(i) = state {
        app.minecraft.last_host = Some(candidates[i].clone());
    }
    // Where the guests go: the device that answers, else the one that
    // answered last, else this device.
    let host = match state {
        OwnerState::Online(i) => Some(candidates[i].clone()),
        _ => app
            .minecraft
            .last_host
            .clone()
            .filter(|h| candidates.iter().any(|c| c.device == h.device))
            .or_else(|| candidates.first().cloned()),
    };

    // "Invitar a jugar": the Invites screen, Minecraft on the host.
    let text = app.t("minecraft.invite");
    let bw = paint::button_width(ui, &text, true);
    let brect = Rect::from_min_size(
        Pos2::new(head.max.x - bw, head.min.y),
        Vec2::new(bw, layout::BUTTON_H),
    );
    let r = ui
        .interact(brect, ui.scope_id().with("mc-invite"), Sense::click())
        .on_hover_cursor(CursorIcon::PointingHand);
    paint::paint_button(ui, &theme, brect, &r, &text, Some(Icon::UserPlus), true);
    if r.clicked() {
        invites::minecraft_preset(app, host.as_ref().map(|h| h.device));
        return;
    }

    let rest = Rect::from_min_max(Pos2::new(inner.min.x, head.max.y + 16.0), inner.max);
    let mut sui = child(ui, rest, "minecraft");
    ScrollArea::vertical()
        .id_salt("minecraft-scroll")
        .auto_shrink([false, false])
        .show(&mut sui, |ui| {
            ui.spacing_mut().item_spacing = Vec2::new(0.0, 14.0);
            if candidates.is_empty() {
                notice(
                    app,
                    ui,
                    Dot::Offline,
                    &app.t("devices.empty.no_status.title"),
                    &app.texts.tf(
                        "devices.empty.no_status.body",
                        &[("command", view::INSTALL_COMMAND)],
                    ),
                );
                return;
            }
            status_card(app, ui, &candidates, &probes, state);
            let reply = match state {
                OwnerState::Online(i) => probes[i].online().cloned(),
                _ => None,
            };
            if let Some(host) = &host {
                side_cards(app, ui, host, reply.as_ref());
                let sample = reply
                    .as_ref()
                    .and_then(|r| r.status.players.as_ref())
                    .map(|p| p.sample.clone())
                    .unwrap_or_default();
                access_card(app, ui, host, &sample);
                invites::action_failure(app, ui);
            }
            ui.add_space(20.0);
        });
}

/// The big card: where the server runs, its version, port, answer time,
/// MOTD and the players count; or that it is being looked for, or offline.
fn status_card(app: &mut App, ui: &mut Ui, cands: &[Target], probes: &[Probe], state: OwnerState) {
    let theme = app.theme;
    let t = &app.texts;
    let w = ui.available_width();
    let painter = ui.painter().clone();
    let port = MINECRAFT_PORT.to_string();

    let (dot, title, mut lines, count) = match state {
        OwnerState::Online(i) => {
            let reply = probes[i]
                .online()
                .cloned()
                .expect("owner_state picks an online probe");
            let mut lines = vec![(model::owner_detail(t, &reply, cands[i].port), false)];
            if let Some(motd) = model::motd_text(&reply.status.motd) {
                lines.push((motd, true));
            }
            let count = reply.status.players.as_ref().map(|p| (p.online, p.max));
            (
                Dot::Ok,
                t.tf(
                    "minecraft.owner.online",
                    &[("device", &cands[i].device_name)],
                ),
                lines,
                count,
            )
        }
        OwnerState::Searching => (
            Dot::Offline,
            t.t("minecraft.owner.searching"),
            vec![(
                t.tf("minecraft.owner.searching.body", &[("port", &port)]),
                false,
            )],
            None,
        ),
        OwnerState::Offline => (
            Dot::Warn,
            t.t("minecraft.owner.offline"),
            vec![(
                t.tf("minecraft.owner.offline.body", &[("port", &port)]),
                false,
            )],
            None,
        ),
    };
    if state == OwnerState::Offline {
        for (target, probe) in cands.iter().zip(probes) {
            if let Probe::Offline(reason) = probe {
                lines.push((
                    format!(
                        "{}: {}",
                        target.device_name,
                        model::offline_text(t, *reason)
                    ),
                    false,
                ));
            }
        }
    }

    // The right side: the players count, a spinner, or "Comprobar ahora".
    let check = t.t("minecraft.check_now");
    let players_word = t.t("minecraft.owner.players");
    let count_g = count.map(|(online, max)| {
        let mut job = LayoutJob::default();
        job.append(
            &online.to_string(),
            0.0,
            TextFormat::simple(paint::strong(30.0), c(theme.text)),
        );
        job.append(
            &format!(" / {max}"),
            0.0,
            TextFormat::simple(paint::body(16.0), c(theme.text_muted)),
        );
        let word = painter.layout_no_wrap(
            players_word.clone(),
            paint::body(size::SMALL),
            c(theme.text_muted),
        );
        (painter.layout_job(job), word)
    });
    let right_w = match (&count_g, state) {
        (Some((n, word)), _) => n.size().x.max(word.size().x),
        (None, OwnerState::Offline) => paint::button_width(ui, &check, false),
        (None, OwnerState::Searching) => 24.0,
        (None, _) => 0.0,
    };

    let pad_x = 20.0;
    let icon = 64.0;
    let text_x = pad_x + icon + 18.0;
    let text_w = (w - text_x - 18.0 - right_w - pad_x).max(80.0);
    let title_g = paint::line(
        &painter,
        &title,
        paint::strong(18.0),
        c(theme.text),
        text_w - 18.0,
    );
    let line_gs: Vec<_> = lines
        .iter()
        .map(|(text, italic)| {
            let colour = if *italic {
                theme.text
            } else {
                theme.text_muted
            };
            let mut format = TextFormat::simple(paint::body(size::DETAIL), c(colour));
            format.italics = *italic;
            let mut job = LayoutJob::single_section(view::keep_units(text), format);
            job.wrap.max_width = text_w;
            (painter.layout_job(job), colour)
        })
        .collect();
    let text_h = title_g.size().y + line_gs.iter().map(|(g, _)| 4.0 + g.size().y).sum::<f32>();
    let h = 18.0 + text_h.max(icon) + 18.0;
    let (rect, response) = ui.allocate_exact_size(Vec2::new(w, h), Sense::click());
    let response = response
        .on_hover_text(check.clone())
        .on_hover_cursor(CursorIcon::PointingHand);
    painter.rect(
        rect,
        paint::radius(&theme),
        c(theme.surface),
        Stroke::new(1.0, c(theme.border)),
        StrokeKind::Inside,
    );
    let tile = Rect::from_min_size(
        Pos2::new(rect.min.x + pad_x, rect.center().y - icon / 2.0),
        Vec2::splat(icon),
    );
    painter.rect_filled(tile, paint::radius(&theme), c(theme.chip_on()));
    paint::icon(
        &painter,
        Icon::Minecraft,
        Rect::from_center_size(tile.center(), Vec2::splat(30.0)),
        c(theme.accent),
    );
    let x = rect.min.x + text_x;
    let mut y = rect.center().y - text_h / 2.0;
    let th = title_g.size().y;
    paint::dot(
        &painter,
        Pos2::new(x + 5.0, y + th / 2.0),
        paint::dot_colour(&theme, dot),
    );
    painter.galley(Pos2::new(x + 18.0, y), title_g, c(theme.text));
    y += th;
    for (g, colour) in line_gs {
        y += 4.0;
        let gh = g.size().y;
        painter.galley(Pos2::new(x, y), g, c(colour));
        y += gh;
    }

    let right_x = rect.max.x - pad_x;
    let mut clicked = response.clicked();
    match (count_g, state) {
        (Some((n, word)), _) => {
            let total = n.size().y + 4.0 + word.size().y;
            let top = rect.center().y - total / 2.0;
            let nh = n.size().y;
            painter.galley(Pos2::new(right_x - n.size().x, top), n, c(theme.text));
            painter.galley(
                Pos2::new(right_x - word.size().x, top + nh + 4.0),
                word,
                c(theme.text_muted),
            );
        }
        (None, OwnerState::Offline) => {
            let br = Rect::from_min_size(
                Pos2::new(right_x - right_w, rect.center().y - layout::BUTTON_H / 2.0),
                Vec2::new(right_w, layout::BUTTON_H),
            );
            let r = ui
                .interact(br, ui.scope_id().with("mc-check"), Sense::click())
                .on_hover_cursor(CursorIcon::PointingHand);
            paint::paint_button(ui, &theme, br, &r, &check, None, false);
            clicked |= r.clicked();
        }
        (None, OwnerState::Searching) => {
            let sr = Rect::from_center_size(
                Pos2::new(right_x - 12.0, rect.center().y),
                Vec2::splat(20.0),
            );
            // Painted, not placed: placing it would move the cards below up.
            egui::Spinner::new().color(c(theme.accent)).paint_at(ui, sr);
        }
        (None, _) => {}
    }
    if clicked {
        app.minecraft.check_now();
    }
}

/// "Jugando ahora" and "Dirección para tus invitados", side by side
/// (one above the other when narrow).
fn side_cards(app: &mut App, ui: &mut Ui, host: &Target, reply: Option<&nexus_ports::PingReply>) {
    let theme = app.theme;
    let w = ui.available_width();
    let two = w >= 560.0;
    let cw = if two { (w - 14.0) / 2.0 } else { w };
    let inner = cw - 32.0;
    let painter = ui.painter().clone();
    let t = &app.texts;

    // Players.
    let playing_h = card_heading(&painter, &theme, &t.t("minecraft.playing"), inner);
    let (chips, note) = match reply {
        Some(r) => {
            let p = model::playing(t, r.status.players.as_ref());
            let note = p.note.or_else(|| Some(t.t("minecraft.owner.playing_note")));
            (p.chips, note)
        }
        None => (Vec::new(), Some(t.t("minecraft.players.offline"))),
    };
    let widths: Vec<f32> = chips
        .iter()
        .map(|s| paint::chip_width(&painter, s))
        .collect();
    let (spots, chips_h) = paint::flow(&widths, inner, CHIP_H, 6.0);
    let note_g = note.map(|n| {
        paint::wrapped(
            &painter,
            &n,
            paint::body(size::SMALL),
            c(theme.text_muted),
            inner,
        )
    });
    let mut left_h = 14.0 + playing_h.size().y;
    if !chips.is_empty() {
        left_h += 10.0 + chips_h;
    }
    if let Some(g) = &note_g {
        left_h += 10.0 + g.size().y;
    }
    left_h += 14.0;

    // Address.
    let address = host.address();
    let addr_h = card_heading(&painter, &theme, &t.t("minecraft.owner.address"), inner);
    let copy = t.t("minecraft.owner.copy");
    let copy_w = paint::button_width(ui, &copy, false);
    let addr_note = paint::wrapped(
        &painter,
        &t.t("minecraft.owner.address_note"),
        paint::body(size::SMALL),
        c(theme.text_muted),
        inner,
    );
    let right_h =
        14.0 + addr_h.size().y + 10.0 + layout::BUTTON_H + 10.0 + addr_note.size().y + 14.0;

    let row_h = if two {
        left_h.max(right_h)
    } else {
        left_h + 14.0 + right_h
    };
    let (area, _) = ui.allocate_exact_size(Vec2::new(w, row_h), Sense::hover());
    let left = Rect::from_min_size(area.min, Vec2::new(cw, if two { row_h } else { left_h }));
    let right = if two {
        Rect::from_min_size(area.min + Vec2::new(cw + 14.0, 0.0), Vec2::new(cw, row_h))
    } else {
        Rect::from_min_size(
            area.min + Vec2::new(0.0, left_h + 14.0),
            Vec2::new(cw, right_h),
        )
    };
    for r in [left, right] {
        painter.rect(
            r,
            paint::radius(&theme),
            c(theme.surface),
            Stroke::new(1.0, c(theme.border)),
            StrokeKind::Inside,
        );
    }

    // Players card.
    let x0 = left.min.x + 16.0;
    let mut y = left.min.y + 14.0;
    let hh = playing_h.size().y;
    painter.galley(Pos2::new(x0, y), playing_h, c(theme.text_muted));
    y += hh;
    if !chips.is_empty() {
        y += 10.0;
        for ((name, w), at) in chips.iter().zip(&widths).zip(&spots) {
            let r = Rect::from_min_size(Pos2::new(x0, y) + *at, Vec2::new(*w, CHIP_H));
            paint::chip(&painter, &theme, r, name);
        }
        y += chips_h;
    }
    if let Some(g) = note_g {
        y += 10.0;
        painter.galley(Pos2::new(x0, y), g, c(theme.text_muted));
    }

    // Address card.
    let x0 = right.min.x + 16.0;
    let x1 = right.max.x - 16.0;
    let mut y = right.min.y + 14.0;
    let hh = addr_h.size().y;
    painter.galley(Pos2::new(x0, y), addr_h, c(theme.text_muted));
    y += hh + 10.0;
    let code = Rect::from_min_max(
        Pos2::new(x0, y),
        Pos2::new((x1 - copy_w - 10.0).max(x0 + 60.0), y + layout::BUTTON_H),
    );
    painter.rect(
        code,
        paint::radius(&theme),
        c(theme.title_bar),
        Stroke::new(1.0, c(theme.border)),
        StrokeKind::Inside,
    );
    let g = paint::line(
        &painter,
        &address,
        FontId::monospace(15.0),
        c(theme.text),
        code.width() - 24.0,
    );
    paint::galley_mid(
        &painter,
        g,
        code.min.x + 12.0,
        code.center().y,
        c(theme.text),
    );
    let br = Rect::from_min_size(
        Pos2::new(x1 - copy_w, y),
        Vec2::new(copy_w, layout::BUTTON_H),
    );
    let r = ui
        .interact(br, ui.scope_id().with("mc-copy"), Sense::click())
        .on_hover_cursor(CursorIcon::PointingHand);
    paint::paint_button(ui, &theme, br, &r, &copy, None, false);
    y += layout::BUTTON_H + 10.0;
    painter.galley(Pos2::new(x0, y), addr_note, c(theme.text_muted));
    if r.clicked() {
        ui.ctx().copy_text(address.clone());
        let note = app.texts.tf("minecraft.copied", &[("address", &address)]);
        app.toast(note);
    }
}

/// "Quién tiene acceso": guests with the port on the host, each with
/// "Quitar acceso" (behind a confirmation; only this port goes, or, when it
/// is the guest's last one, the device), then "Tus equipos".
fn access_card(app: &mut App, ui: &mut Ui, host: &Target, sample: &[String]) {
    let theme = app.theme;
    let (guests, names) = match (invites::snapshot(app), &app.status) {
        (Some(snap), _) => (model::guests_from_snapshot(snap), snap.names()),
        (None, Some(status)) => (
            model::guests_from_status(status),
            model::names_from_status(status),
        ),
        (None, None) => Default::default(),
    };
    let rows = model::access_rows(&app.texts, &guests, &names, host, sample);
    let asks = |row: &AccessRow| PortConfirm {
        at: row.removal.at,
        last: row.removal.last,
    };
    // The question closes when the guest, the host or its meaning changes.
    if let Some(open) = app.minecraft.confirm_remove {
        if !rows.iter().any(|r| asks(r) == open) {
            app.minecraft.confirm_remove = None;
        }
    }

    let w = ui.available_width();
    let inner = w - 32.0;
    let painter = ui.painter().clone();
    let title = card_heading(&painter, &theme, &app.t("minecraft.access.title"), inner);
    let nobody = rows.is_empty().then(|| {
        paint::wrapped(
            &painter,
            &app.t("minecraft.access.nobody"),
            paint::body(size::DETAIL),
            c(theme.text_muted),
            inner,
        )
    });
    // Each row's height (a confirmation is taller).
    let confirm_texts = |row: &AccessRow| {
        (
            paint::wrapped(
                &painter,
                &row.removal.title,
                paint::strong(size::BODY),
                c(theme.text),
                inner,
            ),
            paint::wrapped(
                &painter,
                &row.removal.body,
                paint::body(size::SMALL),
                c(theme.text_muted),
                inner,
            ),
        )
    };
    let plain_h = 10.0 + SMALL_BUTTON_H + 10.0;
    let heights: Vec<f32> = rows
        .iter()
        .map(|row| {
            if app.minecraft.confirm_remove == Some(asks(row)) {
                let (a, b) = confirm_texts(row);
                10.0 + a.size().y + 4.0 + b.size().y + 10.0 + SMALL_BUTTON_H + 12.0
            } else {
                plain_h
            }
        })
        .collect();
    let mine_h = 10.0 + 20.0 + 10.0;
    let mut h = 14.0 + title.size().y + 6.0;
    h += heights.iter().sum::<f32>();
    if let Some(g) = &nobody {
        h += 10.0 + g.size().y + 10.0;
    }
    h += 1.0 + mine_h + 4.0;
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
    y += th + 6.0;

    let mut remove: Option<&AccessRow> = None;
    let mut ask: Option<Option<PortConfirm>> = None;
    for (row, rh) in rows.iter().zip(&heights) {
        paint::hline(&painter, x0, x1, y, c(theme.border));
        let removing =
            invites::removing(app, row.id) || invites::removing_port(app, row.removal.at);
        if app.minecraft.confirm_remove == Some(asks(row)) {
            let (a, b) = confirm_texts(row);
            let mut cy = y + 10.0;
            let ah = a.size().y;
            painter.galley(Pos2::new(x0, cy), a, c(theme.text));
            cy += ah + 4.0;
            let bh = b.size().y;
            painter.galley(Pos2::new(x0, cy), b, c(theme.text_muted));
            cy += bh + 10.0;
            let yes = app.t(if removing {
                "minecraft.access.removing"
            } else if row.removal.last {
                "invites.remove.device"
            } else {
                "minecraft.access.remove"
            });
            let no = app.t("minecraft.access.cancel");
            let yw = invites::small_width(ui, &yes, Small::Danger);
            let nw = invites::small_width(ui, &no, Small::Neutral);
            let yr = Rect::from_min_size(Pos2::new(x0, cy), Vec2::new(yw, SMALL_BUTTON_H));
            let nr =
                Rect::from_min_size(Pos2::new(yr.max.x + 8.0, cy), Vec2::new(nw, SMALL_BUTTON_H));
            if invites::small_button(
                ui,
                &theme,
                yr,
                ("mc-remove-yes", row.id.0),
                &yes,
                Small::Danger,
                !removing,
            ) {
                remove = Some(row);
            }
            if invites::small_button(
                ui,
                &theme,
                nr,
                ("mc-remove-no", row.id.0),
                &no,
                Small::Neutral,
                !removing,
            ) {
                ask = Some(None);
            }
        } else {
            let mid = y + rh / 2.0;
            let label = app.t(if removing {
                "minecraft.access.removing"
            } else {
                "minecraft.access.remove"
            });
            let bw = invites::small_width(ui, &label, Small::Danger);
            let br = Rect::from_min_size(
                Pos2::new(x1 - bw, mid - SMALL_BUTTON_H / 2.0),
                Vec2::new(bw, SMALL_BUTTON_H),
            );
            let detail =
                painter.layout_no_wrap(row.detail.clone(), paint::body(13.0), c(theme.text_muted));
            let dw = detail.size().x.min((x1 - x0) * 0.5);
            let detail = paint::line(
                &painter,
                &row.detail,
                paint::body(13.0),
                c(theme.text_muted),
                dw,
            );
            let dx = br.min.x - 12.0 - detail.size().x;
            paint::galley_mid(&painter, detail, dx, mid, c(theme.text_muted));
            let name = paint::line(
                &painter,
                &row.name,
                paint::strong(size::BODY),
                c(theme.text),
                (dx - 12.0 - x0).max(20.0),
            );
            paint::galley_mid(&painter, name, x0, mid, c(theme.text));
            if invites::small_button(
                ui,
                &theme,
                br,
                ("mc-remove", row.id.0),
                &label,
                Small::Danger,
                !removing,
            ) {
                ask = Some(Some(asks(row)));
            }
        }
        y += rh;
    }
    if let Some(g) = nobody {
        paint::hline(&painter, x0, x1, y, c(theme.border));
        let gh = g.size().y;
        painter.galley(Pos2::new(x0, y + 10.0), g, c(theme.text_muted));
        y += 10.0 + gh + 10.0;
    }
    // "Tus equipos: acceso completo".
    paint::hline(&painter, x0, x1, y, c(theme.border));
    let mid = y + 1.0 + mine_h / 2.0;
    let full = painter.layout_no_wrap(
        app.t("minecraft.access.full"),
        paint::body(13.0),
        c(theme.text_muted),
    );
    let fx = x1 - full.size().x;
    paint::galley_mid(&painter, full, fx, mid, c(theme.text_muted));
    let mine = paint::line(
        &painter,
        &app.t("minecraft.access.mine"),
        paint::strong(size::BODY),
        c(theme.text),
        (fx - 12.0 - x0).max(20.0),
    );
    paint::galley_mid(&painter, mine, x0, mid, c(theme.text));

    if let Some(choice) = ask {
        app.minecraft.confirm_remove = choice;
    }
    if let Some(row) = remove {
        if row.removal.last {
            invites::remove(app, row.id);
        } else {
            invites::remove_port(app, row.removal.at);
        }
    }
}
