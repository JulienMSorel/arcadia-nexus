//! The explorer drawn without a window: egui lays everything out and the
//! tests look at the texts, and send clicks and keys.

use std::time::{Duration, Instant};

use eframe::egui::{
    epaint, Event, FullOutput, HoveredFile, Key, Modifiers, PointerButton, RawInput,
};
use nexus_core::device::DeviceId;
use nexus_core::files::{Caller, Entry, EntryKind, RelPath, ShareInfo, TrashItem};
use nexus_files::transfer::{Direction, FailCode, TransferState};
use nexus_files::{ClientError, NetworkError};

use super::*;
use crate::files::explorer::devices::Network;
use crate::files::explorer::listing::{How, Row};
use crate::files::explorer::queue::tests::samples;
use crate::files::explorer::state::tests::Sample;
use crate::files::explorer::state::Dialog;
use crate::fonts;
use crate::gui::files::{tree_head, Tab};
use crate::gui::screens;
use crate::i18n::Lang;
use crate::status::PathKind;
use crate::theme::{CLARO, GRAFITO, ORO_ARCANO};

const NOW: u64 = 1_800_000_000;
const PC: DeviceId = DeviceId(1);

fn network() -> Network {
    let peer = |id, name: &str, online, path| Peer {
        id: DeviceId(id),
        name: name.into(),
        addr: format!("100.64.0.{id}:41642").parse().unwrap(),
        online,
        path,
        seen: Some(NOW - 7200),
    };
    Network {
        me: "100.64.0.9".parse().unwrap(),
        peers: vec![
            peer(1, "ArcadiaPC", true, Some(PathKind::Direct)),
            peer(2, "Laptop", true, Some(PathKind::Relay)),
            peer(3, "Un equipo con un nombre larguísimo", false, None),
        ],
    }
}

fn shares() -> Vec<(DeviceId, Vec<ShareInfo>)> {
    let share = |id: &str, name: &str, read_only| ShareInfo {
        id: id.into(),
        name: name.into(),
        read_only,
    };
    vec![
        (
            PC,
            vec![
                share("fotos", "Fotos", true),
                share("proyectos", "Proyectos", false),
                share("mods", "Mods de Minecraft", true),
            ],
        ),
        (DeviceId(2), vec![]),
    ]
}

fn folder(share: &str, path: &str) -> Place {
    Place::Folder {
        at: at(share),
        path: RelPath::parse(path).unwrap(),
    }
}

fn at(share: &str) -> ShareRef {
    ShareRef {
        device: PC,
        share: share.into(),
    }
}

fn row(name: &str, kind: EntryKind, size: u64, ago: u64) -> Row {
    Row::from(Entry {
        name: name.into(),
        kind,
        size,
        modified: Some((NOW - ago) as i64),
        hidden: false,
    })
}

fn entries() -> Vec<Row> {
    use EntryKind::{Dir, File};
    vec![
        row("texturas", Dir, 0, 3 * 3600),
        row("música", Dir, 0, 40 * 86_400),
        row("boceto-v2.psd", File, 184 << 20, 86_400),
        row("video-final.mp4", File, 5_046_586_572, 90_000),
        row("notas.txt", File, 3 << 10, 300),
        row("a\u{202e}gpj.exe", File, 1, 300),
        row(&format!("{}.tar.gz", "muy largo ".repeat(24)), File, 1, 300),
    ]
}

fn trash() -> Vec<TrashItem> {
    let item = |id: &str, path: &str, kind, ago: i64| TrashItem {
        id: id.into(),
        path: path.into(),
        kind,
        size: 184 << 20,
        deleted_at: NOW as i64 - ago,
        expires_at: NOW as i64 - ago + 30 * 86_400,
        deleted_by: Some(Caller {
            device_id: DeviceId(2),
            name: "Laptop".into(),
        }),
    };
    vec![
        item("a", "Arcadia/boceto-v2.psd", EntryKind::File, 60),
        item("b", "Arcadia/música", EntryKind::Dir, 60),
        item(
            "c",
            "Arcadia/salida/render-viejo.mp4",
            EntryKind::File,
            350_000,
        ),
    ]
}

fn state(sample: Sample) -> State {
    let mut s = State::new(Arc::new(|| {}));
    s.ex = Explorer::sample(Sample {
        network: sample.network.or_else(|| Some(network())),
        shares: shares(),
        ..sample
    });
    s
}

fn open_folder(share: &str) -> State {
    state(Sample {
        place: folder(share, "Arcadia"),
        rows: Some(entries()),
        trash: Some(trash()[..2].to_vec()),
        ..Sample::default()
    })
}

fn failed(error: ClientError) -> State {
    state(Sample {
        place: folder("proyectos", ""),
        error: Some(error),
        ..Sample::default()
    })
}

fn choose(s: &mut State, names: &[&str]) {
    let listing = s.ex.listing.value.as_mut().unwrap();
    for n in 0..listing.len() {
        if names.contains(&listing.row(n).unwrap().name.as_str()) {
            listing.choose(n, How::Toggle);
        }
    }
}

const CONFLICT: TransferState = TransferState::Failed(FailCode::AlreadyExists);

/// Every state the screen can be in.
pub fn scenes() -> Vec<(&'static str, State)> {
    use Direction::{Download, Upload};
    let mut all = Vec::new();
    let mut mockup = open_folder("proyectos");
    choose(&mut mockup, &["video-final.mp4"]);
    mockup.ex.queue.sample(samples(&[
        (Download, TransferState::Running),
        (Upload, TransferState::Done),
    ]));
    all.push(("mockup", mockup));
    all.push(("read-only", open_folder("fotos")));

    let mut busy = open_folder("proyectos");
    let net = FailCode::Network(NetworkError::Closed);
    let mut items = samples(&[
        (Upload, TransferState::Retrying(net)),
        (Upload, TransferState::Paused),
        (Download, TransferState::Queued),
        (Download, TransferState::Verifying),
        (Download, TransferState::Failed(net)),
        (Upload, TransferState::Cancelled),
        (Upload, CONFLICT),
    ]);
    items[6].later = true;
    busy.ex.queue.sample(items);
    busy.ex.problem = Some(("Título".into(), "Una explicación. ".repeat(12)));
    all.push(("busy", busy));

    let mut other = open_folder("proyectos");
    other.ex.go(Place::Nowhere);
    all.push(("choose", other));
    let nothing = |place| {
        state(Sample {
            place,
            ..Sample::default()
        })
    };
    all.push(("no shares", nothing(Place::Device(DeviceId(2)))));
    all.push(("offline", nothing(Place::Device(DeviceId(3)))));
    all.push(("loading", nothing(folder("proyectos", ""))));
    all.push((
        "empty",
        state(Sample {
            place: folder("proyectos", "a"),
            rows: Some(Vec::new()),
            ..Sample::default()
        }),
    ));
    let alone = Network {
        peers: Vec::new(),
        ..network()
    };
    all.push((
        "no devices",
        state(Sample {
            network: Some(alone),
            ..Sample::default()
        }),
    ));
    all.push(("no network", State::new(Arc::new(|| {}))));
    all.push(("failed", failed(ClientError::SourceTooShort)));
    let not = ClientError::Network(NetworkError::NotAccepted);
    all.push(("not accepted", failed(not)));

    let deep = format!("{}última", "una carpeta con nombre/".repeat(12));
    all.push((
        "deep",
        state(Sample {
            place: folder("proyectos", &deep),
            rows: Some(entries()),
            ..Sample::default()
        }),
    ));

    let open_trash = || {
        state(Sample {
            place: Place::Trash(at("proyectos")),
            trash: Some(trash()),
            ..Sample::default()
        })
    };
    all.push(("trash", open_trash()));
    all.push((
        "empty trash",
        state(Sample {
            place: Place::Trash(at("fotos")),
            trash: Some(Vec::new()),
            ..Sample::default()
        }),
    ));

    let mut s = open_trash();
    s.ex.ask_purge(None);
    all.push(("purge", s));
    let mut s = open_folder("proyectos");
    choose(&mut s, &["boceto-v2.psd", "música"]);
    s.ex.ask_delete();
    all.push(("delete", s));
    let mut s = open_folder("proyectos");
    choose(&mut s, &["boceto-v2.psd"]);
    s.ex.ask_rename();
    all.push(("rename", s));
    let mut s = open_folder("proyectos");
    s.ex.ask_new_folder();
    if let Some(Dialog::NewFolder { name, .. }) = &mut s.ex.dialog {
        *name = "a:b".into();
    }
    all.push(("new folder", s));
    let mut s = open_folder("proyectos");
    s.ex.queue
        .sample(samples(&[(Upload, CONFLICT), (Upload, CONFLICT)]));
    all.push(("exists", s));
    let mut s = open_folder("proyectos");
    s.ex.queue.sample(samples(&[
        (Download, TransferState::Running),
        (Upload, TransferState::Paused),
    ]));
    assert_eq!(quit::ask(&mut s), quit::Next::Show);
    all.push(("quit", s));
    all
}

/// A window that is not on any screen.
pub struct Stage {
    pub ctx: egui::Context,
    theme: Theme,
    t: Texts,
    size: Vec2,
    time: f64,
}

impl Stage {
    pub fn new(theme: Theme, lang: Lang, size: Vec2) -> Stage {
        let ctx = egui::Context::default();
        let (defs, _) = fonts::for_theme(&theme);
        ctx.set_fonts(defs);
        ctx.all_styles_mut(|style| screens::style(style, &theme));
        Stage {
            ctx,
            theme,
            t: Texts::new(lang),
            size,
            time: 0.0,
        }
    }

    pub fn frame(&mut self, s: &mut State, events: Vec<Event>) -> FullOutput {
        self.input(
            s,
            RawInput {
                events,
                ..RawInput::default()
            },
        )
    }

    fn input(&mut self, s: &mut State, mut input: RawInput) -> FullOutput {
        self.time += 0.05;
        input.time = Some(self.time);
        input.screen_rect = Some(Rect::from_min_size(Pos2::ZERO, self.size));
        let cx = Cx {
            theme: self.theme,
            t: &self.t,
            now: NOW,
        };
        let theme = self.theme;
        self.ctx.run_ui(input, |ui| {
            let full = ui.ctx().content_rect();
            ui.painter().rect_filled(full, 0, c(theme.bg));
            let left = Rect::from_min_size(
                Pos2::new(220.0, 36.0),
                Vec2::new(TREE_W, full.height() - 36.0),
            );
            let (left, _) = tree_head(ui, &theme, cx.t, Tab::Explore, left);
            let min = Pos2::new(220.0 + TREE_W, 36.0);
            draw(s, &cx, ui, left, Rect::from_min_max(min, full.max));
            quit::show(s, &cx, ui);
        })
    }

    /// Draws it twice, as egui needs for a window over the window.
    fn settle(&mut self, s: &mut State) -> Vec<(String, Rect, Rect)> {
        let out = self.frame(s, Vec::new());
        out.drop_without_applying_deltas();
        let out = self.frame(s, Vec::new());
        texts_of(out)
    }

    fn click(&mut self, s: &mut State, label: &str) {
        let texts = self.settle(s);
        // The last one is on top.
        let (_, rect, _) = texts
            .iter()
            .rev()
            .find(|(t, ..)| t == label)
            .unwrap_or_else(|| panic!("no {label:?} in {texts:?}"));
        let pos = rect.center();
        let press = |pressed| Event::PointerButton {
            pos,
            button: PointerButton::Primary,
            pressed,
            modifiers: Modifiers::NONE,
        };
        for events in [
            vec![Event::PointerMoved(pos)],
            vec![press(true)],
            vec![press(false)],
        ] {
            self.frame(s, events).drop_without_applying_deltas();
        }
    }

    fn key(&mut self, s: &mut State, key: Key, modifiers: Modifiers) {
        let event = Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers,
        };
        let input = RawInput {
            events: vec![Event::ModifiersChanged(modifiers), event],
            ..RawInput::default()
        };
        self.input(s, input).drop_without_applying_deltas();
    }
}

/// The texts that were painted: where, and the part that can be seen.
fn texts_of(out: FullOutput) -> Vec<(String, Rect, Rect)> {
    fn walk(shape: &epaint::Shape, clip: Rect, all: &mut Vec<(String, Rect, Rect)>) {
        match shape {
            epaint::Shape::Text(t) => {
                let rect = t.galley.rect.translate(t.pos.to_vec2());
                let seen = rect.intersect(clip);
                if seen.is_positive() {
                    all.push((t.galley.text().to_string(), rect, seen));
                }
            }
            epaint::Shape::Vec(shapes) => shapes.iter().for_each(|s| walk(s, clip, all)),
            _ => {}
        }
    }
    let mut all = Vec::new();
    for s in &out.shapes {
        walk(&s.shape, s.clip_rect, &mut all);
    }
    out.drop_without_applying_deltas();
    all
}

fn stage() -> Stage {
    Stage::new(ORO_ARCANO, Lang::Es, Vec2::new(1200.0, 780.0))
}

fn has(texts: &[(String, Rect, Rect)], what: &str) -> bool {
    texts.iter().any(|(t, ..)| t.contains(what))
}

#[test]
fn every_state_is_drawn_in_every_theme_language_and_size() {
    for theme in [ORO_ARCANO, GRAFITO, CLARO] {
        for lang in [Lang::Es, Lang::En] {
            for size in [Vec2::new(940.0, 600.0), Vec2::new(1200.0, 780.0)] {
                let mut stage = Stage::new(theme, lang, size);
                for (name, mut s) in scenes() {
                    let texts = stage.settle(&mut s);
                    let what = format!("{name} {lang:?} {size:?}");
                    assert!(texts.len() > 3, "{what}: {texts:?}");
                    let inside = Rect::from_min_size(Pos2::ZERO, size).expand(0.5);
                    for (text, rect, _) in &texts {
                        assert!(!text.contains("files."), "{what}: {text}");
                        assert!(!text.contains('\u{202e}'), "{what}: {text}");
                        let across = rect.min.x >= inside.min.x && rect.max.x <= inside.max.x;
                        assert!(across, "{what}: {text} at {rect:?}");
                    }
                }
            }
        }
    }
}

#[test]
fn the_folder_reads_like_the_mockup() {
    let (_, mut s) = scenes().swap_remove(0);
    let texts = stage().settle(&mut s);
    for what in [
        "directo",
        "por relay",
        "Mods de Minecraft",
        "ArcadiaPC",
        "Lectura y escritura",
        "Papelera (2)",
        "Subir",
        "Nueva carpeta",
        "Descargar",
        "Renombrar",
        "Mover a…",
        "Borrar",
        "Nombre",
        "Tamaño",
        "Modificado",
        "hace 5 min",
        "Arrastra archivos aquí para subirlos a Arcadia",
        "Transferencias",
        "Si se corta la red, siguen donde quedaron",
        "2,1 de 4,7 GB · 38 MB/s · queda 1 min",
        "Pausar",
        "Cancelar",
        "subido a Proyectos › Arcadia · verificado",
    ] {
        assert!(has(&texts, what), "{what}: {texts:?}");
    }
    // The disguised name shows what it is.
    assert!(has(&texts, "a[U+202E]gpj.exe"));
}

#[test]
fn a_hundred_thousand_entries_are_drawn_as_fast_as_ten() {
    let rows = (0..100_000)
        .map(|n| row(&format!("archivo {n:06}.txt"), EntryKind::File, n, 300))
        .collect();
    let mut s = state(Sample {
        place: folder("proyectos", ""),
        rows: Some(rows),
        ..Sample::default()
    });
    let mut stage = stage();
    let texts = stage.settle(&mut s);
    let shown = texts.iter().filter(|t| t.0.starts_with("archivo")).count();
    assert!((5..40).contains(&shown), "{shown} rows were laid out");
    s.list.take_focus();
    stage.settle(&mut s);
    stage.key(&mut s, Key::End, Modifiers::NONE);
    let began = Instant::now();
    let texts = stage.settle(&mut s);
    // Two frames, in a debug build on a busy PC.
    assert!(began.elapsed() < Duration::from_millis(500));
    assert!(has(&texts, "archivo 099999.txt"), "{texts:?}");
}

#[test]
fn the_keyboard_does_what_the_mouse_does() {
    let mut s = open_folder("proyectos");
    let mut stage = stage();
    s.list.take_focus();
    stage.settle(&mut s);
    let chosen = |s: &State| -> Vec<String> {
        let listing = s.ex.listing.value.as_ref().unwrap();
        listing.selected().iter().map(|r| r.name.clone()).collect()
    };
    stage.key(&mut s, Key::Home, Modifiers::NONE);
    assert_eq!(chosen(&s), ["música"]);
    stage.key(&mut s, Key::ArrowDown, Modifiers::SHIFT);
    assert_eq!(chosen(&s), ["música", "texturas"]);
    stage.key(&mut s, Key::A, Modifiers::COMMAND);
    assert_eq!(chosen(&s).len(), entries().len());
    stage.key(&mut s, Key::Home, Modifiers::NONE);
    stage.key(&mut s, Key::Delete, Modifiers::NONE);
    assert!(matches!(s.ex.dialog, Some(Dialog::Delete(_))));
    // Esc says no, and the list has the keyboard again.
    stage.settle(&mut s);
    stage.key(&mut s, Key::Escape, Modifiers::NONE);
    assert!(s.ex.dialog.is_none());
    stage.settle(&mut s);
    stage.key(&mut s, Key::F2, Modifiers::NONE);
    assert!(matches!(s.ex.dialog, Some(Dialog::Rename { .. })));
    s.ex.close_dialog();
    s.list.take_focus();
    stage.settle(&mut s);
    stage.key(&mut s, Key::Enter, Modifiers::NONE);
    assert_eq!(s.ex.place(), &folder("proyectos", "Arcadia/música"));
}

#[test]
fn a_question_starts_on_the_answer_that_changes_nothing() {
    let mut s = open_folder("proyectos");
    choose(&mut s, &["boceto-v2.psd"]);
    s.ex.ask_delete();
    let mut stage = stage();
    stage.settle(&mut s);
    // Enter without looking: nothing is deleted.
    stage.key(&mut s, Key::Enter, Modifiers::NONE);
    stage.settle(&mut s);
    assert!(s.ex.dialog.is_none());
    assert!(s.ex.working(&stage.t).is_empty());
}

#[test]
fn a_read_only_folder_has_no_button_that_changes_it() {
    let mut s = open_folder("fotos");
    choose(&mut s, &["boceto-v2.psd"]);
    let mut stage = stage();
    for label in ["Subir", "Nueva carpeta", "Renombrar", "Mover a…", "Borrar"] {
        stage.click(&mut s, label);
        assert!(s.ex.dialog.is_none(), "{label}");
        let texts = stage.settle(&mut s);
        assert!(!has(&texts, "Una carpeta…"), "{label} opened a menu");
    }
    let texts = stage.settle(&mut s);
    assert!(has(&texts, "Solo lectura: puedes ver y bajar archivos"));
    assert!(!has(&texts, "Arrastra archivos"));
}

#[test]
fn buttons_and_links_work_with_the_mouse() {
    let mut s = open_folder("proyectos");
    let mut stage = stage();
    stage.click(&mut s, "Subir");
    let texts = stage.settle(&mut s);
    assert!(has(&texts, "Archivos…") && has(&texts, "Una carpeta…"));
    stage.key(&mut s, Key::Escape, Modifiers::NONE);
    stage.click(&mut s, "boceto-v2.psd");
    stage.click(&mut s, "Borrar");
    assert!(matches!(&s.ex.dialog, Some(Dialog::Delete(c)) if c.items.len() == 1));
    stage.click(&mut s, "Cancelar");
    assert!(s.ex.dialog.is_none());
    stage.click(&mut s, "Tamaño");
    assert_eq!(
        s.ex.sort().by,
        crate::files::explorer::listing::Column::Size
    );
    stage.click(&mut s, "Papelera (2)");
    assert_eq!(s.ex.place(), &Place::Trash(at("proyectos")));
    stage.click(&mut s, "Fotos");
    assert_eq!(s.ex.place(), &folder("fotos", ""));
}

#[test]
fn replace_waits_a_moment_before_it_can_be_clicked() {
    let mut s = open_folder("proyectos");
    s.ex.queue.sample(samples(&[(Direction::Upload, CONFLICT)]));
    let mut stage = stage();
    let texts = stage.settle(&mut s);
    assert!(has(&texts, "no va a la papelera"), "{texts:?}");
    stage.click(&mut s, "Reemplazar");
    // Too soon: the question is still there.
    assert!(s.ex.queue.question().is_some());
    std::thread::sleep(Duration::from_millis(650));
    stage.click(&mut s, "Decidir después");
    assert!(s.ex.queue.question().is_none());
}

#[test]
fn dragging_over_the_list_says_where_it_goes() {
    let mut stage = stage();
    for (share, words) in [
        ("proyectos", "Suelta para subir a Arcadia"),
        ("fotos", "Esta carpeta es de solo lectura."),
    ] {
        let mut s = open_folder(share);
        let input = RawInput {
            hovered_files: vec![HoveredFile::default()],
            ..RawInput::default()
        };
        let texts = texts_of(stage.input(&mut s, input));
        assert!(has(&texts, words), "{share}: {texts:?}");
    }
}

#[test]
fn quitting_asks_while_transfers_are_left() {
    let mut stage = stage();
    let mut s = open_folder("proyectos");
    // Nothing to lose: no question.
    s.ex.queue
        .sample(samples(&[(Direction::Upload, TransferState::Done)]));
    assert_eq!(quit::ask(&mut s), quit::Next::Hide);
    assert_eq!(quit::poll(&mut s), quit::Next::Exit);

    let mut s = open_folder("proyectos");
    let running = [(Direction::Download, TransferState::Running)];
    s.ex.queue.sample(samples(&running));
    assert_eq!(quit::ask(&mut s), quit::Next::Show);
    let texts = stage.settle(&mut s);
    assert!(has(&texts, "empezar de cero"), "{texts:?}");
    stage.click(&mut s, "Seguir aquí");
    assert!(matches!(s.quit, quit::Quit::No));
    assert_eq!(quit::poll(&mut s), quit::Next::Stay);
    quit::ask(&mut s);
    stage.click(&mut s, "Cerrar de todos modos");
    assert!(s.quit.is_ending());
    assert_eq!(quit::poll(&mut s), quit::Next::Exit);

    // They end while the question is open.
    let mut s = open_folder("proyectos");
    s.ex.queue.sample(samples(&running));
    quit::ask(&mut s);
    s.ex.queue.sample(Vec::new());
    assert_eq!(quit::poll(&mut s), quit::Next::Hide);
}
