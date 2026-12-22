//! The transfer queue as the window uses it: one [`TransferManager`] that
//! lives as long as the app, what each transfer looks like in the list,
//! the question when a target already exists, and the question before
//! quitting with transfers left.

use std::collections::{HashMap, HashSet};
use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver};
use std::sync::Arc;

use nexus_core::device::DeviceId;
use nexus_core::files::{EntryKind, RelPath};
use nexus_files::transfer::{
    AddError, Conflict, Direction, Download, FailCode, ManagerOptions, TransferId, TransferManager,
    TransferState, TransferView, Upload,
};

use super::devices::Network;
use super::worker::Host;
use super::{dates, names, texts};
use crate::i18n::Texts;
use crate::view::{bytes_text, relative_time};

/// The person's answer when a target exists. Replacing happens with this
/// answer only: everything is added with [`Conflict::Ask`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Choice {
    Replace,
    KeepBoth,
    Skip,
}

impl From<Choice> for Conflict {
    fn from(c: Choice) -> Self {
        match c {
            Choice::Replace => Conflict::Replace,
            Choice::KeepBoth => Conflict::KeepBoth,
            Choice::Skip => Conflict::Skip,
        }
    }
}

/// Where a transfer goes or comes from, as it was called when it started.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Place {
    pub device: DeviceId,
    pub share: String,
    pub share_name: String,
}

#[derive(Debug, Clone)]
struct Track {
    place: Place,
    state: Option<TransferState>,
    /// Files whose target exists.
    conflicts: u32,
    finished: Option<u64>,
    /// "Replace" was answered.
    replacing: bool,
    /// It did not help: something is there that cannot be replaced.
    no_replace: bool,
    /// The question was put aside.
    later: bool,
}

/// One transfer of the list.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub view: TransferView,
    pub place: Place,
    pub conflicts: u32,
    pub finished: Option<u64>,
    pub no_replace: bool,
    pub later: bool,
    /// The device is not the owner's any more (or its address is another
    /// device's now): held back.
    pub away: bool,
}

impl Item {
    /// Is there nothing left to do or to answer?
    pub fn is_over(&self) -> bool {
        self.view.state.is_finished() && self.conflicts == 0
    }
}

/// An upload that ended: folders that show it need a fresh look.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Landed {
    pub device: DeviceId,
    pub share: String,
    pub path: RelPath,
}

pub struct Queue {
    wake: Arc<dyn Fn() + Send + Sync>,
    /// With the virtual IP it connects from.
    manager: Option<(Ipv4Addr, TransferManager)>,
    tracks: HashMap<TransferId, Track>,
    items: Vec<Item>,
}

/// Active transfers whose device is no longer the one they were meant for.
fn strangers<'a>(
    views: impl IntoIterator<Item = (&'a TransferView, DeviceId)>,
    network: &Network,
) -> HashSet<TransferId> {
    views
        .into_iter()
        .filter(|(v, _)| !v.state.is_finished())
        .filter(|(v, device)| network.peer(*device).is_none_or(|p| p.addr != v.device))
        .map(|(v, _)| v.id)
        .collect()
}

/// Drops the queue on a thread of its own: it may take 3 seconds. The
/// answer comes when it is done, and wakes the app.
fn drop_aside(manager: TransferManager, wake: Arc<dyn Fn() + Send + Sync>) -> Receiver<()> {
    let (tx, rx) = channel();
    // If no thread starts, the closure is dropped here, and the queue with
    // it.
    let _ = std::thread::Builder::new()
        .name("nexus-explorer-end".into())
        .spawn(move || {
            drop(manager);
            let _ = tx.send(());
            wake();
        });
    rx
}

impl Queue {
    pub fn new(wake: Arc<dyn Fn() + Send + Sync>) -> Queue {
        Queue {
            wake,
            manager: None,
            tracks: HashMap::new(),
            items: Vec::new(),
        }
    }

    /// The queue, started at the first transfer: before that this device's
    /// virtual IP may not be known.
    fn manager(&mut self, host: Host) -> std::io::Result<&TransferManager> {
        if self
            .manager
            .as_ref()
            .is_some_and(|(ip, _)| *ip != host.local)
        {
            // Another network: nothing in the old queue can go on.
            self.stop();
        }
        if self.manager.is_none() {
            let wake = self.wake.clone();
            let options = ManagerOptions {
                client: host.options(),
                ..ManagerOptions::default()
            };
            let manager = TransferManager::start(options, Arc::new(move |_| wake()))?;
            self.manager = Some((host.local, manager));
        }
        match &self.manager {
            Some((_, manager)) => Ok(manager),
            None => Err(std::io::ErrorKind::NotFound.into()),
        }
    }

    fn add(
        &mut self,
        host: Host,
        place: Place,
        start: impl FnOnce(&TransferManager) -> Result<TransferId, AddError>,
    ) -> Result<(), String> {
        let id = match self.manager(host) {
            Ok(manager) => start(manager).map_err(|e| format!("{e:?}"))?,
            Err(e) => return Err(e.to_string()),
        };
        self.tracks.insert(
            id,
            Track {
                place,
                state: None,
                conflicts: 0,
                finished: None,
                replacing: false,
                no_replace: false,
                later: false,
            },
        );
        Ok(())
    }

    pub fn download(
        &mut self,
        t: &Texts,
        host: Host,
        place: Place,
        path: &RelPath,
        kind: EntryKind,
        into: &Path,
    ) -> Result<(), String> {
        let download = Download {
            device: host.addr,
            share: place.share.clone(),
            path: path.to_string(),
            kind,
            into: into.to_path_buf(),
            conflict: Conflict::Ask,
        };
        let mut why = None;
        self.add(host, place, |m| {
            m.download(download)
                .inspect_err(|e| why = Some(texts::add_error(t, e)))
        })
        .map_err(|_| why.unwrap_or_else(|| texts::fail_code(t, FailCode::Internal)))
    }

    pub fn upload(
        &mut self,
        t: &Texts,
        host: Host,
        place: Place,
        into: &RelPath,
        local: PathBuf,
    ) -> Result<(), String> {
        let upload = Upload {
            device: host.addr,
            share: place.share.clone(),
            into: into.to_string(),
            local,
            conflict: Conflict::Ask,
        };
        let mut why = None;
        self.add(host, place, |m| {
            m.upload(upload)
                .inspect_err(|e| why = Some(texts::add_error(t, e)))
        })
        .map_err(|_| why.unwrap_or_else(|| texts::fail_code(t, FailCode::Internal)))
    }

    /// Reads the queue again; the uploads that ended since the last time.
    /// Transfers whose device is not the owner's any more are paused.
    pub fn update(&mut self, network: Option<&Network>, now: u64) -> Vec<Landed> {
        let Some((_, manager)) = &self.manager else {
            return Vec::new();
        };
        let views = manager.snapshot();
        let tracks = &mut self.tracks;
        let known: HashSet<TransferId> = views.iter().map(|v| v.id).collect();
        tracks.retain(|id, _| known.contains(id));
        let away = network.map_or_else(HashSet::new, |n| {
            strangers(
                views
                    .iter()
                    .filter_map(|v| Some((v, tracks.get(&v.id)?.place.device))),
                n,
            )
        });
        let mut landed = Vec::new();
        self.items.clear();
        for view in views {
            let Some(track) = tracks.get_mut(&view.id) else {
                continue;
            };
            if away.contains(&view.id) && view.state.is_active() {
                manager.pause(view.id);
            }
            if track.state != Some(view.state) {
                track.state = Some(view.state);
                let finished = view.state.is_finished();
                track.finished = finished.then_some(now);
                track.conflicts = match view.state {
                    // A folder: its last error may be another one.
                    TransferState::Failed(_) if view.files.is_some() => manager
                        .children(view.id)
                        .iter()
                        .filter(|c| c.state == TransferState::Failed(FailCode::AlreadyExists))
                        .count()
                        as u32,
                    TransferState::Failed(FailCode::AlreadyExists) => 1,
                    _ => 0,
                };
                if track.conflicts > 0 && track.replacing {
                    track.no_replace = true;
                }
                if finished && view.direction == Direction::Upload {
                    if let Ok(path) = RelPath::parse(&view.remote) {
                        landed.push(Landed {
                            device: track.place.device,
                            share: track.place.share.clone(),
                            path,
                        });
                    }
                }
            }
            self.items.push(Item {
                place: track.place.clone(),
                conflicts: track.conflicts,
                finished: track.finished,
                no_replace: track.no_replace,
                later: track.later,
                away: away.contains(&view.id),
                view,
            });
        }
        landed
    }

    /// Oldest first, as of the last [`Queue::update`].
    pub fn items(&self) -> &[Item] {
        &self.items
    }

    pub fn act(&mut self, id: TransferId, act: Act) {
        let Some((_, manager)) = &self.manager else {
            return;
        };
        match act {
            Act::Pause => manager.pause(id),
            Act::Resume => manager.resume(id),
            Act::Cancel => manager.cancel(id),
            Act::Retry => manager.retry(id),
            Act::Remove => {
                manager.remove(id);
            }
            Act::Answer => {
                if let Some(track) = self.tracks.get_mut(&id) {
                    track.later = false;
                }
            }
        }
    }

    /// Takes what is over off the list, but not what waits for an answer.
    pub fn remove_finished(&mut self) {
        if let Some((_, manager)) = &self.manager {
            for item in self.items.iter().filter(|i| i.is_over()) {
                manager.remove(item.view.id);
            }
        }
    }

    /// The question to ask now, if any.
    pub fn question(&self) -> Option<Question> {
        question(&self.items)
    }

    /// The person's answer for these transfers; only those that wait for
    /// one take it.
    pub fn answer(&mut self, ids: &[TransferId], choice: Choice) {
        let Some((_, manager)) = &self.manager else {
            return;
        };
        for id in ids {
            let Some(track) = self.tracks.get_mut(id).filter(|t| t.conflicts > 0) else {
                continue;
            };
            track.conflicts = 0;
            track.state = None;
            track.later = false;
            track.replacing = choice == Choice::Replace;
            manager.resolve(*id, choice.into());
        }
        for item in &mut self.items {
            if ids.contains(&item.view.id) {
                item.conflicts = 0;
            }
        }
    }

    /// Puts the question aside; the row keeps an "Answer" button.
    pub fn later(&mut self, ids: &[TransferId]) {
        for id in ids {
            if let Some(track) = self.tracks.get_mut(id) {
                track.later = true;
            }
        }
        for item in &mut self.items {
            item.later |= ids.contains(&item.view.id);
        }
    }

    /// Ends the queue without waiting for it. `None`: there is nothing to
    /// wait for.
    pub fn stop(&mut self) -> Option<Receiver<()>> {
        self.tracks.clear();
        self.items.clear();
        let wake = self.wake.clone();
        self.manager.take().map(|(_, m)| drop_aside(m, wake))
    }
}

// --------------------------------------------------------------- the list

/// A button of a transfer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Act {
    Pause,
    Resume,
    Cancel,
    Retry,
    /// Takes it off the list.
    Remove,
    /// Opens the question again.
    Answer,
}

impl Act {
    pub fn key(self) -> &'static str {
        match self {
            Act::Pause => "files.transfers.pause",
            Act::Resume => "files.transfers.resume",
            Act::Cancel => "files.transfers.cancel",
            Act::Retry => "files.transfers.retry",
            Act::Remove => "files.transfers.remove",
            Act::Answer => "files.transfers.answer",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    Down,
    Up,
    Done,
    Problem,
}

/// How a transfer looks in the list.
#[derive(Debug, Clone, PartialEq)]
pub struct Line {
    pub mark: Mark,
    pub name: String,
    pub detail: String,
    /// At the right: when it ended.
    pub side: Option<String>,
    /// 0..=1.
    pub progress: Option<f32>,
    pub acts: Vec<Act>,
}

/// The order of the list: first what is not finished or waits for an
/// answer, the oldest on top; then the rest, what ended last on top.
pub fn order(items: &[Item]) -> Vec<usize> {
    let (mut open, mut rest): (Vec<usize>, Vec<usize>) =
        (0..items.len()).partition(|n| !items[*n].is_over());
    rest.sort_by_key(|n| std::cmp::Reverse((items[*n].finished, *n)));
    open.append(&mut rest);
    open
}

fn file_name(view: &TransferView) -> String {
    let remote = view.remote.rsplit('/').next().unwrap_or_default();
    let name = match view.direction {
        Direction::Upload => view.local.file_name().map(|n| n.to_string_lossy()),
        Direction::Download => None,
    };
    let name = name.unwrap_or(remote.into());
    if name.is_empty() {
        // A whole share.
        return names::show(&view.share);
    }
    names::show(&name)
}

/// The place it was put in: "Proyectos › Arcadia", or the local folder's
/// name.
fn destination(item: &Item) -> String {
    let view = &item.view;
    match view.direction {
        Direction::Upload => {
            let path = RelPath::parse(&view.remote).unwrap_or_default();
            names::trail(&item.place.share_name, &path.parent().unwrap_or_default())
        }
        Direction::Download => {
            let folder = view.local.parent().unwrap_or(Path::new(""));
            let name = folder.file_name().map(|n| n.to_string_lossy());
            names::show(&name.unwrap_or(folder.to_string_lossy()))
        }
    }
}

pub fn line(t: &Texts, item: &Item, now: u64) -> Line {
    let v = &item.view;
    let amount = || {
        let mut parts = Vec::new();
        if let Some(f) = v.files.filter(|f| f.total > 0) {
            parts.push(t.tf(
                "files.transfers.files",
                &[
                    ("done", &(f.done + f.skipped).to_string()),
                    ("total", &f.total.to_string()),
                ],
            ));
        }
        if v.total.is_some() || v.done > 0 {
            parts.push(dates::progress(t, v.done, v.total));
        }
        parts
    };
    let joined = |first: Option<String>, rest: Vec<String>| {
        first
            .into_iter()
            .chain(rest)
            .collect::<Vec<_>>()
            .join(" · ")
    };
    let share = v
        .total
        .filter(|t| *t > 0)
        .map(|total| (v.done as f64 / total as f64).clamp(0.0, 1.0) as f32);
    let direction = match v.direction {
        Direction::Download => Mark::Down,
        Direction::Upload => Mark::Up,
    };
    let (mark, detail, progress, acts) = match v.state {
        _ if item.away => (
            direction,
            t.t("files.transfers.away"),
            share,
            vec![Act::Cancel],
        ),
        TransferState::Queued => (
            direction,
            joined(Some(t.t("files.transfers.queued")), amount()),
            share.or(Some(0.0)),
            vec![Act::Pause, Act::Cancel],
        ),
        TransferState::Running => {
            let mut parts = amount();
            if let Some(speed) = v.speed.filter(|s| *s > 0) {
                parts.push(t.tf(
                    "files.transfers.speed",
                    &[("amount", &bytes_text(t, speed))],
                ));
            }
            if let Some(left) = v.time_left {
                parts.push(dates::time_left(t, left));
            }
            if parts.is_empty() {
                parts.push(t.t("files.transfers.starting"));
            }
            (
                direction,
                joined(None, parts),
                share.or(Some(0.0)),
                vec![Act::Pause, Act::Cancel],
            )
        }
        TransferState::Verifying => (
            direction,
            joined(Some(t.t("files.transfers.verifying")), amount()),
            share.or(Some(1.0)),
            vec![Act::Pause, Act::Cancel],
        ),
        TransferState::Paused => (
            direction,
            joined(Some(t.t("files.transfers.paused")), amount()),
            share.or(Some(0.0)),
            vec![Act::Resume, Act::Cancel],
        ),
        TransferState::Retrying(code) => {
            let secs = v.retry_in.map_or(0, |d| d.as_secs_f32().ceil() as u64);
            let again = t.tf("files.transfers.retry_in", &[("n", &secs.to_string())]);
            (
                direction,
                format!("{} {again}", texts::fail_code(t, code)),
                share.or(Some(0.0)),
                vec![Act::Retry, Act::Pause, Act::Cancel],
            )
        }
        TransferState::Done if v.skipped => {
            (Mark::Done, t.t("files.transfers.skipped"), None, Vec::new())
        }
        TransferState::Done => {
            let key = match v.direction {
                Direction::Download => "files.transfers.downloaded",
                Direction::Upload => "files.transfers.uploaded",
            };
            let mut parts = vec![t.tf(key, &[("place", &destination(item))])];
            parts.push(t.t("files.transfers.verified"));
            if let Some(n) = v.files.map(|f| f.skipped).filter(|n| *n > 0) {
                parts.push(t.tf("files.transfers.some_skipped", &[("n", &n.to_string())]));
            }
            if v.left_out > 0 {
                parts.push(t.tf(
                    "files.transfers.left_out",
                    &[("n", &v.left_out.to_string())],
                ));
            }
            (Mark::Done, joined(None, parts), None, Vec::new())
        }
        TransferState::Failed(_) if item.conflicts > 0 => (
            Mark::Problem,
            if v.files.is_some() {
                t.tf(
                    "files.transfers.exist_many",
                    &[("n", &item.conflicts.to_string())],
                )
            } else {
                t.t("files.transfers.exists")
            },
            None,
            vec![Act::Answer, Act::Remove],
        ),
        TransferState::Failed(code) => {
            let mut detail = texts::fail_code(t, code);
            if let Some(f) = v.files {
                let counts = t.tf(
                    "files.transfers.some_failed",
                    &[
                        ("n", &f.failed.to_string()),
                        ("total", &f.total.to_string()),
                    ],
                );
                detail = format!("{counts} {detail}");
            }
            (Mark::Problem, detail, None, vec![Act::Retry, Act::Remove])
        }
        TransferState::Cancelled => (
            Mark::Problem,
            t.t("files.transfers.cancelled"),
            None,
            vec![Act::Retry, Act::Remove],
        ),
    };
    Line {
        mark,
        name: file_name(v),
        detail,
        side: item
            .finished
            .filter(|_| v.state == TransferState::Done)
            .map(|at| relative_time(t, now.saturating_sub(at))),
        progress,
        acts,
    }
}

// ----------------------------------------------------------- the question

/// "It already exists": what to ask about.
#[derive(Debug, Clone, PartialEq)]
pub struct Question {
    pub item: Item,
    /// Other transfers that wait for the same kind of answer.
    pub others: Vec<TransferId>,
    /// False when replacing cannot work (a folder is in the way).
    pub can_replace: bool,
}

fn replaceable(item: &Item) -> bool {
    // A folder itself is never replaced, only files in it.
    let folder = item.view.kind == EntryKind::Dir && item.view.files.is_none();
    !folder && !item.no_replace
}

fn question(items: &[Item]) -> Option<Question> {
    let mut open = items.iter().filter(|i| i.conflicts > 0 && !i.later);
    let first = open.next()?;
    let can_replace = replaceable(first);
    Some(Question {
        item: first.clone(),
        can_replace,
        others: open
            .filter(|i| i.view.direction == first.view.direction)
            .filter(|i| replaceable(i) == can_replace)
            .map(|i| i.view.id)
            .collect(),
    })
}

/// Title and text of the question.
pub fn question_texts(t: &Texts, q: &Question) -> (String, String) {
    let item = &q.item;
    let up = item.view.direction == Direction::Upload;
    let name = names::short(&file_name(&item.view), 60);
    let place = names::short(&destination(item), 60);
    let many = item.view.files.is_some();
    let title = match (many, up) {
        (false, true) => "files.exists.title.remote",
        (false, false) => "files.exists.title.local",
        (true, true) => "files.exists.title.folder.remote",
        (true, false) => "files.exists.title.folder.local",
    };
    let n = item.conflicts.to_string();
    let title = t.tf(title, &[("name", &name), ("place", &place), ("n", &n)]);
    let body = t.t(if !q.can_replace {
        "files.exists.body.no_replace"
    } else if many {
        "files.exists.body.folder"
    } else {
        "files.exists.body"
    });
    (title, body)
}

// -------------------------------------------------------------- quitting

/// What would stop if the app quit now.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Unfinished {
    pub downloads: usize,
    pub uploads: usize,
}

/// `None`: nothing is left to do, the app may quit without asking.
pub fn unfinished<'a>(views: impl IntoIterator<Item = &'a TransferView>) -> Option<Unfinished> {
    let mut left = Unfinished::default();
    for v in views {
        if !v.state.is_finished() {
            match v.direction {
                Direction::Download => left.downloads += 1,
                Direction::Upload => left.uploads += 1,
            }
        }
    }
    (left != Unfinished::default()).then_some(left)
}

/// The question before quitting: title and text.
pub fn quit_question(t: &Texts, left: Unfinished) -> (String, String) {
    let n = left.downloads + left.uploads;
    let title = if n == 1 {
        t.t("files.quit.title.one")
    } else {
        t.tf("files.quit.title", &[("n", &n.to_string())])
    };
    let mut body = Vec::new();
    if left.downloads > 0 {
        body.push(t.t("files.quit.downloads"));
    }
    if left.uploads > 0 {
        body.push(t.t("files.quit.uploads"));
    }
    (title, body.join(" "))
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::files::explorer::devices::Peer;
    use crate::i18n::Lang;
    use nexus_files::transfer::FileCounts;
    use std::time::Duration;

    const GB: u64 = 1 << 30;

    fn quiet() -> Arc<dyn Fn() + Send + Sync> {
        Arc::new(|| {})
    }

    /// Ids come from a queue; one that connects nowhere will do.
    fn ids(n: usize) -> Vec<TransferId> {
        let mut q = Queue::new(quiet());
        let host = Host {
            addr: "127.0.0.1:9".parse().unwrap(),
            local: Ipv4Addr::new(127, 0, 0, 2),
        };
        let t = Texts::new(Lang::Es);
        for i in 0..n {
            let name = PathBuf::from(format!("Z:\\no hay\\{i}.txt"));
            let into = RelPath::root();
            q.upload(&t, host, place(), &into, name).unwrap();
        }
        q.update(None, 0);
        q.items().iter().map(|i| i.view.id).collect()
    }

    fn place() -> Place {
        Place {
            device: DeviceId(2),
            share: "proyectos-x".into(),
            share_name: "Proyectos".into(),
        }
    }

    fn item(id: TransferId, direction: Direction, state: TransferState) -> Item {
        let view = TransferView {
            id,
            parent: None,
            direction,
            device: "100.64.0.2:41642".parse().unwrap(),
            share: "proyectos-x".into(),
            remote: "Arcadia/video-final.mp4".into(),
            local: Path::new("C:\\Descargas").join("video-final.mp4"),
            kind: EntryKind::File,
            state,
            skipped: false,
            done: GB * 21 / 10,
            total: Some(GB * 47 / 10),
            speed: None,
            time_left: None,
            retry_in: None,
            files: None,
            left_out: 0,
        };
        let conflict = state == TransferState::Failed(FailCode::AlreadyExists);
        Item {
            view,
            place: place(),
            conflicts: conflict.into(),
            finished: state.is_finished().then_some(1000),
            no_replace: false,
            later: false,
            away: false,
        }
    }

    impl Queue {
        /// Puts transfers in the list without a queue behind them.
        pub fn sample(&mut self, items: Vec<Item>) {
            self.items = items;
        }
    }

    /// One transfer for each of these.
    pub fn samples(what: &[(Direction, TransferState)]) -> Vec<Item> {
        ids(what.len())
            .into_iter()
            .zip(what)
            .map(|(id, (direction, state))| {
                let mut i = item(id, *direction, *state);
                if *state == TransferState::Running {
                    i.view.speed = Some(38 << 20);
                    i.view.time_left = Some(Duration::from_secs(60));
                }
                i
            })
            .collect()
    }

    #[test]
    fn lines_read_like_the_mockup() {
        let t = Texts::new(Lang::Es);
        let id = ids(1)[0];
        let mut run = item(id, Direction::Download, TransferState::Running);
        run.view.speed = Some(38 << 20);
        run.view.time_left = Some(Duration::from_secs(58));
        let l = line(&t, &run, 1000);
        assert_eq!(l.detail, "2,1 de 4,7 GB · 38 MB/s · quedan 58 s");
        assert_eq!((l.mark, l.name.as_str()), (Mark::Down, "video-final.mp4"));
        assert!((l.progress.unwrap() - 0.447).abs() < 0.01);
        assert_eq!(l.acts, [Act::Pause, Act::Cancel]);

        let done = item(id, Direction::Upload, TransferState::Done);
        let l = line(&t, &done, 1300);
        assert_eq!(l.detail, "subido a Proyectos › Arcadia · verificado");
        assert_eq!(l.side.as_deref(), Some("hace 5 min"));
        assert_eq!((l.mark, l.progress), (Mark::Done, None));
        #[cfg(windows)]
        {
            let done = item(id, Direction::Download, TransferState::Done);
            assert_eq!(
                line(&t, &done, 1300).detail,
                "descargado en Descargas · verificado"
            );
        }
    }

    #[test]
    fn every_state_offers_what_can_be_done() {
        let id = ids(1)[0];
        let net = FailCode::Network(nexus_files::NetworkError::Connect);
        let cases = [
            (TransferState::Queued, vec![Act::Pause, Act::Cancel]),
            (TransferState::Verifying, vec![Act::Pause, Act::Cancel]),
            (TransferState::Paused, vec![Act::Resume, Act::Cancel]),
            (
                TransferState::Retrying(net),
                vec![Act::Retry, Act::Pause, Act::Cancel],
            ),
            (TransferState::Failed(net), vec![Act::Retry, Act::Remove]),
            (
                TransferState::Failed(FailCode::AlreadyExists),
                vec![Act::Answer, Act::Remove],
            ),
            (TransferState::Cancelled, vec![Act::Retry, Act::Remove]),
            (TransferState::Done, vec![]),
        ];
        for lang in [Lang::Es, Lang::En] {
            let t = Texts::new(lang);
            for (state, acts) in &cases {
                let l = line(&t, &item(id, Direction::Upload, *state), 1000);
                assert_eq!(&l.acts, acts, "{state:?}");
                assert!(
                    !l.detail.contains("files.") && !l.detail.contains('{'),
                    "{l:?}"
                );
                for act in &l.acts {
                    assert_ne!(t.t(act.key()), act.key());
                }
            }
        }
        let t = Texts::new(Lang::Es);
        let mut wait = item(id, Direction::Upload, TransferState::Retrying(net));
        wait.view.retry_in = Some(Duration::from_millis(3200));
        assert!(line(&t, &wait, 0).detail.ends_with("Se reintenta en 4 s."));
    }

    #[test]
    fn what_goes_on_is_on_top() {
        let id = ids(1)[0];
        let up = |state, at| {
            let mut i = item(id, Direction::Upload, state);
            i.finished = at;
            i
        };
        let items = [
            up(TransferState::Done, Some(10)),
            up(TransferState::Running, None),
            up(TransferState::Done, Some(30)),
            up(TransferState::Failed(FailCode::AlreadyExists), Some(5)),
            up(TransferState::Cancelled, Some(20)),
        ];
        assert_eq!(order(&items), [1, 3, 2, 4, 0]);
    }

    #[test]
    fn a_folder_counts_its_files() {
        let t = Texts::new(Lang::Es);
        let mut f = item(ids(1)[0], Direction::Upload, TransferState::Running);
        f.view.kind = EntryKind::Dir;
        f.view.files = Some(FileCounts {
            total: 12,
            done: 3,
            ..FileCounts::default()
        });
        assert_eq!(line(&t, &f, 0).detail, "3 de 12 archivos · 2,1 de 4,7 GB");
        f.view.state = TransferState::Done;
        f.view.left_out = 2;
        f.view.files = Some(FileCounts {
            total: 12,
            done: 11,
            skipped: 1,
            ..FileCounts::default()
        });
        let l = line(&t, &f, 0);
        assert!(l.detail.contains("1 ") && l.detail.contains("2 "), "{l:?}");
        // Some files exist, and another one failed last: still a question.
        f.view.state = TransferState::Failed(FailCode::HashMismatch);
        f.conflicts = 3;
        assert_eq!(line(&t, &f, 0).acts, [Act::Answer, Act::Remove]);
        assert!(question(&[f]).unwrap().can_replace);
    }

    #[test]
    fn the_question_says_that_a_replaced_file_is_lost() {
        let id = ids(3);
        let conflict = TransferState::Failed(FailCode::AlreadyExists);
        let up = item(id[0], Direction::Upload, conflict);
        let down = item(id[1], Direction::Download, conflict);
        for (lang, trash) in [(Lang::Es, "papelera"), (Lang::En, "trash")] {
            let t = Texts::new(lang);
            for i in [&up, &down] {
                let q = question(std::slice::from_ref(i)).unwrap();
                assert!(q.can_replace);
                let (title, body) = question_texts(&t, &q);
                assert!(title.contains("video-final.mp4"), "{title}");
                assert!(body.contains(trash), "{body}");
                let mut folder = q.clone();
                folder.item.view.files = Some(FileCounts::default());
                folder.item.conflicts = 3;
                let (title, body) = question_texts(&t, &folder);
                assert!(
                    title.contains('3') && body.contains(trash),
                    "{title} {body}"
                );
            }
        }
        // The same answer can go to others in the same direction only.
        let third = item(id[2], Direction::Upload, conflict);
        let q = question(&[up.clone(), down, third.clone()]).unwrap();
        assert_eq!(q.others, [id[2]]);
        // Put aside: the next one is asked.
        let mut later = up;
        later.later = true;
        assert_eq!(
            question(&[later.clone(), third]).unwrap().item.view.id,
            id[2]
        );
        assert_eq!(question(&[later]), None);
    }

    #[test]
    fn a_folder_in_the_way_is_never_offered_for_replacing() {
        let conflict = TransferState::Failed(FailCode::AlreadyExists);
        let mut i = item(ids(1)[0], Direction::Download, conflict);
        i.view.kind = EntryKind::Dir;
        let q = question(&[i.clone()]).unwrap();
        assert!(!q.can_replace);
        let t = Texts::new(Lang::Es);
        assert_eq!(
            question_texts(&t, &q).1,
            t.t("files.exists.body.no_replace")
        );
        i.view.kind = EntryKind::File;
        i.no_replace = true;
        assert!(!question(&[i]).unwrap().can_replace);
    }

    #[test]
    fn quitting_asks_only_while_something_is_left() {
        let id = ids(1)[0];
        let v = |d, s| item(id, d, s).view;
        let finished = [
            v(Direction::Download, TransferState::Done),
            v(Direction::Upload, TransferState::Cancelled),
            v(Direction::Upload, TransferState::Failed(FailCode::Internal)),
        ];
        assert_eq!(unfinished(&finished), None);
        assert_eq!(unfinished(&[]), None);
        let left = [
            v(Direction::Download, TransferState::Paused),
            v(Direction::Download, TransferState::Queued),
            v(Direction::Upload, TransferState::Running),
        ];
        let left = unfinished(&left).unwrap();
        assert_eq!((left.downloads, left.uploads), (2, 1));
        for lang in [Lang::Es, Lang::En] {
            let t = Texts::new(lang);
            let (title, both) = quit_question(&t, left);
            assert!(title.contains('3'), "{title}");
            let only = |downloads, uploads| quit_question(&t, Unfinished { downloads, uploads });
            let (down, up) = (only(1, 0), only(0, 1));
            assert_eq!(both, format!("{} {}", down.1, up.1));
            assert_ne!(down.1, up.1);
            assert_eq!(down.0, up.0);
            for text in [title, both, down.0] {
                assert!(!text.contains("files.") && !text.contains('{'), "{text}");
            }
        }
    }

    #[test]
    fn transfers_to_a_device_that_left_are_held_back() {
        let id = ids(1)[0];
        let run = item(id, Direction::Upload, TransferState::Running).view;
        let peer = |id, addr: &str| Peer {
            id: DeviceId(id),
            name: "x".into(),
            addr: addr.parse().unwrap(),
            online: true,
            path: None,
            seen: None,
        };
        let me = Ipv4Addr::new(100, 64, 0, 1);
        let net = |peers| Network { me, peers };
        let held = |v: &TransferView, n: &Network| !strangers([(v, DeviceId(2))], n).is_empty();
        assert!(!held(&run, &net(vec![peer(2, "100.64.0.2:41642")])));
        assert!(held(&run, &net(vec![])));
        // Its address belongs to another device now.
        assert!(held(&run, &net(vec![peer(3, "100.64.0.2:41642")])));
        assert!(held(&run, &net(vec![peer(2, "100.64.0.9:41642")])));
        let done = item(id, Direction::Upload, TransferState::Done).view;
        assert!(!held(&done, &net(vec![])));
    }

    #[test]
    fn nothing_is_added_without_a_usable_name() {
        let mut q = Queue::new(quiet());
        let host = Host {
            addr: "127.0.0.1:9".parse().unwrap(),
            local: Ipv4Addr::new(127, 0, 0, 2),
        };
        let t = Texts::new(Lang::Es);
        let bad = q.upload(&t, host, place(), &RelPath::root(), PathBuf::from("/"));
        assert_eq!(bad, Err(t.t("files.code.no_name")));
        let bad = q.download(
            &t,
            host,
            place(),
            &RelPath::root(),
            EntryKind::File,
            Path::new("."),
        );
        assert_eq!(bad, Err(t.t("files.code.no_name")));
        q.update(None, 0);
        assert!(q.items().is_empty());
        let ended = q.stop().unwrap();
        ended.recv_timeout(Duration::from_secs(30)).unwrap();
        assert!(q.stop().is_none());
    }
}
