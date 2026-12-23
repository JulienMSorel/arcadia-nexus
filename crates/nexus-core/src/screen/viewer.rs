//! The controlling device's side of a session as a state machine. The
//! window feeds it and performs the [`ViewerAction`]s it answers, in
//! order. Pictures do not go through it: see
//! [`super::flow::FrameReceiver`].
//!
//! | Phase | The host may send (control) |
//! |---|---|
//! | greeting | `Hello`, `Refused`, `End` |
//! | starting | `Started`, `Refused`, `Pong`, `End` |
//! | attaching, active | all but `Hello`, `Refused`, `Started`, `Attached` |
//!
//! Anything else ends the session with [`EndReason::Protocol`].

use super::clipboard::{ClipboardSync, Skip};
use super::input::{merge_moves, InputEvent};
use super::wire::{
    Capabilities, EndReason, HostMsg, HostState, MediaMsg, Monitor, Options, QualityMode, Refusal,
    SessionId, SoundFormat, SoundPacket, VersionRange, VideoCodec, ViewerMsg,
};
use super::{
    ATTACH_TIMEOUT_MS, HANDSHAKE_TIMEOUT_MS, IDLE_TIMEOUT_MS, MAX_INPUT_EVENTS, PING_INTERVAL_MS,
    VERSIONS,
};

/// Wait before opening the media connection again.
const MEDIA_RETRY_MS: u64 = 500;

/// How it ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    /// It never started (or the media connection was refused).
    Refused {
        reason: Refusal,
        /// What the host speaks: compare with [`VERSIONS`] to say which
        /// side needs an update.
        versions: VersionRange,
    },
    Ended(EndReason),
}

impl Outcome {
    /// Stable name for i18n keys.
    pub fn as_str(self) -> &'static str {
        match self {
            Outcome::Refused { reason, .. } => reason.as_str(),
            Outcome::Ended(reason) => reason.as_str(),
        }
    }

    /// May the window try again by itself? See
    /// [`EndReason::may_reconnect`].
    pub fn may_reconnect(self) -> bool {
        matches!(self, Outcome::Ended(reason) if reason.may_reconnect())
    }
}

/// What the window must do, in this order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ViewerAction {
    /// On the control connection.
    Send(ViewerMsg),
    /// Open the media connection: magic, then [`ViewerMsg::Attach`] with
    /// this id. Then use [`Viewer::media_message`] and
    /// [`Viewer::media_closed`].
    OpenMedia(SessionId),
    /// Pictures come now; make a decoder and a new
    /// [`super::flow::FrameReceiver`].
    Attached(VideoCodec),
    /// State, monitors or options changed: read them again.
    Changed,
    /// Windows line ends.
    SetClipboard(String),
    /// The local text was too long to send.
    ClipboardTooLarge,
    SoundFormat(SoundFormat),
    Sound(SoundPacket),
    RoundTrip(u32),
    /// Over. Close both connections once what was sent is out.
    Over(Outcome),
}

type Actions = Vec<ViewerAction>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    Greeting,
    Starting,
    /// Started, without a media connection (yet, or it was cut).
    Attaching,
    Active,
    Over,
}

/// What the person wants when the session starts.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Wishes {
    pub monitor: Option<u32>,
    pub options: Options,
    pub quality: QualityMode,
}

#[derive(Debug)]
pub struct Viewer {
    phase: Phase,
    wishes: Wishes,
    session: Option<(SessionId, VideoCodec)>,
    state: HostState,
    allowed: Options,
    monitors: Vec<Monitor>,
    current: Option<u32>,
    clipboard: ClipboardSync,
    /// When this phase began.
    since: u64,
    retry_at: Option<u64>,
    heard_at: u64,
    pinged_at: u64,
    ping: Option<u64>,
}

impl Viewer {
    /// The control connection is open and the magic exchanged.
    pub fn new(caps: Capabilities, wishes: Wishes, now: u64) -> (Self, Actions) {
        let viewer = Self {
            phase: Phase::Greeting,
            wishes,
            session: None,
            state: HostState::NoDesktop,
            allowed: Options::default(),
            monitors: Vec::new(),
            current: None,
            clipboard: ClipboardSync::new(false),
            since: now,
            retry_at: None,
            heard_at: now,
            pinged_at: now,
            ping: None,
        };
        let versions = VERSIONS;
        let hello = ViewerMsg::Hello { versions, caps };
        (viewer, vec![ViewerAction::Send(hello)])
    }

    pub fn phase(&self) -> Phase {
        self.phase
    }

    pub fn host_state(&self) -> HostState {
        self.state
    }

    pub fn monitors(&self) -> &[Monitor] {
        &self.monitors
    }

    /// The monitor the host shows.
    pub fn current_monitor(&self) -> Option<&Monitor> {
        self.monitors.iter().find(|m| Some(m.id) == self.current)
    }

    /// What the host allows, whatever this side wants.
    pub fn host_allows(&self) -> Options {
        self.allowed
    }

    /// What is on: allowed there and wanted here.
    pub fn options(&self) -> Options {
        self.allowed.and(self.wishes.options)
    }

    fn in_session(&self) -> bool {
        matches!(self.phase, Phase::Attaching | Phase::Active)
    }

    // -------------------------------------------------- from the host

    /// Bytes arrived on the control connection, also part of a message.
    pub fn heard(&mut self, now: u64) {
        self.heard_at = now;
    }

    /// A message on the control connection.
    pub fn message(&mut self, msg: HostMsg, now: u64) -> Actions {
        if self.phase == Phase::Over {
            return Vec::new();
        }
        self.heard_at = now;
        let session = self.in_session();
        match (self.phase, msg) {
            (_, HostMsg::End(reason)) => self.over(Outcome::Ended(reason)),
            (Phase::Greeting | Phase::Starting, HostMsg::Refused { reason, versions }) => {
                self.over(Outcome::Refused { reason, versions })
            }
            (Phase::Greeting, HostMsg::Hello { version, .. })
                if (VERSIONS.min..=VERSIONS.max).contains(&version) =>
            {
                self.phase = Phase::Starting;
                self.since = now;
                vec![ViewerAction::Send(ViewerMsg::Start {
                    monitor: self.wishes.monitor,
                    options: self.wishes.options,
                    quality: self.wishes.quality,
                })]
            }
            (
                Phase::Starting,
                HostMsg::Started {
                    session,
                    codec,
                    state,
                    options,
                },
            ) => {
                self.phase = Phase::Attaching;
                self.since = now;
                self.session = Some((session, codec));
                self.state = state;
                self.allowed = options;
                self.apply_options();
                vec![ViewerAction::Changed, ViewerAction::OpenMedia(session)]
            }
            (_, HostMsg::Pong { token }) if self.phase != Phase::Greeting => {
                if self.ping != Some(token) {
                    return Vec::new();
                }
                self.ping = None;
                let rtt = u32::try_from(now.saturating_sub(token)).unwrap_or(u32::MAX);
                vec![ViewerAction::RoundTrip(rtt)]
            }
            (_, HostMsg::Ping { token }) if session => {
                vec![ViewerAction::Send(ViewerMsg::Pong { token })]
            }
            (_, HostMsg::Monitors { list, current }) if session => {
                self.monitors = list;
                self.current = current;
                vec![ViewerAction::Changed]
            }
            (_, HostMsg::State(state)) if session => {
                self.state = state;
                vec![ViewerAction::Changed]
            }
            (_, HostMsg::Options(options)) if session => {
                self.allowed = options;
                self.apply_options();
                vec![ViewerAction::Changed]
            }
            (_, HostMsg::Clipboard(text)) if session => self
                .clipboard
                .received(&text)
                .map(ViewerAction::SetClipboard)
                .into_iter()
                .collect(),
            // What was on its way when the person switched sound off.
            (_, HostMsg::SoundFormat(_) | HostMsg::Sound(_))
                if session && !self.options().sound =>
            {
                Vec::new()
            }
            (_, HostMsg::SoundFormat(format)) if session => {
                vec![ViewerAction::SoundFormat(format)]
            }
            (_, HostMsg::Sound(packet)) if session => vec![ViewerAction::Sound(packet)],
            _ => self.broken(),
        }
    }

    /// A message on the media connection other than a picture (those only
    /// count in [`Phase::Active`]).
    pub fn media_message(&mut self, msg: &MediaMsg, now: u64) -> Actions {
        match (self.phase, msg) {
            (Phase::Over, _) | (Phase::Active, MediaMsg::Video(..)) => Vec::new(),
            (Phase::Attaching, MediaMsg::Attached) => {
                self.phase = Phase::Active;
                self.since = now;
                self.session
                    .map(|(_, codec)| ViewerAction::Attached(codec))
                    .into_iter()
                    .collect()
            }
            (_, MediaMsg::Refused { reason, versions }) => self.over(Outcome::Refused {
                reason: *reason,
                versions: *versions,
            }),
            (_, MediaMsg::End(reason)) => self.over(Outcome::Ended(*reason)),
            _ => self.broken(),
        }
    }

    /// The media connection was cut or could not be opened. It is opened
    /// again shortly, as long as the control connection lives.
    pub fn media_closed(&mut self, now: u64) -> Actions {
        if self.phase == Phase::Active {
            self.phase = Phase::Attaching;
            self.since = now;
        }
        if self.phase == Phase::Attaching {
            self.retry_at = Some(now.saturating_add(MEDIA_RETRY_MS));
        }
        Vec::new()
    }

    /// The control connection was cut.
    pub fn closed(&mut self) -> Actions {
        self.over(Outcome::Ended(EndReason::ConnectionLost))
    }

    /// The host sent something that is not a valid message.
    pub fn broken(&mut self) -> Actions {
        self.leave(EndReason::Protocol)
    }

    // ------------------------------------------------ from the person

    /// The person closed the window or pressed "Disconnect".
    pub fn close(&mut self) -> Actions {
        self.leave(EndReason::ViewerClosed)
    }

    /// Mouse and keyboard. Nothing is sent while the host takes no input.
    pub fn input(&mut self, events: Vec<InputEvent>) -> Actions {
        if self.phase != Phase::Active || !self.state.takes_input() {
            return Vec::new();
        }
        merge_moves(events)
            .chunks(MAX_INPUT_EVENTS)
            .map(|part| ViewerAction::Send(ViewerMsg::Input(part.to_vec())))
            .collect()
    }

    /// The window lost the focus: the host lets go of every key.
    pub fn focus_lost(&mut self) -> Actions {
        self.input(vec![InputEvent::ReleaseAll])
    }

    pub fn clipboard_changed(&mut self, text: &str) -> Actions {
        if !self.in_session() {
            return Vec::new();
        }
        match self.clipboard.local_changed(text) {
            Ok(text) => vec![ViewerAction::Send(ViewerMsg::Clipboard(text))],
            Err(Skip::TooLarge) => vec![ViewerAction::ClipboardTooLarge],
            Err(_) => Vec::new(),
        }
    }

    pub fn select_monitor(&mut self, id: u32) -> Actions {
        self.wishes.monitor = Some(id);
        self.send_in_session(ViewerMsg::SelectMonitor { id })
    }

    pub fn set_options(&mut self, options: Options) -> Actions {
        self.wishes.options = options;
        self.apply_options();
        self.send_in_session(ViewerMsg::SetOptions(options))
    }

    pub fn set_quality(&mut self, mode: QualityMode) -> Actions {
        self.wishes.quality = mode;
        self.send_in_session(ViewerMsg::SetQuality(mode))
    }

    /// The wishes as they are now, to start again after an accident.
    pub fn wishes(&self) -> Wishes {
        self.wishes
    }

    /// Call it a few times per second.
    pub fn tick(&mut self, now: u64) -> Actions {
        let limit = match self.phase {
            Phase::Greeting | Phase::Starting => HANDSHAKE_TIMEOUT_MS,
            Phase::Attaching => ATTACH_TIMEOUT_MS,
            Phase::Active => u64::MAX,
            Phase::Over => return Vec::new(),
        };
        if now.saturating_sub(self.since) >= limit
            || now.saturating_sub(self.heard_at) >= IDLE_TIMEOUT_MS
        {
            return self.leave(EndReason::Timeout);
        }
        let mut out = Vec::new();
        if let (Some(at), Some((id, _))) = (self.retry_at, self.session) {
            if now >= at && self.phase == Phase::Attaching {
                self.retry_at = None;
                out.push(ViewerAction::OpenMedia(id));
            }
        }
        if self.in_session()
            && self.ping.is_none()
            && now.saturating_sub(self.pinged_at) >= PING_INTERVAL_MS
        {
            self.ping = Some(now);
            self.pinged_at = now;
            out.push(ViewerAction::Send(ViewerMsg::Ping { token: now }));
        }
        out
    }

    // ------------------------------------------------------- internal

    fn send_in_session(&self, msg: ViewerMsg) -> Actions {
        // Before that, `Start` carries the wishes.
        if self.in_session() {
            vec![ViewerAction::Send(msg)]
        } else {
            Vec::new()
        }
    }

    fn apply_options(&mut self) {
        let on = self.options().clipboard;
        if self.clipboard.is_on() != on {
            self.clipboard.set_on(on);
        }
    }

    fn over(&mut self, outcome: Outcome) -> Actions {
        if self.phase == Phase::Over {
            return Vec::new();
        }
        self.phase = Phase::Over;
        vec![ViewerAction::Over(outcome)]
    }

    /// Ends it from this side.
    fn leave(&mut self, reason: EndReason) -> Actions {
        let mut out = self.over(Outcome::Ended(reason));
        if !out.is_empty() {
            out.insert(0, ViewerAction::Send(ViewerMsg::End(reason)));
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::super::host::{Host, HostAction};
    use super::super::input::{Key, KeyPrefix, PointerPos};
    use super::super::wire::{FrameHeader, SoundCodec, Stream, HEADER_LEN};
    use super::super::Caller;
    use super::*;
    use crate::device::DeviceId;
    use std::collections::VecDeque;
    use std::net::Ipv4Addr;

    const IP: Ipv4Addr = Ipv4Addr::new(100, 64, 0, 2);
    const ALL: Options = Options {
        clipboard: true,
        sound: true,
    };
    const WISHES: Wishes = Wishes {
        monitor: Some(5),
        options: ALL,
        quality: QualityMode::Sharp,
    };

    fn caps() -> Capabilities {
        Capabilities {
            video: vec![VideoCodec::H264],
            sound: vec![SoundCodec::Pcm16],
            clipboard: true,
        }
    }

    fn split(frame: &[u8], stream: Stream) -> (u8, &[u8]) {
        let (head, body) = frame.split_at(HEADER_LEN);
        let header = FrameHeader::decode(head.try_into().unwrap(), stream).unwrap();
        assert_eq!(header.len, body.len());
        (header.kind, body)
    }

    /// Both machines, joined by encoded messages. Control connections have
    /// odd numbers, media connections even ones.
    struct Pair {
        host: Host,
        viewer: Viewer,
        now: u64,
        control: u64,
        media: u64,
        host_did: Vec<HostAction>,
        viewer_did: Vec<ViewerAction>,
    }

    impl Pair {
        fn new() -> Self {
            let mut host = Host::new(caps());
            host.set_enabled(true);
            host.set_allowed(ALL);
            let device_id = DeviceId(2);
            let name = "laptop".to_string();
            host.set_callers([(IP, Caller { device_id, name })].into());
            host.set_state(HostState::Desktop);
            host.set_monitors(vec![5, 6].into_iter().map(monitor).collect());
            let (viewer, first) = Viewer::new(caps(), WISHES, 0);
            let mut p = Pair {
                host,
                viewer,
                now: 0,
                control: 1,
                media: 0,
                host_did: Vec::new(),
                viewer_did: Vec::new(),
            };
            let id = SessionId::from_random([9; 16]).unwrap();
            p.host.connected(1, IP, id, 0);
            p.viewer_does(first);
            p
        }

        fn viewer_does(&mut self, actions: Actions) {
            let mut todo: VecDeque<_> = actions.into();
            while let Some(action) = todo.pop_front() {
                self.viewer_did.push(action.clone());
                let (conn, msg) = match action {
                    ViewerAction::Send(msg) => (self.control, msg),
                    ViewerAction::OpenMedia(session) => {
                        self.media += 2;
                        let id = SessionId::from_random([1; 16]).unwrap();
                        self.host.connected(self.media, IP, id, self.now);
                        (self.media, ViewerMsg::Attach { session })
                    }
                    _ => continue,
                };
                let frame = msg.encode().unwrap();
                let (kind, body) = split(&frame, Stream::FromViewer);
                let msg = ViewerMsg::decode(kind, body).unwrap().unwrap();
                let out = self.host.message(conn, msg, self.now);
                todo.extend(self.deliver(out));
            }
        }

        /// The host's actions; answers what the viewer does with them.
        fn deliver(&mut self, actions: Vec<HostAction>) -> Actions {
            let mut answers = Vec::new();
            for action in actions {
                self.host_did.push(action.clone());
                let HostAction::Send { conn, msg } = action else {
                    continue;
                };
                let frame = msg.encode().unwrap();
                if conn == self.media {
                    let (kind, body) = split(&frame, Stream::HostMedia);
                    let msg = MediaMsg::decode(kind, body).unwrap().unwrap();
                    answers.extend(self.viewer.media_message(&msg, self.now));
                } else if conn == self.control {
                    let (kind, body) = split(&frame, Stream::HostControl);
                    let msg = HostMsg::decode(kind, body).unwrap().unwrap();
                    answers.extend(self.viewer.message(msg, self.now));
                }
            }
            answers
        }

        fn host_does(&mut self, f: impl FnOnce(&mut Host, u64) -> Vec<HostAction>) {
            let out = f(&mut self.host, self.now);
            let answers = self.deliver(out);
            self.viewer_does(answers);
        }

        fn person(&mut self, f: impl FnOnce(&mut Viewer) -> Actions) {
            let out = f(&mut self.viewer);
            self.viewer_does(out);
        }

        fn time(&mut self, now: u64) {
            self.now = now;
            self.host_does(|h, now| h.tick(now));
            self.person(|v| v.tick(now));
        }
    }

    fn monitor(id: u32) -> Monitor {
        Monitor {
            id,
            x: 0,
            y: 0,
            width: 800,
            height: 600,
            primary: id == 6,
            name: String::new(),
        }
    }

    fn key(down: bool) -> InputEvent {
        InputEvent::Key {
            key: Key::new(0x2A, KeyPrefix::None).unwrap(),
            down,
        }
    }

    #[test]
    fn a_whole_session() {
        let mut p = Pair::new();
        assert_eq!(p.viewer.phase(), Phase::Active);
        assert_eq!(p.viewer.host_state(), HostState::Desktop);
        assert_eq!(p.viewer.current_monitor().unwrap().id, 5);
        assert_eq!(p.viewer.options(), ALL);
        assert!(p
            .viewer_did
            .contains(&ViewerAction::Attached(VideoCodec::H264)));
        assert!(p
            .host_did
            .contains(&HostAction::Quality(QualityMode::Sharp)));

        p.person(|v| v.input(vec![key(true)]));
        assert!(p.host_did.contains(&HostAction::Inject(key(true))));
        p.person(Viewer::focus_lost);
        assert!(matches!(p.host_did.last(), Some(HostAction::Release(r)) if r.len() == 1));

        p.person(|v| v.select_monitor(6));
        assert_eq!(p.viewer.current_monitor().unwrap().id, 6);
        assert_eq!(p.viewer.monitors().len(), 2);

        // A text goes over and does not come back.
        p.person(|v| v.clipboard_changed("hola\r\n"));
        let set = HostAction::SetClipboard("hola\r\n".into());
        assert_eq!(p.host_did.last(), Some(&set));
        let before = p.viewer_did.len();
        p.host_does(|h, _| h.clipboard_changed("hola\r\n"));
        assert_eq!(p.viewer_did.len(), before);
        p.host_does(|h, _| h.clipboard_changed("chau"));
        let set = ViewerAction::SetClipboard("chau".into());
        assert_eq!(p.viewer_did.last(), Some(&set));
        let before = p.host_did.len();
        p.person(|v| v.clipboard_changed("chau"));
        assert_eq!(p.host_did.len(), before);

        p.person(Viewer::close);
        assert_eq!(p.viewer.phase(), Phase::Over);
        assert!(p.host.viewer().is_none());
        assert!(p.viewer.input(vec![key(true)]).is_empty());
        assert!(p.viewer.close().is_empty());
    }

    #[test]
    fn the_host_disconnects() {
        let mut p = Pair::new();
        p.host_does(|h, now| h.disconnect(now));
        let over = Outcome::Ended(EndReason::HostDisconnected);
        assert_eq!(p.viewer_did.last(), Some(&ViewerAction::Over(over)));
        assert!(!over.may_reconnect());
        assert_eq!(over.as_str(), "host_disconnected");
        assert!(Outcome::Ended(EndReason::ConnectionLost).may_reconnect());
        assert!(!Outcome::Ended(EndReason::Replaced).may_reconnect());
    }

    #[test]
    fn a_quiet_session_stays_alive_and_measures() {
        let mut p = Pair::new();
        for now in (0..=120_000).step_by(250) {
            p.time(now);
        }
        assert_eq!(p.viewer.phase(), Phase::Active);
        assert!(p.host_did.contains(&HostAction::RoundTrip(0)));
        assert!(p.viewer_did.contains(&ViewerAction::RoundTrip(0)));
    }

    #[test]
    fn the_media_connection_comes_back() {
        let mut p = Pair::new();
        p.host_does(|h, now| h.closed(2, now));
        p.person(|v| v.media_closed(0));
        assert_eq!(p.viewer.phase(), Phase::Attaching);
        assert!(p.viewer.input(vec![key(true)]).is_empty(), "blind");
        p.time(MEDIA_RETRY_MS - 1);
        assert_eq!(p.viewer.phase(), Phase::Attaching);
        p.time(MEDIA_RETRY_MS);
        assert_eq!(p.viewer.phase(), Phase::Active);
        assert_eq!(p.media, 4);
        // It never comes back.
        let mut v = p.viewer;
        v.media_closed(1000);
        v.heard(1000 + ATTACH_TIMEOUT_MS);
        assert!(matches!(
            v.tick(1000 + ATTACH_TIMEOUT_MS)[..],
            [_, ViewerAction::Over(Outcome::Ended(EndReason::Timeout))]
        ));
    }

    #[test]
    fn a_silent_host_is_given_up() {
        let (mut v, _) = Viewer::new(caps(), WISHES, 0);
        assert!(v.tick(HANDSHAKE_TIMEOUT_MS - 1).is_empty());
        let out = v.tick(HANDSHAKE_TIMEOUT_MS);
        let over = Outcome::Ended(EndReason::Timeout);
        assert_eq!(out.last(), Some(&ViewerAction::Over(over)));
        let mut p = Pair::new();
        let out = p.viewer.tick(IDLE_TIMEOUT_MS);
        assert_eq!(out.last(), Some(&ViewerAction::Over(over)));
    }

    #[test]
    fn refusals_and_versions() {
        let refused = HostMsg::Refused {
            reason: Refusal::Busy,
            versions: VERSIONS,
        };
        let (mut v, _) = Viewer::new(caps(), WISHES, 0);
        let out = v.message(refused.clone(), 0);
        assert!(matches!(&out[..], [ViewerAction::Over(o)] if o.as_str() == "busy"));
        // Not in the middle of a session.
        let mut p = Pair::new();
        let out = p.viewer.message(refused, 0);
        let over = Outcome::Ended(EndReason::Protocol);
        assert_eq!(out.last(), Some(&ViewerAction::Over(over)));
        // A version nobody offered.
        let (mut v, _) = Viewer::new(caps(), WISHES, 0);
        let odd = HostMsg::Hello {
            version: 2,
            caps: caps(),
        };
        assert_eq!(v.message(odd, 0).last(), Some(&ViewerAction::Over(over)));
    }

    #[test]
    fn what_the_host_may_not_send() {
        let sound = || {
            HostMsg::Sound(SoundPacket {
                seq: 1,
                time_us: 0,
                data: vec![1],
            })
        };
        let over = Some(ViewerAction::Over(Outcome::Ended(EndReason::Protocol)));
        for msg in [
            sound(),
            HostMsg::Clipboard("x".into()),
            HostMsg::State(HostState::Desktop),
            HostMsg::Attached,
        ] {
            let (mut v, _) = Viewer::new(caps(), WISHES, 0);
            assert_eq!(v.message(msg, 0).pop(), over);
        }
        // Switched off here: ignored, not an error.
        let mut p = Pair::new();
        assert_eq!(p.viewer.message(sound(), 0).len(), 1);
        p.person(|v| v.set_options(Options::default()));
        assert!(p.viewer.message(sound(), 0).is_empty());
        let text = HostMsg::Clipboard("x".into());
        assert!(p.viewer.message(text, 0).is_empty());
        assert!(p.viewer.clipboard_changed("secret").is_empty());
        assert_eq!(p.viewer.host_allows(), ALL);
    }

    #[test]
    fn input_goes_in_small_messages_and_only_when_it_works() {
        let mut p = Pair::new();
        let at = PointerPos {
            monitor: 5,
            x: 1,
            y: 1,
        };
        let mut events = vec![InputEvent::Move(at); 500];
        assert_eq!(p.viewer.input(events.clone()).len(), 1);
        events = (0..130).map(|i| key(i % 2 == 0)).collect();
        assert_eq!(p.viewer.input(events).len(), 3);
        p.host_does(|h, _| h.set_state(HostState::ProtectedNoInput));
        assert!(p.viewer.input(vec![key(true)]).is_empty());
    }
}
