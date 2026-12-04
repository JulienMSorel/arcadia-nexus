//! Which way the datagrams of one peer go: straight over UDP ("direct"),
//! or through the coordinator's relay. Pure state machine, one per peer;
//! the [`crate::engine::Engine`] feeds it what it sees and the time.
//!
//! - A peer starts **direct** when it has an endpoint, else on the
//!   **relay** (when the relay may be used for it at all).
//! - Direct gives way to the relay when no handshake completes over UDP
//!   within [`PathTiming::direct_timeout`] of starting, or when a working
//!   direct path falls silent for [`PathTiming::direct_silence`] (both
//!   sides send a keepalive every 25 s, so silence means the path broke),
//!   or as soon as the peer itself talks to us through the relay while
//!   nothing came directly for `direct_timeout`.
//! - On the relay, a direct handshake is tried every
//!   [`PathTiming::probe_interval`] (and at once when the peer's endpoint
//!   changes). A handshake response or data arriving straight over UDP
//!   proves the direct path works both ways and switches back.
//!
//! Only authenticated packets count (the engine checks), so a stranger
//! cannot move a peer from one path to the other.

use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// The path a peer's datagrams take now.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PathKind {
    /// UDP straight to the peer's endpoint.
    Direct,
    /// Through the coordinator's relay (TLS over TCP).
    Relay,
}

/// The times the path decisions use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PathTiming {
    /// A direct path without a handshake for this long gives way to the
    /// relay.
    pub direct_timeout: Duration,
    /// A direct path that worked and then heard nothing for this long
    /// gives way to the relay.
    pub direct_silence: Duration,
    /// On the relay, a direct handshake is tried this often.
    pub probe_interval: Duration,
}

impl Default for PathTiming {
    fn default() -> Self {
        PathTiming {
            direct_timeout: Duration::from_secs(12),
            direct_silence: Duration::from_secs(40),
            probe_interval: Duration::from_secs(60),
        }
    }
}

/// What [`PathState::poll`] asks the engine to do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathAction {
    Nothing,
    /// The peer just moved to the relay: start a handshake through it.
    SwitchedToRelay,
    /// Send a handshake initiation straight to the endpoint over UDP.
    Probe,
}

/// The path of one peer.
#[derive(Debug, Clone)]
pub struct PathState {
    kind: PathKind,
    relay_allowed: bool,
    /// When the current attempt at a direct path started.
    direct_since: Instant,
    /// Last proof that the direct path works.
    last_direct: Option<Instant>,
    /// Next direct probe while on the relay.
    next_probe: Instant,
}

impl PathState {
    /// A new peer: direct if it has an endpoint (or may not use the
    /// relay), else on the relay.
    pub fn new(now: Instant, relay_allowed: bool, has_endpoint: bool, timing: &PathTiming) -> Self {
        let kind = if relay_allowed && !has_endpoint {
            PathKind::Relay
        } else {
            PathKind::Direct
        };
        PathState {
            kind,
            relay_allowed,
            direct_since: now,
            last_direct: None,
            next_probe: now + timing.probe_interval,
        }
    }

    pub fn kind(&self) -> PathKind {
        self.kind
    }

    /// May this peer use the relay?
    pub fn relay_allowed(&self) -> bool {
        self.relay_allowed
    }

    fn direct_within(&self, now: Instant, window: Duration) -> bool {
        self.last_direct
            .is_some_and(|at| now.saturating_duration_since(at) < window)
    }

    /// An authenticated handshake response or data packet came straight
    /// over UDP: the direct path works both ways. True when this moved
    /// the peer back from the relay.
    pub fn direct_proof(&mut self, now: Instant) -> bool {
        self.last_direct = Some(now);
        if self.kind == PathKind::Relay {
            self.kind = PathKind::Direct;
            self.direct_since = now;
            return true;
        }
        false
    }

    /// An authenticated packet came through the relay: the peer gave up
    /// on the direct path. True when this moved the peer to the relay
    /// (only if nothing came directly for `direct_timeout`).
    pub fn relayed(&mut self, now: Instant, timing: &PathTiming) -> bool {
        if self.kind == PathKind::Direct
            && self.relay_allowed
            && !self.direct_within(now, timing.direct_timeout)
        {
            self.switch_to_relay(now, timing);
            return true;
        }
        false
    }

    /// The peer's endpoint changed: a fresh direct attempt (on the relay:
    /// probe at the next poll).
    pub fn endpoint_changed(&mut self, now: Instant) {
        match self.kind {
            PathKind::Direct => self.direct_since = now,
            PathKind::Relay => self.next_probe = now,
        }
    }

    fn switch_to_relay(&mut self, now: Instant, timing: &PathTiming) {
        self.kind = PathKind::Relay;
        self.next_probe = now + timing.probe_interval;
    }

    /// Called on every timer tick: switches to the relay when the direct
    /// path does not work, and says when to probe the direct path.
    pub fn poll(&mut self, now: Instant, has_endpoint: bool, timing: &PathTiming) -> PathAction {
        match self.kind {
            PathKind::Direct => {
                if !self.relay_allowed {
                    return PathAction::Nothing;
                }
                let in_grace =
                    now.saturating_duration_since(self.direct_since) < timing.direct_timeout;
                let healthy =
                    has_endpoint && (in_grace || self.direct_within(now, timing.direct_silence));
                if healthy {
                    PathAction::Nothing
                } else {
                    self.switch_to_relay(now, timing);
                    PathAction::SwitchedToRelay
                }
            }
            PathKind::Relay => {
                if has_endpoint && now >= self.next_probe {
                    self.next_probe = now + timing.probe_interval;
                    PathAction::Probe
                } else {
                    PathAction::Nothing
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    #[test]
    fn starts_direct_with_an_endpoint_and_on_the_relay_without() {
        let t = PathTiming::default();
        let now = Instant::now();
        assert_eq!(PathState::new(now, true, true, &t).kind(), PathKind::Direct);
        assert_eq!(PathState::new(now, true, false, &t).kind(), PathKind::Relay);
        // Without the relay (static test config) it is always direct.
        assert_eq!(
            PathState::new(now, false, false, &t).kind(),
            PathKind::Direct
        );
    }

    #[test]
    fn no_direct_handshake_in_time_moves_to_the_relay() {
        let t = PathTiming::default();
        let t0 = Instant::now();
        let mut p = PathState::new(t0, true, true, &t);
        assert_eq!(p.poll(t0 + secs(11), true, &t), PathAction::Nothing);
        assert_eq!(p.poll(t0 + secs(12), true, &t), PathAction::SwitchedToRelay);
        assert_eq!(p.kind(), PathKind::Relay);
        assert_eq!(p.poll(t0 + secs(13), true, &t), PathAction::Nothing);
    }

    #[test]
    fn a_working_direct_path_stays_until_it_falls_silent() {
        let t = PathTiming::default();
        let t0 = Instant::now();
        let mut p = PathState::new(t0, true, true, &t);
        assert!(!p.direct_proof(t0 + secs(1)));
        // Keepalives every 25 s keep it direct long after the grace time.
        for n in 1..10 {
            let at = t0 + secs(1 + 25 * n);
            assert_eq!(p.poll(at, true, &t), PathAction::Nothing);
            p.direct_proof(at);
        }
        let last = t0 + secs(1 + 25 * 9);
        assert_eq!(p.poll(last + secs(39), true, &t), PathAction::Nothing);
        assert_eq!(
            p.poll(last + secs(40), true, &t),
            PathAction::SwitchedToRelay
        );
    }

    #[test]
    fn without_the_relay_nothing_ever_changes() {
        let t = PathTiming::default();
        let t0 = Instant::now();
        let mut p = PathState::new(t0, false, true, &t);
        assert_eq!(p.poll(t0 + secs(3600), false, &t), PathAction::Nothing);
        assert!(!p.relayed(t0 + secs(3600), &t));
        assert_eq!(p.kind(), PathKind::Direct);
        assert!(!p.relay_allowed());
    }

    #[test]
    fn on_the_relay_the_direct_path_is_probed_and_wins_when_it_answers() {
        let t = PathTiming::default();
        let t0 = Instant::now();
        let mut p = PathState::new(t0, true, false, &t);
        // No endpoint: nothing to probe.
        assert_eq!(p.poll(t0 + secs(120), false, &t), PathAction::Nothing);
        // An endpoint appears: probe at once, then every 60 s.
        p.endpoint_changed(t0 + secs(120));
        assert_eq!(p.poll(t0 + secs(120), true, &t), PathAction::Probe);
        assert_eq!(p.poll(t0 + secs(121), true, &t), PathAction::Nothing);
        assert_eq!(p.poll(t0 + secs(179), true, &t), PathAction::Nothing);
        assert_eq!(p.poll(t0 + secs(180), true, &t), PathAction::Probe);
        // The probe's answer came straight back.
        assert!(p.direct_proof(t0 + secs(181)));
        assert_eq!(p.kind(), PathKind::Direct);
        assert_eq!(p.poll(t0 + secs(200), true, &t), PathAction::Nothing);
    }

    #[test]
    fn the_peer_relaying_to_us_moves_us_too_unless_direct_works() {
        let t = PathTiming::default();
        let t0 = Instant::now();
        let mut p = PathState::new(t0, true, true, &t);
        assert!(p.relayed(t0 + secs(1), &t), "nothing direct yet");
        assert_eq!(p.kind(), PathKind::Relay);
        assert!(!p.relayed(t0 + secs(2), &t), "already on the relay");

        let mut p = PathState::new(t0, true, true, &t);
        p.direct_proof(t0 + secs(5));
        assert!(!p.relayed(t0 + secs(10), &t), "direct worked 5 s ago");
        assert!(p.relayed(t0 + secs(17), &t));
    }

    #[test]
    fn a_new_endpoint_restarts_the_direct_attempt() {
        let t = PathTiming::default();
        let t0 = Instant::now();
        let mut p = PathState::new(t0, true, true, &t);
        p.endpoint_changed(t0 + secs(10));
        assert_eq!(p.poll(t0 + secs(21), true, &t), PathAction::Nothing);
        assert_eq!(p.poll(t0 + secs(22), true, &t), PathAction::SwitchedToRelay);
    }

    #[test]
    fn path_kinds_are_lowercase_in_json() {
        assert_eq!(
            serde_json::to_string(&PathKind::Relay).unwrap(),
            "\"relay\""
        );
        assert_eq!(
            serde_json::from_str::<PathKind>("\"direct\"").unwrap(),
            PathKind::Direct
        );
    }
}
