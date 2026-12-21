//! Smoothed speed and time left. Pure: the time is passed in.

use std::time::{Duration, Instant};

/// How far back the average looks, roughly.
const WINDOW: f64 = 3.0;

/// Samples closer together than this are put together.
const SHORTEST: Duration = Duration::from_millis(100);

/// An exponential moving average of bytes per second.
#[derive(Debug, Clone, Default)]
pub struct SpeedMeter {
    last: Option<(Instant, u64)>,
    speed: Option<f64>,
}

impl SpeedMeter {
    /// `moved`: bytes since the start of the run, never less than before.
    pub fn sample(&mut self, moved: u64, now: Instant) {
        let Some((at, before)) = self.last else {
            self.last = Some((now, moved));
            return;
        };
        let time = now.saturating_duration_since(at);
        if time < SHORTEST {
            return;
        }
        let secs = time.as_secs_f64();
        let current = moved.saturating_sub(before) as f64 / secs;
        let weight = 1.0 - (-secs / WINDOW).exp();
        self.speed = Some(match self.speed {
            Some(speed) => speed + (current - speed) * weight,
            None => current,
        });
        self.last = Some((now, moved));
    }

    /// Bytes per second, once known.
    pub fn speed(&self) -> Option<f64> {
        self.speed
    }
}

/// Time to move `left` bytes; `None` when it practically stands still.
pub fn time_left(left: u64, speed: f64) -> Option<Duration> {
    if speed < 1.0 {
        return None;
    }
    Duration::try_from_secs_f64((left as f64 / speed).ceil()).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SEC: Duration = Duration::from_secs(1);

    #[test]
    fn a_steady_flow_gives_its_speed() {
        let start = Instant::now();
        let mut m = SpeedMeter::default();
        m.sample(0, start);
        assert_eq!(m.speed(), None);
        for i in 1..=10u32 {
            m.sample(u64::from(i) * 1000, start + SEC * i);
        }
        assert!((m.speed().unwrap() - 1000.0).abs() < 0.001);
        assert_eq!(time_left(10_500, m.speed().unwrap()), Some(SEC * 11));
    }

    #[test]
    fn a_burst_is_smoothed_and_a_stall_fades() {
        let start = Instant::now();
        let mut m = SpeedMeter::default();
        m.sample(0, start);
        m.sample(1000, start + SEC);
        m.sample(11_000, start + SEC * 2);
        let burst = m.speed().unwrap();
        assert!(burst > 1000.0 && burst < 6000.0, "{burst}");
        for i in 3..60 {
            m.sample(11_000, start + SEC * i);
        }
        assert!(m.speed().unwrap() < 1.0);
        assert_eq!(time_left(1, m.speed().unwrap()), None);
    }

    #[test]
    fn close_samples_are_put_together() {
        let start = Instant::now();
        let mut m = SpeedMeter::default();
        m.sample(0, start);
        m.sample(500, start + Duration::from_millis(1));
        assert_eq!(m.speed(), None);
        m.sample(1000, start + SEC);
        assert_eq!(m.speed(), Some(1000.0));
    }

    #[test]
    fn nothing_left_takes_no_time() {
        assert_eq!(time_left(0, 5.0), Some(Duration::ZERO));
        assert_eq!(time_left(5, 0.0), None);
    }
}
