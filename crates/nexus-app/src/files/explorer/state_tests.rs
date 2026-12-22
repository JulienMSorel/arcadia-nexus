//! The explorer against the real file server on 127.0.0.1, called from
//! 127.0.0.2, as the window runs it: through its background worker.

use std::collections::BTreeMap;
use std::fs;
use std::net::{Ipv4Addr, SocketAddrV4};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use nexus_core::files::{Caller, Share};
use nexus_files::transfer::TransferState;
use nexus_files::{
    start, AllowedCallers, FileServer, Limits, NetworkError, ServerOptions, SharedShares,
};

use super::*;
use crate::files::explorer::listing::How;
use crate::files::explorer::queue::Act;
use crate::i18n::Lang;

const SERVER: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 1);
const ME: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 2);
const PC: DeviceId = DeviceId(1);
const PATIENCE: Duration = Duration::from_secs(60);

/// An explorer as it is after loading, for drawing it without a device.
#[derive(Default)]
pub struct Sample {
    pub network: Option<Network>,
    pub shares: Vec<(DeviceId, Vec<ShareInfo>)>,
    pub place: Place,
    pub rows: Option<Vec<Row>>,
    pub trash: Option<Vec<TrashItem>>,
    pub error: Option<ClientError>,
}

impl Explorer {
    pub fn sample(sample: Sample) -> Explorer {
        let mut ex = Explorer::new(Arc::new(|| {}));
        ex.network = sample.network;
        for (id, shares) in sample.shares {
            ex.shares.entry(id).or_default().value = Some(shares);
        }
        ex.place = sample.place;
        ex.trash_count.value = sample.trash.as_ref().map(|t| t.len() as u32);
        ex.listing.value = sample.rows.map(|r| Listing::new(r, Sort::default()));
        ex.listing.error = sample.error.clone();
        ex.trash.value = sample.trash;
        ex.trash.error = sample.error;
        ex
    }
}

struct Rig {
    dir: tempfile::TempDir,
    rw: PathBuf,
    ro: PathBuf,
    local: PathBuf,
    server: FileServer,
    callers: AllowedCallers,
    shares: SharedShares,
    ex: Explorer,
    net: Network,
    t: Texts,
    notes: Vec<String>,
}

fn share(id: &str, name: &str, dir: &std::path::Path, read_only: bool) -> Share {
    let mut share = Share::new(id, name, dir.to_string_lossy());
    share.read_only = read_only;
    share
}

impl Rig {
    fn new() -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let [rw, ro, local] = ["rw", "ro", "local"].map(|n| dir.path().join(n));
        for d in [&rw, &ro, &local] {
            fs::create_dir_all(d).unwrap();
        }
        let me = Caller {
            device_id: DeviceId(2),
            name: "Laptop".into(),
        };
        let callers = AllowedCallers::new(BTreeMap::from([(ME, me)]));
        let shares = SharedShares::new(vec![
            share("rw", "Proyectos", &rw, false),
            share("ro", "Fotos", &ro, true),
        ]);
        let server = start(
            ServerOptions {
                bind: SocketAddrV4::new(SERVER, 0),
                trash_dir: dir.path().join("agent").join("trash"),
                protected: vec![dir.path().join("agent")],
                limits: Limits::default(),
            },
            callers.clone(),
            shares.clone(),
            Arc::new(|_| {}),
        )
        .unwrap();
        let net = Network {
            me: ME,
            peers: vec![Peer {
                id: PC,
                name: "ArcadiaPC".into(),
                addr: server.local_addr(),
                online: true,
                path: None,
                seen: None,
            }],
        };
        Rig {
            dir,
            rw,
            ro,
            local,
            server,
            callers,
            shares,
            ex: Explorer::new(Arc::new(|| {})),
            net,
            t: Texts::new(Lang::Es),
            notes: Vec::new(),
        }
    }

    fn tick(&mut self) {
        let notes = self.ex.tick(&self.t, Some(self.net.clone()), true, 1000);
        self.notes.extend(notes);
    }

    fn until(&mut self, what: &str, mut done: impl FnMut(&Explorer) -> bool) {
        let start = Instant::now();
        loop {
            self.tick();
            if done(&self.ex) {
                return;
            }
            assert!(
                start.elapsed() < PATIENCE,
                "gave up waiting for {what}: {:?} {:?}",
                self.ex.showing(),
                self.ex.problem
            );
            std::thread::sleep(Duration::from_millis(3));
        }
    }

    fn at(share: &str) -> ShareRef {
        ShareRef {
            device: PC,
            share: share.into(),
        }
    }

    fn open(&mut self, share: &str, path: &str) {
        self.until("the shares", |ex| {
            ex.shares(PC).is_some_and(|s| s.value.is_some())
        });
        self.ex.go(Place::Folder {
            at: Self::at(share),
            path: RelPath::parse(path).unwrap(),
        });
        self.settle();
    }

    /// Until nothing is on its way.
    fn settle(&mut self) {
        self.until("everything", |ex| {
            !ex.listing.is_busy()
                && !ex.trash.is_busy()
                && !ex.trash_count.is_busy()
                && ex.works.is_empty()
                && !matches!(
                    &ex.dialog,
                    Some(Dialog::NewFolder { call: Some(_), .. })
                        | Some(Dialog::Rename { call: Some(_), .. })
                )
                && !matches!(&ex.dialog, Some(Dialog::MoveTo { folders, .. }) if folders.is_busy())
        });
    }

    fn names(&self) -> Vec<String> {
        let listing = self.ex.listing.value.as_ref().expect("no listing");
        (0..listing.len())
            .map(|n| listing.row(n).unwrap().name.clone())
            .collect()
    }

    fn choose(&mut self, names: &[&str]) {
        let listing = self.ex.listing.value.as_mut().unwrap();
        listing.clear_selection();
        for n in 0..listing.len() {
            if names.contains(&listing.row(n).unwrap().name.as_str()) {
                listing.choose(n, How::Toggle);
            }
        }
        assert_eq!(listing.selected_count(), names.len());
    }

    fn yes(&mut self) {
        self.ex.accept(&self.t);
        self.settle();
    }

    fn trashed(&self) -> Vec<TrashItem> {
        self.ex.trash.value.clone().expect("no trash")
    }
}

#[test]
fn browsing_a_device() {
    let mut rig = Rig::new();
    fs::create_dir_all(rig.rw.join("Arcadia/salida")).unwrap();
    fs::write(rig.rw.join("Arcadia/notas.txt"), "hola").unwrap();
    assert_eq!(rig.ex.showing(), Showing::NoNetwork);
    rig.tick();
    assert_eq!(rig.ex.showing(), Showing::Choose);
    rig.open("rw", "");
    assert_eq!(rig.names(), ["Arcadia"]);
    assert!(!rig.ex.is_read_only(&Rig::at("rw")) && rig.ex.is_read_only(&Rig::at("ro")));
    rig.ex.enter("Arcadia");
    assert_eq!(rig.ex.showing(), Showing::Loading);
    rig.settle();
    assert_eq!(rig.names(), ["salida", "notas.txt"]);
    let Place::Folder { at, path } = rig.ex.place().clone() else {
        panic!();
    };
    assert_eq!(rig.ex.trail(&at, &path), "Proyectos › Arcadia");
    rig.ex.enter("salida");
    rig.settle();
    assert_eq!(rig.ex.showing(), Showing::Empty);
    rig.ex.up();
    rig.ex.up();
    rig.settle();
    assert_eq!(rig.names(), ["Arcadia"]);
    // The share itself is the top.
    rig.ex.up();
    assert!(!rig.ex.listing.is_busy());

    rig.ex.enter("Arcadia");
    rig.settle();
    fs::remove_dir_all(rig.rw.join("Arcadia")).unwrap();
    rig.ex.refresh();
    rig.settle();
    let Showing::Failed(e) = rig.ex.showing() else {
        panic!("{:?}", rig.ex.showing());
    };
    assert_eq!(e.code(), Some(ErrorCode::NotFound));
}

#[test]
fn a_late_answer_for_a_folder_that_was_left_is_ignored() {
    let mut rig = Rig::new();
    fs::create_dir_all(rig.rw.join("a/dentro de a")).unwrap();
    fs::create_dir_all(rig.rw.join("b/dentro de b")).unwrap();
    rig.open("rw", "");
    let old = {
        rig.ex.enter("a");
        let call = rig.ex.listing.call.as_ref().unwrap();
        (0..10_000).find(|n| call.is(*n)).unwrap()
    };
    rig.ex.up();
    rig.ex.enter("b");
    // The old answer arrives now, while b is still loading.
    let late = Answer {
        ticket: old,
        done: Done::List(Ok(Vec::new())),
    };
    assert_eq!(rig.ex.take(&rig.t, late), None);
    assert_eq!(rig.ex.showing(), Showing::Loading);
    rig.settle();
    assert_eq!(rig.names(), ["dentro de b"]);
    // And after b is there.
    let late = Answer {
        ticket: old,
        done: Done::List(Err(ClientError::Cancelled)),
    };
    rig.ex.take(&rig.t, late);
    assert_eq!(rig.names(), ["dentro de b"]);
    assert_eq!(rig.ex.showing(), Showing::Content);
}

#[test]
fn folders_are_made_and_renamed_with_the_question_open_until_it_works() {
    let mut rig = Rig::new();
    fs::write(rig.rw.join("b.txt"), "b").unwrap();
    rig.open("rw", "");
    rig.ex.ask_new_folder();
    let write = |ex: &mut Explorer, text: &str| match &mut ex.dialog {
        Some(Dialog::NewFolder { name, .. } | Dialog::Rename { name, .. }) => *name = text.into(),
        other => panic!("{other:?}"),
    };
    for bad in ["", "a/b", "B.TXT", "nul"] {
        write(&mut rig.ex, bad);
        assert!(rig.ex.dialog_problem(&rig.t).is_some(), "{bad}");
        rig.ex.accept(&rig.t);
        assert!(rig.ex.dialog.is_some());
    }
    // Made by somebody else since the list was read: the device says no,
    // and the question stays.
    fs::create_dir(rig.rw.join("nueva")).unwrap();
    write(&mut rig.ex, "nueva");
    rig.yes();
    let Some(Dialog::NewFolder { error, .. }) = &rig.ex.dialog else {
        panic!("{:?}", rig.ex.dialog);
    };
    assert_eq!(
        error.as_deref(),
        Some(&*rig.t.t("files.code.already_exists"))
    );
    write(&mut rig.ex, "otra");
    rig.yes();
    assert!(rig.ex.dialog.is_none());
    assert_eq!(rig.names(), ["nueva", "otra", "b.txt"]);
    assert!(rig.notes.last().unwrap().contains("otra"));

    rig.choose(&["b.txt"]);
    rig.ex.ask_rename();
    write(&mut rig.ex, "c.txt");
    rig.yes();
    assert_eq!(rig.names(), ["nueva", "otra", "c.txt"]);
    assert!(rig.notes.last().unwrap().contains("c.txt"));
}

#[test]
fn moving_stays_inside_the_share() {
    let mut rig = Rig::new();
    fs::create_dir_all(rig.rw.join("a/hija")).unwrap();
    fs::create_dir_all(rig.rw.join("b")).unwrap();
    fs::write(rig.rw.join("x.txt"), "x").unwrap();
    rig.open("rw", "");
    rig.choose(&["a", "x.txt"]);
    rig.ex.ask_move();
    rig.settle();
    let folders = |ex: &Explorer| match &ex.dialog {
        Some(Dialog::MoveTo { folders, .. }) => folders.value.clone().unwrap(),
        other => panic!("{other:?}"),
    };
    assert_eq!(folders(&rig.ex), ["a", "b"]);
    // Here already, or into itself: no.
    for to in ["", "a", "a/hija"] {
        rig.ex.move_look(RelPath::parse(to).unwrap());
        rig.settle();
        assert!(rig.ex.dialog_problem(&rig.t).is_some(), "{to}");
    }
    rig.ex.move_look(RelPath::parse("b").unwrap());
    rig.settle();
    assert!(folders(&rig.ex).is_empty());
    rig.yes();
    assert_eq!(rig.names(), ["b"]);
    assert!(rig.rw.join("b/a/hija").is_dir() && rig.rw.join("b/x.txt").is_file());
}

#[test]
fn the_trash_gives_back_and_never_replaces() {
    let mut rig = Rig::new();
    let file = rig.rw.join("nota.txt");
    fs::write(&file, "vieja").unwrap();
    fs::write(rig.rw.join("otra.txt"), "x").unwrap();
    rig.open("rw", "");
    assert_eq!(rig.ex.trash_count(), Some(0));
    rig.choose(&["nota.txt"]);
    rig.ex.ask_delete();
    // Nothing happens before the answer.
    assert!(file.exists());
    rig.yes();
    assert!(!file.exists());
    assert_eq!(rig.ex.trash_count(), Some(1));

    fs::write(&file, "nueva").unwrap();
    fs::write(rig.rw.join("nota (restaurado).txt"), "tampoco").unwrap();
    rig.ex.go(Place::Trash(Rig::at("rw")));
    rig.settle();
    let item = rig.trashed().remove(0);
    rig.ex.restore(item.clone());
    // Twice is once.
    rig.ex.restore(item.clone());
    assert_eq!(rig.ex.works.len(), 1);
    rig.settle();
    let to = |ex: &Explorer| match &ex.dialog {
        Some(Dialog::RestoreAs(r)) => r.to.to_string(),
        other => panic!("{other:?}"),
    };
    assert_eq!(to(&rig.ex), "nota (restaurado).txt");
    // That name is taken too: another one is offered.
    rig.yes();
    assert_eq!(to(&rig.ex), "nota (restaurado 2).txt");
    rig.yes();
    assert!(rig.ex.dialog.is_none() && rig.ex.problem.is_none());
    let read = |name: &str| fs::read_to_string(rig.rw.join(name)).unwrap();
    assert_eq!(read("nota.txt"), "nueva");
    assert_eq!(read("nota (restaurado).txt"), "tampoco");
    assert_eq!(read("nota (restaurado 2).txt"), "vieja");
    assert_eq!(rig.ex.showing(), Showing::Empty);
}

#[test]
fn deleting_for_good_is_asked_first() {
    let mut rig = Rig::new();
    for n in ["a", "b", "c"] {
        fs::write(rig.rw.join(n), n).unwrap();
    }
    rig.open("rw", "");
    rig.choose(&["a", "b", "c"]);
    rig.ex.ask_delete();
    rig.yes();
    rig.ex.go(Place::Trash(Rig::at("rw")));
    rig.settle();
    let items = rig.trashed();
    assert_eq!(items.len(), 3);
    rig.ex.ask_purge(Some(items[0].clone()));
    rig.settle();
    assert_eq!(rig.trashed().len(), 3);
    rig.yes();
    assert_eq!(rig.trashed().len(), 2);
    rig.ex.ask_purge(None);
    rig.yes();
    assert_eq!(rig.ex.showing(), Showing::Empty);
    // Nothing to empty: no question.
    rig.ex.ask_purge(None);
    assert!(rig.ex.dialog.is_none());
}

#[test]
fn a_read_only_share_offers_no_change_and_the_device_refuses_it() {
    let mut rig = Rig::new();
    fs::write(rig.ro.join("foto.jpg"), "x").unwrap();
    rig.open("ro", "");
    rig.choose(&["foto.jpg"]);
    let can = rig.ex.actions();
    for no in [
        can.upload,
        can.new_folder,
        can.rename,
        can.move_to,
        can.delete,
    ] {
        assert_eq!(no, Some(Why::ReadOnly));
    }
    assert_eq!(can.download, None);
    rig.ex.ask_new_folder();
    rig.ex.ask_rename();
    rig.ex.ask_delete();
    rig.ex.ask_move();
    assert!(rig.ex.dialog.is_none());
    let file = rig.local.join("subir.txt");
    fs::write(&file, "x").unwrap();
    rig.ex.drop_files(&rig.t, vec![file]);
    assert!(rig.ex.problem.take().is_some());
    assert!(rig.ex.queue.items().is_empty());

    // The window's list is old: it was read-write a moment ago. The device
    // says no, and the list is read again.
    rig.open("rw", "");
    rig.shares
        .set(vec![share("rw", "Proyectos", &rig.rw, true)]);
    rig.ex.ask_new_folder();
    if let Some(Dialog::NewFolder { name, .. }) = &mut rig.ex.dialog {
        *name = "n".into();
    }
    rig.yes();
    assert!(!rig.rw.join("n").exists());
    rig.until("the new mode", |ex| ex.is_read_only(&Rig::at("rw")));
    assert_eq!(rig.ex.actions().new_folder, Some(Why::ReadOnly));
}

#[test]
fn an_offline_or_unwilling_device_says_so_and_comes_back() {
    let mut rig = Rig::new();
    rig.open("rw", "");
    rig.net.peers[0].online = false;
    rig.tick();
    assert_eq!(rig.ex.actions().upload, Some(Why::Offline));
    // What was loaded is still readable.
    assert_eq!(rig.ex.showing(), Showing::Empty);

    // Not in the device's list: the connection is closed at once.
    rig.net.peers[0].online = true;
    let me = rig.callers.clone();
    me.set(BTreeMap::new());
    rig.tick();
    rig.ex.go(Place::Folder {
        at: Rig::at("rw"),
        path: RelPath::root(),
    });
    rig.settle();
    assert_eq!(
        rig.ex.showing(),
        Showing::Failed(ClientError::Network(NetworkError::NotAccepted))
    );
    rig.callers.set(BTreeMap::from([(
        ME,
        Caller {
            device_id: DeviceId(2),
            name: "Laptop".into(),
        },
    )]));
    rig.ex.refresh();
    rig.settle();
    assert_eq!(rig.ex.showing(), Showing::Empty);

    // Off, and then on again: the screen loads by itself.
    let addr = rig.net.peers[0].addr;
    rig.net.peers[0].addr = "127.0.0.1:9".parse().unwrap();
    rig.net.peers[0].online = false;
    rig.settle();
    assert_eq!(rig.ex.showing(), Showing::Offline);
    rig.net.peers[0].addr = addr;
    rig.net.peers[0].online = true;
    rig.settle();
    assert_eq!(rig.ex.showing(), Showing::Empty);

    // Gone from the network.
    let peers = std::mem::take(&mut rig.net.peers);
    rig.tick();
    assert_eq!(rig.ex.showing(), Showing::NoDevices);
    assert_eq!(rig.ex.place(), &Place::Nowhere);
    rig.net.peers = peers;
    rig.tick();
    // This device's own address is not known: nothing connects.
    let t = Texts::new(Lang::Es);
    rig.ex.tick(&t, None, true, 0);
    assert_eq!(rig.ex.showing(), Showing::NoNetwork);
    rig.ex.go(Place::Folder {
        at: Rig::at("rw"),
        path: RelPath::root(),
    });
    assert!(!rig.ex.listing.is_busy() && rig.ex.shares.is_empty());
}

#[test]
fn an_existing_file_is_replaced_only_after_the_answer() {
    let mut rig = Rig::new();
    let there = rig.rw.join("informe.txt");
    fs::write(&there, "el de antes").unwrap();
    let mine = rig.local.join("informe.txt");
    fs::write(&mine, "el nuevo").unwrap();
    rig.open("rw", "");
    rig.ex.drop_files(&rig.t, vec![mine.clone()]);
    rig.until("the question", |ex| ex.queue.question().is_some());
    assert_eq!(fs::read_to_string(&there).unwrap(), "el de antes");
    // Put aside, asked again from the row, and skipped.
    rig.ex.conflict_later();
    rig.tick();
    assert!(rig.ex.queue.question().is_none());
    let id = rig.ex.queue.items()[0].view.id;
    rig.ex.queue.act(id, Act::Answer);
    rig.until("the question again", |ex| ex.queue.question().is_some());
    rig.ex.answer_conflict(Choice::Skip, false);
    let done = |n: usize| {
        move |ex: &Explorer| {
            ex.queue.items().len() == n
                && ex
                    .queue
                    .items()
                    .iter()
                    .all(|i| i.view.state == TransferState::Done)
        }
    };
    rig.until("the skipped one", done(1));
    assert_eq!(fs::read_to_string(&there).unwrap(), "el de antes");

    rig.ex.drop_files(&rig.t, vec![mine.clone()]);
    rig.until("the question", |ex| ex.queue.question().is_some());
    rig.ex.answer_conflict(Choice::KeepBoth, false);
    rig.until("both", done(2));
    assert_eq!(fs::read_to_string(&there).unwrap(), "el de antes");
    // The folder on the screen shows what arrived, by itself.
    rig.until("the new file in the list", |ex| {
        ex.listing.value.as_ref().is_some_and(|l| l.len() == 2)
    });

    rig.ex.drop_files(&rig.t, vec![mine]);
    rig.until("the question", |ex| ex.queue.question().is_some());
    rig.ex.answer_conflict(Choice::Replace, false);
    rig.until("the replaced one", done(3));
    assert_eq!(fs::read_to_string(&there).unwrap(), "el nuevo");
    // As the question said: it is not in the trash.
    rig.ex.refresh();
    rig.settle();
    assert_eq!(rig.ex.trash_count(), Some(0));
}

#[test]
fn a_folder_is_downloaded_and_the_same_answer_goes_to_the_others() {
    let mut rig = Rig::new();
    fs::create_dir_all(rig.rw.join("disco/caras")).unwrap();
    fs::write(rig.rw.join("disco/caras/a.txt"), "a").unwrap();
    fs::write(rig.rw.join("1.txt"), "uno").unwrap();
    fs::write(rig.rw.join("2.txt"), "dos").unwrap();
    fs::write(rig.local.join("1.txt"), "mío 1").unwrap();
    fs::write(rig.local.join("2.txt"), "mío 2").unwrap();
    rig.open("rw", "");
    rig.choose(&["disco", "1.txt", "2.txt"]);
    let chosen = rig.ex.chosen().unwrap();
    let into = rig.local.clone();
    rig.ex.download_to(&rig.t, &chosen, &into);
    assert_eq!(rig.ex.problem, None);
    rig.until("both questions", |ex| {
        ex.queue.question().is_some_and(|q| q.others.len() == 1)
    });
    rig.ex.answer_conflict(Choice::KeepBoth, true);
    rig.until("all three", |ex| {
        ex.queue
            .items()
            .iter()
            .all(|i| i.view.state == TransferState::Done)
    });
    let read = |name: &str| fs::read_to_string(rig.local.join(name)).unwrap();
    assert_eq!(read("disco/caras/a.txt"), "a");
    assert_eq!(read("1.txt"), "mío 1");
    assert_eq!(read("2.txt"), "mío 2");
    assert_eq!(fs::read_dir(&rig.local).unwrap().count(), 5);
    rig.ex.queue.remove_finished();
    rig.tick();
    assert!(rig.ex.queue.items().is_empty());
}

#[test]
fn quitting_in_the_middle_of_a_download_leaves_no_partial() {
    let mut rig = Rig::new();
    let big = fs::File::create(rig.rw.join("grande.bin")).unwrap();
    big.set_len(3 << 30).unwrap();
    rig.open("rw", "");
    rig.choose(&["grande.bin"]);
    let chosen = rig.ex.chosen().unwrap();
    let into = rig.local.clone();
    rig.ex.download_to(&rig.t, &chosen, &into);
    rig.until("some bytes", |ex| {
        ex.queue.items().iter().any(|i| i.view.done > 0)
    });
    assert_eq!(fs::read_dir(&rig.local).unwrap().count(), 1);
    let began = Instant::now();
    let ended = rig.ex.queue.stop().unwrap();
    // The window does not wait for it.
    assert!(began.elapsed() < Duration::from_millis(500));
    ended.recv_timeout(PATIENCE).unwrap();
    assert_eq!(fs::read_dir(&rig.local).unwrap().count(), 0);
}

#[test]
fn closing_forgets_everything() {
    let mut rig = Rig::new();
    rig.open("rw", "");
    rig.ex.ask_new_folder();
    rig.ex.close();
    assert_eq!(rig.ex.showing(), Showing::NoNetwork);
    assert!(rig.ex.dialog.is_none() && rig.ex.queue.items().is_empty());
    let Rig { dir, server, .. } = rig;
    drop(server);
    drop(dir);
}
