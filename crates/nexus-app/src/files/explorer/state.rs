//! The explorer's state, without a window. Navigation: every load has a
//! ticket, and what is not waited for any more is cancelled and its late
//! answer ignored. Changes: checked here, made by the device, and followed
//! by a fresh look at the folder.

use std::collections::{HashMap, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use nexus_core::device::DeviceId;
use nexus_core::files::{EntryKind, ErrorCode, RelPath, ShareInfo, TrashItem};
use nexus_files::ClientError;

use super::devices::{shown_name, Network, Peer};
use super::listing::{actions, Actions, Listing, Row, Sort, Why};
use super::queue::{Choice, Landed, Place as Source, Queue};
use super::worker::{Answer, Call, Change, Done, Host, Job, Worker};
use super::{names, texts};
use crate::i18n::Texts;

/// The lists of shares are read again this often while the screen is
/// open, and sooner after a failure.
const SHARES_EVERY: Duration = Duration::from_secs(30);
const SHARES_AGAIN: Duration = Duration::from_secs(10);
/// A folder that uploads land in is not read more often than this.
const LANDED_EVERY: Duration = Duration::from_secs(2);

/// Something that is loaded, or being loaded.
#[derive(Debug)]
pub struct Load<T> {
    pub value: Option<T>,
    pub error: Option<ClientError>,
    call: Option<Call>,
    asked: Option<Instant>,
}

impl<T> Default for Load<T> {
    fn default() -> Self {
        Load {
            value: None,
            error: None,
            call: None,
            asked: None,
        }
    }
}

impl<T> Load<T> {
    fn waits_for(&self, ticket: u64) -> bool {
        self.call.as_ref().is_some_and(|c| c.is(ticket))
    }

    pub fn is_busy(&self) -> bool {
        self.call.is_some()
    }

    fn start(&mut self, call: Call) {
        self.call = Some(call);
        self.asked = Some(Instant::now());
    }

    fn end<U>(&mut self, result: Result<U, ClientError>, set: impl FnOnce(&mut Option<T>, U)) {
        self.call = None;
        match result {
            Ok(value) => {
                self.error = None;
                set(&mut self.value, value);
            }
            Err(e) => self.error = Some(e),
        }
    }

    fn older_than(&self, age: Duration) -> bool {
        self.asked.is_none_or(|t| t.elapsed() >= age)
    }
}

/// A share of a device.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ShareRef {
    pub device: DeviceId,
    pub share: String,
}

/// Where the person is.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Place {
    #[default]
    Nowhere,
    Device(DeviceId),
    Folder {
        at: ShareRef,
        path: RelPath,
    },
    Trash(ShareRef),
}

impl Place {
    pub fn device(&self) -> Option<DeviceId> {
        match self {
            Place::Nowhere => None,
            Place::Device(id) => Some(*id),
            Place::Folder { at, .. } | Place::Trash(at) => Some(at.device),
        }
    }

    pub fn share(&self) -> Option<&ShareRef> {
        match self {
            Place::Folder { at, .. } | Place::Trash(at) => Some(at),
            _ => None,
        }
    }
}

/// What the right side shows.
#[derive(Debug, Clone, PartialEq)]
pub enum Showing {
    /// This device's address is not known: the service does not run yet.
    NoNetwork,
    /// There is no other device of the owner.
    NoDevices,
    /// A device or folder must be chosen.
    Choose,
    /// The device shares nothing.
    NoShares,
    Loading,
    Offline,
    Failed(ClientError),
    Empty,
    /// The folder or the trash.
    Content,
}

/// The entries something is done with: their names in one folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Chosen {
    pub at: ShareRef,
    pub folder: RelPath,
    pub items: Vec<(String, EntryKind)>,
}

impl Chosen {
    fn paths(&self) -> Vec<RelPath> {
        self.items
            .iter()
            .filter_map(|(name, _)| self.folder.join(name).ok())
            .collect()
    }
}

/// The open question.
#[derive(Debug)]
pub enum Dialog {
    NewFolder {
        at: ShareRef,
        folder: RelPath,
        name: String,
        /// The device's answer to the last try.
        error: Option<String>,
        call: Option<Call>,
    },
    Rename {
        at: ShareRef,
        folder: RelPath,
        old: String,
        name: String,
        error: Option<String>,
        call: Option<Call>,
    },
    Delete(Chosen),
    /// Another folder of the share, browsed in the question.
    MoveTo {
        chosen: Chosen,
        path: RelPath,
        /// Names of the folders there.
        folders: Load<Vec<String>>,
    },
    /// For good: one item, or everything (`None`).
    Purge {
        at: ShareRef,
        item: Option<TrashItem>,
        count: usize,
    },
    RestoreAs(RestoreAs),
}

/// The old place of a trashed item is taken.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RestoreAs {
    pub at: ShareRef,
    pub item: TrashItem,
    pub to: RelPath,
    n: u32,
}

/// A change that is being made.
struct Work {
    call: Call,
    at: ShareRef,
    change: Change,
    /// Which restored name is being tried (0: the old one).
    n: u32,
}

/// What Windows' picker is open for. The place is the one at the click,
/// wherever the person goes meanwhile.
enum Picking {
    Upload { at: ShareRef, folder: RelPath },
    Download(Chosen),
}

pub struct Explorer {
    worker: Worker,
    network: Option<Network>,
    shares: HashMap<DeviceId, Load<Vec<ShareInfo>>>,
    place: Place,
    pub listing: Load<Listing>,
    pub trash: Load<Vec<TrashItem>>,
    trash_count: Load<u32>,
    sort: Sort,
    pub dialog: Option<Dialog>,
    /// Restores that wait to be asked about.
    asks: VecDeque<RestoreAs>,
    works: Vec<Work>,
    picking: Option<(Call, Picking)>,
    /// Title and text of the last failure, until it is closed.
    pub problem: Option<(String, String)>,
    pub queue: Queue,
    /// Uploads landed in the folder on the screen.
    stale: bool,
}

impl Explorer {
    /// `wake` is called whenever there is something new to draw.
    pub fn new(wake: Arc<dyn Fn() + Send + Sync>) -> Explorer {
        Explorer {
            worker: Worker::new(wake.clone()),
            network: None,
            shares: HashMap::new(),
            place: Place::default(),
            listing: Load::default(),
            trash: Load::default(),
            trash_count: Load::default(),
            sort: Sort::default(),
            dialog: None,
            asks: VecDeque::new(),
            works: Vec::new(),
            picking: None,
            problem: None,
            queue: Queue::new(wake),
            stale: false,
        }
    }

    // ------------------------------------------------------------ looking

    pub fn network(&self) -> Option<&Network> {
        self.network.as_ref()
    }

    pub fn place(&self) -> &Place {
        &self.place
    }

    fn peer(&self, id: DeviceId) -> Option<&Peer> {
        self.network.as_ref()?.peer(id)
    }

    fn host(&self, id: DeviceId) -> Option<Host> {
        self.network.as_ref()?.host(id)
    }

    pub fn is_online(&self, id: DeviceId) -> bool {
        self.peer(id).is_some_and(|p| p.online)
    }

    pub fn shares(&self, id: DeviceId) -> Option<&Load<Vec<ShareInfo>>> {
        self.shares.get(&id)
    }

    pub fn share_info(&self, at: &ShareRef) -> Option<&ShareInfo> {
        let shares = self.shares.get(&at.device)?.value.as_ref()?;
        shares.iter().find(|s| s.id == at.share)
    }

    /// A share that is not known (any more) counts as read-only.
    pub fn is_read_only(&self, at: &ShareRef) -> bool {
        self.share_info(at).is_none_or(|s| s.read_only)
    }

    pub fn share_name(&self, at: &ShareRef) -> String {
        self.share_info(at)
            .map_or_else(|| at.share.clone(), |s| s.name.clone())
    }

    /// The share on the screen.
    pub fn current(&self) -> Option<&ShareRef> {
        self.place.share()
    }

    pub fn device_name(&self, id: DeviceId) -> String {
        shown_name(self.network.as_ref(), id)
    }

    /// Items in the trash of the share on the screen, once known.
    pub fn trash_count(&self) -> Option<u32> {
        self.trash_count.value
    }

    pub fn sort(&self) -> Sort {
        self.sort
    }

    pub fn showing(&self) -> Showing {
        let Some(network) = &self.network else {
            return Showing::NoNetwork;
        };
        if network.peers.is_empty() {
            return Showing::NoDevices;
        }
        fn of<T>(load: Option<&Load<T>>, online: bool, some: impl Fn(&T) -> Showing) -> Showing {
            let nothing = Load::default();
            let load = load.unwrap_or(&nothing);
            match (&load.error, &load.value) {
                (Some(ClientError::Network(_)), _) if !online => Showing::Offline,
                (Some(e), _) => Showing::Failed(e.clone()),
                (None, Some(value)) => some(value),
                (None, None) if load.is_busy() || online => Showing::Loading,
                (None, None) => Showing::Offline,
            }
        }
        let content = |empty: bool| {
            if empty {
                Showing::Empty
            } else {
                Showing::Content
            }
        };
        match &self.place {
            Place::Nowhere => Showing::Choose,
            Place::Device(id) => of(self.shares.get(id), self.is_online(*id), |s| {
                if s.is_empty() {
                    Showing::NoShares
                } else {
                    Showing::Choose
                }
            }),
            Place::Folder { at, .. } => of(Some(&self.listing), self.is_online(at.device), |l| {
                content(l.is_empty())
            }),
            Place::Trash(at) => of(Some(&self.trash), self.is_online(at.device), |t| {
                content(t.is_empty())
            }),
        }
    }

    /// What can be done in the folder on the screen.
    pub fn actions(&self) -> Actions {
        let Place::Folder { at, .. } = &self.place else {
            return actions(false, true, true, 0);
        };
        let chosen = self
            .listing
            .value
            .as_ref()
            .map_or(0, Listing::selected_count);
        let ready = self.listing.value.is_some() && self.listing.error.is_none();
        let known = self.share_info(at).is_some();
        actions(
            ready && known,
            self.is_online(at.device),
            self.is_read_only(at),
            chosen,
        )
    }

    /// Why the trash on the screen cannot be changed; `None`: it can.
    pub fn trash_locked(&self) -> Option<Why> {
        let at = self.current()?;
        actions(true, self.is_online(at.device), self.is_read_only(at), 1).delete
    }

    /// "Proyectos › Arcadia".
    pub fn trail(&self, at: &ShareRef, path: &RelPath) -> String {
        names::trail(&self.share_name(at), path)
    }

    /// Lines for the changes that are being made.
    pub fn working(&self, t: &Texts) -> Vec<String> {
        self.works
            .iter()
            .map(|w| texts::working(t, &w.change))
            .collect()
    }

    // ------------------------------------------------------------- moving

    /// Goes to a place. What the old one was waiting for is cancelled.
    pub fn go(&mut self, place: Place) {
        let same_share = self.place.share() == place.share();
        self.place = place;
        self.listing = Load::default();
        self.trash = Load::default();
        self.stale = false;
        if !same_share {
            self.trash_count = Load::default();
        }
        if let Place::Device(id) = &self.place {
            // Going there again is a retry.
            let id = *id;
            if self.shares.get(&id).is_none_or(|s| s.error.is_some()) {
                self.load_shares(id);
            }
        }
        self.load();
    }

    /// Into a folder of the listing.
    pub fn enter(&mut self, name: &str) {
        if let Place::Folder { at, path } = &self.place {
            if let Ok(path) = path.join(name) {
                self.go(Place::Folder {
                    at: at.clone(),
                    path,
                });
            }
        }
    }

    /// One folder up (from the trash: back to the share).
    pub fn up(&mut self) {
        let place = match &self.place {
            Place::Folder { at, path } => match path.parent() {
                Some(path) => Place::Folder {
                    at: at.clone(),
                    path,
                },
                None => return,
            },
            Place::Trash(at) => Place::Folder {
                at: at.clone(),
                path: RelPath::root(),
            },
            _ => return,
        };
        self.go(place);
    }

    /// Reads what is on the screen again.
    pub fn refresh(&mut self) {
        if let Some(id) = self.place.device() {
            self.load_shares(id);
        }
        self.load();
    }

    fn load_shares(&mut self, id: DeviceId) {
        if let Some(host) = self.host(id) {
            let call = self.worker.ask(host, Job::Shares);
            self.shares.entry(id).or_default().start(call);
        }
    }

    /// Loads the folder or trash on the screen. A running call for the
    /// same place is cancelled.
    fn load(&mut self) {
        let Some(at) = self.place.share().cloned() else {
            return;
        };
        let Some(host) = self.host(at.device) else {
            return;
        };
        self.stale = false;
        let share = at.share.clone();
        match &self.place {
            Place::Folder { path, .. } => {
                let path = path.clone();
                let call = self.worker.ask(host, Job::List { share, path });
                self.listing.start(call);
                let share = at.share;
                let call = self.worker.ask(host, Job::TrashCount { share });
                self.trash_count.start(call);
            }
            Place::Trash(_) => {
                let call = self.worker.ask(host, Job::Trash { share });
                self.trash.start(call);
            }
            _ => {}
        }
    }

    pub fn set_sort(&mut self, sort: Sort) {
        self.sort = sort;
        if let Some(listing) = &mut self.listing.value {
            listing.set_sort(sort);
        }
    }

    // --------------------------------------------------------- every frame

    /// Takes the devices as `status.json` has them now, the answers that
    /// arrived, and the queue. `open`: the explorer is on the screen.
    /// Returns short notes to show.
    pub fn tick(
        &mut self,
        t: &Texts,
        network: Option<Network>,
        open: bool,
        now: u64,
    ) -> Vec<String> {
        self.meet(network);
        let mut notes = Vec::new();
        for answer in self.worker.poll() {
            notes.extend(self.take(t, answer));
        }
        let landed = self.queue.update(self.network.as_ref(), now);
        self.stale |= landed.iter().any(|l| self.shows(l));
        if open {
            self.keep_fresh();
        }
        if self.dialog.is_none() {
            self.dialog = self.asks.pop_front().map(Dialog::RestoreAs);
        }
        notes
    }

    fn meet(&mut self, network: Option<Network>) {
        if self.network == network {
            return;
        }
        let was_online: Vec<DeviceId> = self
            .network
            .iter()
            .flat_map(|n| n.peers.iter().filter(|p| p.online).map(|p| p.id))
            .collect();
        let before = std::mem::replace(&mut self.network, network);
        if self.network.is_none() {
            // Nothing may be called now. When it is back, the screen loads
            // again.
            self.listing.call = None;
            self.trash.call = None;
            self.trash_count.call = None;
            self.shares.clear();
        }
        let network = self.network.as_ref();
        self.shares
            .retain(|id, _| network.is_some_and(|n| n.peer(*id).is_some()));
        if let Some(id) = self.place.device() {
            let moved = before.as_ref().and_then(|n| n.host(id)) != self.host(id);
            if self.peer(id).is_none() && self.network.is_some() {
                // The device is gone from the network, with its folders.
                self.go(Place::Nowhere);
            } else if moved {
                self.refresh();
            } else if self.is_online(id) && !was_online.contains(&id) {
                // It is back: try again what failed.
                if self.listing.error.is_some() || self.trash.error.is_some() {
                    self.refresh();
                }
            }
        }
        let back: Vec<DeviceId> = self
            .network
            .iter()
            .flat_map(|n| n.peers.iter())
            .filter(|p| p.online && !was_online.contains(&p.id))
            .map(|p| p.id)
            .collect();
        for id in back {
            // The next tick with the screen open reads its shares.
            if let Some(load) = self.shares.get_mut(&id) {
                load.asked = None;
            }
        }
    }

    fn keep_fresh(&mut self) {
        let due: Vec<DeviceId> = self
            .network
            .iter()
            .flat_map(|n| n.peers.iter())
            .filter(|p| p.online)
            .map(|p| p.id)
            .filter(|id| match self.shares.get(id) {
                None => true,
                Some(l) if l.is_busy() => false,
                Some(l) if l.error.is_some() => l.older_than(SHARES_AGAIN),
                Some(l) => l.older_than(SHARES_EVERY),
            })
            .collect();
        for id in due {
            self.load_shares(id);
        }
        if self.stale && !self.listing.is_busy() && self.listing.older_than(LANDED_EVERY) {
            self.load();
        }
    }

    /// Is an upload that ended in (or part of) the folder on the screen?
    fn shows(&self, landed: &Landed) -> bool {
        match &self.place {
            Place::Folder { at, path } => {
                at.device == landed.device
                    && at.share == landed.share
                    && (landed.path.parent().is_some_and(|p| p.same_as(path))
                        || path.is_within(&landed.path))
            }
            _ => false,
        }
    }

    /// An answer; a note to show, if any. One that nothing waits for is
    /// ignored.
    fn take(&mut self, t: &Texts, answer: Answer) -> Option<String> {
        let ticket = answer.ticket;
        match answer.done {
            Done::Shares(result) => {
                let load = self.shares.values_mut().find(|l| l.waits_for(ticket))?;
                load.end(result, |value, new| *value = Some(new));
            }
            Done::List(result) => {
                if self.listing.waits_for(ticket) {
                    let sort = self.sort;
                    let gone = is_share_error(result.as_ref().err());
                    self.listing.end(result, |value, rows| match value {
                        Some(listing) => listing.renew(rows),
                        None => *value = Some(Listing::new(rows, sort)),
                    });
                    if gone {
                        self.reload_current_shares();
                    }
                } else if let Some(Dialog::MoveTo { folders, .. }) = &mut self.dialog {
                    if folders.waits_for(ticket) {
                        folders.end(result, |value, rows| *value = Some(folder_names(rows)));
                    }
                }
            }
            Done::TrashCount(result) => {
                if self.trash_count.waits_for(ticket) {
                    self.trash_count.end(result, |value, n| *value = Some(n));
                }
            }
            Done::Trash(result) => {
                if self.trash.waits_for(ticket) {
                    let count = result.as_ref().ok().map(|i| i.len() as u32);
                    self.trash_count.value = count.or(self.trash_count.value);
                    self.trash.end(result, |value, items| *value = Some(items));
                }
            }
            Done::Changed(result) => return self.changed(t, ticket, result),
            Done::Picked(paths) => {
                let (_, what) = self.picking.take_if(|(call, _)| call.is(ticket))?;
                if !paths.is_empty() {
                    match what {
                        Picking::Upload { at, folder } => self.upload_to(t, &at, &folder, paths),
                        Picking::Download(chosen) => self.download_to(t, &chosen, &paths[0]),
                    }
                }
            }
        }
        None
    }

    fn reload_current_shares(&mut self) {
        if let Some(id) = self.place.device() {
            self.load_shares(id);
        }
    }

    // ------------------------------------------------------------- changes

    fn change(&mut self, at: ShareRef, change: Change, n: u32) {
        let Some(host) = self.host(at.device) else {
            return;
        };
        let job = Job::Change {
            share: at.share.clone(),
            change: change.clone(),
        };
        let call = self.worker.ask(host, job);
        self.works.push(Work {
            call,
            at,
            change,
            n,
        });
    }

    fn changed(
        &mut self,
        t: &Texts,
        ticket: u64,
        result: super::worker::Changed,
    ) -> Option<String> {
        let exists = |e: &ClientError| e.code() == Some(ErrorCode::AlreadyExists);
        // From a question that stays open until it works.
        if let Some(
            Dialog::NewFolder {
                call,
                error,
                at,
                folder,
                name,
                ..
            }
            | Dialog::Rename {
                call,
                error,
                at,
                folder,
                name,
                ..
            },
        ) = &mut self.dialog
        {
            if call.as_ref().is_some_and(|c| c.is(ticket)) {
                *call = None;
                if let Some((_, e)) = result.failed.first() {
                    *error = Some(texts::client_error(t, e));
                    let gone = is_share_error(Some(e));
                    if gone {
                        self.reload_current_shares();
                    }
                    return None;
                }
                let (at, path) = (at.clone(), folder.join(name).unwrap_or_default());
                let change = match self.dialog.take() {
                    Some(Dialog::Rename { name, .. }) => Change::Rename { path, name },
                    _ => Change::Mkdir { path },
                };
                self.look_again(&at);
                return match texts::said(t, &change, &result) {
                    texts::Said::Note(note) => Some(note),
                    texts::Said::Problem(..) => None,
                };
            }
        }
        let at = self.works.iter().position(|w| w.call.is(ticket))?;
        let work = self.works.remove(at);
        self.look_again(&work.at);
        if is_share_error(result.failed.first().map(|(_, e)| e)) {
            self.reload_current_shares();
        }
        if let (Change::Restore { item, .. }, Some((_, e))) = (&work.change, result.failed.first())
        {
            if exists(e) {
                self.ask_restore_as(t, work.at, item.clone(), work.n + 1);
                return None;
            }
        }
        match texts::said(t, &work.change, &result) {
            texts::Said::Note(note) => Some(note),
            texts::Said::Problem(title, body) => {
                self.problem = Some((title, body));
                None
            }
        }
    }

    /// Something changed in a share: reads what the screen shows of it.
    fn look_again(&mut self, at: &ShareRef) {
        if self.place.share() == Some(at) {
            self.load();
        }
    }

    // ----------------------------------------------------------- questions

    /// The chosen entries of the folder on the screen.
    fn chosen(&self) -> Option<Chosen> {
        let Place::Folder { at, path } = &self.place else {
            return None;
        };
        let items: Vec<(String, EntryKind)> = self
            .listing
            .value
            .as_ref()?
            .selected()
            .iter()
            .map(|r| (r.name.clone(), r.kind))
            .collect();
        (!items.is_empty()).then(|| Chosen {
            at: at.clone(),
            folder: path.clone(),
            items,
        })
    }

    pub fn ask_new_folder(&mut self) {
        if self.actions().new_folder.is_some() {
            return;
        }
        if let Place::Folder { at, path } = &self.place {
            self.dialog = Some(Dialog::NewFolder {
                at: at.clone(),
                folder: path.clone(),
                name: String::new(),
                error: None,
                call: None,
            });
        }
    }

    pub fn ask_rename(&mut self) {
        if self.actions().rename.is_some() {
            return;
        }
        if let Some(Chosen { at, folder, items }) = self.chosen() {
            let old = items[0].0.clone();
            self.dialog = Some(Dialog::Rename {
                at,
                folder,
                name: old.clone(),
                old,
                error: None,
                call: None,
            });
        }
    }

    pub fn ask_delete(&mut self) {
        if self.actions().delete.is_none() {
            self.dialog = self.chosen().map(Dialog::Delete);
        }
    }

    pub fn ask_move(&mut self) {
        if self.actions().move_to.is_some() {
            return;
        }
        if let Some(chosen) = self.chosen() {
            let path = chosen.folder.clone();
            self.dialog = Some(Dialog::MoveTo {
                chosen,
                path: path.clone(),
                folders: Load::default(),
            });
            self.move_look(path);
        }
    }

    /// Goes to another folder in the "Move to" question.
    pub fn move_look(&mut self, to: RelPath) {
        let Some(Dialog::MoveTo { chosen, .. }) = &self.dialog else {
            return;
        };
        let at = chosen.at.clone();
        let Some(host) = self.host(at.device) else {
            return;
        };
        let job = Job::List {
            share: at.share,
            path: to.clone(),
        };
        let call = self.worker.ask(host, job);
        if let Some(Dialog::MoveTo { path, folders, .. }) = &mut self.dialog {
            *path = to;
            *folders = Load::default();
            folders.start(call);
        }
    }

    /// Before deleting for good: an item, or the whole trash.
    pub fn ask_purge(&mut self, item: Option<TrashItem>) {
        if self.trash_locked().is_some() {
            return;
        }
        if let (Place::Trash(at), Some(items)) = (&self.place, &self.trash.value) {
            if !items.is_empty() {
                self.dialog = Some(Dialog::Purge {
                    at: at.clone(),
                    item,
                    count: items.len(),
                });
            }
        }
    }

    pub fn restore(&mut self, item: TrashItem) {
        if self.trash_locked().is_some() {
            return;
        }
        // Two clicks are one restore.
        let running = self.is_restoring(&item.id);
        if let (Place::Trash(at), false) = (&self.place, running) {
            self.change(at.clone(), Change::Restore { item, to: None }, 0);
        }
    }

    pub fn is_restoring(&self, id: &str) -> bool {
        self.works.iter().any(|w| match &w.change {
            Change::Restore { item, .. } => item.id == id,
            Change::Purge { id: which } => which.as_deref().is_none_or(|w| w == id),
            _ => false,
        })
    }

    fn ask_restore_as(&mut self, t: &Texts, at: ShareRef, item: TrashItem, n: u32) {
        let old = RelPath::parse(&item.path).unwrap_or_default();
        match names::restored_path(t, &old, item.kind, n) {
            Some(to) => self.asks.push_back(RestoreAs { at, item, to, n }),
            None => {
                self.problem = Some((
                    t.t("files.failed.restore"),
                    t.t("files.code.already_exists"),
                ));
            }
        }
    }

    /// "No" to the open question.
    pub fn close_dialog(&mut self) {
        // It was sent already, and may have happened all the same.
        if let Some(
            Dialog::NewFolder {
                at, call: Some(_), ..
            }
            | Dialog::Rename {
                at, call: Some(_), ..
            },
        ) = self.dialog.take()
        {
            self.look_again(&at);
        }
    }

    /// Is the open question ready for a "yes"?
    pub fn dialog_problem(&self, t: &Texts) -> Option<String> {
        let entries = |at: &ShareRef, folder: &RelPath| -> Vec<&str> {
            match &self.place {
                Place::Folder { at: here, path } if here == at && path == folder => self
                    .listing
                    .value
                    .iter()
                    .flat_map(|l| l.rows())
                    .map(|r| r.name.as_str())
                    .collect(),
                _ => Vec::new(),
            }
        };
        match self.dialog.as_ref()? {
            Dialog::NewFolder {
                at, folder, name, ..
            } => texts::new_name_problem(t, name, entries(at, folder), None),
            Dialog::Rename {
                at,
                folder,
                name,
                old,
                ..
            } => texts::new_name_problem(t, name, entries(at, folder), Some(old)),
            Dialog::MoveTo { chosen, path, .. } => move_problem(t, chosen, path),
            _ => None,
        }
    }

    /// "Yes" to the open question. Does nothing while it has a problem.
    pub fn accept(&mut self, t: &Texts) {
        if self.dialog_problem(t).is_some() {
            return;
        }
        match self.dialog.take() {
            None => {}
            Some(Dialog::NewFolder {
                at,
                folder,
                name,
                call: None,
                ..
            }) => {
                let path = folder.join(&name).unwrap_or_default();
                let call = self.send(&at, Change::Mkdir { path });
                self.dialog = Some(Dialog::NewFolder {
                    at,
                    folder,
                    name,
                    error: None,
                    call,
                });
            }
            Some(Dialog::Rename {
                at,
                folder,
                old,
                name,
                call: None,
                ..
            }) => {
                if old == name {
                    return;
                }
                let change = Change::Rename {
                    path: folder.join(&old).unwrap_or_default(),
                    name: name.clone(),
                };
                let call = self.send(&at, change);
                self.dialog = Some(Dialog::Rename {
                    at,
                    folder,
                    old,
                    name,
                    error: None,
                    call,
                });
            }
            // Already sent.
            Some(sent @ (Dialog::NewFolder { .. } | Dialog::Rename { .. })) => {
                self.dialog = Some(sent);
            }
            Some(Dialog::Delete(chosen)) => {
                let paths = chosen.paths();
                self.change(chosen.at, Change::Delete { paths }, 0);
            }
            Some(Dialog::MoveTo { chosen, path, .. }) => {
                let items = chosen
                    .paths()
                    .into_iter()
                    .filter_map(|from| {
                        let to = path.join(from.name()?).ok()?;
                        Some((from, to))
                    })
                    .collect();
                self.change(chosen.at, Change::Move { items }, 0);
            }
            Some(Dialog::Purge { at, item, .. }) => {
                let id = item.map(|i| i.id);
                self.change(at, Change::Purge { id }, 0);
            }
            Some(Dialog::RestoreAs(RestoreAs { at, item, to, n })) => {
                let to = Some(to);
                self.change(at, Change::Restore { item, to }, n);
            }
        }
    }

    fn send(&mut self, at: &ShareRef, change: Change) -> Option<Call> {
        let host = self.host(at.device)?;
        let share = at.share.clone();
        Some(self.worker.ask(host, Job::Change { share, change }))
    }

    /// This device can use no shared folder any more (it is a guest's):
    /// forgets everything, transfers too.
    pub fn close(&mut self) {
        self.meet(None);
        self.go(Place::Nowhere);
        self.dialog = None;
        self.asks.clear();
        self.works.clear();
        self.picking = None;
        self.problem = None;
        // It ends on a thread of its own.
        self.queue.stop();
    }

    // ----------------------------------------------------------- transfers

    fn source(&self, at: &ShareRef) -> Source {
        Source {
            device: at.device,
            share: at.share.clone(),
            share_name: self.share_name(at),
        }
    }

    /// Opens Windows' picker for uploads: files, or a folder.
    pub fn pick_upload(&mut self, title: String, folder: bool) {
        if self.actions().upload.is_some() || self.picking.is_some() {
            return;
        }
        if let Place::Folder { at, path } = &self.place {
            let what = Picking::Upload {
                at: at.clone(),
                folder: path.clone(),
            };
            let call = self.worker.pick(title, folder);
            self.picking = Some((call, what));
        }
    }

    /// Asks where the chosen entries go, then downloads them.
    pub fn pick_download(&mut self, title: String) {
        if self.actions().download.is_some() || self.picking.is_some() {
            return;
        }
        if let Some(chosen) = self.chosen() {
            let call = self.worker.pick(title, true);
            self.picking = Some((call, Picking::Download(chosen)));
        }
    }

    /// Files and folders dropped onto the list.
    pub fn drop_files(&mut self, t: &Texts, paths: Vec<PathBuf>) {
        if self.dialog.is_some() || paths.is_empty() {
            return;
        }
        if let Some(why) = self.actions().upload {
            self.problem = Some((t.t("files.failed.upload"), t.t(why.key())));
            return;
        }
        if let Place::Folder { at, path } = self.place.clone() {
            self.upload_to(t, &at, &path, paths);
        }
    }

    pub fn upload_to(&mut self, t: &Texts, at: &ShareRef, into: &RelPath, paths: Vec<PathBuf>) {
        let source = self.source(at);
        let host = self.host(at.device);
        let mut failed = Vec::new();
        for path in paths {
            let name = path
                .file_name()
                .map_or_else(|| path.to_string_lossy(), |n| n.to_string_lossy())
                .into_owned();
            let result = match host {
                Some(host) => self.queue.upload(t, host, source.clone(), into, path),
                None => Err(t.t(Why::Offline.key())),
            };
            if let Err(why) = result {
                failed.push((name, why));
            }
        }
        self.not_added(t, "files.failed.upload", failed);
    }

    pub fn download_to(&mut self, t: &Texts, chosen: &Chosen, into: &std::path::Path) {
        let source = self.source(&chosen.at);
        let host = self.host(chosen.at.device);
        let mut failed = Vec::new();
        for (name, kind) in &chosen.items {
            let result = match (host, chosen.folder.join(name)) {
                (Some(host), Ok(path)) => {
                    let source = source.clone();
                    self.queue.download(t, host, source, &path, *kind, into)
                }
                (Some(_), Err(e)) => Err(texts::name_problem(t, &e)),
                (None, _) => Err(t.t(Why::Offline.key())),
            };
            if let Err(why) = result {
                failed.push((name.clone(), why));
            }
        }
        self.not_added(t, "files.failed.download", failed);
    }

    fn not_added(&mut self, t: &Texts, title: &str, failed: Vec<(String, String)>) {
        let Some((name, why)) = failed.first() else {
            return;
        };
        let mut body = format!("{}: {why}", names::short(name, 60));
        if failed.len() > 1 {
            let n = (failed.len() - 1).to_string();
            body = format!("{body} {}", t.tf("files.failed.more", &[("n", &n)]));
        }
        self.problem = Some((t.t(title), body));
    }

    /// The answer to "it already exists"; for the others too if `all`.
    pub fn answer_conflict(&mut self, choice: Choice, all: bool) {
        if let Some(q) = self.queue.question() {
            if choice == Choice::Replace && !q.can_replace {
                return;
            }
            let mut ids = vec![q.item.view.id];
            if all {
                ids.extend(q.others);
            }
            self.queue.answer(&ids, choice);
        }
    }

    /// Puts all open questions about existing files aside.
    pub fn conflict_later(&mut self) {
        if let Some(q) = self.queue.question() {
            let mut ids = vec![q.item.view.id];
            ids.extend(q.others);
            self.queue.later(&ids);
        }
    }
}

/// The share is gone or its mode changed: its device's list is old.
fn is_share_error(e: Option<&ClientError>) -> bool {
    matches!(
        e.and_then(|e| e.code()),
        Some(ErrorCode::UnknownShare | ErrorCode::ReadOnly | ErrorCode::ShareMissing)
    )
}

fn folder_names(rows: Vec<Row>) -> Vec<String> {
    let mut names: Vec<String> = rows
        .into_iter()
        .filter(Row::is_dir)
        .map(|r| r.name)
        .collect();
    names.sort_by_cached_key(|n| n.to_lowercase());
    names
}

/// Why the chosen entries cannot go to `to`.
fn move_problem(t: &Texts, chosen: &Chosen, to: &RelPath) -> Option<String> {
    if to.same_as(&chosen.folder) {
        return Some(t.t("files.move.same"));
    }
    let inside = chosen
        .items
        .iter()
        .filter(|(_, kind)| *kind == EntryKind::Dir)
        .filter_map(|(name, _)| chosen.folder.join(name).ok())
        .any(|dir| to.is_within(&dir));
    if inside {
        return Some(t.t("files.move.inside"));
    }
    let too_long = chosen
        .items
        .iter()
        .find_map(|(name, _)| to.join(name).err());
    too_long.map(|e| texts::name_problem(t, &e))
}

#[cfg(test)]
#[path = "state_tests.rs"]
pub mod tests;
