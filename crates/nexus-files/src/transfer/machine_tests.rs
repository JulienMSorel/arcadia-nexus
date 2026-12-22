//! Every transition of the queue, with a made-up clock.

use super::*;
use crate::client::NetworkError;
use nexus_core::files::ErrorCode;

const SEC: Duration = Duration::from_secs(1);
const CUT: FailCode = FailCode::Network(NetworkError::Closed);
const DOWN: FailCode = FailCode::Network(NetworkError::Connect);
const STOPPED: Outcome = Outcome::Stopped;
const FINISHED: Outcome = Outcome::Finished { skipped: false };

/// A machine with a clock and the workers it asked for.
struct Sim {
    m: Machine,
    now: Instant,
    runs: BTreeMap<TransferId, u64>,
    /// Effects other than events since the last [`Sim::did`].
    did: Vec<Effect>,
    events: Vec<TransferEvent>,
}

impl Sim {
    fn new() -> Self {
        Self {
            m: Machine::new(Rules::default()),
            now: Instant::now(),
            runs: BTreeMap::new(),
            did: Vec::new(),
            events: Vec::new(),
        }
    }

    fn settle(&mut self) {
        for effect in self.m.take_effects() {
            match effect {
                Effect::Event(e) => self.events.push(e),
                Effect::Start { id, run } => {
                    assert!(
                        self.runs.insert(id, run).is_none(),
                        "two runs of {id} at once"
                    );
                    self.did.push(Effect::Start { id, run });
                }
                other => self.did.push(other),
            }
        }
        self.check();
    }

    /// The folder totals always equal a recount of its files.
    fn check(&self) {
        for (id, item) in &self.m.items {
            let Some(f) = &item.folder else { continue };
            let files: Vec<&Item> = f.files.iter().map(|c| &self.m.items[c]).collect();
            let count =
                |test: &dyn Fn(&Item) -> bool| files.iter().filter(|i| test(i)).count() as u32;
            assert_eq!(f.done, files.iter().map(|i| i.done).sum::<u64>(), "{id}");
            assert_eq!(f.total, files.iter().filter_map(|i| i.total).sum::<u64>());
            assert_eq!(f.running, count(&|i| i.state == TransferState::Running));
            assert_eq!(f.verifying, count(&|i| i.state == TransferState::Verifying));
            assert_eq!(f.queued, count(&|i| i.state == TransferState::Queued));
            assert_eq!(f.paused, count(&|i| i.state == TransferState::Paused));
            assert_eq!(
                f.retrying,
                count(&|i| matches!(i.state, TransferState::Retrying(_)))
            );
            let c = f.counts;
            assert_eq!(c.total, files.len() as u32);
            assert_eq!(
                c.done,
                count(&|i| i.state == TransferState::Done && !i.skipped)
            );
            assert_eq!(c.skipped, count(&|i| i.skipped));
            assert_eq!(
                c.failed,
                count(&|i| matches!(i.state, TransferState::Failed(_)))
            );
            assert_eq!(c.cancelled, count(&|i| i.state == TransferState::Cancelled));
        }
        for device in self.m.devices.values() {
            assert!(device.running.len() <= self.m.rules.per_device);
        }
    }

    fn did(&mut self) -> Vec<Effect> {
        self.settle();
        std::mem::take(&mut self.did)
    }

    fn add(&mut self) -> TransferId {
        self.add_to(1)
    }

    fn add_to(&mut self, device: u8) -> TransferId {
        let id = self.m.add(spec(device, Some(100)), self.now);
        self.settle();
        id
    }

    fn pass(&mut self, time: Duration) {
        self.now += time;
        self.m.tick(self.now);
        self.settle();
    }

    fn state(&self, id: TransferId) -> TransferState {
        self.view(id).state
    }

    fn view(&self, id: TransferId) -> TransferView {
        self.m.get(id, self.now).expect("in the list")
    }

    fn progress(&mut self, id: TransferId, done: u64, moved: u64) {
        self.gauge(id, done, moved, false);
    }

    fn gauge(&mut self, id: TransferId, done: u64, moved: u64, verifying: bool) {
        let gauge = Gauge {
            done,
            total: Some(100),
            moved,
            verifying,
        };
        self.m.progress(id, self.runs[&id], gauge, self.now);
        self.settle();
    }

    fn end(&mut self, id: TransferId, outcome: Outcome) {
        let run = self.runs.remove(&id).expect("a run");
        self.m.ended(id, run, outcome, self.now);
        self.settle();
    }

    fn fail(&mut self, id: TransferId, code: FailCode) {
        self.end(id, Outcome::Failed(code));
    }

    fn runs(&self, id: TransferId) -> bool {
        self.runs.contains_key(&id)
    }

    /// A folder transfer whose scan found `files` files of 100 bytes.
    fn folder(&mut self, files: usize) -> (TransferId, Vec<TransferId>) {
        let id = self.add();
        self.end(
            id,
            Outcome::Expanded {
                files: vec![spec(1, Some(100)); files],
                left_out: 1,
            },
        );
        let children = self.m.children(id, self.now);
        (id, children.iter().map(|c| c.id).collect())
    }
}

fn spec(device: u8, size: Option<u64>) -> Spec {
    Spec {
        direction: Direction::Download,
        device: SocketAddrV4::new([100, 64, 0, device].into(), 41642),
        share: "s".into(),
        remote: "a".into(),
        local: "a".into(),
        kind: EntryKind::File,
        conflict: Conflict::Ask,
        size,
    }
}

fn cleaned(effects: &[Effect], id: TransferId) -> bool {
    effects.contains(&Effect::Cleanup { id })
}

fn interrupted(effects: &[Effect], id: TransferId) -> bool {
    effects.contains(&Effect::Interrupt { id })
}

#[test]
fn from_queued_to_done() {
    let mut s = Sim::new();
    let id = s.add();
    assert_eq!(s.state(id), TransferState::Running);
    assert!(s.runs(id));
    s.progress(id, 50, 50);
    s.gauge(id, 100, 100, true);
    assert_eq!(s.state(id), TransferState::Verifying);
    // Starting again (the remote file changed) goes back to running.
    s.gauge(id, 0, 100, false);
    assert_eq!(s.state(id), TransferState::Running);
    s.did();
    s.end(id, FINISHED);
    let v = s.view(id);
    assert_eq!(
        (v.state, v.done, v.skipped),
        (TransferState::Done, 100, false)
    );
    assert_eq!(v.speed, None);
    assert_eq!(s.did(), [Effect::Forget { id }]);
    assert!(s.m.is_idle(v.device));
}

#[test]
fn at_most_two_at_once_per_device_in_order() {
    let mut s = Sim::new();
    let ids: Vec<_> = (0..4).map(|_| s.add()).collect();
    let other = s.add_to(2);
    assert!(s.runs(ids[0]) && s.runs(ids[1]) && s.runs(other));
    assert_eq!(s.state(ids[2]), TransferState::Queued);
    s.end(ids[1], FINISHED);
    assert!(s.runs(ids[2]) && !s.runs(ids[3]));
    s.end(ids[0], Outcome::Finished { skipped: true });
    assert!(s.view(ids[0]).skipped);
    assert!(s.runs(ids[3]));
}

#[test]
fn pause_and_resume_in_each_state() {
    let mut s = Sim::new();
    let (a, b, c) = (s.add(), s.add(), s.add());
    // Queued.
    s.m.pause(c, s.now);
    s.settle();
    assert_eq!(s.state(c), TransferState::Paused);
    // Running: paused at once, the slot is free when the worker ended.
    s.did();
    s.m.pause(a, s.now);
    assert!(interrupted(&s.did(), a));
    assert_eq!(s.state(a), TransferState::Paused);
    s.m.resume(c, s.now);
    s.settle();
    assert_eq!(s.state(c), TransferState::Queued);
    s.end(a, STOPPED);
    assert_eq!(s.state(a), TransferState::Paused);
    assert!(s.runs(c));
    // Verifying.
    s.gauge(b, 100, 100, true);
    s.m.pause(b, s.now);
    s.settle();
    s.end(b, STOPPED);
    assert_eq!(s.state(b), TransferState::Paused);
    assert_eq!(s.view(b).done, 100);
    // Resumed: back in its place.
    s.m.resume(a, s.now);
    s.settle();
    assert!(s.runs(a));
    // Paused and finished ones do not change.
    s.end(a, FINISHED);
    s.m.pause(a, s.now);
    s.m.resume(a, s.now);
    s.m.pause(b, s.now);
    s.settle();
    assert_eq!(s.state(a), TransferState::Done);
    assert_eq!(s.state(b), TransferState::Paused);
}

#[test]
fn resuming_before_the_worker_stopped_waits_for_it() {
    let mut s = Sim::new();
    let id = s.add();
    s.m.pause(id, s.now);
    s.m.resume(id, s.now);
    s.settle(); // panics on a second run
    assert_eq!(s.state(id), TransferState::Queued);
    s.end(id, STOPPED);
    assert_eq!(s.state(id), TransferState::Running);
    assert!(s.runs(id));
}

#[test]
fn a_worker_that_finished_anyway_counts() {
    let mut s = Sim::new();
    for command in [Machine::pause, Machine::cancel] {
        let id = s.add();
        command(&mut s.m, id, s.now);
        s.did();
        s.end(id, FINISHED);
        assert_eq!(s.state(id), TransferState::Done);
        assert!(!cleaned(&s.did(), id));
    }
}

#[test]
fn backoff_grows_to_thirty_seconds() {
    let secs: Vec<u64> = (1..=8)
        .map(|n| backoff(n, SEC, SEC * 30).as_secs())
        .collect();
    assert_eq!(secs, [1, 2, 4, 8, 16, 30, 30, 30]);
    assert_eq!(backoff(1000, SEC, SEC * 30), SEC * 30);
}

#[test]
fn a_device_that_cannot_be_reached_is_tried_for_ever() {
    let mut s = Sim::new();
    let id = s.add();
    for wait in [1, 2, 4, 8, 16, 30, 30, 30, 30, 30, 30, 30, 30] {
        s.fail(id, DOWN);
        assert_eq!(s.state(id), TransferState::Retrying(DOWN));
        assert_eq!(s.view(id).retry_in, Some(SEC * wait));
        assert_eq!(s.m.next_deadline(), Some(s.now + SEC * wait));
        s.pass(SEC * wait - Duration::from_millis(1));
        assert!(!s.runs(id));
        s.pass(Duration::from_millis(1));
        assert!(s.runs(id));
    }
    // Progress starts the pauses anew.
    s.progress(id, 10, 10);
    s.fail(id, CUT);
    assert_eq!(s.view(id).retry_in, Some(SEC));
}

#[test]
fn a_connection_that_always_breaks_without_progress_fails() {
    let mut s = Sim::new();
    let id = s.add();
    for _ in 1..MAX_STALLED {
        s.fail(id, CUT);
        assert_eq!(s.state(id), TransferState::Retrying(CUT));
        s.pass(SEC * 30);
    }
    s.fail(id, CUT);
    assert_eq!(s.state(id), TransferState::Failed(CUT));
    // Not when something moved each time.
    let id = s.add();
    for _ in 0..MAX_STALLED * 2 {
        s.progress(id, 1, 1);
        s.fail(id, CUT);
        s.pass(SEC * 30);
    }
    assert!(s.runs(id));
}

#[test]
fn a_network_failure_holds_the_whole_device() {
    let mut s = Sim::new();
    let (a, b, c) = (s.add(), s.add(), s.add());
    s.fail(a, DOWN);
    s.fail(b, DOWN);
    // c does not start only to fail the same way; another device does.
    assert_eq!(s.state(c), TransferState::Queued);
    let other = s.add_to(2);
    assert!(s.runs(other));
    s.pass(SEC);
    assert!(s.runs(a) && s.runs(b));
    // Busy concerns one file only.
    s.fail(a, FailCode::Server(ErrorCode::Busy));
    assert!(s.runs(c));
}

#[test]
fn pause_cancel_and_retry_while_waiting_to_try_again() {
    let mut s = Sim::new();
    let id = s.add();
    s.fail(id, DOWN);
    s.m.pause(id, s.now);
    s.settle();
    assert_eq!(s.state(id), TransferState::Paused);
    assert_eq!(s.view(id).retry_in, None);
    assert_eq!(s.m.next_deadline(), None);
    s.pass(SEC * 100);
    assert_eq!(s.state(id), TransferState::Paused);
    // Resumed: at once, and the pauses start from 1 s again.
    s.m.resume(id, s.now);
    s.settle();
    assert!(s.runs(id));
    s.fail(id, DOWN);
    s.pass(SEC);
    s.fail(id, DOWN);
    assert_eq!(s.view(id).retry_in, Some(SEC * 2));
    // "Try now".
    s.m.retry(id, s.now);
    s.settle();
    assert!(s.runs(id));
    s.fail(id, DOWN);
    s.did();
    s.m.cancel(id, s.now);
    assert!(cleaned(&s.did(), id));
    s.pass(SEC * 100);
    assert_eq!(s.state(id), TransferState::Cancelled);
}

#[test]
fn a_retryable_failure_while_pausing_stays_paused_a_final_one_shows() {
    let mut s = Sim::new();
    let (a, b) = (s.add(), s.add());
    s.m.pause(a, s.now);
    s.m.pause(b, s.now);
    s.settle();
    s.fail(a, CUT);
    assert_eq!(s.state(a), TransferState::Paused);
    s.fail(b, FailCode::HashMismatch);
    assert_eq!(s.state(b), TransferState::Failed(FailCode::HashMismatch));
}

#[test]
fn cancel_in_each_state() {
    let mut s = Sim::new();
    let (running, verifying, queued) = (s.add(), s.add(), s.add());
    s.did();
    // Queued: nothing was touched.
    s.m.cancel(queued, s.now);
    assert_eq!(s.did(), []);
    assert_eq!(s.state(queued), TransferState::Cancelled);
    // Running and verifying: clean up once the worker is out.
    s.gauge(verifying, 100, 100, true);
    for id in [running, verifying] {
        s.m.cancel(id, s.now);
        assert_eq!(s.did(), [Effect::Interrupt { id }]);
        assert_eq!(s.state(id), TransferState::Cancelled);
        s.end(id, STOPPED);
        assert_eq!(s.did(), [Effect::Cleanup { id }]);
        assert_eq!(s.state(id), TransferState::Cancelled);
        assert_eq!(s.view(id).done, 0);
    }
    // Paused, worker gone.
    let id = s.add();
    s.m.pause(id, s.now);
    s.settle();
    s.end(id, STOPPED);
    s.did();
    s.m.cancel(id, s.now);
    assert_eq!(s.did(), [Effect::Cleanup { id }]);
    // Paused, worker still stopping.
    let id = s.add();
    s.m.pause(id, s.now);
    s.m.cancel(id, s.now);
    assert!(!cleaned(&s.did(), id));
    s.fail(id, CUT);
    assert_eq!(s.state(id), TransferState::Cancelled);
    assert!(cleaned(&s.did(), id));
    // Finished ones stay as they are.
    let id = s.add();
    s.end(id, FINISHED);
    s.did();
    s.m.cancel(id, s.now);
    assert_eq!(s.did(), []);
    assert_eq!(s.state(id), TransferState::Done);
    assert!(s.runs.is_empty());
}

#[test]
fn retry_after_failing_and_after_cancelling() {
    let mut s = Sim::new();
    let id = s.add();
    s.fail(id, FailCode::Server(ErrorCode::NotFound));
    assert_eq!(
        s.state(id),
        TransferState::Failed(FailCode::Server(ErrorCode::NotFound))
    );
    s.pass(SEC * 100);
    assert!(!s.runs(id));
    s.did();
    s.m.retry(id, s.now);
    assert!(matches!(s.did()[..], [Effect::Start { .. }]));
    s.m.cancel(id, s.now);
    s.settle();
    s.end(id, STOPPED);
    s.did();
    // Cleaned first, then the new run.
    s.m.retry(id, s.now);
    s.settle();
    assert!(s.runs(id));
    // Cancelled and tried again before the worker stopped.
    s.m.cancel(id, s.now);
    s.m.retry(id, s.now);
    s.settle();
    s.end(id, STOPPED);
    assert!(s.runs(id));
    // Running and done: nothing to retry.
    s.m.retry(id, s.now);
    s.settle();
    s.end(id, FINISHED);
    s.m.retry(id, s.now);
    s.settle();
    assert_eq!(s.state(id), TransferState::Done);
}

#[test]
fn an_existing_target_is_asked_about() {
    let mut s = Sim::new();
    let id = s.add();
    s.fail(id, FailCode::AlreadyExists);
    assert_eq!(s.state(id), TransferState::Failed(FailCode::AlreadyExists));
    s.m.resolve(id, Conflict::Replace, s.now);
    s.settle();
    assert!(s.runs(id));
    assert_eq!(s.m.spec(id).unwrap().conflict, Conflict::Replace);
    s.end(id, FINISHED);
    s.m.resolve(id, Conflict::Skip, s.now);
    assert_eq!(s.m.spec(id).unwrap().conflict, Conflict::Replace);
}

#[test]
fn only_finished_transfers_are_removed() {
    let mut s = Sim::new();
    let (done, failed, running) = (s.add(), s.add(), s.add());
    s.end(done, FINISHED);
    s.fail(failed, FailCode::HashMismatch);
    s.did();
    assert!(!s.m.remove(running, s.now));
    assert!(s.m.remove(done, s.now));
    assert_eq!(s.did(), [Effect::Forget { id: done }]);
    // A failed one may have left a partial.
    s.m.remove_finished(s.now);
    assert_eq!(
        s.did(),
        [
            Effect::Cleanup { id: failed },
            Effect::Forget { id: failed }
        ]
    );
    assert_eq!(s.events.last(), Some(&TransferEvent::Removed(failed)));
    assert_eq!(s.m.views(s.now).len(), 1);
    assert!(!s.m.remove(done, s.now));
    // Cancelled, removed at once, the worker still stopping.
    s.m.cancel(running, s.now);
    assert!(s.m.remove(running, s.now));
    assert!(s.m.views(s.now).is_empty());
    assert!(!s.m.remove(running, s.now));
    s.did();
    s.end(running, STOPPED);
    assert_eq!(
        s.did(),
        [
            Effect::Cleanup { id: running },
            Effect::Forget { id: running }
        ]
    );
    assert!(s.m.items.is_empty());
}

#[test]
fn a_late_report_of_an_old_run_is_ignored() {
    let mut s = Sim::new();
    let id = s.add();
    let old = s.runs[&id];
    s.m.pause(id, s.now);
    s.settle();
    s.end(id, STOPPED);
    s.m.resume(id, s.now);
    s.settle();
    s.m.ended(id, old, FINISHED, s.now);
    let gauge = Gauge {
        done: 77,
        ..Gauge::default()
    };
    s.m.progress(id, old, gauge, s.now);
    s.settle();
    assert_eq!((s.state(id), s.view(id).done), (TransferState::Running, 0));
}

#[test]
fn speed_and_time_left() {
    let mut s = Sim::new();
    let id = s.add();
    // Resumed at 40: that is no speed.
    s.progress(id, 40, 0);
    assert_eq!(s.view(id).speed, None);
    s.now += SEC;
    s.progress(id, 50, 10);
    let v = s.view(id);
    assert_eq!((v.done, v.total), (50, Some(100)));
    assert_eq!((v.speed, v.time_left), (Some(10), Some(SEC * 5)));
    s.m.pause(id, s.now);
    s.settle();
    let v = s.view(id);
    assert_eq!((v.done, v.speed, v.time_left), (50, None, None));
}

#[test]
fn at_most_five_progress_events_per_second() {
    let mut s = Sim::new();
    let id = s.add();
    s.events.clear();
    for i in 0..1000 {
        s.now += Duration::from_millis(1);
        s.progress(id, i / 10, i / 10);
    }
    assert!((4..=5).contains(&s.events.len()), "{}", s.events.len());
    // A new state shows at once.
    s.events.clear();
    s.gauge(id, 100, 100, true);
    assert_eq!(s.events.len(), 1);
}

#[test]
fn a_folder_sums_up_its_files() {
    let mut s = Sim::new();
    let (id, files) = s.folder(4);
    let v = s.view(id);
    assert_eq!(v.kind, EntryKind::Dir);
    assert_eq!((v.done, v.total, v.left_out), (0, Some(400), 1));
    assert_eq!(v.state, TransferState::Running);
    assert_eq!(s.m.views(s.now).len(), 1);
    assert!(!s.m.remove(files[0], s.now));

    s.progress(files[0], 0, 0);
    s.progress(files[1], 0, 0);
    s.now += SEC;
    s.progress(files[0], 30, 30);
    s.progress(files[1], 20, 20);
    let v = s.view(id);
    assert_eq!((v.done, v.speed), (50, Some(50)));
    assert_eq!(v.time_left, Some(SEC * 7));

    s.end(files[0], FINISHED);
    s.fail(files[1], FailCode::AlreadyExists);
    s.end(files[2], Outcome::Finished { skipped: true });
    assert_eq!(s.state(id), TransferState::Running);
    s.end(files[3], FINISHED);
    let v = s.view(id);
    assert_eq!(v.state, TransferState::Failed(FailCode::AlreadyExists));
    assert_eq!(
        v.files,
        Some(FileCounts {
            total: 4,
            done: 2,
            skipped: 1,
            failed: 1,
            cancelled: 0
        })
    );
    let last = s.events.last().cloned();
    assert_eq!(last, Some(TransferEvent::Changed(v)));
    // The answer goes to the files that need one.
    s.m.resolve(id, Conflict::Skip, s.now);
    s.settle();
    s.end(files[1], Outcome::Finished { skipped: true });
    assert_eq!(s.state(id), TransferState::Done);
    assert!(s.m.remove(id, s.now));
    s.settle();
    assert!(s.m.items.is_empty());
}

#[test]
fn commands_on_a_folder_reach_its_files() {
    let mut s = Sim::new();
    let (id, files) = s.folder(5);
    s.m.pause(id, s.now);
    s.settle();
    assert_eq!(s.state(id), TransferState::Paused);
    s.end(files[0], STOPPED);
    s.end(files[1], STOPPED);
    assert!(s.runs.is_empty());
    s.m.resume(id, s.now);
    s.settle();
    assert!(s.runs(files[0]) && s.runs(files[1]));
    s.fail(files[0], DOWN);
    s.end(files[1], FINISHED);
    let v = s.view(id);
    assert_eq!(v.state, TransferState::Retrying(DOWN));
    assert_eq!(v.retry_in, Some(SEC));
    s.pass(SEC);
    s.did();
    s.m.cancel(id, s.now);
    let did = s.did();
    assert!(interrupted(&did, files[0]) && interrupted(&did, files[2]));
    assert_eq!(s.state(id), TransferState::Cancelled);
    s.end(files[0], STOPPED);
    s.end(files[2], STOPPED);
    assert_eq!(s.view(id).files.unwrap().cancelled, 4);
    s.m.retry(id, s.now);
    s.settle();
    assert_eq!(s.state(id), TransferState::Running);
    assert_eq!(s.view(id).files.unwrap().done, 1);
}

#[test]
fn a_folder_paused_cancelled_or_empty_when_its_scan_ends() {
    let scan = || Outcome::Expanded {
        files: vec![spec(1, Some(1)); 2],
        left_out: 0,
    };
    let mut s = Sim::new();
    let id = s.add();
    s.m.pause(id, s.now);
    s.settle();
    s.end(id, scan());
    assert_eq!(s.state(id), TransferState::Paused);
    assert!(s.runs.is_empty());
    s.m.resume(id, s.now);
    s.settle();
    assert_eq!(s.runs.len(), 2);

    let mut s = Sim::new();
    let id = s.add();
    s.m.cancel(id, s.now);
    s.settle();
    s.end(id, scan());
    assert_eq!(s.state(id), TransferState::Cancelled);
    assert!(s.runs.is_empty());

    // Resumed before the scan noticed the pause.
    let mut s = Sim::new();
    let id = s.add();
    s.m.pause(id, s.now);
    s.m.resume(id, s.now);
    s.settle();
    s.end(id, scan());
    assert_eq!(s.runs.len(), 2);
    assert!(!s.runs(id));

    let mut s = Sim::new();
    let (id, _) = s.folder(0);
    assert_eq!(s.state(id), TransferState::Done);
}

#[test]
fn removing_a_cancelled_folder_whose_workers_still_stop() {
    let mut s = Sim::new();
    let (id, files) = s.folder(3);
    s.m.cancel(id, s.now);
    assert!(s.m.remove(id, s.now));
    assert!(s.m.views(s.now).is_empty());
    s.did();
    s.end(files[0], STOPPED);
    assert!(cleaned(&s.did(), files[0]));
    s.end(files[1], FINISHED);
    assert!(s.m.items.is_empty());
}

#[test]
fn pause_all_and_resume_all() {
    let mut s = Sim::new();
    let (a, b) = (s.add(), s.add_to(2));
    s.m.pause_all(s.now);
    s.settle();
    assert_eq!(s.state(a), TransferState::Paused);
    assert_eq!(s.state(b), TransferState::Paused);
    s.end(a, STOPPED);
    s.end(b, STOPPED);
    s.m.resume_all(s.now);
    s.settle();
    assert_eq!(s.runs.len(), 2);
}

#[test]
fn a_big_folder_is_handled_quickly() {
    // Quadratic work would take minutes here.
    let mut m = Machine::new(Rules::default());
    let now = Instant::now();
    let id = m.add(spec(1, None), now);
    let run = m.items[&id].run.unwrap();
    let files = vec![spec(1, Some(1)); 100_000];
    m.ended(id, run, Outcome::Expanded { files, left_out: 0 }, now);
    m.pause(id, now);
    m.resume(id, now);
    m.cancel(id, now);
    assert_eq!(m.get(id, now).unwrap().state, TransferState::Cancelled);
    // Files that never started have no events of their own.
    assert!(m.take_effects().len() < 100);
}
