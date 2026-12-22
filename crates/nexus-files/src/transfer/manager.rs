//! The threads around the state machine: one that runs its effects and
//! delivers events, one per running transfer, and one that cleans up after
//! cancelled ones. The app only touches the machine behind a lock that is
//! never held during I/O.

use std::collections::HashMap;
use std::fmt;
use std::net::SocketAddrV4;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::path::PathBuf;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use nexus_core::files::{EntryKind, PathError, RelPath};

use super::local::{Claims, Holder};
use super::machine::{backoff, Effect, Gauge, Machine, Outcome, Rules, Spec};
use super::worker::{Job, Report, Run};
use super::{Conflict, Direction, FailCode, TransferEvent, TransferId, TransferView};
use crate::client::{CancelToken, ClientOptions, FileClient};

/// How often running transfers are looked at.
const SAMPLE: Duration = Duration::from_millis(100);

/// How long [`TransferManager`] waits for its workers when dropped; one
/// that is still connecting may need longer and ends by itself.
const FAREWELL: Duration = Duration::from_secs(3);

/// Tries to drop a cancelled upload's partial on the server, about a
/// minute in all.
const CLEAN_TRIES: u32 = 7;

/// Called for every event, on the queue's own thread: do not block there.
pub type Notify = Arc<dyn Fn(TransferEvent) + Send + Sync>;

#[derive(Debug, Clone, Default)]
pub struct ManagerOptions {
    pub client: ClientOptions,
    pub rules: Rules,
}

/// A file or folder to fetch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Download {
    pub device: SocketAddrV4,
    pub share: String,
    /// Inside the share; `""` (with [`EntryKind::Dir`]) is all of it, into
    /// a folder named like the share's id.
    pub path: String,
    pub kind: EntryKind,
    /// The local folder it goes into, under its own name.
    pub into: PathBuf,
    pub conflict: Conflict,
}

/// A file or folder to send (the queue finds out which).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Upload {
    pub device: SocketAddrV4,
    pub share: String,
    /// The folder inside the share it goes into, under its own name; `""`
    /// is the share itself.
    pub into: String,
    pub local: PathBuf,
    pub conflict: Conflict,
}

/// Why a transfer cannot even be queued.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AddError {
    /// The path or name is not allowed in a share.
    InvalidPath(PathError),
    /// It has no name to use on the other side (a whole drive, the share's
    /// folder as a file), or the name is not Unicode.
    NoName,
}

impl fmt::Display for AddError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AddError::InvalidPath(e) => write!(f, "invalid path: {e}"),
            AddError::NoName => write!(f, "no usable name"),
        }
    }
}

impl std::error::Error for AddError {}

impl From<PathError> for AddError {
    fn from(e: PathError) -> Self {
        AddError::InvalidPath(e)
    }
}

/// The transfer queue. See the module docs.
pub struct TransferManager {
    shared: Arc<Shared>,
    threads: Vec<JoinHandle<()>>,
}

struct Shared {
    options: ManagerOptions,
    notify: Notify,
    claims: Claims,
    state: Mutex<State>,
    wake: Condvar,
    cleaner: Cleaner,
}

struct State {
    machine: Machine,
    /// What the transfers without a run remember.
    jobs: HashMap<TransferId, Job>,
    runs: HashMap<TransferId, Handle>,
    messages: Vec<Message>,
    /// Open connections for the next runs.
    idle: Vec<FileClient>,
    /// A command changed something.
    changed: bool,
    stopping: bool,
    /// Nobody reads messages any more.
    stopped: bool,
}

struct Handle {
    run: u64,
    token: CancelToken,
    gauge: Arc<Mutex<Gauge>>,
}

enum Message {
    Gauge {
        id: TransferId,
        run: u64,
        gauge: Gauge,
    },
    Ended {
        id: TransferId,
        run: u64,
        job: Box<Job>,
        client: Option<FileClient>,
        outcome: Outcome,
    },
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn send(&self, message: Message) {
        let mut state = self.state();
        if state.stopped {
            if let Message::Ended { mut job, .. } = message {
                drop(state);
                let _ = job.discard_local();
            }
            return;
        }
        state.messages.push(message);
        self.wake.notify_all();
    }
}

impl TransferManager {
    /// Starts the queue's threads.
    pub fn start(options: ManagerOptions, notify: Notify) -> std::io::Result<Self> {
        let shared = Arc::new(Shared {
            notify,
            claims: Claims::default(),
            state: Mutex::new(State {
                machine: Machine::new(options.rules.clone()),
                jobs: HashMap::new(),
                runs: HashMap::new(),
                messages: Vec::new(),
                idle: Vec::new(),
                changed: false,
                stopping: false,
                stopped: false,
            }),
            wake: Condvar::new(),
            cleaner: Cleaner::default(),
            options,
        });
        let mut manager = Self {
            shared,
            threads: Vec::new(),
        };
        for (name, job) in [
            ("nexus-files-queue", queue as fn(Arc<Shared>)),
            ("nexus-files-clean", clean),
        ] {
            let shared = manager.shared.clone();
            // On an error, dropping `manager` stops what already runs.
            let thread = thread::Builder::new()
                .name(name.into())
                .spawn(move || job(shared))?;
            manager.threads.push(thread);
        }
        Ok(manager)
    }

    /// Queues a download.
    pub fn download(&self, download: Download) -> Result<TransferId, AddError> {
        let remote = RelPath::parse(&download.path)?;
        let name = match (remote.name(), download.kind) {
            (Some(name), _) => name.to_string(),
            (None, EntryKind::Dir) => {
                nexus_core::files::validate_name(&download.share)?;
                download.share.clone()
            }
            (None, EntryKind::File) => return Err(AddError::NoName),
        };
        Ok(self.add(Spec {
            direction: Direction::Download,
            device: download.device,
            share: download.share,
            remote: remote.to_string(),
            local: download.into.join(name),
            kind: download.kind,
            conflict: download.conflict,
            size: None,
        }))
    }

    /// Queues an upload.
    pub fn upload(&self, upload: Upload) -> Result<TransferId, AddError> {
        let name = upload
            .local
            .file_name()
            .and_then(|n| n.to_str())
            .ok_or(AddError::NoName)?;
        let remote = RelPath::parse(&upload.into)?.join(name)?;
        Ok(self.add(Spec {
            direction: Direction::Upload,
            device: upload.device,
            share: upload.share,
            remote: remote.to_string(),
            local: upload.local,
            kind: EntryKind::File,
            conflict: upload.conflict,
            size: None,
        }))
    }

    fn add(&self, spec: Spec) -> TransferId {
        self.command(|m, now| m.add(spec, now))
    }

    /// Stops a transfer and keeps what it has.
    pub fn pause(&self, id: TransferId) {
        self.command(|m, now| m.pause(id, now));
    }

    /// Goes on with a paused transfer.
    pub fn resume(&self, id: TransferId) {
        self.command(|m, now| m.resume(id, now));
    }

    pub fn pause_all(&self) {
        self.command(Machine::pause_all);
    }

    pub fn resume_all(&self) {
        self.command(Machine::resume_all);
    }

    /// Gives a transfer up and removes what it left, here and there.
    pub fn cancel(&self, id: TransferId) {
        self.command(|m, now| m.cancel(id, now));
    }

    /// Tries a failed or cancelled transfer again; one that waits for its
    /// next try, right now.
    pub fn retry(&self, id: TransferId) {
        self.command(|m, now| m.retry(id, now));
    }

    /// Answers [`FailCode::AlreadyExists`]. On a folder: for all its files
    /// that are not finished.
    pub fn resolve(&self, id: TransferId, conflict: Conflict) {
        self.command(|m, now| m.resolve(id, conflict, now));
    }

    /// Takes a finished transfer off the list; false if it is not
    /// finished (cancel it first) or belongs to a folder.
    pub fn remove(&self, id: TransferId) -> bool {
        self.command(|m, now| m.remove(id, now))
    }

    pub fn remove_finished(&self) {
        self.command(Machine::remove_finished);
    }

    /// The whole list, oldest first; a folder is one entry.
    pub fn snapshot(&self) -> Vec<TransferView> {
        self.shared.state().machine.views(Instant::now())
    }

    /// The files of a folder.
    pub fn children(&self, id: TransferId) -> Vec<TransferView> {
        self.shared.state().machine.children(id, Instant::now())
    }

    pub fn get(&self, id: TransferId) -> Option<TransferView> {
        self.shared.state().machine.get(id, Instant::now())
    }

    fn command<T>(&self, action: impl FnOnce(&mut Machine, Instant) -> T) -> T {
        let mut state = self.shared.state();
        let result = action(&mut state.machine, Instant::now());
        state.changed = true;
        self.shared.wake.notify_all();
        result
    }
}

impl Drop for TransferManager {
    fn drop(&mut self) {
        self.shared.state().stopping = true;
        self.shared.wake.notify_all();
        self.shared.cleaner.stop();
        for thread in self.threads.drain(..) {
            let _ = thread.join();
        }
    }
}

// ---------------------------------------------------------------- queue

fn queue(shared: Arc<Shared>) {
    let mut state = shared.state();
    while !state.stopping {
        state.changed = false;
        let now = Instant::now();
        for message in std::mem::take(&mut state.messages) {
            receive(&mut state, message, now);
        }
        let State { machine, runs, .. } = &mut *state;
        for (id, handle) in runs.iter() {
            let gauge = *handle.gauge.lock().unwrap_or_else(|e| e.into_inner());
            machine.progress(*id, handle.run, gauge, now);
        }
        machine.tick(now);

        let mut events = Vec::new();
        for effect in state.machine.take_effects() {
            match effect {
                Effect::Event(event) => events.push(event),
                Effect::Start { id, run } => start(&shared, &mut state, id, run),
                Effect::Interrupt { id } => {
                    if let Some(handle) = state.runs.get(&id) {
                        handle.token.cancel();
                    }
                }
                Effect::Cleanup { id } => {
                    if let Some(job) = state.jobs.remove(&id) {
                        shared.cleaner.add(job);
                    }
                }
                Effect::Forget { id } => {
                    state.jobs.remove(&id);
                }
            }
        }
        // No connections kept open for nothing.
        let State { machine, idle, .. } = &mut *state;
        idle.retain(|client| !machine.is_idle(client.server()));

        if !events.is_empty() {
            // The callback may call the manager.
            drop(state);
            for event in events {
                (shared.notify)(event);
            }
            state = shared.state();
            continue;
        }
        if state.changed || !state.messages.is_empty() || state.stopping {
            continue;
        }
        let sample = (!state.runs.is_empty()).then_some(SAMPLE);
        let deadline = state
            .machine
            .next_deadline()
            .map(|at| at.saturating_duration_since(Instant::now()));
        state = match sample.into_iter().chain(deadline).min() {
            Some(time) => {
                let waited = shared.wake.wait_timeout(state, time);
                waited.unwrap_or_else(|e| e.into_inner()).0
            }
            None => shared.wake.wait(state).unwrap_or_else(|e| e.into_inner()),
        };
    }
    farewell(&shared, state);
}

fn receive(state: &mut State, message: Message, now: Instant) {
    match message {
        Message::Gauge { id, run, gauge } => state.machine.progress(id, run, gauge, now),
        Message::Ended {
            id,
            run,
            job,
            client,
            outcome,
        } => {
            if let Some(handle) = state.runs.remove(&id) {
                let gauge = *handle.gauge.lock().unwrap_or_else(|e| e.into_inner());
                state.machine.progress(id, run, gauge, now);
            }
            state.idle.extend(client);
            state.machine.ended(id, run, outcome, now);
            let mut job = *job;
            if state.machine.has_failed(id) {
                job.hold(Holder::Failed);
            }
            state.jobs.insert(id, job);
        }
    }
}

/// Starts a worker thread.
fn start(shared: &Arc<Shared>, state: &mut State, id: TransferId, run: u64) {
    let Some(spec) = state.machine.spec(id).cloned() else {
        return;
    };
    let mut client = match state.idle.iter().position(|c| c.server() == spec.device) {
        Some(at) => state.idle.swap_remove(at),
        None => FileClient::new(spec.device, shared.options.client.clone()),
    };
    let token = CancelToken::new();
    client.set_cancel_token(token.clone());
    let gauge = Arc::new(Mutex::new(Gauge {
        done: state.machine.done_of(id),
        ..Gauge::default()
    }));
    state.runs.insert(
        id,
        Handle {
            run,
            token,
            gauge: gauge.clone(),
        },
    );
    let tell = shared.clone();
    let mut work = Run {
        spec,
        job: state.jobs.remove(&id).unwrap_or_default(),
        client,
        claims: shared.claims.clone(),
        report: Report {
            gauge,
            changed: Box::new(move |gauge| tell.send(Message::Gauge { id, run, gauge })),
        },
    };
    let shared = shared.clone();
    let done = shared.clone();
    let spawned = thread::Builder::new()
        .name("nexus-files-transfer".into())
        .spawn(move || {
            let outcome = catch_unwind(AssertUnwindSafe(|| work.go()))
                .unwrap_or(Outcome::Failed(FailCode::Internal));
            let keep = matches!(outcome, Outcome::Finished { .. } | Outcome::Expanded { .. });
            let Run { job, client, .. } = work;
            done.send(Message::Ended {
                id,
                run,
                job: Box::new(job),
                client: keep.then_some(client),
                outcome,
            });
        });
    if spawned.is_err() {
        // Out of threads: the next pass reads this.
        state.messages.push(Message::Ended {
            id,
            run,
            job: Box::default(),
            client: None,
            outcome: Outcome::Failed(FailCode::Internal),
        });
    }
}

/// Stops the workers and removes the local partial files: nobody will go
/// on with them.
fn farewell(shared: &Shared, mut state: MutexGuard<'_, State>) {
    for handle in state.runs.values() {
        handle.token.cancel();
    }
    let end = Instant::now() + FAREWELL;
    let mut jobs: Vec<Job> = state.jobs.drain().map(|(_, job)| job).collect();
    loop {
        for message in std::mem::take(&mut state.messages) {
            if let Message::Ended { id, job, .. } = message {
                state.runs.remove(&id);
                jobs.push(*job);
            }
        }
        let left = end.saturating_duration_since(Instant::now());
        if state.runs.is_empty() || left.is_zero() {
            break;
        }
        let waited = shared.wake.wait_timeout(state, left);
        state = waited.unwrap_or_else(|e| e.into_inner()).0;
    }
    state.stopped = true;
    drop(state);
    for mut job in jobs {
        let _ = job.discard_local();
    }
}

// ---------------------------------------------------------------- cleanup

/// Cancelled transfers whose remains must go.
#[derive(Default)]
struct Cleaner {
    state: Mutex<CleanerState>,
    wake: Condvar,
}

#[derive(Default)]
struct CleanerState {
    tasks: Vec<Task>,
    stop: bool,
    /// Ends the call to a server that is running.
    token: CancelToken,
}

struct Task {
    job: Job,
    tries: u32,
    due: Instant,
}

impl Cleaner {
    fn state(&self) -> MutexGuard<'_, CleanerState> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn add(&self, mut job: Job) {
        job.hold(Holder::Cleanup);
        self.state().tasks.push(Task {
            job,
            tries: 0,
            due: Instant::now(),
        });
        self.wake.notify_all();
    }

    fn stop(&self) {
        let mut state = self.state();
        state.stop = true;
        state.token.cancel();
        self.wake.notify_all();
    }
}

fn clean(shared: Arc<Shared>) {
    let cleaner = &shared.cleaner;
    let mut state = cleaner.state();
    loop {
        let now = Instant::now();
        let stop = state.stop;
        let next = state.tasks.iter().position(|t| stop || t.due <= now);
        if let Some(at) = next {
            let mut task = state.tasks.swap_remove(at);
            let token = state.token.clone();
            drop(state);
            let clean = clean_one(&mut task, &shared.options.client, token);
            state = cleaner.state();
            task.tries += 1;
            if !clean && !stop && task.tries < CLEAN_TRIES {
                let pause = backoff(task.tries, Duration::from_secs(1), Duration::from_secs(30));
                task.due = Instant::now() + pause;
                state.tasks.push(task);
            }
            continue;
        }
        if stop {
            return;
        }
        let deadline = state.tasks.iter().map(|t| t.due).min();
        state = match deadline {
            Some(at) => {
                let waited = cleaner
                    .wake
                    .wait_timeout(state, at.saturating_duration_since(now));
                waited.unwrap_or_else(|e| e.into_inner()).0
            }
            None => cleaner.wake.wait(state).unwrap_or_else(|e| e.into_inner()),
        };
    }
}

/// False to try again later.
fn clean_one(task: &mut Task, options: &ClientOptions, token: CancelToken) -> bool {
    let local = task.job.discard_local().is_ok();
    let Some((spec, remote)) = task.job.left_on_server() else {
        return local;
    };
    let mut client = FileClient::new(spec.device, options.clone());
    client.set_cancel_token(token);
    match client.upload_cancel(&spec.share, &remote) {
        Ok(()) => local,
        // Busy: the server has not noticed yet that the upload stopped.
        Err(e) => !FailCode::from(e).is_retryable() && local,
    }
}
