//! The controlled device's rules as a state machine. The service feeds it
//! with connections, messages, local changes and the clock, and performs
//! the [`HostAction`]s it answers, in order.
//!
//! A connection goes: *new* (magic exchanged) → `Hello` → *greeted* →
//! `Start` → *control connection of the session*; or *new* → `Attach` →
//! *media connection of the session*. What may arrive in each state:
//!
//! | State | Accepted | Anything else |
//! |---|---|---|
//! | new | `Hello`, `Attach` | closed |
//! | greeted | `Start`, `Ping`, `End` | closed |
//! | control | all but `Hello`, `Attach`, `Start` | the session ends |
//! | media | nothing | the session ends |
//!
//! Input counts only while the media connection is there (nobody works
//! blind) and the [`HostState`] takes it. Whatever a person at the host
//! decides wins: [`Host::disconnect`] and [`Host::set_enabled`] forget the
//! session before the viewer is told, so nothing it sends later matters.

use std::collections::BTreeMap;
use std::net::Ipv4Addr;

use super::clipboard::{ClipboardSync, Skip};
use super::input::{InputEvent, InputFilter, Release, Verdict};
use super::wire::{
    choose, Capabilities, EndReason, FrameAck, HostMsg, HostState, Monitor, Options, QualityMode,
    Refusal, SessionId, SoundCodec, VideoCodec, ViewerMsg,
};
use super::{
    Bucket, Caller, ATTACH_TIMEOUT_MS, DISCONNECT_HOLD_MS, HANDSHAKE_TIMEOUT_MS, IDLE_TIMEOUT_MS,
    MAX_CONNECTIONS, MAX_MONITORS, PING_INTERVAL_MS, VERSIONS,
};

/// A number the service gives each accepted connection; never reused.
pub type ConnId = u64;

/// What the service must do, in this order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostAction {
    Send {
        conn: ConnId,
        msg: HostMsg,
    },
    /// Close it once what was sent is out (or after a second).
    Close {
        conn: ConnId,
    },
    /// Show the notice with "Disconnect". Comes before any picture.
    SessionStarted {
        caller: Caller,
    },
    /// Take the notice away.
    SessionEnded {
        caller: Caller,
        reason: EndReason,
    },
    /// Send pictures to this (new) media connection.
    StartVideo {
        conn: ConnId,
        codec: VideoCodec,
        monitor: Option<u32>,
    },
    StopVideo,
    /// Another monitor from now on.
    ShowMonitor(Option<u32>),
    /// See [`super::flow::FrameSender::key_requested`].
    KeyFrameRequested,
    FrameAck(FrameAck),
    /// See [`super::flow::FrameSender::round_trip`].
    RoundTrip(u32),
    Quality(QualityMode),
    /// Send sound with this codec, or stop.
    Sound(Option<SoundCodec>),
    Inject(InputEvent),
    /// Let go of these keys and buttons, without moving the mouse.
    Release(Vec<Release>),
    /// Windows line ends.
    SetClipboard(String),
    /// The local text was too long to send.
    ClipboardTooLarge,
}

type Actions = Vec<HostAction>;

#[derive(Debug)]
enum Stage {
    New,
    Greeted(Capabilities),
    Control,
    Media,
}

#[derive(Debug)]
struct Conn {
    ip: Ipv4Addr,
    /// The session's id if this connection starts one.
    id: SessionId,
    since: u64,
    stage: Stage,
}

#[derive(Debug)]
struct Session {
    ip: Ipv4Addr,
    caller: Caller,
    id: SessionId,
    control: ConnId,
    media: Option<ConnId>,
    /// Since when there is no media connection.
    media_lost_at: u64,
    codec: VideoCodec,
    sound_codec: Option<SoundCodec>,
    /// What both sides are able to do, and what the viewer wants.
    able: Options,
    wanted: Options,
    /// Last [`HostAction::Sound`].
    sound: Option<SoundCodec>,
    monitor: Option<u32>,
    quality: QualityMode,
    input: InputFilter,
    clipboard: ClipboardSync,
    clipboard_rate: Bucket,
    request_rate: Bucket,
    heard_at: u64,
    pinged_at: u64,
    ping: Option<u64>,
}

/// The remote screen of this device. One session at a time.
#[derive(Debug)]
pub struct Host {
    caps: Capabilities,
    enabled: bool,
    allowed: Options,
    callers: BTreeMap<Ipv4Addr, Caller>,
    state: HostState,
    monitors: Vec<Monitor>,
    conns: BTreeMap<ConnId, Conn>,
    session: Option<Session>,
    hold_until: u64,
}

impl Host {
    /// Off, with nobody allowed, until told otherwise.
    pub fn new(caps: Capabilities) -> Self {
        Self {
            caps,
            enabled: false,
            allowed: Options::default(),
            callers: BTreeMap::new(),
            state: HostState::NoDesktop,
            monitors: Vec::new(),
            conns: BTreeMap::new(),
            session: None,
            hold_until: 0,
        }
    }

    /// Who is controlling this device now.
    pub fn viewer(&self) -> Option<&Caller> {
        self.session.as_ref().map(|s| &s.caller)
    }

    // ------------------------------------------------------- local side

    /// From `screen.toml`. Off ends the session at once.
    pub fn set_enabled(&mut self, enabled: bool) -> Actions {
        let mut out = Vec::new();
        self.enabled = enabled;
        if !enabled {
            self.finish(EndReason::SwitchedOff, &mut out);
            for conn in self.conns.keys().copied().collect::<Vec<_>>() {
                self.refuse(conn, Refusal::SwitchedOff, &mut out);
            }
        }
        out
    }

    /// From `screen.toml`: clipboard and sound allowed or not.
    pub fn set_allowed(&mut self, allowed: Options) -> Actions {
        let mut out = Vec::new();
        if allowed != self.allowed {
            self.allowed = allowed;
            if let Some(s) = &self.session {
                out.push(send(s.control, HostMsg::Options(allowed.and(s.able))));
            }
            self.apply_options(&mut out);
        }
        out
    }

    /// From [`super::allowed_viewers`], at every sync. A caller that is not
    /// there any more is cut off.
    pub fn set_callers(&mut self, callers: BTreeMap<Ipv4Addr, Caller>) -> Actions {
        let mut out = Vec::new();
        self.callers = callers;
        let gone = self.session.as_ref().is_some_and(|s| {
            // The address may belong to another device now.
            self.callers.get(&s.ip).map(|c| c.device_id) != Some(s.caller.device_id)
        });
        if gone {
            self.finish(EndReason::NotAllowed, &mut out);
        }
        let others: Vec<ConnId> = self
            .conns
            .iter()
            .filter(|(_, c)| !self.callers.contains_key(&c.ip))
            .map(|(id, _)| *id)
            .collect();
        for conn in others {
            self.refuse(conn, Refusal::NotAllowed, &mut out);
        }
        out
    }

    /// What is on the screen. Keys are let go when it stops taking input.
    pub fn set_state(&mut self, state: HostState) -> Actions {
        let mut out = Vec::new();
        if state != self.state {
            self.state = state;
            if let Some(s) = &mut self.session {
                if !state.takes_input() {
                    release(s, &mut out);
                }
                out.push(send(s.control, HostMsg::State(state)));
            }
        }
        out
    }

    /// The monitors now (at most [`MAX_MONITORS`] are kept). If the shown
    /// one is gone, the main one takes its place.
    pub fn set_monitors(&mut self, mut monitors: Vec<Monitor>) -> Actions {
        let mut out = Vec::new();
        monitors.truncate(MAX_MONITORS);
        if monitors != self.monitors {
            self.monitors = monitors;
            let current = self.session.as_ref().and_then(|s| s.monitor);
            self.show_monitor(current, &mut out);
        }
        out
    }

    /// The Windows clipboard has a new text.
    pub fn clipboard_changed(&mut self, text: &str) -> Actions {
        let Some(s) = &mut self.session else {
            return Vec::new();
        };
        match s.clipboard.local_changed(text) {
            Ok(text) => vec![send(s.control, HostMsg::Clipboard(text))],
            Err(Skip::TooLarge) => vec![HostAction::ClipboardTooLarge],
            Err(_) => Vec::new(),
        }
    }

    /// The person at this device pressed "Disconnect".
    pub fn disconnect(&mut self, now: u64) -> Actions {
        self.hold_until = now.saturating_add(DISCONNECT_HOLD_MS);
        self.end(EndReason::HostDisconnected)
    }

    /// Ends the session for another reason of this device:
    /// [`EndReason::HostStopping`], [`EndReason::HostFailed`].
    pub fn end(&mut self, reason: EndReason) -> Actions {
        let mut out = Vec::new();
        self.finish(reason, &mut out);
        out
    }

    // ------------------------------------------------------ connections

    /// May this address connect at all? Ask before reading or sending a
    /// byte; if not, close the connection without an answer.
    pub fn may_connect(&self, ip: Ipv4Addr) -> bool {
        self.callers.contains_key(&ip) && self.conns.len() < MAX_CONNECTIONS
    }

    /// A connection was accepted and the magic exchanged. `id` is fresh
    /// randomness for this connection.
    pub fn connected(&mut self, conn: ConnId, ip: Ipv4Addr, id: SessionId, now: u64) -> Actions {
        if !self.may_connect(ip) {
            return vec![HostAction::Close { conn }];
        }
        let stage = Stage::New;
        let since = now;
        self.conns.insert(
            conn,
            Conn {
                ip,
                id,
                since,
                stage,
            },
        );
        Vec::new()
    }

    /// Bytes arrived, also a part of a message or one of an unknown kind:
    /// a long message on a slow path is not silence.
    pub fn heard(&mut self, conn: ConnId, now: u64) {
        if let Some(s) = self.session.as_mut().filter(|s| s.control == conn) {
            s.heard_at = now;
        }
    }

    /// The connection ended by itself.
    pub fn closed(&mut self, conn: ConnId, now: u64) -> Actions {
        let mut out = Vec::new();
        self.conns.remove(&conn);
        if let Some(s) = &mut self.session {
            if s.control == conn {
                self.finish(EndReason::ConnectionLost, &mut out);
            } else if s.media == Some(conn) {
                s.media = None;
                s.media_lost_at = now;
                release(s, &mut out);
                out.push(HostAction::StopVideo);
                self.apply_options(&mut out);
            }
        }
        out
    }

    /// The connection sent something that is not a valid message.
    pub fn broken(&mut self, conn: ConnId) -> Actions {
        let mut out = Vec::new();
        self.violation(conn, &mut out);
        out
    }

    pub fn message(&mut self, conn: ConnId, msg: ViewerMsg, now: u64) -> Actions {
        let mut out = Vec::new();
        // A connection that was just closed may still have messages.
        let Some(c) = self.conns.get_mut(&conn) else {
            return out;
        };
        match (&c.stage, msg) {
            (Stage::New, ViewerMsg::Hello { versions, caps }) => {
                if !self.enabled {
                    self.refuse(conn, Refusal::SwitchedOff, &mut out);
                } else if let Some(version) = VERSIONS.common(versions) {
                    c.stage = Stage::Greeted(caps);
                    let caps = self.caps.clone();
                    out.push(send(conn, HostMsg::Hello { version, caps }));
                } else {
                    self.refuse(conn, Refusal::Version, &mut out);
                }
            }
            (Stage::New, ViewerMsg::Attach { session }) => self.attach(conn, session, &mut out),
            (
                Stage::Greeted(_),
                ViewerMsg::Start {
                    monitor,
                    options,
                    quality,
                },
            ) => self.start(conn, monitor, options, quality, now, &mut out),
            (Stage::Greeted(_), ViewerMsg::Ping { token }) => {
                out.push(send(conn, HostMsg::Pong { token }));
            }
            (Stage::Greeted(_), ViewerMsg::End(_)) => {
                self.conns.remove(&conn);
                out.push(HostAction::Close { conn });
            }
            (Stage::Control, msg) => self.in_session(conn, msg, now, &mut out),
            _ => self.violation(conn, &mut out),
        }
        out
    }

    /// Call it a few times per second.
    pub fn tick(&mut self, now: u64) -> Actions {
        let mut out = Vec::new();
        let slow: Vec<ConnId> = self
            .conns
            .iter()
            .filter(|(_, c)| {
                matches!(c.stage, Stage::New | Stage::Greeted(_))
                    && now.saturating_sub(c.since) >= HANDSHAKE_TIMEOUT_MS
            })
            .map(|(id, _)| *id)
            .collect();
        for conn in slow {
            self.conns.remove(&conn);
            out.push(HostAction::Close { conn });
        }
        if let Some(s) = &mut self.session {
            let no_picture =
                s.media.is_none() && now.saturating_sub(s.media_lost_at) >= ATTACH_TIMEOUT_MS;
            if no_picture || now.saturating_sub(s.heard_at) >= IDLE_TIMEOUT_MS {
                self.finish(EndReason::Timeout, &mut out);
            } else if s.ping.is_none() && now.saturating_sub(s.pinged_at) >= PING_INTERVAL_MS {
                s.ping = Some(now);
                s.pinged_at = now;
                out.push(send(s.control, HostMsg::Ping { token: now }));
            }
        }
        out
    }

    // --------------------------------------------------------- internal

    fn start(
        &mut self,
        conn: ConnId,
        monitor: Option<u32>,
        wanted: Options,
        quality: QualityMode,
        now: u64,
        out: &mut Actions,
    ) {
        let Some(c) = self.conns.get(&conn) else {
            return;
        };
        let (ip, id) = (c.ip, c.id);
        let Stage::Greeted(viewer) = &c.stage else {
            return;
        };
        let Some(caller) = self.callers.get(&ip).cloned() else {
            return self.refuse(conn, Refusal::NotAllowed, out);
        };
        if !self.enabled {
            return self.refuse(conn, Refusal::SwitchedOff, out);
        }
        if now < self.hold_until {
            return self.refuse(conn, Refusal::JustDisconnected, out);
        }
        if self.session.as_ref().is_some_and(|s| s.ip != ip) {
            return self.refuse(conn, Refusal::Busy, out);
        }
        if self.state == HostState::NoDesktop {
            return self.refuse(conn, Refusal::NoDesktop, out);
        }
        let Some(codec) = choose(&self.caps.video, &viewer.video) else {
            return self.refuse(conn, Refusal::NoCodec, out);
        };
        let sound_codec = choose(&self.caps.sound, &viewer.sound);
        let able = Options {
            clipboard: self.caps.clipboard && viewer.clipboard,
            sound: sound_codec.is_some(),
        };
        // The same device again: its connection broke and this side has not
        // noticed yet, or the person opened it twice. The newest wins.
        self.finish(EndReason::Replaced, out);

        if let Some(c) = self.conns.get_mut(&conn) {
            c.stage = Stage::Control;
        }
        let monitor = self.existing_or_main(monitor);
        self.session = Some(Session {
            ip,
            caller: caller.clone(),
            id,
            control: conn,
            media: None,
            media_lost_at: now,
            codec,
            sound_codec,
            able,
            wanted,
            sound: None,
            monitor,
            quality,
            input: InputFilter::new(now),
            clipboard: ClipboardSync::new(false),
            clipboard_rate: Bucket::new(4, 8, now),
            request_rate: Bucket::new(20, 40, now),
            heard_at: now,
            pinged_at: now,
            ping: None,
        });
        out.push(HostAction::SessionStarted { caller });
        out.push(HostAction::Quality(quality));
        out.push(send(
            conn,
            HostMsg::Started {
                session: id,
                codec,
                state: self.state,
                options: self.allowed.and(able),
            },
        ));
        out.push(send(conn, self.monitors_msg(monitor)));
        self.apply_options(out);
    }

    fn attach(&mut self, conn: ConnId, id: SessionId, out: &mut Actions) {
        let ip = self.conns.get(&conn).map(|c| c.ip);
        let Some(s) = self
            .session
            .as_mut()
            .filter(|s| Some(s.ip) == ip && s.id == id)
        else {
            let reason = if self.enabled {
                Refusal::BadSession
            } else {
                Refusal::SwitchedOff
            };
            return self.refuse(conn, reason, out);
        };
        if let Some(old) = s.media.replace(conn) {
            self.conns.remove(&old);
            out.push(HostAction::StopVideo);
            out.push(HostAction::Close { conn: old });
        }
        if let Some(c) = self.conns.get_mut(&conn) {
            c.stage = Stage::Media;
        }
        out.push(send(conn, HostMsg::Attached));
        out.push(HostAction::StartVideo {
            conn,
            codec: s.codec,
            monitor: s.monitor,
        });
        self.apply_options(out);
    }

    fn in_session(&mut self, conn: ConnId, msg: ViewerMsg, now: u64, out: &mut Actions) {
        let Some(s) = self.session.as_mut().filter(|s| s.control == conn) else {
            return;
        };
        s.heard_at = now;
        match msg {
            ViewerMsg::Hello { .. } | ViewerMsg::Attach { .. } | ViewerMsg::Start { .. } => {
                self.violation(conn, out);
            }
            ViewerMsg::Input(events) => {
                let works = s.media.is_some() && self.state.takes_input();
                for event in events {
                    // Without input nothing is down, so nothing to let go.
                    if !works {
                        break;
                    }
                    match s.input.check(&event, s.monitor, now) {
                        Verdict::Inject => out.push(HostAction::Inject(event)),
                        Verdict::Release(list) if !list.is_empty() => {
                            out.push(HostAction::Release(list));
                        }
                        Verdict::Release(_) | Verdict::Drop => {}
                    }
                }
            }
            ViewerMsg::Clipboard(text) => {
                if s.clipboard_rate.take(now) {
                    out.extend(s.clipboard.received(&text).map(HostAction::SetClipboard));
                }
            }
            ViewerMsg::SetOptions(wanted) => {
                s.wanted = wanted;
                self.apply_options(out);
            }
            ViewerMsg::FrameAck(ack) => {
                if s.media.is_some() {
                    out.push(HostAction::FrameAck(ack));
                }
            }
            ViewerMsg::Pong { token } => {
                if s.ping == Some(token) {
                    s.ping = None;
                    let rtt = u32::try_from(now.saturating_sub(token)).unwrap_or(u32::MAX);
                    out.push(HostAction::RoundTrip(rtt));
                }
            }
            ViewerMsg::End(_) => self.finish(EndReason::ViewerClosed, out),
            // The rest makes work for the host: not more than 20 a second.
            _ if !s.request_rate.take(now) => {}
            ViewerMsg::SelectMonitor { id } => {
                // One that was just unplugged: the answer tells.
                let exists = self.monitors.iter().any(|m| m.id == id);
                let id = if exists { Some(id) } else { s.monitor };
                self.show_monitor(id, out);
            }
            ViewerMsg::SetQuality(mode) => {
                if mode != s.quality {
                    s.quality = mode;
                    out.push(HostAction::Quality(mode));
                }
            }
            ViewerMsg::RequestKeyFrame => out.push(HostAction::KeyFrameRequested),
            ViewerMsg::Ping { token } => out.push(send(conn, HostMsg::Pong { token })),
        }
    }

    /// Shows `id`, or the main monitor if it is not there, and tells the
    /// viewer.
    fn show_monitor(&mut self, id: Option<u32>, out: &mut Actions) {
        let id = self.existing_or_main(id);
        let msg = self.monitors_msg(id);
        let Some(s) = &mut self.session else {
            return;
        };
        if s.monitor != id {
            release(s, out);
            s.monitor = id;
            out.push(HostAction::ShowMonitor(id));
        }
        out.push(send(s.control, msg));
    }

    fn existing_or_main(&self, id: Option<u32>) -> Option<u32> {
        let all = &self.monitors;
        all.iter()
            .find(|m| Some(m.id) == id)
            .or_else(|| all.iter().find(|m| m.primary))
            .or_else(|| all.first())
            .map(|m| m.id)
    }

    fn monitors_msg(&self, current: Option<u32>) -> HostMsg {
        HostMsg::Monitors {
            list: self.monitors.clone(),
            current,
        }
    }

    /// Clipboard and sound follow what is allowed, possible and wanted.
    fn apply_options(&mut self, out: &mut Actions) {
        let Some(s) = &mut self.session else {
            return;
        };
        let on = self.allowed.and(s.able).and(s.wanted);
        if s.clipboard.is_on() != on.clipboard {
            s.clipboard.set_on(on.clipboard);
        }
        let sound = s.sound_codec.filter(|_| on.sound && s.media.is_some());
        if s.sound != sound {
            s.sound = sound;
            out.push(HostAction::Sound(sound));
        }
    }

    /// Ends the session, if there is one: first what matters on this
    /// device, then the viewer is told.
    fn finish(&mut self, reason: EndReason, out: &mut Actions) {
        let Some(mut s) = self.session.take() else {
            return;
        };
        release(&mut s, out);
        if s.sound.is_some() {
            out.push(HostAction::Sound(None));
        }
        if s.media.is_some() {
            out.push(HostAction::StopVideo);
        }
        out.push(HostAction::SessionEnded {
            caller: s.caller,
            reason,
        });
        if self.conns.remove(&s.control).is_some() {
            out.push(send(s.control, HostMsg::End(reason)));
            out.push(HostAction::Close { conn: s.control });
        }
        if let Some(conn) = s.media.filter(|m| self.conns.remove(m).is_some()) {
            out.push(HostAction::Close { conn });
        }
    }

    fn refuse(&mut self, conn: ConnId, reason: Refusal, out: &mut Actions) {
        self.conns.remove(&conn);
        let versions = VERSIONS;
        out.push(send(conn, HostMsg::Refused { reason, versions }));
        out.push(HostAction::Close { conn });
    }

    fn violation(&mut self, conn: ConnId, out: &mut Actions) {
        let in_session = self
            .session
            .as_ref()
            .is_some_and(|s| s.control == conn || s.media == Some(conn));
        if in_session {
            self.finish(EndReason::Protocol, out);
        } else if self.conns.remove(&conn).is_some() {
            out.push(send(conn, HostMsg::End(EndReason::Protocol)));
            out.push(HostAction::Close { conn });
        }
    }
}

fn send(conn: ConnId, msg: HostMsg) -> HostAction {
    HostAction::Send { conn, msg }
}

fn release(s: &mut Session, out: &mut Actions) {
    let list = s.input.release_all();
    if !list.is_empty() {
        out.push(HostAction::Release(list));
    }
}

#[cfg(test)]
mod tests {
    use super::super::input::{Key, KeyPrefix, MouseButton, PointerPos};
    use super::super::wire::VersionRange;
    use super::*;
    use crate::device::DeviceId;

    const LAPTOP: Ipv4Addr = Ipv4Addr::new(100, 64, 0, 2);
    const TABLET: Ipv4Addr = Ipv4Addr::new(100, 64, 0, 3);
    const STRANGER: Ipv4Addr = Ipv4Addr::new(100, 64, 0, 9);
    const ALL: Options = Options {
        clipboard: true,
        sound: true,
    };

    fn id(n: u8) -> SessionId {
        SessionId::from_random([n; 16]).unwrap()
    }

    fn caps() -> Capabilities {
        Capabilities {
            video: vec![VideoCodec::H264],
            sound: vec![SoundCodec::AacLc],
            clipboard: true,
        }
    }

    fn monitor(id: u32, primary: bool) -> Monitor {
        Monitor {
            id,
            x: 0,
            y: 0,
            width: 1920,
            height: 1080,
            primary,
            name: format!("Monitor {id}"),
        }
    }

    fn callers(ips: &[Ipv4Addr]) -> BTreeMap<Ipv4Addr, Caller> {
        ips.iter()
            .map(|ip| {
                let device_id = DeviceId(u64::from(ip.octets()[3]));
                let name = format!("d{}", ip.octets()[3]);
                (*ip, Caller { device_id, name })
            })
            .collect()
    }

    fn host() -> Host {
        let mut h = Host::new(caps());
        h.set_enabled(true);
        h.set_allowed(ALL);
        h.set_callers(callers(&[LAPTOP, TABLET]));
        h.set_state(HostState::Desktop);
        h.set_monitors(vec![monitor(1, false), monitor(2, true)]);
        h
    }

    fn hello() -> ViewerMsg {
        ViewerMsg::Hello {
            versions: VERSIONS,
            caps: caps(),
        }
    }

    fn start_msg() -> ViewerMsg {
        ViewerMsg::Start {
            monitor: None,
            options: ALL,
            quality: QualityMode::Automatic,
        }
    }

    /// Connection `conn` greets and asks to start.
    fn start(h: &mut Host, conn: ConnId, ip: Ipv4Addr, now: u64) -> Actions {
        assert!(h.connected(conn, ip, id(conn as u8), now).is_empty());
        let out = h.message(conn, hello(), now);
        assert!(
            matches!(
                &out[..],
                [HostAction::Send {
                    msg: HostMsg::Hello { version: 1, .. },
                    ..
                }]
            ),
            "{out:?}"
        );
        h.message(conn, start_msg(), now)
    }

    /// A running session of the laptop: control 1, media 2.
    fn active(now: u64) -> Host {
        let mut h = host();
        start(&mut h, 1, LAPTOP, now);
        h.connected(2, LAPTOP, id(200), now);
        let out = h.message(2, ViewerMsg::Attach { session: id(1) }, now);
        assert!(out.contains(&HostAction::StartVideo {
            conn: 2,
            codec: VideoCodec::H264,
            monitor: Some(2)
        }));
        assert!(out.contains(&HostAction::Sound(Some(SoundCodec::AacLc))));
        h
    }

    fn refused(out: &Actions) -> Option<Refusal> {
        out.iter().find_map(|a| match a {
            HostAction::Send {
                msg: HostMsg::Refused { reason, .. },
                ..
            } => Some(*reason),
            _ => None,
        })
    }

    fn ended(out: &Actions) -> Option<EndReason> {
        out.iter().find_map(|a| match a {
            HostAction::SessionEnded { reason, .. } => Some(*reason),
            _ => None,
        })
    }

    fn key(down: bool) -> InputEvent {
        InputEvent::Key {
            key: Key::new(0x1E, KeyPrefix::None).unwrap(),
            down,
        }
    }

    fn press_all(h: &mut Host, now: u64) -> Vec<Release> {
        let button = InputEvent::Button {
            button: MouseButton::Left,
            down: true,
            at: PointerPos {
                monitor: 2,
                x: 0,
                y: 0,
            },
        };
        let out = h.message(1, ViewerMsg::Input(vec![key(true), button.clone()]), now);
        assert_eq!(
            out,
            [HostAction::Inject(key(true)), HostAction::Inject(button)]
        );
        vec![
            Release::Button(MouseButton::Left),
            Release::Key(Key::new(0x1E, KeyPrefix::None).unwrap()),
        ]
    }

    #[test]
    fn a_new_host_is_off_and_lets_nobody_in() {
        let mut h = Host::new(caps());
        assert!(!h.may_connect(LAPTOP));
        assert_eq!(
            h.connected(1, LAPTOP, id(1), 0),
            [HostAction::Close { conn: 1 }]
        );
        h.set_callers(callers(&[LAPTOP]));
        h.connected(2, LAPTOP, id(2), 0);
        let out = h.message(2, hello(), 0);
        assert_eq!(refused(&out), Some(Refusal::SwitchedOff));
        assert_eq!(out.last(), Some(&HostAction::Close { conn: 2 }));
        assert!(h.message(2, start_msg(), 0).is_empty(), "already closed");
    }

    #[test]
    fn unknown_addresses_get_no_answer() {
        let mut h = host();
        assert!(!h.may_connect(STRANGER));
        assert_eq!(
            h.connected(1, STRANGER, id(1), 0),
            [HostAction::Close { conn: 1 }]
        );
        assert!(h.message(1, hello(), 0).is_empty());
    }

    #[test]
    fn a_session_starts_with_the_notice_first() {
        let mut h = host();
        let out = start(&mut h, 1, LAPTOP, 0);
        assert!(matches!(&out[0], HostAction::SessionStarted { caller } if caller.name == "d2"));
        assert!(out.contains(&send(
            1,
            HostMsg::Started {
                session: id(1),
                codec: VideoCodec::H264,
                state: HostState::Desktop,
                options: ALL,
            }
        )));
        assert!(matches!(
            out.last(),
            Some(HostAction::Send { msg: HostMsg::Monitors { list, current: Some(2) }, .. })
                if list.len() == 2
        ));
        assert_eq!(h.viewer().unwrap().device_id, DeviceId(2));
    }

    #[test]
    fn refusals() {
        // Another device while busy.
        let mut h = active(0);
        let out = start(&mut h, 3, TABLET, 0);
        assert_eq!(refused(&out), Some(Refusal::Busy));
        assert!(h.viewer().is_some_and(|v| v.name == "d2"));

        let mut h = host();
        h.connected(1, LAPTOP, id(1), 0);
        let newer = ViewerMsg::Hello {
            versions: VersionRange { min: 2, max: 3 },
            caps: caps(),
        };
        assert_eq!(refused(&h.message(1, newer, 0)), Some(Refusal::Version));

        h.connected(2, LAPTOP, id(2), 0);
        let odd = ViewerMsg::Hello {
            versions: VERSIONS,
            caps: Capabilities {
                video: vec![VideoCodec::Other(9)],
                ..caps()
            },
        };
        h.message(2, odd, 0);
        let out = h.message(2, start_msg(), 0);
        assert_eq!(refused(&out), Some(Refusal::NoCodec));

        h.set_state(HostState::NoDesktop);
        let out = start(&mut h, 3, LAPTOP, 0);
        assert_eq!(refused(&out), Some(Refusal::NoDesktop));
        // A protected screen is no reason to refuse.
        h.set_state(HostState::ProtectedHidden);
        assert_eq!(refused(&start(&mut h, 4, LAPTOP, 0)), None);
    }

    #[test]
    fn the_same_device_replaces_its_own_session() {
        let mut h = active(0);
        let held = press_all(&mut h, 0);
        let out = start(&mut h, 5, LAPTOP, 100);
        assert_eq!(out[0], HostAction::Release(held));
        assert_eq!(ended(&out), Some(EndReason::Replaced));
        assert!(out.contains(&HostAction::Close { conn: 1 }));
        assert!(out.contains(&HostAction::Close { conn: 2 }));
        assert!(out
            .iter()
            .any(|a| matches!(a, HostAction::SessionStarted { .. })));
        // The old connections mean nothing now, nor does the old id.
        assert!(h.closed(1, 100).is_empty());
        assert!(h
            .message(1, ViewerMsg::Input(vec![key(true)]), 100)
            .is_empty());
        h.connected(6, LAPTOP, id(6), 100);
        let out = h.message(6, ViewerMsg::Attach { session: id(1) }, 100);
        assert_eq!(refused(&out), Some(Refusal::BadSession));
        assert!(h.viewer().is_some());
    }

    #[test]
    fn the_media_connection_must_belong_to_the_session() {
        let mut h = host();
        h.connected(1, LAPTOP, id(1), 0);
        let out = h.message(1, ViewerMsg::Attach { session: id(1) }, 0);
        assert_eq!(refused(&out), Some(Refusal::BadSession), "no session");
        start(&mut h, 2, LAPTOP, 0);
        // Wrong id; right id from another device.
        h.connected(3, LAPTOP, id(3), 0);
        let out = h.message(3, ViewerMsg::Attach { session: id(3) }, 0);
        assert_eq!(refused(&out), Some(Refusal::BadSession));
        h.connected(4, TABLET, id(4), 0);
        let out = h.message(4, ViewerMsg::Attach { session: id(2) }, 0);
        assert_eq!(refused(&out), Some(Refusal::BadSession));
        // A second right one takes the place of the first.
        h.connected(5, LAPTOP, id(5), 0);
        h.message(5, ViewerMsg::Attach { session: id(2) }, 0);
        h.connected(6, LAPTOP, id(6), 0);
        let out = h.message(6, ViewerMsg::Attach { session: id(2) }, 0);
        assert!(out.contains(&HostAction::Close { conn: 5 }));
        assert!(h.closed(5, 0).is_empty());
        assert!(h.viewer().is_some());
    }

    #[test]
    fn messages_out_of_order_end_the_connection() {
        let mut h = host();
        h.connected(1, LAPTOP, id(1), 0);
        let out = h.message(1, ViewerMsg::Input(vec![key(true)]), 0);
        assert_eq!(out[0], send(1, HostMsg::End(EndReason::Protocol)));
        assert_eq!(out[1], HostAction::Close { conn: 1 });
        h.connected(2, LAPTOP, id(2), 0);
        h.message(2, hello(), 0);
        let out = h.message(2, hello(), 0);
        assert_eq!(out[1], HostAction::Close { conn: 2 });

        for (conn, msg) in [
            (1, start_msg()),
            (1, hello()),
            (2, ViewerMsg::RequestKeyFrame),
            (2, ViewerMsg::Input(vec![key(true)])),
        ] {
            let mut h = active(0);
            assert_eq!(ended(&h.message(conn, msg, 0)), Some(EndReason::Protocol));
        }
        let mut h = active(0);
        assert_eq!(ended(&h.broken(2)), Some(EndReason::Protocol));
        assert!(h.broken(2).is_empty());
    }

    #[test]
    fn the_person_at_the_host_wins() {
        let mut h = active(1000);
        let held = press_all(&mut h, 1000);
        let out = h.disconnect(2000);
        assert_eq!(out[0], HostAction::Release(held));
        assert_eq!(ended(&out), Some(EndReason::HostDisconnected));
        let told = send(1, HostMsg::End(EndReason::HostDisconnected));
        assert!(out.contains(&told));
        assert!(h.viewer().is_none());
        assert!(h
            .message(1, ViewerMsg::Input(vec![key(true)]), 2001)
            .is_empty());
        // Nobody comes back at once, whatever the viewer does.
        let out = start(&mut h, 3, LAPTOP, 2002);
        assert_eq!(refused(&out), Some(Refusal::JustDisconnected));
        let out = start(&mut h, 4, LAPTOP, 2000 + DISCONNECT_HOLD_MS);
        assert_eq!(refused(&out), None);
    }

    #[test]
    fn switching_off_ends_everything_at_once() {
        let mut h = active(0);
        h.connected(3, TABLET, id(3), 0);
        let held = press_all(&mut h, 0);
        let out = h.set_enabled(false);
        assert_eq!(out[0], HostAction::Release(held));
        assert_eq!(ended(&out), Some(EndReason::SwitchedOff));
        assert_eq!(refused(&out), Some(Refusal::SwitchedOff));
        assert_eq!(out.last(), Some(&HostAction::Close { conn: 3 }));
        h.connected(4, LAPTOP, id(4), 0);
        let out = h.message(4, ViewerMsg::Attach { session: id(1) }, 0);
        assert_eq!(refused(&out), Some(Refusal::SwitchedOff));
    }

    #[test]
    fn a_removed_device_is_cut_off() {
        let mut h = active(0);
        assert!(h.set_callers(callers(&[LAPTOP])).is_empty());
        assert_eq!(
            ended(&h.set_callers(callers(&[TABLET]))),
            Some(EndReason::NotAllowed)
        );
        // The same address given to another device is another caller.
        let mut h = active(0);
        let mut other = callers(&[LAPTOP]);
        other.get_mut(&LAPTOP).unwrap().device_id = DeviceId(77);
        assert_eq!(ended(&h.set_callers(other)), Some(EndReason::NotAllowed));
        // A connection that has not started is refused.
        let mut h = host();
        h.connected(1, LAPTOP, id(1), 0);
        let out = h.set_callers(BTreeMap::new());
        assert_eq!(refused(&out), Some(Refusal::NotAllowed));
    }

    #[test]
    fn input_needs_a_picture_and_a_screen_that_takes_it() {
        let mut h = host();
        start(&mut h, 1, LAPTOP, 0);
        let press = || ViewerMsg::Input(vec![key(true)]);
        assert!(h.message(1, press(), 0).is_empty(), "no picture yet");
        h.connected(2, LAPTOP, id(9), 0);
        h.message(2, ViewerMsg::Attach { session: id(1) }, 0);
        assert_eq!(h.message(1, press(), 0).len(), 1);
        let out = h.set_state(HostState::ProtectedNoInput);
        assert!(matches!(&out[0], HostAction::Release(r) if r.len() == 1));
        assert_eq!(out[1], send(1, HostMsg::State(HostState::ProtectedNoInput)));
        assert!(h.message(1, press(), 0).is_empty());
        assert!(h.set_state(HostState::ProtectedNoInput).is_empty());
        for (state, works) in [
            (HostState::ProtectedHidden, false),
            (HostState::Protected, true),
            (HostState::NoDesktop, false),
            (HostState::Desktop, true),
        ] {
            h.set_state(state);
            let up = ViewerMsg::Input(vec![key(true), key(false)]);
            assert_eq!(h.message(1, up, 0).is_empty(), !works, "{state}");
        }
        // The media connection is cut: keys go up, sound and video stop.
        h.message(1, press(), 0);
        let out = h.closed(2, 10);
        assert!(matches!(&out[0], HostAction::Release(_)));
        assert_eq!(out[1..], [HostAction::StopVideo, HostAction::Sound(None)]);
        assert!(h.message(1, press(), 20).is_empty());
        assert!(h.viewer().is_some(), "the session waits for a new one");
    }

    #[test]
    fn choosing_and_losing_monitors() {
        let mut h = active(0);
        let held = press_all(&mut h, 0);
        let out = h.message(1, ViewerMsg::SelectMonitor { id: 1 }, 0);
        assert_eq!(out[0], HostAction::Release(held));
        assert_eq!(out[1], HostAction::ShowMonitor(Some(1)));
        // One that does not exist changes nothing, but gets the list.
        let out = h.message(1, ViewerMsg::SelectMonitor { id: 99 }, 0);
        assert!(matches!(
            &out[..],
            [HostAction::Send {
                msg: HostMsg::Monitors {
                    current: Some(1),
                    ..
                },
                ..
            }]
        ));
        let out = h.set_monitors(vec![monitor(2, true)]);
        assert_eq!(out[0], HostAction::ShowMonitor(Some(2)));
        assert!(h.set_monitors(vec![monitor(2, true)]).is_empty());
        let out = h.set_monitors(vec![]);
        assert_eq!(out[0], HostAction::ShowMonitor(None));
        let many = (0..40).map(|i| monitor(i, false)).collect();
        let out = h.set_monitors(many);
        assert_eq!(out[0], HostAction::ShowMonitor(Some(0)));
        let HostAction::Send { msg, .. } = &out[1] else {
            panic!("{out:?}");
        };
        assert!(msg.encode().is_ok());
    }

    #[test]
    fn clipboard_and_sound_need_both_sides() {
        let mut h = active(0);
        let text = |t: &str| ViewerMsg::Clipboard(t.into());
        assert_eq!(
            h.message(1, text("a\nb"), 0),
            [HostAction::SetClipboard("a\r\nb".into())]
        );
        assert!(h.clipboard_changed("a\r\nb").is_empty(), "no loop");
        assert_eq!(
            h.clipboard_changed("c"),
            [send(1, HostMsg::Clipboard("c".into()))]
        );
        assert_eq!(
            h.clipboard_changed(&"x".repeat(super::super::MAX_CLIPBOARD_BYTES + 1)),
            [HostAction::ClipboardTooLarge]
        );
        // The host switches both off.
        let out = h.set_allowed(Options::default());
        assert_eq!(
            out,
            [
                send(1, HostMsg::Options(Options::default())),
                HostAction::Sound(None)
            ]
        );
        assert!(h.message(1, text("late"), 0).is_empty());
        assert!(h.clipboard_changed("secret").is_empty());
        // On again there, off at the viewer.
        assert_eq!(
            h.set_allowed(ALL).last(),
            Some(&HostAction::Sound(Some(SoundCodec::AacLc)))
        );
        let off = ViewerMsg::SetOptions(Options::default());
        assert_eq!(h.message(1, off, 0), [HostAction::Sound(None)]);
        assert!(h.clipboard_changed("secret").is_empty());
        h.disconnect(0);
        assert!(h.clipboard_changed("after").is_empty());
    }

    #[test]
    fn floods_are_limited() {
        let mut h = active(0);
        let keys = (0..1000)
            .filter(|_| !h.message(1, ViewerMsg::RequestKeyFrame, 0).is_empty())
            .count();
        assert_eq!(keys, 40);
        let texts = (0..1000)
            .filter(|i| {
                let text = ViewerMsg::Clipboard(format!("text {i}"));
                !h.message(1, text, 0).is_empty()
            })
            .count();
        assert_eq!(texts, 8);
        // Connections that never greet.
        for conn in 10..100 {
            h.connected(conn, TABLET, id(1), 0);
        }
        assert_eq!(h.conns.len(), MAX_CONNECTIONS);
        assert!(!h.may_connect(TABLET));
        h.heard(1, HANDSHAKE_TIMEOUT_MS);
        h.tick(HANDSHAKE_TIMEOUT_MS);
        assert_eq!(h.conns.len(), 2, "only the session's");
    }

    #[test]
    fn timeouts_and_round_trips() {
        let mut h = active(0);
        assert!(h.tick(PING_INTERVAL_MS - 1).is_empty());
        assert_eq!(h.tick(1000), [send(1, HostMsg::Ping { token: 1000 })]);
        assert!(h.tick(2500).is_empty(), "one at a time");
        assert!(h.message(1, ViewerMsg::Pong { token: 5 }, 2600).is_empty());
        assert_eq!(
            h.message(1, ViewerMsg::Pong { token: 1000 }, 2600),
            [HostAction::RoundTrip(1600)]
        );
        h.heard(1, 10_000); // part of a long message
        assert_eq!(ended(&h.tick(2600 + IDLE_TIMEOUT_MS)), None);
        assert_eq!(
            ended(&h.tick(10_000 + IDLE_TIMEOUT_MS)),
            Some(EndReason::Timeout)
        );
        // A session that never gets its media connection.
        let mut h = host();
        start(&mut h, 1, LAPTOP, 0);
        h.heard(1, ATTACH_TIMEOUT_MS - 1);
        assert_eq!(ended(&h.tick(ATTACH_TIMEOUT_MS - 1)), None);
        assert_eq!(ended(&h.tick(ATTACH_TIMEOUT_MS)), Some(EndReason::Timeout));
    }

    #[test]
    fn other_endings() {
        let mut h = active(0);
        // The viewer cannot claim another reason.
        let end = ViewerMsg::End(EndReason::HostDisconnected);
        assert_eq!(ended(&h.message(1, end, 0)), Some(EndReason::ViewerClosed));
        let mut h = active(0);
        let out = h.closed(1, 0);
        assert_eq!(ended(&out), Some(EndReason::ConnectionLost));
        assert!(!out.contains(&HostAction::Close { conn: 1 }));
        assert!(out.contains(&HostAction::Close { conn: 2 }));
        let mut h = active(0);
        assert_eq!(
            ended(&h.end(EndReason::HostFailed)),
            Some(EndReason::HostFailed)
        );
        assert!(h.end(EndReason::HostFailed).is_empty());
    }
}
