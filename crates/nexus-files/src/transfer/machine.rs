//! The transfer queue as a pure state machine: commands, worker reports
//! and the time go in, [`Effect`]s come out. No I/O, no clock, no threads;
//! `manager` runs the effects.
//!
//! A transfer's *state* is what the user sees and changes at once; its
//! *run* is the worker thread behind it, which may need a moment to stop.
//! A slot of the device stays taken until the run really ended, and a
//! transfer never has two runs at a time.

use std::collections::{BTreeMap, BTreeSet};
use std::net::SocketAddrV4;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use nexus_core::files::EntryKind;

use super::speed::SpeedMeter;
use super::{
    Conflict, Direction, FailCode, FileCounts, TransferEvent, TransferId, TransferState,
    TransferView,
};

/// Progress events of one transfer are at least this far apart.
pub const EVENT_EVERY: Duration = Duration::from_millis(200);

/// Tries in a row that connected but moved nothing before giving up. (A
/// device that cannot be reached is tried for ever.)
pub const MAX_STALLED: u32 = 10;

/// Pause before try number `attempt` (1, 2, ...): `first`, doubled each
/// time, at most `most`.
pub fn backoff(attempt: u32, first: Duration, most: Duration) -> Duration {
    let factor = 1u32
        .checked_shl(attempt.saturating_sub(1))
        .unwrap_or(u32::MAX);
    first.saturating_mul(factor.max(1)).min(most)
}

/// What to transfer. `remote` is a checked path inside the share.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spec {
    pub direction: Direction,
    pub device: SocketAddrV4,
    pub share: String,
    /// Download: the source. Upload: the target.
    pub remote: String,
    /// Download: the target. Upload: the source.
    pub local: PathBuf,
    /// For an upload `File` until the worker looked.
    pub kind: EntryKind,
    pub conflict: Conflict,
    pub size: Option<u64>,
}

/// How a run ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// Everything is in place (or was left alone: `skipped`).
    Finished {
        skipped: bool,
    },
    /// A folder was read and its folders created; these are its files.
    Expanded {
        files: Vec<Spec>,
        left_out: u32,
    },
    /// Stopped because it was interrupted.
    Stopped,
    Failed(FailCode),
}

/// What a run says about itself. `done` jumps when a transfer resumes or
/// starts again; `moved` only counts what this run transferred.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Gauge {
    pub done: u64,
    pub total: Option<u64>,
    pub moved: u64,
    pub verifying: bool,
}

/// What the manager must do, in this order.
#[derive(Debug, Clone, PartialEq)]
pub enum Effect {
    /// Start run number `run` of this transfer.
    Start { id: TransferId, run: u64 },
    /// Make the running worker stop; it still reports its end.
    Interrupt { id: TransferId },
    /// Remove what an unfinished transfer left: the local partial file,
    /// the server's partial upload.
    Cleanup { id: TransferId },
    /// Forget the memory kept between runs: the transfer is over.
    Forget { id: TransferId },
    /// Tell the app.
    Event(TransferEvent),
}

#[derive(Debug)]
struct Item {
    spec: Spec,
    /// The folder this file belongs to.
    parent: Option<TransferId>,
    /// A folder that was expanded.
    folder: Option<Folder>,
    state: TransferState,
    /// The worker, also while it is still stopping.
    run: Option<u64>,
    /// A worker ran since the last cleanup: something may be left behind.
    touched: bool,
    /// Removed by the user while its worker was still stopping.
    removed: bool,
    skipped: bool,
    /// Failures in a row without progress, for the pause between tries.
    attempt: u32,
    stalled: u32,
    retry_at: Option<Instant>,
    done: u64,
    total: Option<u64>,
    moved: u64,
    meter: SpeedMeter,
    last_event: Option<Instant>,
}

/// Totals over a folder's files, kept up to date on every change.
#[derive(Debug, Default)]
struct Folder {
    files: Vec<TransferId>,
    counts: FileCounts,
    running: u32,
    verifying: u32,
    retrying: u32,
    queued: u32,
    paused: u32,
    done: u64,
    total: u64,
    left_out: u32,
    last_error: Option<FailCode>,
    last_event: Option<Instant>,
}

#[derive(Debug, Default)]
struct Device {
    /// Queued and retrying transfers; ids grow, so this is first come,
    /// first served.
    queue: BTreeSet<TransferId>,
    /// Transfers with a worker.
    running: BTreeSet<TransferId>,
    /// Nothing starts before this: the device could not be reached.
    hold_until: Option<Instant>,
}

/// Limits of the queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rules {
    /// Workers per device.
    pub per_device: usize,
    pub first_retry: Duration,
    pub longest_retry: Duration,
}

impl Default for Rules {
    fn default() -> Self {
        Self {
            per_device: 2,
            first_retry: Duration::from_secs(1),
            longest_retry: Duration::from_secs(30),
        }
    }
}

/// See the module docs.
#[derive(Debug, Default)]
pub struct Machine {
    rules: Rules,
    items: BTreeMap<TransferId, Item>,
    devices: BTreeMap<SocketAddrV4, Device>,
    retrying: BTreeSet<TransferId>,
    next_id: u64,
    next_run: u64,
    effects: Vec<Effect>,
}

impl Machine {
    pub fn new(rules: Rules) -> Self {
        Self {
            rules,
            ..Self::default()
        }
    }

    // ------------------------------------------------------------ commands

    pub fn add(&mut self, spec: Spec, now: Instant) -> TransferId {
        let id = self.insert(spec, None);
        self.emit(id, now);
        self.schedule(now);
        id
    }

    /// Stops a transfer and keeps what it has. A folder: all its files.
    pub fn pause(&mut self, id: TransferId, now: Instant) {
        for id in self.family(id) {
            let state = self.items[&id].state;
            if state.is_active() {
                self.set_state(id, TransferState::Paused, now);
                self.interrupt(id);
            }
        }
        self.schedule(now);
    }

    /// Puts a paused transfer back in the queue, at its old place.
    pub fn resume(&mut self, id: TransferId, now: Instant) {
        for id in self.family(id) {
            if self.items[&id].state == TransferState::Paused {
                self.fresh_tries(id);
                self.set_state(id, TransferState::Queued, now);
            }
        }
        self.schedule(now);
    }

    /// Gives a transfer up and removes what it left.
    pub fn cancel(&mut self, id: TransferId, now: Instant) {
        for id in self.family(id) {
            if self.items[&id].state.is_finished() {
                continue;
            }
            self.set_state(id, TransferState::Cancelled, now);
            if !self.interrupt(id) {
                self.cleanup(id);
            }
        }
        self.schedule(now);
    }

    /// Tries a failed or cancelled transfer again, or one waiting for its
    /// next try right now. A folder: those of its files.
    pub fn retry(&mut self, id: TransferId, now: Instant) {
        for id in self.family(id) {
            let state = self.items[&id].state;
            if matches!(
                state,
                TransferState::Failed(_) | TransferState::Cancelled | TransferState::Retrying(_)
            ) {
                self.fresh_tries(id);
                self.set_state(id, TransferState::Queued, now);
            }
        }
        self.schedule(now);
    }

    /// Answers "it already exists": the transfer that failed with
    /// [`FailCode::AlreadyExists`] goes on with this choice. For a folder
    /// it holds for every file not finished yet.
    pub fn resolve(&mut self, id: TransferId, conflict: Conflict, now: Instant) {
        for id in self.family(id) {
            let Some(item) = self.items.get_mut(&id) else {
                continue;
            };
            let exists = item.state == TransferState::Failed(FailCode::AlreadyExists);
            if !exists && item.state.is_finished() {
                continue;
            }
            item.spec.conflict = conflict;
            if exists {
                self.fresh_tries(id);
                self.set_state(id, TransferState::Queued, now);
            }
        }
        self.schedule(now);
    }

    /// Takes a finished transfer (done, failed, cancelled) off the list;
    /// what a failed one left is removed. A folder goes with its files,
    /// once all are finished. False when it cannot be removed.
    pub fn remove(&mut self, id: TransferId, now: Instant) -> bool {
        match self.items.get(&id) {
            Some(item) if item.parent.is_none() && !item.removed => {}
            _ => return false,
        }
        if !self.state_of(id).is_finished() {
            return false;
        }
        for member in self.family(id).into_iter().chain([id]) {
            self.drop_item(member);
        }
        self.effects.push(Effect::Event(TransferEvent::Removed(id)));
        self.schedule(now);
        true
    }

    /// Removes every finished transfer.
    pub fn remove_finished(&mut self, now: Instant) {
        let finished: Vec<TransferId> = self
            .roots()
            .filter(|id| self.state_of(*id).is_finished())
            .collect();
        for id in finished {
            self.remove(id, now);
        }
    }

    pub fn pause_all(&mut self, now: Instant) {
        for id in self.roots().collect::<Vec<_>>() {
            self.pause(id, now);
        }
    }

    pub fn resume_all(&mut self, now: Instant) {
        for id in self.roots().collect::<Vec<_>>() {
            self.resume(id, now);
        }
    }

    // ------------------------------------------------------------ workers

    /// A run's latest numbers. May come as often as wanted.
    pub fn progress(&mut self, id: TransferId, run: u64, gauge: Gauge, now: Instant) {
        let Some(item) = self.items.get_mut(&id) else {
            return;
        };
        if item.run != Some(run) {
            return;
        }
        let (old_done, old_total) = (item.done, item.total);
        item.done = gauge.done;
        item.total = gauge.total.or(item.total);
        if gauge.moved > item.moved {
            item.moved = gauge.moved;
            item.attempt = 0;
            item.stalled = 0;
        }
        item.meter.sample(gauge.moved, now);
        let (done, total) = (item.done, item.total);
        if let Some(folder) = self.folder_of(id) {
            folder.done = folder.done + done - old_done;
            folder.total = folder.total + total.unwrap_or(0) - old_total.unwrap_or(0);
        }
        let state = self.items[&id].state;
        let shown = if gauge.verifying {
            TransferState::Verifying
        } else {
            TransferState::Running
        };
        if state.is_running() && state != shown {
            self.set_state(id, shown, now);
        } else {
            self.emit_progress(id, now);
        }
    }

    /// A run ended.
    pub fn ended(&mut self, id: TransferId, run: u64, outcome: Outcome, now: Instant) {
        let Some(item) = self.items.get_mut(&id) else {
            return;
        };
        if item.run != Some(run) {
            return;
        }
        item.run = None;
        let device = item.spec.device;
        let state = item.state;
        let removed = item.removed;
        if let Some(device) = self.devices.get_mut(&device) {
            device.running.remove(&id);
        }
        match outcome {
            Outcome::Finished { skipped } => {
                // Even if it was paused or cancelled meanwhile: the file is
                // in place, and saying anything else would be wrong.
                if let Some(item) = self.items.get_mut(&id) {
                    item.skipped = skipped;
                    item.touched = false;
                }
                self.effects.push(Effect::Forget { id });
                if removed {
                    self.items.remove(&id);
                } else {
                    self.set_state(id, TransferState::Done, now);
                }
            }
            _ if state == TransferState::Cancelled => {
                self.cleanup(id);
                if removed {
                    self.effects.push(Effect::Forget { id });
                    self.items.remove(&id);
                }
            }
            Outcome::Expanded { files, left_out } => {
                self.effects.push(Effect::Forget { id });
                self.expand(id, files, left_out, state == TransferState::Paused, now);
            }
            Outcome::Stopped => {
                // Paused, or resumed before the worker had stopped.
                if state.is_running() {
                    self.set_state(id, TransferState::Queued, now);
                }
            }
            Outcome::Failed(code) => self.failed(id, code, now),
        }
        self.schedule(now);
    }

    fn failed(&mut self, id: TransferId, code: FailCode, now: Instant) {
        let rules = self.rules.clone();
        let Some(item) = self.items.get_mut(&id) else {
            return;
        };
        let state = item.state;
        let mut retry = code.is_retryable();
        if retry && state.is_running() {
            item.attempt += 1;
            if code.is_stall() {
                item.stalled += 1;
                retry = item.stalled < MAX_STALLED;
            }
        }
        if !retry {
            self.set_state(id, TransferState::Failed(code), now);
        } else if state.is_running() {
            let at = now + backoff(item.attempt, rules.first_retry, rules.longest_retry);
            item.retry_at = Some(at);
            let device = item.spec.device;
            if code.is_network() {
                // The others would fail the same way.
                let device = self.devices.entry(device).or_default();
                device.hold_until = device.hold_until.max(Some(at));
            }
            self.set_state(id, TransferState::Retrying(code), now);
        }
        // Otherwise it was paused, or resumed, while the worker stopped:
        // the next run finds out for itself.
    }

    /// Starts what is due. Call it whenever [`next_deadline`] passed.
    ///
    /// [`next_deadline`]: Machine::next_deadline
    pub fn tick(&mut self, now: Instant) {
        self.schedule(now);
    }

    /// When [`tick`](Machine::tick) has something to do next.
    pub fn next_deadline(&self) -> Option<Instant> {
        let holds = self
            .devices
            .values()
            .filter(|d| !d.queue.is_empty() && d.running.len() < self.rules.per_device)
            .filter_map(|d| d.hold_until);
        let retries = self.retrying.iter().filter_map(|id| {
            let item = self.items.get(id)?;
            let device = self.devices.get(&item.spec.device)?;
            // With no free slot the end of a run is what matters.
            (device.running.len() < self.rules.per_device)
                .then_some(item.retry_at.max(device.hold_until))?
        });
        holds.chain(retries).min()
    }

    /// Everything to do since the last call.
    pub fn take_effects(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.effects)
    }

    // ------------------------------------------------------------ views

    pub fn spec(&self, id: TransferId) -> Option<&Spec> {
        self.items.get(&id).map(|i| &i.spec)
    }

    pub fn has_failed(&self, id: TransferId) -> bool {
        let state = self.items.get(&id).map(|i| i.state);
        matches!(state, Some(TransferState::Failed(_)))
    }

    /// Bytes shown as done so far.
    pub fn done_of(&self, id: TransferId) -> u64 {
        self.items.get(&id).map_or(0, |i| i.done)
    }

    /// Does this device have anything left to do?
    pub fn is_idle(&self, device: SocketAddrV4) -> bool {
        self.devices
            .get(&device)
            .is_none_or(|d| d.queue.is_empty() && d.running.is_empty())
    }

    /// The transfers the user started, oldest first (a folder is one).
    pub fn views(&self, now: Instant) -> Vec<TransferView> {
        self.roots().map(|id| self.view(id, now)).collect()
    }

    /// The files of a folder.
    pub fn children(&self, id: TransferId, now: Instant) -> Vec<TransferView> {
        match self.items.get(&id).and_then(|i| i.folder.as_ref()) {
            Some(folder) => folder.files.iter().map(|id| self.view(*id, now)).collect(),
            None => Vec::new(),
        }
    }

    pub fn get(&self, id: TransferId, now: Instant) -> Option<TransferView> {
        self.items
            .get(&id)
            .filter(|i| !i.removed)
            .map(|_| self.view(id, now))
    }

    fn roots(&self) -> impl Iterator<Item = TransferId> + '_ {
        self.items
            .iter()
            .filter(|(_, i)| i.parent.is_none() && !i.removed)
            .map(|(id, _)| *id)
    }

    /// A folder's state sums up its files.
    fn state_of(&self, id: TransferId) -> TransferState {
        let Some(item) = self.items.get(&id) else {
            return TransferState::Cancelled;
        };
        let Some(f) = &item.folder else {
            return item.state;
        };
        let error = f.last_error.unwrap_or(FailCode::Internal);
        if f.running > 0 {
            TransferState::Running
        } else if f.verifying > 0 {
            TransferState::Verifying
        } else if f.retrying > 0 {
            TransferState::Retrying(error)
        } else if f.queued > 0 {
            TransferState::Queued
        } else if f.paused > 0 {
            TransferState::Paused
        } else if f.counts.failed > 0 {
            TransferState::Failed(error)
        } else if f.counts.cancelled > 0 {
            TransferState::Cancelled
        } else {
            TransferState::Done
        }
    }

    fn view(&self, id: TransferId, now: Instant) -> TransferView {
        let item = &self.items[&id];
        let state = self.state_of(id);
        let (done, total, speed, retry_at) = match &item.folder {
            None => {
                let speed = item
                    .state
                    .is_running()
                    .then(|| item.meter.speed())
                    .flatten();
                (item.done, item.total, speed, item.retry_at)
            }
            Some(f) => {
                let running = self.devices.get(&item.spec.device).map(|d| &d.running);
                let speed = running
                    .into_iter()
                    .flatten()
                    .filter_map(|run| self.items.get(run))
                    .filter(|i| i.parent == Some(id) && i.state.is_running())
                    .filter_map(|i| i.meter.speed())
                    .reduce(|a, b| a + b);
                let retry_at = self
                    .retrying
                    .iter()
                    .filter_map(|r| self.items.get(r))
                    .filter(|i| i.parent == Some(id))
                    .filter_map(|i| i.retry_at)
                    .min();
                (f.done, Some(f.total), speed, retry_at)
            }
        };
        let left = total.map(|t| t.saturating_sub(done));
        TransferView {
            id,
            parent: item.parent,
            direction: item.spec.direction,
            device: item.spec.device,
            share: item.spec.share.clone(),
            remote: item.spec.remote.clone(),
            local: item.spec.local.clone(),
            kind: item.spec.kind,
            state,
            skipped: item.skipped,
            done,
            total,
            speed: speed.map(|s| s as u64),
            time_left: speed
                .zip(left)
                .and_then(|(speed, left)| super::speed::time_left(left, speed)),
            retry_in: matches!(state, TransferState::Retrying(_))
                .then(|| retry_at.map(|at| at.saturating_duration_since(now)))
                .flatten(),
            files: item.folder.as_ref().map(|f| f.counts),
            left_out: item.folder.as_ref().map_or(0, |f| f.left_out),
        }
    }

    // ------------------------------------------------------------ inside

    /// What a command on `id` acts on: a folder's files, or the transfer.
    fn family(&self, id: TransferId) -> Vec<TransferId> {
        match self.items.get(&id) {
            Some(item) if item.removed => Vec::new(),
            Some(item) => match &item.folder {
                Some(folder) => folder.files.clone(),
                None => vec![id],
            },
            None => Vec::new(),
        }
    }

    fn folder_of(&mut self, id: TransferId) -> Option<&mut Folder> {
        let parent = self.items.get(&id)?.parent?;
        self.items.get_mut(&parent)?.folder.as_mut()
    }

    fn insert(&mut self, spec: Spec, parent: Option<TransferId>) -> TransferId {
        self.next_id += 1;
        let id = TransferId(self.next_id);
        self.devices
            .entry(spec.device)
            .or_default()
            .queue
            .insert(id);
        let total = spec.size;
        self.items.insert(
            id,
            Item {
                spec,
                parent,
                folder: None,
                state: TransferState::Queued,
                run: None,
                touched: false,
                removed: false,
                skipped: false,
                attempt: 0,
                stalled: 0,
                retry_at: None,
                done: 0,
                total,
                moved: 0,
                meter: SpeedMeter::default(),
                last_event: None,
            },
        );
        id
    }

    fn expand(
        &mut self,
        id: TransferId,
        files: Vec<Spec>,
        left_out: u32,
        paused: bool,
        now: Instant,
    ) {
        // The folder itself has no more work; its files do.
        self.retrying.remove(&id);
        if let Some(item) = self.items.get(&id) {
            if let Some(device) = self.devices.get_mut(&item.spec.device) {
                device.queue.remove(&id);
            }
        }
        let mut folder = Folder {
            left_out,
            queued: files.len() as u32,
            total: files.iter().filter_map(|f| f.size).sum(),
            ..Folder::default()
        };
        folder.counts.total = files.len() as u32;
        folder.files = files
            .into_iter()
            .map(|spec| self.insert(spec, Some(id)))
            .collect();
        if let Some(item) = self.items.get_mut(&id) {
            item.spec.kind = EntryKind::Dir;
            item.touched = false;
            item.folder = Some(folder);
        }
        let state = self.state_of(id);
        if let Some(item) = self.items.get_mut(&id) {
            item.state = state;
        }
        self.emit(id, now);
        if paused {
            self.pause(id, now);
        }
    }

    fn drop_item(&mut self, id: TransferId) {
        self.cleanup_unless_running(id);
        let Some(item) = self.items.get_mut(&id) else {
            return;
        };
        if item.run.is_some() {
            // Its worker is still stopping: `ended` finishes the job.
            item.removed = true;
            item.parent = None;
            item.folder = None;
        } else {
            self.effects.push(Effect::Forget { id });
            self.items.remove(&id);
        }
    }

    /// Starts counting tries anew, also for the device: the user wants it
    /// now.
    fn fresh_tries(&mut self, id: TransferId) {
        if let Some(item) = self.items.get_mut(&id) {
            item.attempt = 0;
            item.stalled = 0;
            let device = item.spec.device;
            if let Some(device) = self.devices.get_mut(&device) {
                device.hold_until = None;
            }
        }
    }

    /// True if there is a worker to stop.
    fn interrupt(&mut self, id: TransferId) -> bool {
        let running = self.items.get(&id).is_some_and(|i| i.run.is_some());
        if running {
            self.effects.push(Effect::Interrupt { id });
        }
        running
    }

    fn cleanup_unless_running(&mut self, id: TransferId) {
        if self.items.get(&id).is_some_and(|i| i.run.is_none()) {
            self.cleanup(id);
        }
    }

    fn cleanup(&mut self, id: TransferId) {
        let Some(item) = self.items.get_mut(&id) else {
            return;
        };
        if std::mem::take(&mut item.touched) {
            let old = std::mem::take(&mut item.done);
            self.effects.push(Effect::Cleanup { id });
            if let Some(folder) = self.folder_of(id) {
                folder.done -= old;
            }
        }
    }

    /// The only place where a state changes: keeps the queue, the folder's
    /// totals and the events in step.
    fn set_state(&mut self, id: TransferId, state: TransferState, now: Instant) {
        let Some(item) = self.items.get_mut(&id) else {
            return;
        };
        let old = std::mem::replace(&mut item.state, state);
        if !matches!(state, TransferState::Retrying(_)) {
            item.retry_at = None;
        }
        if state == TransferState::Done && !item.skipped {
            let done = item.total.unwrap_or(item.done);
            let before = std::mem::replace(&mut item.done, done);
            if let Some(folder) = self.folder_of(id) {
                folder.done = folder.done + done - before;
            }
        }
        let (device, skipped) = {
            let item = &self.items[&id];
            (item.spec.device, item.skipped)
        };
        let device = self.devices.entry(device).or_default();
        if matches!(state, TransferState::Queued | TransferState::Retrying(_)) {
            device.queue.insert(id);
        } else {
            device.queue.remove(&id);
        }
        if matches!(state, TransferState::Retrying(_)) {
            self.retrying.insert(id);
        } else {
            self.retrying.remove(&id);
        }
        if let Some(folder) = self.folder_of(id) {
            *folder.count(old, false) -= 1;
            *folder.count(state, skipped) += 1;
            if let TransferState::Failed(code) | TransferState::Retrying(code) = state {
                folder.last_error = Some(code);
            }
        }
        if old != state {
            self.emit(id, now);
        }
    }

    /// Starts as many due transfers as there are free slots.
    fn schedule(&mut self, now: Instant) {
        let mut starts = Vec::new();
        for device in self.devices.values_mut() {
            if device.hold_until.is_some_and(|at| at > now) {
                continue;
            }
            device.hold_until = None;
            while device.running.len() < self.rules.per_device {
                let due = device.queue.iter().copied().find(|id| {
                    self.items
                        .get(id)
                        .is_some_and(|i| i.run.is_none() && i.retry_at.is_none_or(|at| at <= now))
                });
                let Some(id) = due else { break };
                device.queue.remove(&id);
                device.running.insert(id);
                starts.push(id);
            }
        }
        for id in starts {
            self.next_run += 1;
            let run = self.next_run;
            if let Some(item) = self.items.get_mut(&id) {
                item.run = Some(run);
                item.touched = true;
                item.moved = 0;
                item.meter = SpeedMeter::default();
            }
            self.effects.push(Effect::Start { id, run });
            self.set_state(id, TransferState::Running, now);
        }
    }

    // ------------------------------------------------------------ events

    /// An event now; a file's folder gets one too.
    fn emit(&mut self, id: TransferId, now: Instant) {
        let Some(item) = self.items.get_mut(&id) else {
            return;
        };
        if item.removed {
            return;
        }
        item.last_event = Some(now);
        let parent = item.parent;
        // The files of a big folder change by the thousand when it is
        // cancelled: only those that ran are worth an event.
        if parent.is_none() || item.touched || item.run.is_some() {
            let view = self.view(id, now);
            self.effects
                .push(Effect::Event(TransferEvent::Changed(view)));
        }
        if let Some(parent) = parent {
            self.emit_folder(parent, now);
        }
    }

    /// An event if the last one is long enough ago.
    fn emit_progress(&mut self, id: TransferId, now: Instant) {
        let due = |last: Option<Instant>| {
            last.is_none_or(|t| now.saturating_duration_since(t) >= EVENT_EVERY)
        };
        let Some(item) = self.items.get_mut(&id) else {
            return;
        };
        if item.state.is_running() && !item.removed && due(item.last_event) {
            item.last_event = Some(now);
            let parent = item.parent;
            let view = self.view(id, now);
            self.effects
                .push(Effect::Event(TransferEvent::Changed(view)));
            if let Some(parent) = parent {
                self.emit_folder(parent, now);
            }
        }
    }

    /// The folder's own event: at once when its state changed, else at
    /// most every [`EVENT_EVERY`].
    fn emit_folder(&mut self, id: TransferId, now: Instant) {
        let state = self.state_of(id);
        let Some(item) = self.items.get_mut(&id) else {
            return;
        };
        let changed = std::mem::replace(&mut item.state, state) != state;
        let Some(folder) = item.folder.as_mut() else {
            return;
        };
        let due = folder
            .last_event
            .is_none_or(|t| now.saturating_duration_since(t) >= EVENT_EVERY);
        if changed || due {
            folder.last_event = Some(now);
            let view = self.view(id, now);
            self.effects
                .push(Effect::Event(TransferEvent::Changed(view)));
        }
    }
}

impl Folder {
    fn count(&mut self, state: TransferState, skipped: bool) -> &mut u32 {
        match state {
            TransferState::Queued => &mut self.queued,
            TransferState::Running => &mut self.running,
            TransferState::Verifying => &mut self.verifying,
            TransferState::Paused => &mut self.paused,
            TransferState::Retrying(_) => &mut self.retrying,
            TransferState::Done if skipped => &mut self.counts.skipped,
            TransferState::Done => &mut self.counts.done,
            TransferState::Failed(_) => &mut self.counts.failed,
            TransferState::Cancelled => &mut self.counts.cancelled,
        }
    }
}

#[cfg(test)]
#[path = "machine_tests.rs"]
mod tests;
