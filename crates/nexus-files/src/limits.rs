//! Limits of the file server and the per-caller bookkeeping behind them.
//! Pure: time is passed in.

use std::collections::HashMap;
use std::net::Ipv4Addr;
use std::time::{Duration, Instant};

/// What one server accepts. Defaults suit a home network over WireGuard
/// or the relay.
#[derive(Debug, Clone, PartialEq)]
pub struct Limits {
    /// Open connections in total.
    pub max_connections: usize,
    /// Open connections from one caller.
    pub max_connections_per_caller: usize,
    /// Reads, writes and hashes running at once for one caller.
    pub max_transfers_per_caller: usize,
    /// Time allowed to send the 4-byte greeting after connecting.
    pub handshake_timeout: Duration,
    /// A connection with no new request for this long is closed.
    pub idle_timeout: Duration,
    /// Longest wait for any read or write once a request has started
    /// (inside a frame or a data stream): a stalled transfer ends here.
    pub io_timeout: Duration,
    /// Requests per second one caller may make on average...
    pub requests_per_sec: f64,
    /// ...with bursts up to this many.
    pub request_burst: f64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_connections: 32,
            max_connections_per_caller: 8,
            max_transfers_per_caller: 4,
            handshake_timeout: Duration::from_secs(10),
            idle_timeout: Duration::from_secs(120),
            io_timeout: Duration::from_secs(30),
            requests_per_sec: 50.0,
            request_burst: 200.0,
        }
    }
}

/// A token bucket: `burst` tokens, refilled at `per_sec`.
#[derive(Debug, Clone)]
pub struct TokenBucket {
    tokens: f64,
    burst: f64,
    per_sec: f64,
    last: Instant,
}

impl TokenBucket {
    pub fn new(burst: f64, per_sec: f64, now: Instant) -> Self {
        Self {
            tokens: burst,
            burst,
            per_sec,
            last: now,
        }
    }

    /// Takes one token if there is one.
    pub fn take(&mut self, now: Instant) -> bool {
        let elapsed = now.saturating_duration_since(self.last).as_secs_f64();
        self.last = now;
        self.tokens = (self.tokens + elapsed * self.per_sec).min(self.burst);
        if self.tokens >= 1.0 {
            self.tokens -= 1.0;
            true
        } else {
            false
        }
    }
}

#[derive(Debug)]
struct CallerState {
    connections: usize,
    transfers: usize,
    bucket: TokenBucket,
}

/// Connections, transfers and request rate per caller.
#[derive(Debug)]
pub struct Counters {
    limits: Limits,
    total: usize,
    callers: HashMap<Ipv4Addr, CallerState>,
}

impl Counters {
    pub fn new(limits: Limits) -> Self {
        Self {
            limits,
            total: 0,
            callers: HashMap::new(),
        }
    }

    fn state(&mut self, caller: Ipv4Addr, now: Instant) -> &mut CallerState {
        let (burst, rate) = (self.limits.request_burst, self.limits.requests_per_sec);
        self.callers.entry(caller).or_insert_with(|| CallerState {
            connections: 0,
            transfers: 0,
            bucket: TokenBucket::new(burst, rate, now),
        })
    }

    /// Counts a new connection; false (nothing counted) when over a limit.
    pub fn open(&mut self, caller: Ipv4Addr, now: Instant) -> bool {
        if self.total >= self.limits.max_connections {
            return false;
        }
        let max = self.limits.max_connections_per_caller;
        let state = self.state(caller, now);
        if state.connections >= max {
            return false;
        }
        state.connections += 1;
        self.total += 1;
        true
    }

    /// Ends a connection. The caller's request budget is kept (callers are
    /// only the owner devices, a handful), so reconnecting does not refill
    /// it.
    pub fn close(&mut self, caller: Ipv4Addr) {
        if let Some(state) = self.callers.get_mut(&caller) {
            if state.connections > 0 {
                state.connections -= 1;
                self.total = self.total.saturating_sub(1);
            }
        }
    }

    /// Starts a transfer; false when the caller has too many running.
    pub fn start_transfer(&mut self, caller: Ipv4Addr, now: Instant) -> bool {
        let max = self.limits.max_transfers_per_caller;
        let state = self.state(caller, now);
        if state.transfers >= max {
            return false;
        }
        state.transfers += 1;
        true
    }

    pub fn end_transfer(&mut self, caller: Ipv4Addr) {
        if let Some(state) = self.callers.get_mut(&caller) {
            state.transfers = state.transfers.saturating_sub(1);
        }
    }

    /// One request; false when the caller is over its rate.
    pub fn request(&mut self, caller: Ipv4Addr, now: Instant) -> bool {
        self.state(caller, now).bucket.take(now)
    }

    pub fn connections(&self) -> usize {
        self.total
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: Ipv4Addr = Ipv4Addr::new(100, 64, 0, 2);
    const B: Ipv4Addr = Ipv4Addr::new(100, 64, 0, 3);

    #[test]
    fn bucket_refills() {
        let t0 = Instant::now();
        let mut b = TokenBucket::new(2.0, 1.0, t0);
        assert!(b.take(t0));
        assert!(b.take(t0));
        assert!(!b.take(t0));
        assert!(!b.take(t0 + Duration::from_millis(500)));
        assert!(b.take(t0 + Duration::from_millis(1100)));
        // Never more than the burst.
        let later = t0 + Duration::from_secs(100);
        assert!(b.take(later));
        assert!(b.take(later));
        assert!(!b.take(later));
    }

    #[test]
    fn connection_limits() {
        let now = Instant::now();
        let mut c = Counters::new(Limits {
            max_connections: 3,
            max_connections_per_caller: 2,
            ..Limits::default()
        });
        assert!(c.open(A, now));
        assert!(c.open(A, now));
        assert!(!c.open(A, now), "per caller");
        assert!(c.open(B, now));
        assert!(!c.open(B, now), "total");
        c.close(A);
        assert!(c.open(B, now));
        assert_eq!(c.connections(), 3);
        c.close(A);
        c.close(B);
        c.close(B);
        assert_eq!(c.connections(), 0);
        c.close(B); // extra close does not underflow
        assert_eq!(c.connections(), 0);
    }

    #[test]
    fn transfer_and_rate_limits() {
        let now = Instant::now();
        let mut c = Counters::new(Limits {
            max_transfers_per_caller: 1,
            request_burst: 2.0,
            requests_per_sec: 0.0,
            ..Limits::default()
        });
        assert!(c.open(A, now));
        assert!(c.start_transfer(A, now));
        assert!(!c.start_transfer(A, now));
        assert!(c.start_transfer(B, now), "other caller");
        c.end_transfer(A);
        assert!(c.start_transfer(A, now));
        assert!(c.request(A, now));
        assert!(c.request(A, now));
        assert!(!c.request(A, now));
        assert!(c.request(B, now));
    }
}
