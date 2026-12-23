//! Which picture to send and which to show.
//!
//! An encoded frame needs the one before it, so frames cannot be thrown
//! away once encoded. Therefore the host never queues them: it asks
//! [`FrameSender::next`] **before** encoding, and only takes the newest
//! picture of the screen when the connection has room. "Room" counts what
//! the viewer has not acknowledged, so it includes what waits in the
//! system's and the relay's buffers, where the host cannot look.

use std::collections::VecDeque;

use super::quality::{LinkSample, Quality};
use super::wire::{FrameAck, VideoHeader};

/// Most frames on the way at once.
pub const MAX_IN_FLIGHT: usize = 64;
/// Key frames for the viewer's requests at most this often; also how often
/// the viewer asks.
pub const KEY_FRAME_INTERVAL_MS: u64 = 500;
/// Data on the way beyond the connection's own delay and one picture, in
/// time. All of it has to drain when the connection collapses, so little.
const HEADROOM_MS: u64 = 30;
/// The lowest delay is looked for in this and the previous period, so a
/// path that became longer (direct to relay) is learnt.
const BASE_PERIOD_MS: u64 = 10_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Next {
    /// No room, or too early. Ask again after an acknowledgement or in a
    /// few milliseconds; do not keep the picture.
    Wait,
    /// Encode the newest picture now, as a key frame if `key`.
    Encode { key: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum KeyNeed {
    No,
    /// The viewer asked: at most every [`KEY_FRAME_INTERVAL_MS`].
    Asked,
    /// Nothing can be decoded without it.
    Now,
}

#[derive(Debug, Clone, Copy)]
struct Sent {
    seq: u64,
    bytes: u64,
    at: u64,
}

/// The host's side of the media connection.
#[derive(Debug, Clone)]
pub struct FrameSender {
    next_seq: u64,
    in_flight: VecDeque<Sent>,
    backlog: u64,
    key: KeyNeed,
    key_at: Option<u64>,
    sent_at: Option<u64>,
    /// Lowest delay of the previous and this period, and its start.
    base: [Option<u32>; 2],
    base_since: u64,
    rtt: Option<u32>,
    /// Slowest acknowledged frame and lost ones since the last sample.
    slowest: u32,
    lost: u32,
    /// What was acknowledged in the last second.
    delivered: VecDeque<(u64, u64)>,
}

impl FrameSender {
    pub fn new(now: u64) -> Self {
        Self {
            next_seq: 1,
            in_flight: VecDeque::new(),
            backlog: 0,
            key: KeyNeed::Now,
            key_at: None,
            sent_at: None,
            base: [None; 2],
            base_since: now,
            rtt: None,
            slowest: 0,
            lost: 0,
            delivered: VecDeque::new(),
        }
    }

    /// A new media connection: what was on the way is gone. Sequence
    /// numbers go on.
    pub fn reattached(&mut self) {
        self.in_flight.clear();
        self.backlog = 0;
        self.key = KeyNeed::Now;
    }

    /// The next frame must be a key frame: another monitor, size or
    /// encoder.
    pub fn need_key(&mut self) {
        self.key = KeyNeed::Now;
    }

    /// The viewer asked for a key frame.
    pub fn key_requested(&mut self) {
        if self.key == KeyNeed::No {
            self.key = KeyNeed::Asked;
        }
    }

    pub fn next(&self, quality: &Quality, now: u64) -> Next {
        let interval = 1000 / u64::from(quality.fps.max(1));
        if self
            .sent_at
            .is_some_and(|at| now.saturating_sub(at) < interval)
        {
            return Next::Wait;
        }
        if !self.in_flight.is_empty() {
            let time = u64::from(self.base_ms()) + interval + HEADROOM_MS;
            let room = quality.bitrate_bps.saturating_mul(time) / 8000;
            if self.backlog >= room || self.in_flight.len() >= MAX_IN_FLIGHT {
                return Next::Wait;
            }
        }
        let key = match self.key {
            KeyNeed::No => false,
            KeyNeed::Now => true,
            KeyNeed::Asked => self
                .key_at
                .is_none_or(|at| now.saturating_sub(at) >= KEY_FRAME_INTERVAL_MS),
        };
        Next::Encode { key }
    }

    /// The sequence number for the frame about to be sent.
    pub fn seq(&self) -> u64 {
        self.next_seq
    }

    /// A frame of `bytes` was handed to the connection as [`Self::seq`].
    pub fn sent(&mut self, bytes: usize, key: bool, now: u64) {
        self.in_flight.push_back(Sent {
            seq: self.next_seq,
            bytes: bytes as u64,
            at: now,
        });
        self.backlog += bytes as u64;
        self.next_seq += 1;
        self.sent_at = Some(now);
        if key {
            self.key = KeyNeed::No;
            self.key_at = Some(now);
        }
    }

    /// An acknowledgement. One for a frame that is not on the way (made up,
    /// repeated or from before a new media connection) is ignored.
    pub fn acked(&mut self, ack: FrameAck, now: u64) {
        let Some(last) = self.in_flight.iter().position(|s| s.seq == ack.seq) else {
            return;
        };
        for sent in self.in_flight.drain(..=last) {
            self.backlog -= sent.bytes;
            let delay = ms(now.saturating_sub(sent.at));
            self.slowest = self.slowest.max(delay);
            self.delivered.push_back((now, sent.bytes));
            if sent.seq == ack.seq {
                note_low(&mut self.base[1], delay);
            }
        }
        self.lost = self.lost.saturating_add(u32::from(ack.lost));
        self.trim(now);
    }

    /// A round trip measured on the control connection.
    pub fn round_trip(&mut self, rtt_ms: u32) {
        self.rtt = Some(rtt_ms);
        note_low(&mut self.base[1], rtt_ms);
    }

    /// How the connection did since the last call, for
    /// [`super::quality::QualityControl::update`].
    pub fn sample(&mut self, now: u64) -> LinkSample {
        self.trim(now);
        let waiting = self
            .in_flight
            .front()
            .map_or(0, |s| ms(now.saturating_sub(s.at)));
        let sample = LinkSample {
            backlog_bytes: self.backlog,
            late_ms: waiting.max(self.slowest).saturating_sub(self.base_ms()),
            rtt_ms: self.rtt,
            delivered_bps: self.delivered.iter().map(|(_, b)| b * 8).sum(),
            lost: self.lost,
        };
        self.slowest = 0;
        self.lost = 0;
        if now.saturating_sub(self.base_since) >= BASE_PERIOD_MS {
            // Without any measurement in this period keep the old one.
            if self.base[1].is_some() {
                self.base = [self.base[1], None];
            }
            self.base_since = now;
        }
        sample
    }

    /// The connection's own delay, without queues.
    fn base_ms(&self) -> u32 {
        self.base.iter().flatten().min().copied().unwrap_or(0)
    }

    fn trim(&mut self, now: u64) {
        while self
            .delivered
            .front()
            .is_some_and(|(at, _)| now.saturating_sub(*at) >= 1000)
        {
            self.delivered.pop_front();
        }
    }
}

fn note_low(low: &mut Option<u32>, value: u32) {
    *low = Some(low.map_or(value, |l| l.min(value)));
}

fn ms(v: u64) -> u32 {
    u32::try_from(v).unwrap_or(u32::MAX)
}

/// What the viewer does with a frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Show {
    Decode,
    /// It cannot be decoded. With `ask`, send
    /// [`super::wire::ViewerMsg::RequestKeyFrame`].
    Skip {
        ask: bool,
    },
}

/// The viewer's side of the media connection.
#[derive(Debug, Clone, Default)]
pub struct FrameReceiver {
    /// Sequence, monitor and size of the last frame that was decoded.
    last: Option<(u64, u32, u16, u16)>,
    asked_at: Option<u64>,
    lost: u16,
}

impl FrameReceiver {
    pub fn new() -> Self {
        Self::default()
    }

    /// Call it for every frame, in order, before decoding.
    pub fn check(&mut self, h: &VideoHeader, now: u64) -> Show {
        let follows = self.last.is_some_and(|(seq, monitor, width, height)| {
            h.seq == seq.wrapping_add(1)
                && (h.monitor, h.width, h.height) == (monitor, width, height)
        });
        let newer = self.last.is_none_or(|(seq, ..)| h.seq > seq);
        if (h.key && newer) || follows {
            self.last = Some((h.seq, h.monitor, h.width, h.height));
            return Show::Decode;
        }
        self.skip(now)
    }

    /// The decoder failed on a frame that [`Self::check`] let through, or
    /// the decoder was started again.
    pub fn failed(&mut self, now: u64) -> Show {
        self.last = self.last.map(|(seq, ..)| (seq, 0, 0, 0));
        self.skip(now)
    }

    /// The acknowledgement to send once `seq` was decoded or skipped.
    pub fn ack(&mut self, seq: u64) -> FrameAck {
        FrameAck {
            seq,
            lost: std::mem::take(&mut self.lost),
        }
    }

    fn skip(&mut self, now: u64) -> Show {
        self.lost = self.lost.saturating_add(1);
        let ask = self
            .asked_at
            .is_none_or(|at| now.saturating_sub(at) >= KEY_FRAME_INTERVAL_MS);
        if ask {
            self.asked_at = Some(now);
        }
        Show::Skip { ask }
    }
}

#[cfg(test)]
mod tests {
    use super::super::quality::{QualityControl, MAX_BITRATE, MIN_BITRATE};
    use super::super::wire::QualityMode;
    use super::*;

    const Q: Quality = Quality {
        bitrate_bps: 8_000_000, // 1000 bytes per ms
        fps: 50,
        scale: 100,
    };

    fn ack(seq: u64) -> FrameAck {
        FrameAck { seq, lost: 0 }
    }

    #[test]
    fn waits_for_room_instead_of_queueing() {
        let mut s = FrameSender::new(0);
        assert_eq!(s.next(&Q, 0), Next::Encode { key: true });
        s.sent(200_000, true, 0);
        assert_eq!(s.next(&Q, 10), Next::Wait, "too early");
        assert_eq!(s.next(&Q, 5000), Next::Wait, "no room, however long");
        s.acked(ack(1), 5000);
        assert_eq!(s.next(&Q, 5000), Next::Encode { key: false });
        s.sent(1000, false, 5000);
        assert_eq!(s.next(&Q, 5020), Next::Encode { key: false }, "room left");
    }

    #[test]
    fn frames_in_flight_are_limited() {
        let mut s = FrameSender::new(0);
        let mut now = 0;
        while s.next(&Q, now) != Next::Wait {
            s.sent(1, false, now);
            now += 20;
            assert!(now < 60_000);
        }
        assert_eq!(s.in_flight.len(), MAX_IN_FLIGHT);
    }

    #[test]
    fn key_frame_requests_are_limited_but_needs_are_not() {
        let mut s = FrameSender::new(0);
        s.sent(10, true, 0);
        s.acked(ack(1), 1);
        s.key_requested();
        assert_eq!(s.next(&Q, 100), Next::Encode { key: false });
        assert_eq!(s.next(&Q, 500), Next::Encode { key: true });
        s.need_key();
        s.key_requested();
        assert_eq!(s.next(&Q, 100), Next::Encode { key: true });
        s.sent(10, true, 100);
        assert_eq!(s.next(&Q, 200), Next::Encode { key: false });
        s.sent(1_000_000, false, 200);
        s.reattached();
        assert_eq!(s.next(&Q, 300), Next::Encode { key: true });
        assert_eq!(s.seq(), 4, "numbers go on");
    }

    #[test]
    fn made_up_acknowledgements_are_ignored() {
        let mut s = FrameSender::new(0);
        s.sent(500, true, 0);
        s.acked(ack(0), 1);
        s.acked(ack(2), 1);
        s.acked(ack(u64::MAX), 1);
        assert_eq!(s.sample(1).backlog_bytes, 500);
        s.acked(ack(1), 40);
        s.acked(ack(1), 9000);
        let sample = s.sample(100);
        assert_eq!(sample.backlog_bytes, 0);
        assert_eq!(sample.delivered_bps, 4000);
        assert_eq!(s.sample(1040).delivered_bps, 0, "older than a second");
    }

    #[test]
    fn lateness_is_beyond_the_normal_delay() {
        let mut s = FrameSender::new(0);
        s.round_trip(80);
        s.sent(10, true, 0);
        s.acked(ack(1), 100);
        assert_eq!(s.sample(100).late_ms, 20);
        assert_eq!(s.sample(100).late_ms, 0, "each frame counts once");
        s.sent(10, false, 100);
        assert_eq!(s.sample(600).late_ms, 420, "one still waiting counts");
        // The path became longer: after two periods that is normal.
        s.acked(ack(2), 600);
        s.sample(10_000);
        s.round_trip(300);
        s.sample(20_000);
        s.round_trip(300);
        s.sent(10, false, 20_000);
        s.acked(ack(3), 20_310);
        assert_eq!(s.sample(20_310).late_ms, 10);
    }

    #[test]
    fn the_viewer_starts_with_a_key_frame_and_asks_politely() {
        let mut r = FrameReceiver::new();
        let h = |seq, key| VideoHeader {
            seq,
            time_us: 0,
            monitor: 1,
            width: 640,
            height: 480,
            key,
        };
        assert_eq!(r.check(&h(1, false), 0), Show::Skip { ask: true });
        assert_eq!(r.check(&h(2, false), 100), Show::Skip { ask: false });
        assert_eq!(r.ack(2), FrameAck { seq: 2, lost: 2 });
        assert_eq!(r.check(&h(3, true), 200), Show::Decode);
        assert_eq!(r.check(&h(4, false), 220), Show::Decode);
        assert_eq!(r.ack(4), ack(4));
        // Repeated, missing, another size, a failed decoder.
        assert_eq!(r.check(&h(4, true), 240), Show::Skip { ask: false });
        assert_eq!(r.check(&h(6, false), 900), Show::Skip { ask: true });
        assert_eq!(r.check(&h(7, true), 910), Show::Decode);
        let other = VideoHeader {
            width: 320,
            ..h(8, false)
        };
        assert_eq!(r.check(&other, 920), Show::Skip { ask: false });
        assert_eq!(r.check(&h(9, true), 930), Show::Decode);
        assert_eq!(r.failed(2000), Show::Skip { ask: true });
        assert_eq!(r.check(&h(10, false), 2010), Show::Skip { ask: false });
        assert_eq!(r.check(&h(11, true), 2020), Show::Decode);
    }

    // -------------------------------------- a made-up connection

    /// A path with one queue: `bps(t)` bits per second and `delay` ms each
    /// way. The screen changes all the time and the encoder hits its
    /// bitrate; key frames are five times bigger.
    struct World {
        sender: FrameSender,
        control: QualityControl,
        /// Frame, capture time, bits left to transmit.
        queue: VecDeque<(u64, u64, u64)>,
        acks: VecDeque<(u64, u64)>,
        /// (time shown, age of the picture)
        shown: Vec<(u64, u64)>,
        rates: Vec<(u64, Quality)>,
    }

    fn run(until: u64, delay: u64, bps: impl Fn(u64) -> u64) -> World {
        let mut w = World {
            sender: FrameSender::new(0),
            control: QualityControl::new(QualityMode::Automatic, 1920, 1080, 0),
            queue: VecDeque::new(),
            acks: VecDeque::new(),
            shown: Vec::new(),
            rates: Vec::new(),
        };
        w.sender.round_trip(2 * delay as u32);
        for now in 0..until {
            let mut bits = bps(now) / 1000;
            while let Some((seq, taken, left)) = w.queue.front_mut() {
                let used = bits.min(*left);
                *left -= used;
                bits -= used;
                if *left > 0 {
                    break;
                }
                w.shown.push((now + delay, now + delay - *taken));
                w.acks.push_back((*seq, now + 2 * delay));
                w.queue.pop_front();
            }
            while w.acks.front().is_some_and(|(_, at)| *at <= now) {
                let (seq, _) = w.acks.pop_front().unwrap();
                w.sender.acked(ack(seq), now);
            }
            if now % 250 == 0 {
                let sample = w.sender.sample(now);
                let quality = w.control.update(&sample, now);
                w.rates.push((now, quality));
            }
            let quality = w.control.current();
            if let Next::Encode { key } = w.sender.next(&quality, now) {
                let frame = quality.bitrate_bps / 8 / u64::from(quality.fps);
                let bytes = if key { 5 * frame } else { frame };
                w.queue.push_back((w.sender.seq(), now, bytes * 8));
                w.sender.sent(bytes as usize, key, now);
            }
        }
        w
    }

    impl World {
        fn oldest(&self, from: u64) -> u64 {
            let ages = self.shown.iter().filter(|(t, _)| *t >= from);
            ages.map(|(_, age)| *age).max().expect("pictures shown")
        }
        fn rate(&self, at: u64) -> u64 {
            let before = self.rates.iter().rev().find(|(t, _)| *t <= at);
            before.unwrap().1.bitrate_bps
        }
    }

    #[test]
    fn a_good_connection_gets_the_best_picture() {
        let w = run(40_000, 10, |_| 100_000_000);
        assert_eq!(w.rate(40_000), MAX_BITRATE);
        assert!(w.oldest(0) < 60, "{}", w.oldest(0));
        let last_second = w.shown.iter().filter(|(t, _)| *t >= 39_000).count();
        assert!(last_second >= 55, "{last_second}");
    }

    #[test]
    fn a_slow_connection_stays_current() {
        let w = run(60_000, 60, |_| 800_000);
        assert!((300_000..=1_100_000).contains(&w.rate(60_000)));
        // After settling, pictures are never much older than the delay.
        assert!(w.oldest(10_000) < 700, "{}", w.oldest(10_000));
        let shown = w.shown.iter().filter(|(t, _)| *t >= 10_000).count();
        assert!(shown > 400, "{shown}");
    }

    #[test]
    fn a_collapsing_connection_drops_at_once_and_recovers_slowly() {
        let w = run(80_000, 30, |t| {
            if (30_000..40_000).contains(&t) {
                400_000
            } else {
                50_000_000
            }
        });
        assert!(w.rate(29_900) > 10_000_000);
        assert!(w.rate(32_000) < 1_500_000, "{}", w.rate(32_000));
        assert!(w.rate(39_000) >= MIN_BITRATE);
        // What was on the way has to drain; then pictures are recent again.
        assert!(w.oldest(30_000) < 7000, "{}", w.oldest(30_000));
        assert!(w.oldest(37_000) < 300, "{}", w.oldest(37_000));
        assert!(w.rate(45_000) < 2_000_000, "slowly up");
        assert!(w.rate(79_900) > 5_000_000, "{}", w.rate(79_900));
    }

    #[test]
    fn a_dead_connection_sends_nothing_more() {
        let w = run(30_000, 30, |t| if t < 10_000 { 20_000_000 } else { 0 });
        assert_eq!(w.rate(30_000), MIN_BITRATE);
        let waiting: u64 = w.queue.iter().map(|(_, _, bits)| bits / 8).sum();
        assert!(waiting < 1_000_000, "{waiting}");
        assert!(w.queue.iter().all(|(_, taken, _)| *taken < 10_300));
    }
}
