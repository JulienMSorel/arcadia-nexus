//! Picture quality that follows the connection: a pure machine fed with
//! [`LinkSample`]s (see [`super::flow::FrameSender::sample`]) that answers
//! bitrate, pictures per second and scale.
//!
//! - **Down fast**: when pictures arrive late, the bitrate goes just under
//!   what the connection really delivered, or to 30 % when nothing got
//!   through.
//! - **Up slowly**: 10 % per second, and only after two calm seconds.
//! - Pictures per second and scale come from the bitrate by a table for
//!   each [`QualityMode`]. Going up a row needs 20 % more than the row
//!   asks for, so the scale does not flap (each change costs a key frame).

use super::wire::QualityMode;
use super::MAX_VIDEO_SIDE;

pub const MIN_BITRATE: u64 = 150_000;
pub const START_BITRATE: u64 = 3_000_000;
pub const MAX_BITRATE: u64 = 20_000_000;

/// Pictures this much later than the connection's own delay mean it is
/// overloaded.
pub const LATE_MS: u32 = 250;
/// Calm time before going up.
pub const CALM_MS: u64 = 2000;

/// How the connection did since the last sample.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LinkSample {
    /// Bytes sent and not yet acknowledged.
    pub backlog_bytes: u64,
    /// How late pictures are: the slowest acknowledged one or the oldest
    /// one still waiting, minus the connection's own delay.
    pub late_ms: u32,
    /// Round trip on the control connection.
    pub rtt_ms: Option<u32>,
    /// Bits per second acknowledged in the last second.
    pub delivered_bps: u64,
    /// Pictures the viewer could not show.
    pub lost: u32,
}

/// What the encoder should do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Quality {
    pub bitrate_bps: u64,
    pub fps: u32,
    /// Percent of the monitor's size.
    pub scale: u32,
}

impl Quality {
    /// Size of the encoded picture: even sides (H.264 needs them), never
    /// over [`MAX_VIDEO_SIDE`], same proportions.
    pub fn picture_size(&self, width: u32, height: u32) -> (u16, u16) {
        let max = u64::from(MAX_VIDEO_SIDE);
        let (w, h) = (u64::from(width.max(1)), u64::from(height.max(1)));
        // Parts of 1_000_000.
        let part = (u64::from(self.scale) * 10_000).min(max * 1_000_000 / w.max(h));
        let side = |v: u64| ((v * part / 1_000_000) & !1).clamp(2, max) as u16;
        (side(w), side(h))
    }
}

/// `(from this bitrate for 1920x1080, fps, scale)`, best first.
type Row = (u64, u32, u32);

const AUTOMATIC: [Row; 6] = [
    (8_000_000, 60, 100),
    (3_000_000, 30, 100),
    (1_500_000, 30, 75),
    (800_000, 20, 75),
    (400_000, 15, 50),
    (0, 10, 50),
];
const SHARP: [Row; 6] = [
    (8_000_000, 60, 100),
    (3_000_000, 30, 100),
    (1_500_000, 15, 100),
    (800_000, 10, 100),
    (400_000, 5, 100),
    (0, 3, 100),
];
const SMOOTH: [Row; 6] = [
    (6_000_000, 60, 100),
    (3_000_000, 60, 75),
    (1_500_000, 60, 50),
    (800_000, 30, 50),
    (400_000, 30, 35),
    (0, 24, 25),
];

#[derive(Debug, Clone)]
pub struct QualityControl {
    mode: QualityMode,
    pixels: u64,
    bitrate: u64,
    row: usize,
    /// Last update, last trouble, last cut.
    at: u64,
    trouble_at: u64,
    cut_at: Option<u64>,
}

impl QualityControl {
    /// `width` x `height` is the monitor being shown.
    pub fn new(mode: QualityMode, width: u32, height: u32, now: u64) -> Self {
        let mut c = Self {
            mode,
            pixels: 1,
            bitrate: START_BITRATE,
            row: 0,
            at: now,
            trouble_at: now,
            cut_at: None,
        };
        c.set_monitor(width, height);
        c
    }

    pub fn set_mode(&mut self, mode: QualityMode) {
        self.mode = mode;
        self.row = self.fitting_row(self.bitrate);
    }

    pub fn set_monitor(&mut self, width: u32, height: u32) {
        self.pixels = (u64::from(width) * u64::from(height)).max(1);
        self.row = self.fitting_row(self.bitrate);
    }

    pub fn current(&self) -> Quality {
        let (_, fps, scale) = self.table()[self.row];
        Quality {
            bitrate_bps: self.bitrate,
            fps,
            scale,
        }
    }

    /// Call it a few times per second.
    pub fn update(&mut self, sample: &LinkSample, now: u64) -> Quality {
        // A pause of the host must not count as a long calm time.
        let elapsed = now.saturating_sub(self.at).min(1000);
        self.at = self.at.max(now);
        let late = sample.late_ms > LATE_MS;
        if late || sample.lost > 0 {
            self.trouble_at = now;
            // The effect of a cut is seen one round trip later.
            let wait = 300 + u64::from(sample.rtt_ms.unwrap_or(0).min(2000));
            if self.cut_at.is_none_or(|at| now.saturating_sub(at) >= wait) {
                self.cut(sample, late, now);
            }
        } else if now.saturating_sub(self.trouble_at) >= CALM_MS {
            let step = self.bitrate * elapsed / 10_000;
            self.bitrate = (self.bitrate + step).min(MAX_BITRATE);
        }
        let fitting = self.fitting_row(self.bitrate);
        if fitting > self.row {
            self.row = fitting;
        } else {
            self.row = self.row.min(self.fitting_row(self.bitrate * 10 / 12));
        }
        self.current()
    }

    fn cut(&mut self, sample: &LinkSample, late: bool, now: u64) {
        let target = if late {
            // While pictures queue up, what arrives is what fits. Already
            // below it: the queue is draining, wait.
            (sample.delivered_bps * 85 / 100).max(self.bitrate * 30 / 100)
        } else {
            self.bitrate * 85 / 100
        };
        if target < self.bitrate {
            self.bitrate = target.max(MIN_BITRATE).min(self.bitrate);
            self.cut_at = Some(now);
        }
    }

    fn table(&self) -> &'static [Row; 6] {
        match self.mode {
            QualityMode::Sharp => &SHARP,
            QualityMode::Smooth => &SMOOTH,
            QualityMode::Automatic | QualityMode::Other(_) => &AUTOMATIC,
        }
    }

    fn fitting_row(&self, bitrate: u64) -> usize {
        let full_hd = bitrate.saturating_mul(1920 * 1080) / self.pixels;
        let table = self.table();
        table
            .iter()
            .position(|(from, _, _)| full_hd >= *from)
            .unwrap_or(table.len() - 1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn control(mode: QualityMode) -> QualityControl {
        QualityControl::new(mode, 1920, 1080, 0)
    }

    const CALM: LinkSample = LinkSample {
        backlog_bytes: 0,
        late_ms: 10,
        rtt_ms: Some(20),
        delivered_bps: 1_000_000,
        lost: 0,
    };

    #[test]
    fn good_connection_climbs_slowly_to_the_top() {
        let mut c = control(QualityMode::Automatic);
        let mut last = c.current();
        assert_eq!((last.fps, last.scale), (30, 100));
        for t in (250..=60_000).step_by(250) {
            let q = c.update(&CALM, t);
            assert!(q.bitrate_bps >= last.bitrate_bps);
            assert!(q.bitrate_bps <= last.bitrate_bps * 103 / 100, "slowly");
            if t < CALM_MS {
                assert_eq!(q.bitrate_bps, START_BITRATE);
            }
            last = q;
        }
        assert_eq!(
            last,
            Quality {
                bitrate_bps: MAX_BITRATE,
                fps: 60,
                scale: 100
            }
        );
    }

    #[test]
    fn a_dead_connection_reaches_the_floor_within_two_seconds() {
        let mut c = control(QualityMode::Automatic);
        let dead = LinkSample {
            backlog_bytes: 200_000,
            late_ms: 800,
            delivered_bps: 0,
            ..CALM
        };
        for t in (250..=2000).step_by(250) {
            c.update(&dead, t);
        }
        assert_eq!(
            c.current(),
            Quality {
                bitrate_bps: MIN_BITRATE,
                fps: 10,
                scale: 50
            }
        );
    }

    #[test]
    fn one_cut_per_round_trip_and_not_below_what_arrives() {
        let mut c = control(QualityMode::Automatic);
        let slow = LinkSample {
            late_ms: 600,
            rtt_ms: Some(200),
            delivered_bps: 1_000_000,
            ..CALM
        };
        assert_eq!(c.update(&slow, 100).bitrate_bps, 900_000);
        assert_eq!(c.update(&slow, 300).bitrate_bps, 900_000);
        assert_eq!(c.update(&slow, 700).bitrate_bps, 850_000);
        for t in (1300..10_000).step_by(300) {
            assert_eq!(c.update(&slow, t).bitrate_bps, 850_000, "holds");
        }
    }

    #[test]
    fn lost_pictures_lower_it_a_little() {
        let mut c = control(QualityMode::Automatic);
        let lost = LinkSample { lost: 1, ..CALM };
        assert_eq!(c.update(&lost, 100).bitrate_bps, 2_550_000);
    }

    #[test]
    fn a_long_pause_is_not_calm_time() {
        let mut c = control(QualityMode::Automatic);
        let q = c.update(&CALM, 3_600_000);
        assert_eq!(q.bitrate_bps, 3_300_000);
        // A clock that goes back changes nothing.
        assert_eq!(c.update(&CALM, 5), q);
    }

    #[test]
    fn the_scale_does_not_flap_at_a_limit() {
        let mut c = control(QualityMode::Automatic);
        c.bitrate = 2_999_999;
        c.set_mode(QualityMode::Automatic);
        assert_eq!(c.current().scale, 75);
        c.trouble_at = 1_000_000; // no growth in this test
        c.bitrate = 3_100_000;
        assert_eq!(c.update(&CALM, 1).scale, 75);
        c.bitrate = 3_600_001;
        assert_eq!(c.update(&CALM, 2).scale, 100);
        c.bitrate = 3_000_000;
        assert_eq!(c.update(&CALM, 3).scale, 100);
        c.bitrate = 2_900_000;
        assert_eq!(c.update(&CALM, 4).scale, 75);
    }

    #[test]
    fn the_person_decides_what_to_give_up() {
        for bitrate in [150_000, 500_000, 1_000_000, 2_000_000] {
            let at = |mode| {
                let mut c = control(mode);
                c.bitrate = bitrate;
                c.set_mode(mode);
                c.current()
            };
            let (sharp, smooth) = (at(QualityMode::Sharp), at(QualityMode::Smooth));
            assert_eq!(sharp.scale, 100);
            assert!(smooth.fps >= 24);
            assert!(smooth.scale < 100 && sharp.fps < smooth.fps);
            assert_eq!(at(QualityMode::Other(77)), at(QualityMode::Automatic));
        }
    }

    #[test]
    fn a_bigger_monitor_needs_more() {
        let mut c = control(QualityMode::Automatic);
        c.set_monitor(3840, 2160);
        assert_eq!((c.current().fps, c.current().scale), (15, 50));
        c.set_monitor(0, 0);
        assert_eq!(c.current().fps, 60);
    }

    #[test]
    fn picture_sizes() {
        let q = |scale| Quality {
            bitrate_bps: 1,
            fps: 1,
            scale,
        };
        assert_eq!(q(100).picture_size(1920, 1080), (1920, 1080));
        assert_eq!(q(75).picture_size(1920, 1080), (1440, 810));
        assert_eq!(q(100).picture_size(1367, 769), (1366, 768));
        assert_eq!(q(100).picture_size(16384, 4096), (8192, 2048));
        assert_eq!(q(25).picture_size(1, 0), (2, 2));
    }
}
