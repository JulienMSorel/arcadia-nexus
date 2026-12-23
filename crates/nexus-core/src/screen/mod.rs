//! Own remote screen (phase 4): wire format, input and clipboard rules,
//! who may connect, the session state machines, quality control and
//! `screen.toml`. No I/O here: the clock (`now`, milliseconds of any
//! monotonic clock) and the randomness are passed in.
//!
//! # Protocol (version 1, TCP [`DEFAULT_PORT`] on the virtual IP)
//!
//! The device being controlled is the **host**, the other one the
//! **viewer**. The viewer opens two TCP connections to the same port:
//!
//! - **control**: greeting, session start, input, clipboard, sound, ping,
//!   frame acknowledgements, end;
//! - **media**: video frames only, host to viewer. It is tied to the
//!   session by a random [`SessionId`] that the host sent on the control
//!   connection, and must come from the same virtual IP.
//!
//! TCP delivers in order, so on one connection a big key frame on a slow
//! path would hold back sound, pings, state changes and the end of the
//! session. Input is in the opposite direction and never shares a queue
//! with the picture. The media connection can also be closed and opened
//! again without ending the session.
//!
//! Every connection starts with the 4 bytes [`MAGIC`] in both directions;
//! a caller that is not allowed is disconnected before any byte. Then
//! frames: a 4-byte big-endian length (of what follows), 1 byte kind, and
//! the body. Numbers are big endian. See [`wire`] for the rules on
//! messages and values from newer versions.
//!
//! Messages, events and actions hold what the person types and copies:
//! never write them to a log with `{:?}`.
//!
//! Modules: [`wire`] (frames and messages), [`input`] (events, pressed
//! keys, limits), [`clipboard`], [`host`] and [`viewer`] (session state
//! machines), [`flow`] (which picture to send or show), [`quality`],
//! [`config`] (`screen.toml`).

use std::collections::BTreeMap;
use std::net::Ipv4Addr;

use crate::device::Role;
pub use crate::files::Caller;
use crate::proto::{DeviceRecord, Peer};

pub mod clipboard;
pub mod config;
pub mod flow;
pub mod host;
pub mod input;
pub mod quality;
pub mod viewer;
pub mod wire;

pub use config::ScreenConfig;
pub use wire::{SessionId, VersionRange};

/// TCP port of the remote screen, on the virtual IP only.
pub const DEFAULT_PORT: u16 = 41643;

/// First 4 bytes in both directions; the trailing `1` is the framing
/// version. Messages are versioned by the greeting ([`VERSIONS`]).
pub const MAGIC: [u8; 4] = *b"NXS1";

/// Protocol versions this build speaks.
pub const VERSIONS: VersionRange = VersionRange { min: 1, max: 1 };

/// Most entries in a codec list.
pub const MAX_CODECS: usize = 16;
/// Most monitors in a list.
pub const MAX_MONITORS: usize = 16;
/// Longest monitor name, in UTF-8 bytes.
pub const MAX_MONITOR_NAME: usize = 128;
/// Largest monitor side, in pixels.
pub const MAX_MONITOR_SIDE: u32 = 16_384;
/// Monitor positions stay within plus or minus this many pixels.
pub const MAX_MONITOR_OFFSET: i32 = 262_144;
/// Largest side of an encoded picture.
pub const MAX_VIDEO_SIDE: u16 = 8192;
/// Largest encoded picture.
pub const MAX_VIDEO_PAYLOAD: usize = 4 * 1024 * 1024;
/// Largest sound packet.
pub const MAX_SOUND_PAYLOAD: usize = 16 * 1024;
/// Longest set-up data of a sound codec.
pub const MAX_SOUND_CONFIG: usize = 64;
/// Longest clipboard text, in UTF-8 bytes with `\n` line ends.
pub const MAX_CLIPBOARD_BYTES: usize = 256 * 1024;
/// Most input events in one message.
pub const MAX_INPUT_EVENTS: usize = 64;
/// Longest text of one input event, in UTF-8 bytes.
pub const MAX_TEXT_INPUT: usize = 255;
/// Largest wheel movement of one event (20 notches of 120).
pub const MAX_WHEEL: i16 = 2400;
/// Largest message of a kind this version does not know (read, ignored).
pub const MAX_UNKNOWN_BODY: usize = 64 * 1024;

/// Input events per second the host takes, and the burst it allows.
pub const INPUT_EVENTS_PER_SEC: u64 = 500;
pub const INPUT_BURST: u64 = 1000;

/// Time for the greeting and the start of a connection.
pub const HANDSHAKE_TIMEOUT_MS: u64 = 10_000;
/// Time a session may be without a media connection.
pub const ATTACH_TIMEOUT_MS: u64 = 15_000;
/// A side that hears nothing on the control connection for this long ends
/// the session.
pub const IDLE_TIMEOUT_MS: u64 = 15_000;
/// Each side pings this often.
pub const PING_INTERVAL_MS: u64 = 1000;
/// After "Disconnect" on the host, nobody may start for this long.
pub const DISCONNECT_HOLD_MS: u64 = 10_000;
/// Most connections the host keeps, the session's two included.
pub const MAX_CONNECTIONS: usize = 8;

/// Who may see and control this device: every **owner** device in the
/// peers list, by virtual IP, never this device itself. A guest device
/// (`me` not an owner) lets nobody in. On purpose not shared with
/// [`crate::files::allowed_callers`]: a change of the rules for folders
/// must never open the screen.
pub fn allowed_viewers(me: &DeviceRecord, peers: &[Peer]) -> BTreeMap<Ipv4Addr, Caller> {
    if me.role != Role::Owner {
        return BTreeMap::new();
    }
    peers
        .iter()
        .map(|p| &p.device)
        .filter(|d| {
            d.role == Role::Owner && d.virtual_ip != me.virtual_ip && d.device_id != me.device_id
        })
        .map(|d| {
            (
                d.virtual_ip,
                Caller {
                    device_id: d.device_id,
                    name: d.name.clone(),
                },
            )
        })
        .collect()
}

/// A token bucket with a passed-in clock.
#[derive(Debug, Clone)]
pub(crate) struct Bucket {
    per_sec: u64,
    burst: u64,
    /// Thousandths of a token.
    level: u64,
    at: u64,
}

impl Bucket {
    pub(crate) fn new(per_sec: u64, burst: u64, now: u64) -> Self {
        Self {
            per_sec,
            burst,
            level: burst * 1000,
            at: now,
        }
    }

    pub(crate) fn take(&mut self, now: u64) -> bool {
        let elapsed = now.saturating_sub(self.at);
        self.at = self.at.max(now);
        self.level = self
            .level
            .saturating_add(elapsed.saturating_mul(self.per_sec))
            .min(self.burst * 1000);
        if self.level >= 1000 {
            self.level -= 1000;
            true
        } else {
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::device::{Device, DeviceId};
    use crate::identity::KeyPair;
    use crate::proto::Reach;

    fn record(id: u64, role: Role) -> DeviceRecord {
        DeviceRecord::from_device(Device {
            id: DeviceId(id),
            name: format!("d{id}"),
            public_key: KeyPair::generate().public_key(),
            vip: Ipv4Addr::new(100, 64, 0, id as u8),
            role,
        })
    }

    #[test]
    fn only_other_owner_devices_may_view() {
        let me = record(1, Role::Owner);
        // A guest with this very port shared still gets nothing.
        let guest = record(3, Role::guest([(DeviceId(1), [DEFAULT_PORT])]));
        let peers: Vec<Peer> = [record(2, Role::Owner), guest.clone(), me.clone()]
            .into_iter()
            .map(|device| Peer {
                device,
                reach: Reach::All,
            })
            .collect();
        let allowed = allowed_viewers(&me, &peers);
        assert_eq!(
            allowed.keys().copied().collect::<Vec<_>>(),
            [Ipv4Addr::new(100, 64, 0, 2)]
        );
        assert_eq!(allowed[&Ipv4Addr::new(100, 64, 0, 2)].name, "d2");
        assert!(allowed_viewers(&guest, &peers).is_empty());
    }

    #[test]
    fn bucket_refills_with_the_clock() {
        let mut b = Bucket::new(10, 2, 0);
        assert!(b.take(0) && b.take(0));
        assert!(!b.take(0));
        assert!(!b.take(99));
        assert!(b.take(100));
        // A clock that goes back gives nothing; a huge jump only the burst.
        assert!(!b.take(50));
        assert!(b.take(u64::MAX) && b.take(u64::MAX) && !b.take(u64::MAX));
    }
}
