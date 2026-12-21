//! The transfer queue against the real server, through a proxy that cuts,
//! holds or corrupts the stream at an exact byte, and against hostile
//! servers.

mod common;

use std::fs;
use std::net::SocketAddrV4;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::rig::{client_options, hostile, tree, wait_until, Act, Answer, Dir, Proxy, Rig};
use common::{bytes, loopback_aliases_work};
use nexus_core::files::{Entry, EntryKind, ErrorCode, Reply, Request, Response};
use nexus_files::client::{LocalError, NetworkError, ProtocolError};
use nexus_files::fsops::sha256_of;
use nexus_files::transfer::{
    AddError, Conflict, Download, FailCode, ManagerOptions, Rules, TransferEvent, TransferId,
    TransferManager, TransferState, TransferView, Upload,
};

const SIZE: usize = 3_000_000;
const HALF: u64 = SIZE as u64 / 2;
/// Requests, answers and greetings of one transfer, generously.
const TALK: u64 = 20_000;

type Events = Arc<Mutex<Vec<TransferEvent>>>;

fn manager() -> (TransferManager, Events) {
    let events = Events::default();
    let sink = events.clone();
    let options = ManagerOptions {
        client: client_options(),
        rules: Rules {
            first_retry: Duration::from_millis(10),
            longest_retry: Duration::from_millis(100),
            ..Rules::default()
        },
    };
    let notify = Arc::new(move |e| sink.lock().unwrap().push(e));
    (TransferManager::start(options, notify).unwrap(), events)
}

fn download(device: SocketAddrV4, path: &str, into: &Path) -> Download {
    Download {
        device,
        share: "rw".into(),
        path: path.into(),
        kind: EntryKind::File,
        into: into.into(),
        conflict: Conflict::Ask,
    }
}

fn upload(device: SocketAddrV4, local: PathBuf) -> Upload {
    Upload {
        device,
        share: "rw".into(),
        into: String::new(),
        local,
        conflict: Conflict::Ask,
    }
}

fn wait(m: &TransferManager, id: TransferId) -> TransferView {
    wait_until("the end of a transfer", || {
        m.get(id).unwrap().state.is_finished()
    });
    m.get(id).unwrap()
}

fn wait_done(m: &TransferManager, id: TransferId) -> TransferView {
    let view = wait(m, id);
    assert_eq!(view.state, TransferState::Done, "{view:?}");
    view
}

fn sha(path: &Path) -> String {
    sha256_of(fs::File::open(path).unwrap()).unwrap().1
}

/// Writes a file whose modified time surely differs from `old`'s.
fn rewrite(path: &Path, data: &[u8]) {
    let before = fs::metadata(path).unwrap().modified().unwrap();
    fs::write(path, data).unwrap();
    let file = fs::File::options().write(true).open(path).unwrap();
    file.set_modified(before + Duration::from_secs(60)).unwrap();
}

fn saw(events: &Events, state: impl Fn(TransferState) -> bool) -> bool {
    events
        .lock()
        .unwrap()
        .iter()
        .any(|e| matches!(e, TransferEvent::Changed(v) if state(v.state)))
}

macro_rules! rig {
    () => {{
        if !loopback_aliases_work() {
            eprintln!("SKIPPED: this machine cannot bind 127.0.0.2");
            return;
        }
        Rig::new()
    }};
}

// ---------------------------------------------------------------- resume

#[test]
fn a_download_cut_halfway_goes_on_from_there() {
    let rig = rig!();
    fs::write(rig.rw.join("big.bin"), bytes(SIZE, 1)).unwrap();
    let proxy = Proxy::new(rig.addr());
    proxy.at(Dir::Down, HALF, Act::Cut);
    let (m, events) = manager();
    let id = m
        .download(download(proxy.addr(), "big.bin", &rig.local))
        .unwrap();
    let view = wait_done(&m, id);
    assert_eq!((view.done, view.total), (SIZE as u64, Some(SIZE as u64)));
    assert_eq!(
        sha(&rig.local.join("big.bin")),
        sha(&rig.rw.join("big.bin"))
    );
    assert_eq!(tree(&rig.local), ["big.bin"]);
    assert_eq!(proxy.connections(), 2);
    // Everything once. (What was on its way when it was cut comes twice.)
    let (_, down) = proxy.bytes();
    assert!(down < SIZE as u64 + 300_000, "{down}");
    let retrying = |s| matches!(s, TransferState::Retrying(FailCode::Network(_)));
    assert!(saw(&events, retrying));
    assert!(saw(&events, |s| s == TransferState::Verifying));
}

#[test]
fn an_upload_cut_halfway_goes_on_from_there() {
    let rig = rig!();
    let local = rig.local.join("big.bin");
    fs::write(&local, bytes(SIZE, 2)).unwrap();
    let proxy = Proxy::new(rig.addr());
    proxy.at(Dir::Up, HALF, Act::Cut);
    let (m, _) = manager();
    let id = m.upload(upload(proxy.addr(), local.clone())).unwrap();
    wait_done(&m, id);
    assert_eq!(sha(&rig.rw.join("big.bin")), sha(&local));
    assert_eq!(tree(&rig.rw), ["big.bin"]);
    let (up, _) = proxy.bytes();
    assert!(up < SIZE as u64 + 300_000, "{up}");
}

#[test]
fn pause_and_resume_keep_what_is_there() {
    let rig = rig!();
    fs::write(rig.rw.join("big.bin"), bytes(SIZE, 3)).unwrap();
    let local = rig.local.join("up.bin");
    fs::write(&local, bytes(SIZE, 4)).unwrap();
    let (m, _) = manager();

    let proxy = Proxy::new(rig.addr());
    proxy.at(Dir::Down, HALF, Act::Hold);
    let into = rig.local.join("in");
    let id = m
        .download(download(proxy.addr(), "big.bin", &into))
        .unwrap();
    proxy.wait_held();
    wait_until("what came to be written", || {
        m.get(id).unwrap().done > HALF - TALK
    });
    m.pause(id);
    assert_eq!(m.get(id).unwrap().state, TransferState::Paused);
    proxy.release();
    m.resume(id);
    wait_done(&m, id);
    assert_eq!(sha(&into.join("big.bin")), sha(&rig.rw.join("big.bin")));
    assert!(proxy.bytes().1 < SIZE as u64 + 300_000);

    let proxy = Proxy::new(rig.addr());
    proxy.at(Dir::Up, HALF, Act::Hold);
    let id = m.upload(upload(proxy.addr(), local.clone())).unwrap();
    proxy.wait_held();
    m.pause(id);
    proxy.release();
    m.resume(id);
    wait_done(&m, id);
    assert_eq!(sha(&rig.rw.join("up.bin")), sha(&local));
    // What the sockets held when it was paused may be sent twice.
    assert!(proxy.bytes().0 < SIZE as u64 + HALF);
}

#[test]
fn a_device_that_is_away_is_waited_for() {
    let rig = rig!();
    fs::write(rig.rw.join("a.txt"), "a").unwrap();
    let proxy = Proxy::new(rig.addr());
    proxy.set_down(true);
    let (m, _) = manager();
    let id = m
        .download(download(proxy.addr(), "a.txt", &rig.local))
        .unwrap();
    wait_until("a few tries", || proxy.connections() > 3);
    let state = m.get(id).unwrap().state;
    assert!(state.is_active(), "{state:?}");
    proxy.set_down(false);
    wait_done(&m, id);
}

/// The server put the file in place, but its answer was lost: the next
/// try must see that, not find "a file that already exists".
#[test]
fn a_lost_answer_to_the_end_of_an_upload() {
    let rig = rig!();
    let local = rig.local.join("up.bin");
    fs::write(&local, bytes(SIZE, 5)).unwrap();
    let proxy = Proxy::new(rig.addr());
    proxy.at(Dir::Up, HALF, Act::Hold);
    let (m, _) = manager();
    let id = m.upload(upload(proxy.addr(), local.clone())).unwrap();
    proxy.wait_held();
    // Still to come: the answer to the bytes, `ready`, and the last one.
    let frame = |reply| 4 + serde_json::to_vec(&Response::Ok(reply)).unwrap().len() as u64;
    let before_last = frame(Reply::Written {
        size: SIZE as u64,
        finished: false,
        sha256: None,
    }) + frame(Reply::Ready {
        offset: SIZE as u64,
    });
    proxy.at(Dir::Down, proxy.bytes().1 + before_last + 1, Act::Cut);
    proxy.release();
    wait_done(&m, id);
    assert_eq!(sha(&rig.rw.join("up.bin")), sha(&local));
    assert_eq!(tree(&rig.rw), ["up.bin"]);
    assert!(proxy.bytes().0 < SIZE as u64 + TALK);
    assert_eq!(proxy.connections(), 2);
}

// ---------------------------------------------------------------- changes

#[test]
fn a_remote_file_that_changes_starts_again() {
    let rig = rig!();
    let remote = rig.rw.join("big.bin");
    fs::write(&remote, bytes(SIZE, 6)).unwrap();
    let (m, _) = manager();
    let proxy = Proxy::new(rig.addr());
    proxy.at(Dir::Down, HALF, Act::Hold);
    let id = m
        .download(download(proxy.addr(), "big.bin", &rig.local))
        .unwrap();
    proxy.wait_held();
    // Same size, other bytes: only the time tells.
    rewrite(&remote, &bytes(SIZE, 7));
    proxy.cut_all();
    wait_done(&m, id);
    assert_eq!(sha(&rig.local.join("big.bin")), sha(&remote));
    assert!(proxy.bytes().1 > SIZE as u64 + HALF / 2);
    assert_eq!(tree(&rig.local), ["big.bin"]);

    // Shorter than what we already have, while paused.
    let proxy = Proxy::new(rig.addr());
    proxy.at(Dir::Down, HALF, Act::Hold);
    let into = rig.local.join("2");
    let id = m
        .download(download(proxy.addr(), "big.bin", &into))
        .unwrap();
    proxy.wait_held();
    m.pause(id);
    proxy.release();
    rewrite(&remote, b"short now");
    m.resume(id);
    let view = wait_done(&m, id);
    assert_eq!(view.total, Some(9));
    assert_eq!(fs::read(into.join("big.bin")).unwrap(), b"short now");
}

#[test]
fn a_remote_file_that_changes_without_a_cut_starts_again() {
    let rig = rig!();
    let remote = rig.rw.join("big.bin");
    fs::write(&remote, bytes(SIZE, 8)).unwrap();
    let proxy = Proxy::new(rig.addr());
    proxy.at(Dir::Down, HALF, Act::Hold);
    let (m, _) = manager();
    let id = m
        .download(download(proxy.addr(), "big.bin", &rig.local))
        .unwrap();
    proxy.wait_held();
    rewrite(&remote, &bytes(SIZE, 9));
    proxy.release();
    wait_done(&m, id);
    assert_eq!(sha(&rig.local.join("big.bin")), sha(&remote));
}

#[test]
fn a_local_file_that_changes_starts_the_upload_again() {
    let rig = rig!();
    let local = rig.local.join("up.bin");
    let (m, _) = manager();
    for (seed, cut) in [(10, false), (20, true)] {
        fs::write(&local, bytes(SIZE, seed)).unwrap();
        let proxy = Proxy::new(rig.addr());
        proxy.at(Dir::Up, HALF, Act::Hold);
        let mut request = upload(proxy.addr(), local.clone());
        request.conflict = Conflict::Replace;
        let id = m.upload(request).unwrap();
        proxy.wait_held();
        rewrite(&local, &bytes(SIZE, seed + 1));
        if cut {
            proxy.cut_all();
        } else {
            proxy.release();
        }
        wait_done(&m, id);
        assert_eq!(sha(&rig.rw.join("up.bin")), sha(&local));
        assert_eq!(tree(&rig.rw), ["up.bin"]);
    }
}

// ---------------------------------------------------------------- hashes

#[test]
fn a_damaged_download_is_dropped_and_reported() {
    let rig = rig!();
    fs::write(rig.rw.join("big.bin"), bytes(SIZE, 30)).unwrap();
    let proxy = Proxy::new(rig.addr());
    proxy.at(Dir::Down, HALF, Act::Corrupt);
    let (m, _) = manager();
    let id = m
        .download(download(proxy.addr(), "big.bin", &rig.local))
        .unwrap();
    let state = wait(&m, id).state;
    assert_eq!(state, TransferState::Failed(FailCode::HashMismatch));
    assert!(tree(&rig.local).is_empty());
    m.retry(id);
    wait_done(&m, id);
    assert_eq!(
        sha(&rig.local.join("big.bin")),
        sha(&rig.rw.join("big.bin"))
    );
}

#[test]
fn a_partial_of_another_version_on_the_server_costs_one_restart() {
    let rig = rig!();
    let local = rig.local.join("up.bin");
    fs::write(&local, bytes(SIZE, 31)).unwrap();
    fs::write(rig.rw.join(".up.bin.nexus-part"), bytes(SIZE / 2, 99)).unwrap();
    let proxy = Proxy::new(rig.addr());
    let (m, _) = manager();
    let id = m.upload(upload(proxy.addr(), local.clone())).unwrap();
    wait_done(&m, id);
    assert_eq!(sha(&rig.rw.join("up.bin")), sha(&local));
    assert_eq!(tree(&rig.rw), ["up.bin"]);
    // Half, then all of it.
    let (up, _) = proxy.bytes();
    assert!(up > SIZE as u64 + HALF && up < SIZE as u64 + HALF + TALK);
}

#[test]
fn an_upload_damaged_twice_fails() {
    let rig = rig!();
    let local = rig.local.join("up.bin");
    fs::write(&local, bytes(SIZE, 32)).unwrap();
    let proxy = Proxy::new(rig.addr());
    proxy.at(Dir::Up, HALF, Act::Corrupt);
    proxy.at(Dir::Up, SIZE as u64 + HALF, Act::Corrupt);
    let (m, _) = manager();
    let id = m.upload(upload(proxy.addr(), local)).unwrap();
    let state = wait(&m, id).state;
    assert_eq!(state, TransferState::Failed(FailCode::HashMismatch));
    assert!(tree(&rig.rw).is_empty());
}

// ---------------------------------------------------------------- folders

fn make_tree(root: &Path) -> Vec<String> {
    for dir in ["fotos/2026/enero", "fotos/vacía", "fotos/v1.0"] {
        fs::create_dir_all(root.join(dir)).unwrap();
    }
    for (i, file) in ["a.jpg", "2026/ñandú.jpg", "2026/enero/b.jpg", "v1.0/empty"]
        .iter()
        .enumerate()
    {
        let data = bytes(i.saturating_sub(3) * 100_000 + (3 - i) * 7000, i as u32);
        fs::write(root.join("fotos").join(file), data).unwrap();
    }
    tree(root)
}

fn assert_same_files(a: &Path, b: &Path) {
    assert_eq!(tree(a), tree(b));
    for name in tree(a).iter().filter(|n| !n.ends_with('/')) {
        assert_eq!(sha(&a.join(name)), sha(&b.join(name)), "{name}");
    }
}

#[test]
fn folders_go_down_and_up() {
    let rig = rig!();
    let names = make_tree(&rig.rw);
    assert_eq!(names.len(), 9);
    let (m, _) = manager();
    let mut request = download(rig.addr(), "fotos", &rig.local);
    request.kind = EntryKind::Dir;
    let id = m.download(request.clone()).unwrap();
    let view = wait_done(&m, id);
    assert_eq!(view.files.unwrap().done, 4);
    assert_eq!(view.done, view.total.unwrap());
    assert_eq!(m.children(id).len(), 4);
    assert_eq!(m.snapshot().len(), 1);
    assert_same_files(&rig.rw, &rig.local);

    // And back, into a folder of the share.
    fs::create_dir(rig.rw.join("back")).unwrap();
    let mut back = upload(rig.addr(), rig.local.join("fotos"));
    back.into = "back".into();
    let id = m.upload(back).unwrap();
    let view = wait_done(&m, id);
    assert_eq!((view.kind, view.left_out), (EntryKind::Dir, 0));
    assert_same_files(&rig.local, &rig.rw.join("back"));

    // Again: every file is there already, one answer for all.
    let id = m.download(request.clone()).unwrap();
    let view = wait(&m, id);
    assert_eq!(view.state, TransferState::Failed(FailCode::AlreadyExists));
    assert_eq!(view.files.unwrap().failed, 4);
    m.resolve(id, Conflict::Skip);
    assert_eq!(wait_done(&m, id).files.unwrap().skipped, 4);

    // Keep both: a whole new folder.
    request.conflict = Conflict::KeepBoth;
    let id = m.download(request).unwrap();
    wait_done(&m, id);
    assert!(rig.local.join("fotos (2)/2026/enero/b.jpg").is_file());

    // The whole share, into a folder with its id.
    let mut all = download(rig.addr(), "", &rig.local.join("all"));
    all.kind = EntryKind::Dir;
    let id = m.download(all).unwrap();
    wait_done(&m, id);
    assert_same_files(&rig.rw, &rig.local.join("all/rw"));
    assert!(m.remove(id));
    assert!(m.get(id).is_none());
}

#[test]
fn a_folder_survives_a_cut_during_its_files() {
    let rig = rig!();
    fs::create_dir(rig.rw.join("d")).unwrap();
    for i in 0..5 {
        fs::write(rig.rw.join(format!("d/{i}")), bytes(400_000, i)).unwrap();
    }
    let proxy = Proxy::new(rig.addr());
    for at in [100_000, 700_000, 1_500_000] {
        proxy.at(Dir::Down, at, Act::Cut);
    }
    let (m, _) = manager();
    let mut request = download(proxy.addr(), "d", &rig.local);
    request.kind = EntryKind::Dir;
    let id = m.download(request).unwrap();
    wait_done(&m, id);
    assert_same_files(&rig.rw, &rig.local);
}

#[cfg(windows)]
#[test]
fn links_in_an_uploaded_folder_are_left_out() {
    let rig = rig!();
    let folder = rig.local.join("d");
    let secret = rig.local.join("secret");
    fs::create_dir_all(&folder).unwrap();
    fs::create_dir_all(&secret).unwrap();
    fs::write(secret.join("s.txt"), "s").unwrap();
    fs::write(folder.join("a.txt"), "a").unwrap();
    let made = std::process::Command::new("cmd")
        .args(["/C", "mklink", "/J"])
        .arg(folder.join("link"))
        .arg(&secret)
        .output()
        .unwrap();
    assert!(made.status.success());
    let (m, _) = manager();
    let id = m.upload(upload(rig.addr(), folder)).unwrap();
    assert_eq!(wait_done(&m, id).left_out, 1);
    assert_eq!(tree(&rig.rw), ["d/", "d/a.txt"]);
}

// ---------------------------------------------------------------- refusals

#[test]
fn a_read_only_share_refuses_uploads() {
    let rig = rig!();
    fs::write(rig.ro.join("there.txt"), "old").unwrap();
    fs::write(rig.local.join("there.txt"), "new").unwrap();
    fs::write(rig.local.join("new.txt"), "new").unwrap();
    fs::create_dir(rig.local.join("folder")).unwrap();
    let (m, _) = manager();
    for name in ["there.txt", "new.txt", "folder"] {
        let mut request = upload(rig.addr(), rig.local.join(name));
        request.share = "ro".into();
        let id = m.upload(request).unwrap();
        assert_eq!(
            wait(&m, id).state,
            TransferState::Failed(FailCode::Server(ErrorCode::ReadOnly)),
            "{name}"
        );
    }
    assert_eq!(tree(&rig.ro), ["there.txt"]);
}

#[test]
fn what_is_missing_or_cannot_be_named_says_so() {
    let rig = rig!();
    let (m, _) = manager();
    let id = m
        .download(download(rig.addr(), "no.txt", &rig.local))
        .unwrap();
    let missing = FailCode::Server(ErrorCode::NotFound);
    assert_eq!(wait(&m, id).state, TransferState::Failed(missing));
    let id = m
        .upload(upload(rig.addr(), rig.local.join("no.txt")))
        .unwrap();
    let missing = FailCode::Local(LocalError::NotFound);
    assert_eq!(wait(&m, id).state, TransferState::Failed(missing));
    assert!(tree(&rig.local).is_empty());

    for path in ["../x", "C:/x", "a/../b"] {
        let result = m.download(download(rig.addr(), path, &rig.local));
        assert!(matches!(result, Err(AddError::InvalidPath(_))), "{path}");
    }
    let result = m.download(download(rig.addr(), "", &rig.local));
    assert_eq!(result, Err(AddError::NoName));
    let result = m.upload(upload(rig.addr(), "/".into()));
    assert_eq!(result, Err(AddError::NoName));
}

// ---------------------------------------------------------------- conflicts

#[test]
fn an_existing_local_file_is_never_replaced_unasked() {
    let rig = rig!();
    fs::write(rig.rw.join("a.txt"), "remote").unwrap();
    let local = rig.local.join("a.txt");
    fs::write(&local, "mine").unwrap();
    let (m, _) = manager();
    let start = |conflict| {
        let mut request = download(rig.addr(), "a.txt", &rig.local);
        request.conflict = conflict;
        m.download(request).unwrap()
    };
    let asked = start(Conflict::Ask);
    let exists = TransferState::Failed(FailCode::AlreadyExists);
    assert_eq!(wait(&m, asked).state, exists);
    assert!(wait_done(&m, start(Conflict::Skip)).skipped);
    assert_eq!(fs::read(&local).unwrap(), b"mine");
    assert_eq!(tree(&rig.local), ["a.txt"]);

    wait_done(&m, start(Conflict::KeepBoth));
    m.resolve(asked, Conflict::KeepBoth);
    wait_done(&m, asked);
    assert_eq!(tree(&rig.local), ["a (2).txt", "a (3).txt", "a.txt"]);
    assert_eq!(fs::read(rig.local.join("a (3).txt")).unwrap(), b"remote");
    assert_eq!(fs::read(&local).unwrap(), b"mine");

    wait_done(&m, start(Conflict::Replace));
    assert_eq!(fs::read(&local).unwrap(), b"remote");
}

#[test]
fn a_local_file_that_appears_during_the_download_stays() {
    let rig = rig!();
    fs::write(rig.rw.join("big.bin"), bytes(SIZE, 40)).unwrap();
    let local = rig.local.join("big.bin");
    let (m, _) = manager();
    for conflict in [Conflict::Ask, Conflict::Skip, Conflict::KeepBoth] {
        let _ = fs::remove_file(&local);
        let proxy = Proxy::new(rig.addr());
        proxy.at(Dir::Down, HALF, Act::Hold);
        let mut request = download(proxy.addr(), "big.bin", &rig.local);
        request.conflict = conflict;
        let id = m.download(request).unwrap();
        proxy.wait_held();
        fs::write(&local, "mine").unwrap();
        proxy.release();
        let view = wait(&m, id);
        assert_eq!(fs::read(&local).unwrap(), b"mine");
        match conflict {
            Conflict::Ask => {
                let exists = TransferState::Failed(FailCode::AlreadyExists);
                assert_eq!(view.state, exists);
                // The bytes are kept for the answer: nothing comes twice.
                let before = proxy.bytes().1;
                m.resolve(id, Conflict::Replace);
                wait_done(&m, id);
                assert!(proxy.bytes().1 < before + TALK);
                assert_eq!(sha(&local), sha(&rig.rw.join("big.bin")));
            }
            Conflict::Skip => assert!(view.skipped),
            _ => assert_eq!(
                sha(&rig.local.join("big (2).bin")),
                sha(&rig.rw.join("big.bin"))
            ),
        }
    }
    assert_eq!(tree(&rig.local), ["big (2).bin", "big.bin"]);
}

#[test]
fn an_existing_file_on_the_server_is_reported() {
    let rig = rig!();
    fs::write(rig.rw.join("a.txt"), "theirs").unwrap();
    let local = rig.local.join("a.txt");
    fs::write(&local, "mine").unwrap();
    let (m, _) = manager();
    let id = m.upload(upload(rig.addr(), local.clone())).unwrap();
    let exists = TransferState::Failed(FailCode::AlreadyExists);
    assert_eq!(wait(&m, id).state, exists);
    assert_eq!(fs::read(rig.rw.join("a.txt")).unwrap(), b"theirs");
    m.resolve(id, Conflict::KeepBoth);
    wait_done(&m, id);
    assert_eq!(fs::read(rig.rw.join("a (2).txt")).unwrap(), b"mine");
    let mut request = upload(rig.addr(), local);
    request.conflict = Conflict::Skip;
    let id = m.upload(request.clone()).unwrap();
    assert!(wait_done(&m, id).skipped);
    request.conflict = Conflict::Replace;
    let id = m.upload(request).unwrap();
    wait_done(&m, id);
    assert_eq!(fs::read(rig.rw.join("a.txt")).unwrap(), b"mine");
    assert_eq!(tree(&rig.rw), ["a (2).txt", "a.txt"]);
}

#[test]
fn a_file_that_appears_on_the_server_during_the_upload_stays() {
    let rig = rig!();
    let local = rig.local.join("up.bin");
    fs::write(&local, bytes(SIZE, 41)).unwrap();
    let target = rig.rw.join("up.bin");
    let (m, _) = manager();
    for conflict in [Conflict::Ask, Conflict::Skip, Conflict::KeepBoth] {
        let _ = fs::remove_file(&target);
        let proxy = Proxy::new(rig.addr());
        proxy.at(Dir::Up, HALF, Act::Hold);
        let mut request = upload(proxy.addr(), local.clone());
        request.conflict = conflict;
        let id = m.upload(request).unwrap();
        proxy.wait_held();
        fs::write(&target, "theirs").unwrap();
        proxy.release();
        let view = wait(&m, id);
        assert_eq!(fs::read(&target).unwrap(), b"theirs");
        match conflict {
            Conflict::Ask => {
                let exists = TransferState::Failed(FailCode::AlreadyExists);
                assert_eq!(view.state, exists);
                let before = proxy.bytes().0;
                m.resolve(id, Conflict::Replace);
                wait_done(&m, id);
                assert!(proxy.bytes().0 < before + TALK);
                assert_eq!(sha(&target), sha(&local));
            }
            Conflict::Skip => assert!(view.skipped),
            _ => assert_eq!(sha(&rig.rw.join("up (2).bin")), sha(&local)),
        }
    }
    assert_eq!(tree(&rig.rw), ["up (2).bin", "up.bin"]);
}

#[test]
fn the_same_file_twice_at_once() {
    let rig = rig!();
    fs::write(rig.rw.join("big.bin"), bytes(SIZE, 42)).unwrap();
    let proxy = Proxy::new(rig.addr());
    proxy.at(Dir::Down, HALF, Act::Hold);
    let (m, _) = manager();
    let mut request = download(proxy.addr(), "big.bin", &rig.local);
    let first = m.download(request.clone()).unwrap();
    proxy.wait_held();
    let second = m.download(request.clone()).unwrap();
    let exists = TransferState::Failed(FailCode::AlreadyExists);
    assert_eq!(wait(&m, second).state, exists);
    request.conflict = Conflict::KeepBoth;
    let third = m.download(request.clone()).unwrap();
    request.conflict = Conflict::Replace;
    let fourth = m.download(request).unwrap();
    proxy.release();
    for id in [first, third, fourth] {
        wait_done(&m, id);
    }
    assert_eq!(tree(&rig.local), ["big (2).bin", "big.bin"]);
    for name in tree(&rig.local) {
        assert_eq!(sha(&rig.local.join(name)), sha(&rig.rw.join("big.bin")));
    }
}

// ---------------------------------------------------------------- cancel

#[test]
fn cancel_leaves_nothing_behind() {
    let rig = rig!();
    fs::write(rig.rw.join("big.bin"), bytes(SIZE, 50)).unwrap();
    let up = rig.dir.path().join("up.bin");
    fs::write(&up, bytes(SIZE, 51)).unwrap();
    let (m, _) = manager();
    for paused in [false, true] {
        let proxy = Proxy::new(rig.addr());
        proxy.at(Dir::Down, HALF, Act::Hold);
        let down = m
            .download(download(proxy.addr(), "big.bin", &rig.local))
            .unwrap();
        proxy.wait_held();
        assert_eq!(tree(&rig.local), [".big.bin.nexus-part"]);
        if paused {
            m.pause(down);
        }
        m.cancel(down);
        assert_eq!(m.get(down).unwrap().state, TransferState::Cancelled);
        wait_until("the local partial to go", || tree(&rig.local).is_empty());

        let proxy = Proxy::new(rig.addr());
        proxy.at(Dir::Up, HALF, Act::Hold);
        let id = m.upload(upload(proxy.addr(), up.clone())).unwrap();
        proxy.wait_held();
        assert_eq!(tree(&rig.rw), [".up.bin.nexus-part", "big.bin"]);
        if paused {
            m.pause(id);
        }
        m.cancel(id);
        proxy.release();
        wait_until("the partial upload to go", || tree(&rig.rw) == ["big.bin"]);

        // Tried again after all.
        m.retry(id);
        wait_done(&m, id);
        assert_eq!(sha(&rig.rw.join("up.bin")), sha(&up));
        fs::remove_file(rig.rw.join("up.bin")).unwrap();
        m.remove_finished();
        assert!(m.snapshot().is_empty());
    }
}

#[test]
fn closing_the_queue_removes_local_partials_and_keeps_the_servers() {
    let rig = rig!();
    fs::write(rig.rw.join("big.bin"), bytes(SIZE, 52)).unwrap();
    let up = rig.dir.path().join("up.bin");
    fs::write(&up, bytes(SIZE, 53)).unwrap();
    let (m, _) = manager();
    let proxies = [Proxy::new(rig.addr()), Proxy::new(rig.addr())];
    proxies[0].at(Dir::Down, HALF, Act::Hold);
    proxies[1].at(Dir::Up, HALF, Act::Hold);
    m.download(download(proxies[0].addr(), "big.bin", &rig.local))
        .unwrap();
    m.upload(upload(proxies[1].addr(), up.clone())).unwrap();
    for proxy in &proxies {
        proxy.wait_held();
    }
    drop(m);
    assert!(tree(&rig.local).is_empty());
    for proxy in &proxies {
        proxy.release();
    }
    assert_eq!(tree(&rig.rw), [".up.bin.nexus-part", "big.bin"]);

    // The next queue goes on with the upload.
    let (m, _) = manager();
    let proxy = Proxy::new(rig.addr());
    let id = m.upload(upload(proxy.addr(), up.clone())).unwrap();
    wait_done(&m, id);
    assert_eq!(sha(&rig.rw.join("up.bin")), sha(&up));
    assert!(proxy.bytes().0 < SIZE as u64);
}

// ---------------------------------------------------------------- hostile

fn entry(name: &str, kind: EntryKind) -> Entry {
    Entry {
        name: name.into(),
        kind,
        size: 4,
        modified: Some(0),
        hidden: false,
    }
}

#[test]
fn hostile_names_never_leave_the_chosen_folder() {
    if !loopback_aliases_work() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let into = dir.path().join("a/b/into");
    let (m, _) = manager();
    for name in [
        "..",
        "..\\x",
        "../x",
        "..\\..\\x",
        "C:x",
        "C:\\x",
        "a/b",
        "a\\b",
        "\\\\host\\share\\x",
        "x:stream",
        "NUL",
        "x.",
        "",
    ] {
        for kind in [EntryKind::File, EntryKind::Dir] {
            // The bad name in the folder itself, then one level down.
            for deep in [false, true] {
                let addr = hostile(move |request| {
                    let Request::List { path, .. } = request else {
                        return vec![Answer::Close];
                    };
                    let entries = if deep && path == "d" {
                        vec![entry("sub", EntryKind::Dir)]
                    } else {
                        vec![entry(name, kind)]
                    };
                    vec![Answer::Frame(Response::Ok(Reply::Entries {
                        path: path.clone(),
                        total: 1,
                        start: 0,
                        entries,
                    }))]
                });
                let mut request = download(addr, "d", &into);
                request.kind = EntryKind::Dir;
                let id = m.download(request).unwrap();
                assert_eq!(
                    wait(&m, id).state,
                    TransferState::Failed(FailCode::Protocol(ProtocolError::BadName)),
                    "{name:?}"
                );
            }
        }
    }
    assert_eq!(
        tree(dir.path()),
        ["a/", "a/b/", "a/b/into/", "a/b/into/d/", "a/b/into/d/sub/"]
    );
}

#[test]
fn hostile_frames_lengths_and_hashes_fail() {
    if !loopback_aliases_work() {
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let (m, _) = manager();
    let data = |length, size| {
        Answer::Frame(Response::Ok(Reply::Data {
            offset: 0,
            length,
            size,
            modified: None,
        }))
    };
    let run = |addr| {
        let id = m.download(download(addr, "x", dir.path())).unwrap();
        let state = wait(&m, id).state;
        assert!(tree(dir.path()).iter().all(|n| n.ends_with(".nexus-part")));
        assert!(m.remove(id));
        state
    };
    // An answer of 4 GB.
    let bad_frame = TransferState::Failed(FailCode::Protocol(ProtocolError::BadFrame));
    let oversized = hostile(|_| vec![Answer::Raw(vec![0xff; 4])]);
    assert_eq!(run(oversized), bad_frame);
    // A length that does not fit the size.
    let wrong = hostile(move |_| vec![data(100, 10)]);
    let unexpected = TransferState::Failed(FailCode::Protocol(ProtocolError::Unexpected));
    assert_eq!(run(wrong), unexpected);
    // Announces more than it sends, every time: no endless tries.
    let short = hostile(move |request| match request {
        Request::Read { offset: 0, .. } => {
            vec![data(10, 10), Answer::Raw(b"1234".to_vec()), Answer::Close]
        }
        _ => vec![Answer::Close],
    });
    let closed = TransferState::Failed(FailCode::Network(NetworkError::Closed));
    assert_eq!(run(short), closed);
    // Sends more than it announced.
    let long = hostile(move |request| match request {
        Request::Read { .. } => vec![data(4, 4), Answer::Raw(vec![b'x'; 1000])],
        _ => vec![],
    });
    // The extra bytes are noticed before the next request (a new
    // connection, which this server leaves without a sensible answer) or
    // in its answer.
    let state = {
        let id = m.download(download(long, "x", dir.path())).unwrap();
        wait_until("the hash request or a refusal", || {
            let view = m.get(id).unwrap();
            view.state == TransferState::Verifying || view.state.is_finished()
        });
        let state = m.get(id).unwrap().state;
        m.cancel(id);
        state
    };
    assert!(state == TransferState::Verifying || state == bad_frame);
    wait_until("the partial to go", || tree(dir.path()).is_empty());
    // The right length, a hash of something else.
    let liar = hostile(move |request| {
        vec![match request {
            Request::Read { .. } => {
                return vec![data(4, 4), Answer::Raw(b"1234".to_vec())];
            }
            Request::Hash { .. } => Answer::Frame(Response::Ok(Reply::Hash {
                size: 4,
                sha256: "0".repeat(64),
            })),
            _ => {
                let mut entry = entry("x", EntryKind::File);
                entry.modified = None;
                Answer::Frame(Response::Ok(Reply::Entry { entry }))
            }
        }]
    });
    assert_eq!(run(liar), TransferState::Failed(FailCode::HashMismatch));
    wait_until("the partials to go", || tree(dir.path()).is_empty());
}
