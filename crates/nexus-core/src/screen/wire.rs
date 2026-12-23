//! Frames and messages, with every limit checked before allocating.
//!
//! Reading: take [`HEADER_LEN`] bytes, [`FrameHeader::decode`] them for the
//! stream they came from ([`Stream`]), read exactly `len` more bytes, and
//! decode the body with [`ViewerMsg::decode`], [`HostMsg::decode`] or
//! [`MediaMsg::decode`].
//!
//! What a newer version sends:
//! - an unknown **message kind** is read (up to
//!   [`MAX_UNKNOWN_BODY`](super::MAX_UNKNOWN_BODY)) and ignored: `decode`
//!   answers `None`;
//! - an unknown **input event** or mouse button is skipped;
//! - an unknown **value** of an open list (codec, refusal, end reason,
//!   host state, quality) becomes `Other(n)`, named `unknown`;
//! - unknown **flag bits** and extra bytes after the known fields of a
//!   message are ignored (new fields go at the end). The payload of video,
//!   sound and clipboard messages goes to the end of the frame, so those
//!   cannot grow this way.
//!
//! Anything else that does not fit is a [`WireError`]: the connection
//! cannot be trusted any more and is closed. Encoding checks the same
//! limits, so a message that was encoded always decodes.

use std::collections::BTreeSet;
use std::fmt;

use super::input::{InputEvent, Key, KeyPrefix, MouseButton, PointerPos};
use super::{
    MAX_CLIPBOARD_BYTES, MAX_CODECS, MAX_INPUT_EVENTS, MAX_MONITORS, MAX_MONITOR_NAME,
    MAX_MONITOR_OFFSET, MAX_MONITOR_SIDE, MAX_SOUND_CONFIG, MAX_SOUND_PAYLOAD, MAX_TEXT_INPUT,
    MAX_UNKNOWN_BODY, MAX_VIDEO_PAYLOAD, MAX_VIDEO_SIDE, MAX_WHEEL,
};

/// Bytes before the body: length (4) and kind (1).
pub const HEADER_LEN: usize = 5;

/// Largest body of the small messages.
const SMALL: usize = 1024;

/// Why bytes are not a valid message, or a message cannot be sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WireError {
    /// A zero-length frame.
    Empty,
    /// The body is longer than its kind allows.
    TooLarge { len: usize, max: usize },
    /// The body ends before its fields do.
    Truncated,
    /// A field is out of range.
    Invalid(&'static str),
}

impl fmt::Display for WireError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            WireError::Empty => write!(f, "empty frame"),
            WireError::TooLarge { len, max } => {
                write!(f, "message of {len} bytes is over the {max}-byte limit")
            }
            WireError::Truncated => write!(f, "message cut short"),
            WireError::Invalid(what) => write!(f, "invalid {what}"),
        }
    }
}

impl std::error::Error for WireError {}

/// What the other side's first 4 bytes say.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MagicCheck {
    Ok,
    /// The remote screen of another framing version: tell the person to
    /// update.
    OtherVersion,
    /// Something else.
    Foreign,
}

pub fn check_magic(bytes: [u8; 4]) -> MagicCheck {
    if bytes == super::MAGIC {
        MagicCheck::Ok
    } else if bytes[..3] == super::MAGIC[..3] {
        MagicCheck::OtherVersion
    } else {
        MagicCheck::Foreign
    }
}

// ---------------------------------------------------------------- frames

/// Where a frame comes from; it decides which kinds and sizes are allowed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stream {
    /// Viewer to host, either connection.
    FromViewer,
    /// Host to viewer, control connection.
    HostControl,
    /// Host to viewer, media connection.
    HostMedia,
}

/// The start of a frame, already checked against its limit.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameHeader {
    pub kind: u8,
    /// Bytes of body that follow.
    pub len: usize,
}

impl FrameHeader {
    pub fn decode(bytes: [u8; HEADER_LEN], stream: Stream) -> Result<Self, WireError> {
        let total = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
        let kind = bytes[4];
        let len = total.checked_sub(1).ok_or(WireError::Empty)?;
        check_max(len, max_body(stream, kind))?;
        Ok(Self { kind, len })
    }
}

fn max_body(stream: Stream, kind: u8) -> usize {
    match (stream, kind) {
        (Stream::FromViewer, viewer_kind::INPUT) => MAX_INPUT_EVENTS * (2 + MAX_TEXT_INPUT) + 1,
        (Stream::FromViewer, viewer_kind::CLIPBOARD)
        | (Stream::HostControl, host_kind::CLIPBOARD) => MAX_CLIPBOARD_BYTES,
        (Stream::FromViewer, viewer_kind::HELLO..=viewer_kind::END) => SMALL,
        (Stream::HostControl, host_kind::MONITORS) => 8 * SMALL,
        (Stream::HostControl, host_kind::SOUND) => SOUND_FIELDS + MAX_SOUND_PAYLOAD,
        (Stream::HostMedia, host_kind::VIDEO) => VIDEO_FIELDS + MAX_VIDEO_PAYLOAD,
        (Stream::HostControl | Stream::HostMedia, host_kind::HELLO..=host_kind::END) => SMALL,
        _ => MAX_UNKNOWN_BODY,
    }
}

fn check_max(len: usize, max: usize) -> Result<(), WireError> {
    if len > max {
        Err(WireError::TooLarge { len, max })
    } else {
        Ok(())
    }
}

mod viewer_kind {
    pub const HELLO: u8 = 1;
    pub const ATTACH: u8 = 2;
    pub const START: u8 = 3;
    pub const SELECT_MONITOR: u8 = 4;
    pub const INPUT: u8 = 5;
    pub const CLIPBOARD: u8 = 6;
    pub const SET_OPTIONS: u8 = 7;
    pub const SET_QUALITY: u8 = 8;
    pub const FRAME_ACK: u8 = 9;
    pub const REQUEST_KEY_FRAME: u8 = 10;
    pub const PING: u8 = 11;
    pub const PONG: u8 = 12;
    pub const END: u8 = 13;
}

mod host_kind {
    pub const HELLO: u8 = 1;
    pub const REFUSED: u8 = 2;
    pub const STARTED: u8 = 3;
    pub const ATTACHED: u8 = 4;
    pub const MONITORS: u8 = 5;
    pub const STATE: u8 = 6;
    pub const OPTIONS: u8 = 7;
    pub const SOUND_FORMAT: u8 = 8;
    pub const SOUND: u8 = 9;
    pub const CLIPBOARD: u8 = 10;
    pub const PING: u8 = 11;
    pub const PONG: u8 = 12;
    pub const END: u8 = 13;
    pub const VIDEO: u8 = 64;
}

// ---------------------------------------------------------------- bytes

struct Writer(Vec<u8>);

impl Writer {
    /// Starts a frame; [`Writer::finish`] fills in the length.
    fn new(kind: u8) -> Self {
        Self(vec![0, 0, 0, 0, kind])
    }
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn u16(&mut self, v: u16) {
        self.bytes(&v.to_be_bytes());
    }
    fn u32(&mut self, v: u32) {
        self.bytes(&v.to_be_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.bytes(&v.to_be_bytes());
    }
    fn bytes(&mut self, v: &[u8]) {
        self.0.extend_from_slice(v);
    }
    fn finish(mut self, stream: Stream) -> Result<Vec<u8>, WireError> {
        let body = self.0.len() - HEADER_LEN;
        check_max(body, max_body(stream, self.0[4]))?;
        self.0[..4].copy_from_slice(&(body as u32 + 1).to_be_bytes());
        Ok(self.0)
    }
}

struct Reader<'a>(&'a [u8]);

impl<'a> Reader<'a> {
    fn bytes(&mut self, n: usize) -> Result<&'a [u8], WireError> {
        if n > self.0.len() {
            return Err(WireError::Truncated);
        }
        let (head, tail) = self.0.split_at(n);
        self.0 = tail;
        Ok(head)
    }
    fn array<const N: usize>(&mut self) -> Result<[u8; N], WireError> {
        let mut out = [0; N];
        out.copy_from_slice(self.bytes(N)?);
        Ok(out)
    }
    fn u8(&mut self) -> Result<u8, WireError> {
        Ok(self.array::<1>()?[0])
    }
    fn u16(&mut self) -> Result<u16, WireError> {
        Ok(u16::from_be_bytes(self.array()?))
    }
    fn i16(&mut self) -> Result<i16, WireError> {
        Ok(i16::from_be_bytes(self.array()?))
    }
    fn u32(&mut self) -> Result<u32, WireError> {
        Ok(u32::from_be_bytes(self.array()?))
    }
    fn i32(&mut self) -> Result<i32, WireError> {
        Ok(i32::from_be_bytes(self.array()?))
    }
    fn u64(&mut self) -> Result<u64, WireError> {
        Ok(u64::from_be_bytes(self.array()?))
    }
    fn rest(&mut self) -> &'a [u8] {
        std::mem::take(&mut self.0)
    }
}

fn check(ok: bool, what: &'static str) -> Result<(), WireError> {
    if ok {
        Ok(())
    } else {
        Err(WireError::Invalid(what))
    }
}

fn text<'a>(bytes: &'a [u8], what: &'static str) -> Result<&'a str, WireError> {
    std::str::from_utf8(bytes).map_err(|_| WireError::Invalid(what))
}

// ---------------------------------------------------------------- values

/// A one-byte value list that newer versions may extend.
macro_rules! open_enum {
    ($(#[$meta:meta])* $name:ident { $($(#[$vmeta:meta])* $variant:ident = $num:literal, $text:literal;)+ }) => {
        $(#[$meta])*
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum $name {
            $($(#[$vmeta])* $variant,)+
            /// A value from a newer version.
            Other(u8),
        }

        impl $name {
            /// Every value this version knows (for texts and tests).
            pub const ALL: &'static [$name] = &[$($name::$variant),+];

            pub fn from_wire(value: u8) -> Self {
                match value {
                    $($num => $name::$variant,)+
                    other => $name::Other(other),
                }
            }

            pub fn to_wire(self) -> u8 {
                match self {
                    $($name::$variant => $num,)+
                    $name::Other(other) => other,
                }
            }

            /// Stable name for logs and i18n keys.
            pub fn as_str(self) -> &'static str {
                match self {
                    $($name::$variant => $text,)+
                    $name::Other(_) => "unknown",
                }
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(self.as_str())
            }
        }
    };
}

open_enum! {
    /// How pictures are encoded.
    VideoCodec {
        /// H.264 Annex B; every key frame carries its SPS and PPS.
        H264 = 1, "h264";
    }
}

open_enum! {
    /// How sound is encoded. P4-06 chooses which ones a build offers.
    SoundCodec {
        /// 16-bit little-endian samples, channels interleaved.
        Pcm16 = 1, "pcm16";
        /// AAC-LC without ADTS headers; the set-up data is the
        /// AudioSpecificConfig.
        AacLc = 2, "aac_lc";
        Opus = 3, "opus";
    }
}

open_enum! {
    /// Why the host does not start (or attach to) a session.
    Refusal {
        /// Remote screen is off on that device.
        SwitchedOff = 1, "switched_off";
        /// Another device is in a session with it.
        Busy = 2, "busy";
        /// The caller stopped being one of the owner's devices. A caller
        /// that never was gets no answer at all.
        NotAllowed = 3, "not_allowed";
        /// No protocol version in common.
        Version = 4, "version";
        /// There is no desktop to show.
        NoDesktop = 5, "no_desktop";
        /// No video codec in common.
        NoCodec = 6, "no_codec";
        /// The media connection does not belong to the running session.
        BadSession = 7, "bad_session";
        /// Somebody at the host just pressed "Disconnect".
        JustDisconnected = 8, "just_disconnected";
    }
}

open_enum! {
    /// Why a session ended.
    EndReason {
        /// The person at the viewer closed it.
        ViewerClosed = 1, "viewer_closed";
        /// The person at the host pressed "Disconnect".
        HostDisconnected = 2, "host_disconnected";
        /// Remote screen was switched off on the host.
        SwitchedOff = 3, "switched_off";
        /// Nothing was heard from the other side for too long.
        Timeout = 4, "timeout";
        /// The same device started a new session.
        Replaced = 5, "replaced";
        /// The viewer is not one of the owner's devices any more.
        NotAllowed = 6, "not_allowed";
        /// The other side broke the protocol.
        Protocol = 7, "protocol";
        /// The connection was cut.
        ConnectionLost = 8, "connection_lost";
        /// The host's service is stopping.
        HostStopping = 9, "host_stopping";
        /// The host could not go on (capture or encoder failed).
        HostFailed = 10, "host_failed";
    }
}

impl EndReason {
    /// May the viewer start again by itself? Only after an accident, never
    /// after a decision of a person.
    pub fn may_reconnect(self) -> bool {
        matches!(self, EndReason::ConnectionLost | EndReason::Timeout)
    }
}

open_enum! {
    /// What the host shows now. "Protected" is the lock screen, the logon
    /// screen or a UAC prompt.
    HostState {
        /// The normal desktop.
        Desktop = 1, "desktop";
        /// A protected screen that can be seen and controlled.
        Protected = 2, "protected";
        /// A protected screen that can be seen but takes no input.
        ProtectedNoInput = 3, "protected_no_input";
        /// A protected screen that cannot be seen nor controlled.
        ProtectedHidden = 4, "protected_hidden";
        /// No desktop at all (nobody is logged on, no session on screen).
        NoDesktop = 5, "no_desktop";
    }
}

impl HostState {
    /// Does input reach the host now? An unknown state takes none.
    pub fn takes_input(self) -> bool {
        matches!(self, HostState::Desktop | HostState::Protected)
    }

    /// Are pictures expected? When not, the viewer says why instead of
    /// showing an old picture.
    pub fn has_picture(self) -> bool {
        !matches!(self, HostState::ProtectedHidden | HostState::NoDesktop)
    }
}

open_enum! {
    /// What the person chose for the picture.
    QualityMode {
        /// Balance sharpness and smoothness.
        Automatic = 1, "automatic";
        /// Keep every pixel, give up pictures per second.
        Sharp = 2, "sharp";
        /// Keep pictures per second, give up pixels.
        Smooth = 3, "smooth";
    }
}

/// Protocol versions a side speaks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VersionRange {
    pub min: u16,
    pub max: u16,
}

impl VersionRange {
    /// The newest version both speak.
    pub fn common(self, other: VersionRange) -> Option<u16> {
        let best = self.max.min(other.max);
        (best >= self.min && best >= other.min).then_some(best)
    }

    fn put(self, w: &mut Writer) -> Result<(), WireError> {
        check(self.min >= 1 && self.min <= self.max, "version range")?;
        w.u16(self.min);
        w.u16(self.max);
        Ok(())
    }

    fn take(r: &mut Reader) -> Result<Self, WireError> {
        let (min, max) = (r.u16()?, r.u16()?);
        check(min >= 1 && min <= max, "version range")?;
        Ok(Self { min, max })
    }
}

/// What a side can do. Lists are in order of preference.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Capabilities {
    pub video: Vec<VideoCodec>,
    /// Empty: no sound.
    pub sound: Vec<SoundCodec>,
    pub clipboard: bool,
}

impl Capabilities {
    fn put(&self, w: &mut Writer) -> Result<(), WireError> {
        check(
            self.video.len() <= MAX_CODECS && self.sound.len() <= MAX_CODECS,
            "codec list",
        )?;
        w.u8(self.video.len() as u8);
        self.video.iter().for_each(|c| w.u8(c.to_wire()));
        w.u8(self.sound.len() as u8);
        self.sound.iter().for_each(|c| w.u8(c.to_wire()));
        w.u8(u8::from(self.clipboard));
        Ok(())
    }

    fn take(r: &mut Reader) -> Result<Self, WireError> {
        let list = |r: &mut Reader| {
            let n = r.u8()? as usize;
            check(n <= MAX_CODECS, "codec list")?;
            Ok::<_, WireError>(r.bytes(n)?.to_vec())
        };
        let video = list(r)?.into_iter().map(VideoCodec::from_wire).collect();
        let sound = list(r)?.into_iter().map(SoundCodec::from_wire).collect();
        Ok(Self {
            video,
            sound,
            clipboard: r.u8()? & 1 != 0,
        })
    }
}

/// The host's first choice that the viewer also has. Values this build
/// does not know are never chosen, as the host only lists known ones.
pub fn choose<T: Copy + PartialEq>(host: &[T], viewer: &[T]) -> Option<T> {
    host.iter().copied().find(|c| viewer.contains(c))
}

/// Ties the media connection to its session. 128 random bits; `Debug`
/// never shows them, and comparing takes the same time for any value.
#[derive(Clone, Copy)]
pub struct SessionId([u8; 16]);

impl SessionId {
    /// From the operating system's random generator. All zeros (a
    /// generator that did not work) is refused.
    pub fn from_random(bytes: [u8; 16]) -> Option<Self> {
        (bytes != [0; 16]).then_some(Self(bytes))
    }
}

impl PartialEq for SessionId {
    fn eq(&self, other: &Self) -> bool {
        let diff = self.0.iter().zip(&other.0).fold(0, |d, (a, b)| d | (a ^ b));
        std::hint::black_box(diff) == 0
    }
}

impl Eq for SessionId {}

impl fmt::Debug for SessionId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("SessionId(redacted)")
    }
}

/// Clipboard and sound, each on or off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Options {
    pub clipboard: bool,
    pub sound: bool,
}

impl Options {
    /// What both sides want.
    pub fn and(self, other: Options) -> Options {
        Options {
            clipboard: self.clipboard && other.clipboard,
            sound: self.sound && other.sound,
        }
    }

    fn to_wire(self) -> u8 {
        u8::from(self.clipboard) | u8::from(self.sound) << 1
    }

    fn from_wire(flags: u8) -> Self {
        Self {
            clipboard: flags & 1 != 0,
            sound: flags & 2 != 0,
        }
    }
}

/// One monitor of the host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Monitor {
    /// Chosen by the host; stays the same while the monitor is connected.
    pub id: u32,
    /// Top left corner on the host's virtual desktop, in physical pixels.
    pub x: i32,
    pub y: i32,
    /// Size in physical pixels.
    pub width: u32,
    pub height: u32,
    pub primary: bool,
    pub name: String,
}

fn check_monitors(list: &[Monitor], current: Option<u32>) -> Result<(), WireError> {
    check(list.len() <= MAX_MONITORS, "monitor count")?;
    let mut ids = BTreeSet::new();
    for m in list {
        check(ids.insert(m.id), "monitor id")?;
        check(
            (1..=MAX_MONITOR_SIDE).contains(&m.width) && (1..=MAX_MONITOR_SIDE).contains(&m.height),
            "monitor size",
        )?;
        let offset = -MAX_MONITOR_OFFSET..=MAX_MONITOR_OFFSET;
        check(
            offset.contains(&m.x) && offset.contains(&m.y),
            "monitor position",
        )?;
        check(
            m.name.len() <= MAX_MONITOR_NAME && !m.name.chars().any(char::is_control),
            "monitor name",
        )?;
    }
    check(current.is_none_or(|id| ids.contains(&id)), "monitor id")
}

/// One video frame's fields. The payload follows them on the wire.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoHeader {
    /// Grows by one per frame of the session.
    pub seq: u64,
    /// When it was captured: microseconds of the host's clock since the
    /// session started, the same clock as [`SoundPacket::time_us`].
    pub time_us: u64,
    /// The monitor it shows.
    pub monitor: u32,
    /// Size of the encoded picture (the monitor's, or smaller).
    pub width: u16,
    pub height: u16,
    /// Can be decoded without any earlier frame.
    pub key: bool,
}

const VIDEO_FIELDS: usize = 8 + 8 + 4 + 2 + 2 + 1;

/// Bytes [`VideoHeader::encode`] writes before the payload.
pub const VIDEO_PREFIX_LEN: usize = HEADER_LEN + VIDEO_FIELDS;

impl VideoHeader {
    /// Everything before the payload, so a big picture is not copied:
    /// write these bytes, then the payload.
    pub fn encode(&self, payload_len: usize) -> Result<[u8; VIDEO_PREFIX_LEN], WireError> {
        self.check(payload_len)?;
        let mut w = Writer::new(host_kind::VIDEO);
        w.u64(self.seq);
        w.u64(self.time_us);
        w.u32(self.monitor);
        w.u16(self.width);
        w.u16(self.height);
        w.u8(u8::from(self.key));
        let mut out = [0; VIDEO_PREFIX_LEN];
        out.copy_from_slice(&w.0);
        out[..4].copy_from_slice(&((1 + VIDEO_FIELDS + payload_len) as u32).to_be_bytes());
        Ok(out)
    }

    fn check(&self, payload_len: usize) -> Result<(), WireError> {
        check(payload_len > 0, "empty picture")?;
        check_max(payload_len, MAX_VIDEO_PAYLOAD)?;
        let side = 1..=MAX_VIDEO_SIDE;
        check(
            side.contains(&self.width) && side.contains(&self.height),
            "picture size",
        )
    }

    fn take(r: &mut Reader) -> Result<Self, WireError> {
        Ok(Self {
            seq: r.u64()?,
            time_us: r.u64()?,
            monitor: r.u32()?,
            width: r.u16()?,
            height: r.u16()?,
            key: r.u8()? & 1 != 0,
        })
    }
}

/// How the following sound packets are encoded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SoundFormat {
    pub codec: SoundCodec,
    /// Samples per second, 8000..=192000.
    pub rate: u32,
    /// 1..=8.
    pub channels: u8,
    /// Set-up data of the codec, if it has any.
    pub config: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SoundPacket {
    pub seq: u32,
    /// Same clock as [`VideoHeader::time_us`].
    pub time_us: u64,
    pub data: Vec<u8>,
}

const SOUND_FIELDS: usize = 4 + 8;

/// The viewer decoded (or gave up on) every frame up to `seq`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameAck {
    pub seq: u64,
    /// Frames it could not show since the last acknowledgement.
    pub lost: u16,
}

// ---------------------------------------------------------------- viewer

/// Viewer to host. All on the control connection except `Attach`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ViewerMsg {
    /// First message of the control connection. Answer:
    /// [`HostMsg::Hello`] or [`HostMsg::Refused`].
    Hello {
        versions: VersionRange,
        caps: Capabilities,
    },
    /// First and only message of the media connection. Answer:
    /// [`HostMsg::Attached`] or [`HostMsg::Refused`].
    Attach {
        session: SessionId,
    },
    /// Start the session. Answer: [`HostMsg::Started`] or
    /// [`HostMsg::Refused`].
    Start {
        /// `None`, or one that is not there: the main monitor.
        monitor: Option<u32>,
        options: Options,
        quality: QualityMode,
    },
    /// Show another monitor. Answer: [`HostMsg::Monitors`].
    SelectMonitor {
        id: u32,
    },
    Input(Vec<InputEvent>),
    /// New clipboard text, `\n` line ends.
    Clipboard(String),
    SetOptions(Options),
    SetQuality(QualityMode),
    FrameAck(FrameAck),
    RequestKeyFrame,
    /// Answer: [`HostMsg::Pong`] with the same token.
    Ping {
        token: u64,
    },
    Pong {
        token: u64,
    },
    End(EndReason),
}

impl ViewerMsg {
    /// The whole frame, ready to send.
    pub fn encode(&self) -> Result<Vec<u8>, WireError> {
        use viewer_kind as k;
        let mut w;
        match self {
            ViewerMsg::Hello { versions, caps } => {
                w = Writer::new(k::HELLO);
                versions.put(&mut w)?;
                caps.put(&mut w)?;
            }
            ViewerMsg::Attach { session } => {
                w = Writer::new(k::ATTACH);
                w.bytes(&session.0);
            }
            ViewerMsg::Start {
                monitor,
                options,
                quality,
            } => {
                w = Writer::new(k::START);
                put_monitor(&mut w, *monitor);
                w.u8(options.to_wire());
                w.u8(quality.to_wire());
            }
            ViewerMsg::SelectMonitor { id } => {
                w = Writer::new(k::SELECT_MONITOR);
                w.u32(*id);
            }
            ViewerMsg::Input(events) => {
                w = Writer::new(k::INPUT);
                check(
                    (1..=MAX_INPUT_EVENTS).contains(&events.len()),
                    "input count",
                )?;
                w.u8(events.len() as u8);
                for event in events {
                    put_event(&mut w, event)?;
                }
            }
            ViewerMsg::Clipboard(text) => {
                w = Writer::new(k::CLIPBOARD);
                put_clipboard(&mut w, text)?;
            }
            ViewerMsg::SetOptions(options) => {
                w = Writer::new(k::SET_OPTIONS);
                w.u8(options.to_wire());
            }
            ViewerMsg::SetQuality(mode) => {
                w = Writer::new(k::SET_QUALITY);
                w.u8(mode.to_wire());
            }
            ViewerMsg::FrameAck(ack) => {
                w = Writer::new(k::FRAME_ACK);
                w.u64(ack.seq);
                w.u16(ack.lost);
            }
            ViewerMsg::RequestKeyFrame => w = Writer::new(k::REQUEST_KEY_FRAME),
            ViewerMsg::Ping { token } => {
                w = Writer::new(k::PING);
                w.u64(*token);
            }
            ViewerMsg::Pong { token } => {
                w = Writer::new(k::PONG);
                w.u64(*token);
            }
            ViewerMsg::End(reason) => {
                w = Writer::new(k::END);
                w.u8(reason.to_wire());
            }
        }
        w.finish(Stream::FromViewer)
    }

    /// `Ok(None)`: a kind from a newer version, to be ignored.
    pub fn decode(kind: u8, body: &[u8]) -> Result<Option<Self>, WireError> {
        use viewer_kind as k;
        check_max(body.len(), max_body(Stream::FromViewer, kind))?;
        let r = &mut Reader(body);
        Ok(Some(match kind {
            k::HELLO => ViewerMsg::Hello {
                versions: VersionRange::take(r)?,
                caps: Capabilities::take(r)?,
            },
            k::ATTACH => ViewerMsg::Attach {
                session: take_session(r)?,
            },
            k::START => ViewerMsg::Start {
                monitor: take_monitor(r)?,
                options: Options::from_wire(r.u8()?),
                quality: QualityMode::from_wire(r.u8()?),
            },
            k::SELECT_MONITOR => ViewerMsg::SelectMonitor { id: r.u32()? },
            k::INPUT => {
                let count = r.u8()? as usize;
                check((1..=MAX_INPUT_EVENTS).contains(&count), "input count")?;
                let mut events = Vec::new();
                for _ in 0..count {
                    events.extend(take_event(r)?);
                }
                ViewerMsg::Input(events)
            }
            k::CLIPBOARD => ViewerMsg::Clipboard(take_clipboard(r)?),
            k::SET_OPTIONS => ViewerMsg::SetOptions(Options::from_wire(r.u8()?)),
            k::SET_QUALITY => ViewerMsg::SetQuality(QualityMode::from_wire(r.u8()?)),
            k::FRAME_ACK => ViewerMsg::FrameAck(FrameAck {
                seq: r.u64()?,
                lost: r.u16()?,
            }),
            k::REQUEST_KEY_FRAME => ViewerMsg::RequestKeyFrame,
            k::PING => ViewerMsg::Ping { token: r.u64()? },
            k::PONG => ViewerMsg::Pong { token: r.u64()? },
            k::END => ViewerMsg::End(EndReason::from_wire(r.u8()?)),
            _ => return Ok(None),
        }))
    }
}

fn put_monitor(w: &mut Writer, monitor: Option<u32>) {
    w.u8(u8::from(monitor.is_some()));
    w.u32(monitor.unwrap_or(0));
}

fn take_monitor(r: &mut Reader) -> Result<Option<u32>, WireError> {
    let (some, id) = (r.u8()? & 1 != 0, r.u32()?);
    Ok(some.then_some(id))
}

fn take_session(r: &mut Reader) -> Result<SessionId, WireError> {
    SessionId::from_random(r.array()?).ok_or(WireError::Invalid("session id"))
}

fn put_clipboard(w: &mut Writer, text: &str) -> Result<(), WireError> {
    check_max(text.len(), MAX_CLIPBOARD_BYTES)?;
    check(!text.is_empty() && !text.contains('\0'), "clipboard text")?;
    w.bytes(text.as_bytes());
    Ok(())
}

fn take_clipboard(r: &mut Reader) -> Result<String, WireError> {
    let text = text(r.rest(), "clipboard text")?;
    check(!text.is_empty() && !text.contains('\0'), "clipboard text")?;
    Ok(text.to_string())
}

// Input events: kind (1), length of the fields (1), fields.
const EV_KEY: u8 = 1;
const EV_TEXT: u8 = 2;
const EV_MOVE: u8 = 3;
const EV_BUTTON: u8 = 4;
const EV_WHEEL: u8 = 5;
const EV_RELEASE_ALL: u8 = 6;

fn put_event(w: &mut Writer, event: &InputEvent) -> Result<(), WireError> {
    let start = w.0.len();
    let pos = |w: &mut Writer, at: &PointerPos| {
        w.u32(at.monitor);
        w.u16(at.x);
        w.u16(at.y);
    };
    let kind = match event {
        InputEvent::Key { .. } => EV_KEY,
        InputEvent::Text(_) => EV_TEXT,
        InputEvent::Move(_) => EV_MOVE,
        InputEvent::Button { .. } => EV_BUTTON,
        InputEvent::Wheel { .. } => EV_WHEEL,
        InputEvent::ReleaseAll => EV_RELEASE_ALL,
    };
    w.u8(kind);
    w.u8(0);
    match event {
        InputEvent::Key { key, down } => {
            w.u8(key.code());
            w.u8(key.prefix() as u8);
            w.u8(u8::from(*down));
        }
        InputEvent::Text(text) => {
            check_text(text)?;
            w.bytes(text.as_bytes());
        }
        InputEvent::Move(at) => pos(w, at),
        InputEvent::Button { button, down, at } => {
            w.u8(*button as u8);
            w.u8(u8::from(*down));
            pos(w, at);
        }
        InputEvent::Wheel { dx, dy, at } => {
            check_wheel(*dx, *dy)?;
            w.u16(*dx as u16);
            w.u16(*dy as u16);
            pos(w, at);
        }
        InputEvent::ReleaseAll => {}
    }
    w.0[start + 1] = (w.0.len() - start - 2) as u8;
    Ok(())
}

fn check_text(text: &str) -> Result<(), WireError> {
    check(
        (1..=MAX_TEXT_INPUT).contains(&text.len()) && !text.chars().any(char::is_control),
        "input text",
    )
}

fn check_wheel(dx: i16, dy: i16) -> Result<(), WireError> {
    let range = -MAX_WHEEL..=MAX_WHEEL;
    check(range.contains(&dx) && range.contains(&dy), "wheel movement")
}

/// `None`: an event or button this version does not know.
fn take_event(r: &mut Reader) -> Result<Option<InputEvent>, WireError> {
    let kind = r.u8()?;
    let len = r.u8()? as usize;
    let r = &mut Reader(r.bytes(len)?);
    let pos = |r: &mut Reader| {
        Ok::<_, WireError>(PointerPos {
            monitor: r.u32()?,
            x: r.u16()?,
            y: r.u16()?,
        })
    };
    Ok(Some(match kind {
        EV_KEY => {
            let (code, prefix, down) = (r.u8()?, r.u8()?, r.u8()? & 1 != 0);
            let prefix = KeyPrefix::from_wire(prefix).ok_or(WireError::Invalid("key"))?;
            let key = Key::new(code, prefix).ok_or(WireError::Invalid("key"))?;
            InputEvent::Key { key, down }
        }
        EV_TEXT => {
            let text = text(r.rest(), "input text")?;
            check_text(text)?;
            InputEvent::Text(text.to_string())
        }
        EV_MOVE => InputEvent::Move(pos(r)?),
        EV_BUTTON => {
            let (button, down, at) = (r.u8()?, r.u8()? & 1 != 0, pos(r)?);
            let Some(button) = MouseButton::from_wire(button) else {
                return Ok(None);
            };
            InputEvent::Button { button, down, at }
        }
        EV_WHEEL => {
            let (dx, dy, at) = (r.i16()?, r.i16()?, pos(r)?);
            check_wheel(dx, dy)?;
            InputEvent::Wheel { dx, dy, at }
        }
        EV_RELEASE_ALL => InputEvent::ReleaseAll,
        _ => return Ok(None),
    }))
}

// ---------------------------------------------------------------- host

/// Host to viewer, on the control connection. `Attached`, `Refused` and
/// `End` also on the media connection ([`MediaMsg`]).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HostMsg {
    Hello {
        /// The version both will use.
        version: u16,
        caps: Capabilities,
    },
    /// Followed by the end of the connection.
    Refused {
        reason: Refusal,
        /// What the host speaks, to say which side needs an update.
        versions: VersionRange,
    },
    Started {
        /// For [`ViewerMsg::Attach`].
        session: SessionId,
        codec: VideoCodec,
        state: HostState,
        /// What the host allows; see [`HostMsg::Options`].
        options: Options,
    },
    Attached,
    /// The monitors and the one being shown. Sent after `Started`, after a
    /// `SelectMonitor` and when they change.
    Monitors {
        list: Vec<Monitor>,
        current: Option<u32>,
    },
    State(HostState),
    /// What the host allows now. Off here wins over the viewer's choice.
    Options(Options),
    SoundFormat(SoundFormat),
    Sound(SoundPacket),
    /// New clipboard text, `\n` line ends.
    Clipboard(String),
    /// Answer: [`ViewerMsg::Pong`] with the same token.
    Ping {
        token: u64,
    },
    Pong {
        token: u64,
    },
    End(EndReason),
}

impl HostMsg {
    /// The whole frame, ready to send.
    pub fn encode(&self) -> Result<Vec<u8>, WireError> {
        use host_kind as k;
        let mut w;
        match self {
            HostMsg::Hello { version, caps } => {
                w = Writer::new(k::HELLO);
                w.u16(*version);
                caps.put(&mut w)?;
            }
            HostMsg::Refused { reason, versions } => {
                w = Writer::new(k::REFUSED);
                w.u8(reason.to_wire());
                versions.put(&mut w)?;
            }
            HostMsg::Started {
                session,
                codec,
                state,
                options,
            } => {
                w = Writer::new(k::STARTED);
                w.bytes(&session.0);
                w.u8(codec.to_wire());
                w.u8(state.to_wire());
                w.u8(options.to_wire());
            }
            HostMsg::Attached => w = Writer::new(k::ATTACHED),
            HostMsg::Monitors { list, current } => {
                w = Writer::new(k::MONITORS);
                check_monitors(list, *current)?;
                put_monitor(&mut w, *current);
                w.u8(list.len() as u8);
                for m in list {
                    w.u32(m.id);
                    w.u32(m.x as u32);
                    w.u32(m.y as u32);
                    w.u32(m.width);
                    w.u32(m.height);
                    w.u8(u8::from(m.primary));
                    w.u8(m.name.len() as u8);
                    w.bytes(m.name.as_bytes());
                }
            }
            HostMsg::State(state) => {
                w = Writer::new(k::STATE);
                w.u8(state.to_wire());
            }
            HostMsg::Options(options) => {
                w = Writer::new(k::OPTIONS);
                w.u8(options.to_wire());
            }
            HostMsg::SoundFormat(format) => {
                w = Writer::new(k::SOUND_FORMAT);
                check_sound_format(format)?;
                w.u8(format.codec.to_wire());
                w.u32(format.rate);
                w.u8(format.channels);
                w.u8(format.config.len() as u8);
                w.bytes(&format.config);
            }
            HostMsg::Sound(packet) => {
                w = Writer::new(k::SOUND);
                check(!packet.data.is_empty(), "sound packet")?;
                w.u32(packet.seq);
                w.u64(packet.time_us);
                w.bytes(&packet.data);
            }
            HostMsg::Clipboard(text) => {
                w = Writer::new(k::CLIPBOARD);
                put_clipboard(&mut w, text)?;
            }
            HostMsg::Ping { token } => {
                w = Writer::new(k::PING);
                w.u64(*token);
            }
            HostMsg::Pong { token } => {
                w = Writer::new(k::PONG);
                w.u64(*token);
            }
            HostMsg::End(reason) => {
                w = Writer::new(k::END);
                w.u8(reason.to_wire());
            }
        }
        w.finish(Stream::HostControl)
    }

    /// `Ok(None)`: a kind from a newer version, to be ignored.
    pub fn decode(kind: u8, body: &[u8]) -> Result<Option<Self>, WireError> {
        use host_kind as k;
        check_max(body.len(), max_body(Stream::HostControl, kind))?;
        let r = &mut Reader(body);
        Ok(Some(match kind {
            k::HELLO => HostMsg::Hello {
                version: r.u16()?,
                caps: Capabilities::take(r)?,
            },
            k::REFUSED => HostMsg::Refused {
                reason: Refusal::from_wire(r.u8()?),
                versions: VersionRange::take(r)?,
            },
            k::STARTED => HostMsg::Started {
                session: take_session(r)?,
                codec: VideoCodec::from_wire(r.u8()?),
                state: HostState::from_wire(r.u8()?),
                options: Options::from_wire(r.u8()?),
            },
            k::ATTACHED => HostMsg::Attached,
            k::MONITORS => {
                let current = take_monitor(r)?;
                let count = r.u8()? as usize;
                check(count <= MAX_MONITORS, "monitor count")?;
                let mut list = Vec::new();
                for _ in 0..count {
                    let (id, x, y) = (r.u32()?, r.i32()?, r.i32()?);
                    let (width, height) = (r.u32()?, r.u32()?);
                    let primary = r.u8()? & 1 != 0;
                    let len = r.u8()? as usize;
                    list.push(Monitor {
                        id,
                        x,
                        y,
                        width,
                        height,
                        primary,
                        name: text(r.bytes(len)?, "monitor name")?.to_string(),
                    });
                }
                check_monitors(&list, current)?;
                HostMsg::Monitors { list, current }
            }
            k::STATE => HostMsg::State(HostState::from_wire(r.u8()?)),
            k::OPTIONS => HostMsg::Options(Options::from_wire(r.u8()?)),
            k::SOUND_FORMAT => {
                let (codec, rate, channels) = (SoundCodec::from_wire(r.u8()?), r.u32()?, r.u8()?);
                let len = r.u8()? as usize;
                let format = SoundFormat {
                    codec,
                    rate,
                    channels,
                    config: r.bytes(len)?.to_vec(),
                };
                check_sound_format(&format)?;
                HostMsg::SoundFormat(format)
            }
            k::SOUND => {
                let (seq, time_us, data) = (r.u32()?, r.u64()?, r.rest());
                check(!data.is_empty(), "sound packet")?;
                HostMsg::Sound(SoundPacket {
                    seq,
                    time_us,
                    data: data.to_vec(),
                })
            }
            k::CLIPBOARD => HostMsg::Clipboard(take_clipboard(r)?),
            k::PING => HostMsg::Ping { token: r.u64()? },
            k::PONG => HostMsg::Pong { token: r.u64()? },
            k::END => HostMsg::End(EndReason::from_wire(r.u8()?)),
            _ => return Ok(None),
        }))
    }
}

fn check_sound_format(format: &SoundFormat) -> Result<(), WireError> {
    check(
        (8000..=192_000).contains(&format.rate)
            && (1..=8).contains(&format.channels)
            && format.config.len() <= MAX_SOUND_CONFIG,
        "sound format",
    )
}

/// What the viewer reads from the media connection. The picture is
/// borrowed from the buffer it was read into.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MediaMsg<'a> {
    Attached,
    Refused {
        reason: Refusal,
        versions: VersionRange,
    },
    End(EndReason),
    Video(VideoHeader, &'a [u8]),
}

impl<'a> MediaMsg<'a> {
    /// `Ok(None)`: a kind to be ignored.
    pub fn decode(kind: u8, body: &'a [u8]) -> Result<Option<Self>, WireError> {
        check_max(body.len(), max_body(Stream::HostMedia, kind))?;
        if kind == host_kind::VIDEO {
            let r = &mut Reader(body);
            let header = VideoHeader::take(r)?;
            let payload = r.rest();
            header.check(payload.len())?;
            return Ok(Some(MediaMsg::Video(header, payload)));
        }
        Ok(match kind {
            host_kind::ATTACHED | host_kind::REFUSED | host_kind::END => {
                match HostMsg::decode(kind, body)? {
                    Some(HostMsg::Attached) => Some(MediaMsg::Attached),
                    Some(HostMsg::Refused { reason, versions }) => {
                        Some(MediaMsg::Refused { reason, versions })
                    }
                    Some(HostMsg::End(reason)) => Some(MediaMsg::End(reason)),
                    _ => None,
                }
            }
            _ => None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at() -> PointerPos {
        PointerPos {
            monitor: 3,
            x: 0,
            y: u16::MAX,
        }
    }

    fn id() -> SessionId {
        SessionId::from_random([7; 16]).unwrap()
    }

    fn caps() -> Capabilities {
        Capabilities {
            video: vec![VideoCodec::H264, VideoCodec::Other(200)],
            sound: vec![SoundCodec::AacLc, SoundCodec::Opus],
            clipboard: true,
        }
    }

    fn monitor(id: u32) -> Monitor {
        Monitor {
            id,
            x: -1920,
            y: 0,
            width: 1920,
            height: 1080,
            primary: id == 1,
            name: "Pantalla ñ 🎮".into(),
        }
    }

    fn viewer_messages() -> Vec<ViewerMsg> {
        let key = Key::new(0x4B, KeyPrefix::E0).unwrap();
        let events = vec![
            InputEvent::Key { key, down: true },
            InputEvent::Text("ñ🎮".into()),
            InputEvent::Text("x".repeat(MAX_TEXT_INPUT)),
            InputEvent::Move(at()),
            InputEvent::Button {
                button: MouseButton::Back,
                down: false,
                at: at(),
            },
            InputEvent::wheel(-120, 9999, at()),
            InputEvent::ReleaseAll,
        ];
        let options = Options {
            clipboard: false,
            sound: true,
        };
        vec![
            ViewerMsg::Hello {
                versions: VersionRange { min: 1, max: 4 },
                caps: caps(),
            },
            ViewerMsg::Attach { session: id() },
            ViewerMsg::Start {
                monitor: Some(0),
                options,
                quality: QualityMode::Smooth,
            },
            ViewerMsg::Start {
                monitor: None,
                options,
                quality: QualityMode::Other(99),
            },
            ViewerMsg::SelectMonitor { id: 5 },
            ViewerMsg::Input(events),
            ViewerMsg::Input(vec![
                InputEvent::Text("y".repeat(MAX_TEXT_INPUT));
                MAX_INPUT_EVENTS
            ]),
            ViewerMsg::Clipboard("línea\n\tdos".into()),
            ViewerMsg::Clipboard("z".repeat(MAX_CLIPBOARD_BYTES)),
            ViewerMsg::SetOptions(options),
            ViewerMsg::SetQuality(QualityMode::Sharp),
            ViewerMsg::FrameAck(FrameAck {
                seq: u64::MAX,
                lost: 3,
            }),
            ViewerMsg::RequestKeyFrame,
            ViewerMsg::Ping { token: 1 },
            ViewerMsg::Pong { token: 2 },
            ViewerMsg::End(EndReason::ViewerClosed),
        ]
    }

    fn host_messages() -> Vec<HostMsg> {
        let mut full: Vec<Monitor> = (1..=MAX_MONITORS as u32).map(monitor).collect();
        for m in &mut full {
            m.name = "n".repeat(MAX_MONITOR_NAME);
        }
        vec![
            HostMsg::Hello {
                version: 1,
                caps: caps(),
            },
            HostMsg::Refused {
                reason: Refusal::Busy,
                versions: VersionRange { min: 1, max: 1 },
            },
            HostMsg::Started {
                session: id(),
                codec: VideoCodec::H264,
                state: HostState::ProtectedNoInput,
                options: Options::default(),
            },
            HostMsg::Attached,
            HostMsg::Monitors {
                list: vec![monitor(1), monitor(2)],
                current: Some(2),
            },
            HostMsg::Monitors {
                list: vec![],
                current: None,
            },
            HostMsg::Monitors {
                list: full,
                current: None,
            },
            HostMsg::State(HostState::Other(77)),
            HostMsg::Options(Options::default()),
            HostMsg::SoundFormat(SoundFormat {
                codec: SoundCodec::AacLc,
                rate: 48_000,
                channels: 2,
                config: vec![0x11, 0x90],
            }),
            HostMsg::Sound(SoundPacket {
                seq: 9,
                time_us: 10,
                data: vec![5; MAX_SOUND_PAYLOAD],
            }),
            HostMsg::Clipboard("texto".into()),
            HostMsg::Ping { token: 3 },
            HostMsg::Pong { token: 4 },
            HostMsg::End(EndReason::HostDisconnected),
        ]
    }

    fn video() -> VideoHeader {
        VideoHeader {
            seq: 1 << 40,
            time_us: 123_456_789,
            monitor: 2,
            width: MAX_VIDEO_SIDE,
            height: 2,
            key: true,
        }
    }

    fn split(frame: &[u8], stream: Stream) -> (u8, Vec<u8>) {
        let (head, body) = frame.split_at(HEADER_LEN);
        let header = FrameHeader::decode(head.try_into().unwrap(), stream).unwrap();
        assert_eq!(header.len, body.len());
        (header.kind, body.to_vec())
    }

    #[test]
    fn every_message_round_trips() {
        for msg in viewer_messages() {
            let (kind, body) = split(&msg.encode().unwrap(), Stream::FromViewer);
            assert_eq!(ViewerMsg::decode(kind, &body), Ok(Some(msg)));
        }
        for msg in host_messages() {
            let (kind, body) = split(&msg.encode().unwrap(), Stream::HostControl);
            assert_eq!(HostMsg::decode(kind, &body), Ok(Some(msg)));
        }
    }

    #[test]
    fn video_round_trips_without_copying() {
        let payload = [1, 2, 3];
        let mut frame = video().encode(payload.len()).unwrap().to_vec();
        frame.extend_from_slice(&payload);
        let (kind, body) = split(&frame, Stream::HostMedia);
        assert_eq!(
            MediaMsg::decode(kind, &body),
            Ok(Some(MediaMsg::Video(video(), &payload)))
        );
        assert!(video().encode(MAX_VIDEO_PAYLOAD).is_ok());
        assert!(video().encode(MAX_VIDEO_PAYLOAD + 1).is_err());
        assert!(video().encode(0).is_err());
        let wide = VideoHeader {
            width: MAX_VIDEO_SIDE + 1,
            ..video()
        };
        assert!(wide.encode(3).is_err());
        // The few other messages of the media connection.
        for (msg, expected) in [
            (HostMsg::Attached, MediaMsg::Attached),
            (
                HostMsg::End(EndReason::Timeout),
                MediaMsg::End(EndReason::Timeout),
            ),
        ] {
            let (kind, body) = split(&msg.encode().unwrap(), Stream::HostMedia);
            assert_eq!(MediaMsg::decode(kind, &body), Ok(Some(expected)));
        }
        let (kind, body) = split(
            &HostMsg::Ping { token: 1 }.encode().unwrap(),
            Stream::HostMedia,
        );
        assert_eq!(MediaMsg::decode(kind, &body), Ok(None));
    }

    #[test]
    fn sizes_are_refused_from_the_header_alone() {
        let header = |len: u32, kind: u8, stream| {
            let [a, b, c, d] = len.to_be_bytes();
            FrameHeader::decode([a, b, c, d, kind], stream)
        };
        let all = [Stream::FromViewer, Stream::HostControl, Stream::HostMedia];
        for stream in all {
            assert_eq!(header(0, 1, stream), Err(WireError::Empty));
            for kind in 0..=255 {
                assert!(header(u32::MAX, kind, stream).is_err());
                assert!(header(1, kind, stream).is_ok());
                let big = header(1 << 20, kind, stream);
                let is_video = stream == Stream::HostMedia && kind == host_kind::VIDEO;
                assert_eq!(big.is_ok(), is_video, "{stream:?} {kind}");
            }
        }
        // Unknown kinds may be read, up to their own limit.
        let max = MAX_UNKNOWN_BODY as u32 + 1;
        assert!(header(max, 200, Stream::FromViewer).is_ok());
        assert!(header(max + 1, 200, Stream::FromViewer).is_err());
        // The biggest picture passes.
        let biggest = video().encode(MAX_VIDEO_PAYLOAD).unwrap();
        let head = biggest[..HEADER_LEN].try_into().unwrap();
        assert!(FrameHeader::decode(head, Stream::HostMedia).is_ok());
        // `decode` checks again for a caller that did not.
        let long = vec![b'a'; MAX_CLIPBOARD_BYTES + 1];
        assert!(ViewerMsg::decode(viewer_kind::CLIPBOARD, &long).is_err());
    }

    #[test]
    fn messages_from_a_newer_version() {
        assert_eq!(ViewerMsg::decode(200, &[1, 2, 3]), Ok(None));
        assert_eq!(HostMsg::decode(200, &[]), Ok(None));
        assert_eq!(MediaMsg::decode(200, &[]), Ok(None));
        // New fields at the end are ignored.
        for msg in [
            ViewerMsg::Hello {
                versions: VersionRange { min: 1, max: 9 },
                caps: caps(),
            },
            ViewerMsg::Ping { token: 8 },
        ] {
            let (kind, mut body) = split(&msg.encode().unwrap(), Stream::FromViewer);
            body.extend([9; 20]);
            assert_eq!(ViewerMsg::decode(kind, &body), Ok(Some(msg)));
        }
        // Unknown events and buttons are skipped, the rest stays.
        let mut body = vec![3, 99, 4, 1, 2, 3, 4];
        body.extend([EV_BUTTON, 10, 77, 1, 0, 0, 0, 1, 0, 0, 0, 0]);
        body.extend([EV_RELEASE_ALL, 2, 0, 0]);
        assert_eq!(
            ViewerMsg::decode(viewer_kind::INPUT, &body),
            Ok(Some(ViewerMsg::Input(vec![InputEvent::ReleaseAll])))
        );
        // Unknown flag bits.
        assert_eq!(
            HostMsg::decode(host_kind::OPTIONS, &[0xFE]),
            Ok(Some(HostMsg::Options(Options {
                clipboard: false,
                sound: true
            })))
        );
    }

    #[test]
    fn bad_values_are_refused() {
        let input = |event: &[u8]| {
            let mut body = vec![1];
            body.extend(event);
            ViewerMsg::decode(viewer_kind::INPUT, &body)
        };
        let bad = [
            &[EV_KEY, 3, 0, 0, 1][..], // scancode 0
            &[EV_KEY, 3, 0x80, 0, 1],  // a break code
            &[EV_KEY, 3, 1, 3, 1],     // unknown prefix
            &[EV_KEY, 2, 1, 0],        // short
            &[EV_KEY, 200, 1, 0, 1],   // longer than the message
            &[EV_TEXT, 0],             // empty
            &[EV_TEXT, 1, 7],          // control character
            &[EV_TEXT, 1, 0xFF],       // not UTF-8
            &[EV_WHEEL, 12, 0x7F, 0xFF, 0, 0, 0, 0, 0, 1, 0, 0, 0, 0],
        ];
        for event in bad {
            assert!(input(event).is_err(), "{event:?}");
        }
        for body in [&[][..], &[0], &[65], &[255]] {
            assert!(ViewerMsg::decode(viewer_kind::INPUT, body).is_err());
        }
        let start = |body: &[u8]| ViewerMsg::decode(viewer_kind::HELLO, body);
        assert!(start(&[0, 0, 0, 1, 0, 0, 0]).is_err(), "version 0");
        assert!(start(&[0, 2, 0, 1, 0, 0, 0]).is_err(), "min over max");
        assert!(start(&[0, 1, 0, 1, 255, 0, 0]).is_err(), "codec count");
        assert!(ViewerMsg::decode(viewer_kind::ATTACH, &[0; 16]).is_err());
        assert!(ViewerMsg::decode(viewer_kind::CLIPBOARD, &[]).is_err());
        assert!(ViewerMsg::decode(viewer_kind::CLIPBOARD, b"a\0b").is_err());
        assert!(HostMsg::decode(host_kind::MONITORS, &[0, 0, 0, 0, 0, 255]).is_err());

        let with = |f: &dyn Fn(&mut Monitor)| {
            let mut m = monitor(1);
            f(&mut m);
            HostMsg::Monitors {
                list: vec![m],
                current: None,
            }
            .encode()
        };
        assert!(with(&|_| {}).is_ok());
        assert!(with(&|m| m.width = 0).is_err());
        assert!(with(&|m| m.height = MAX_MONITOR_SIDE + 1).is_err());
        assert!(with(&|m| m.x = i32::MIN).is_err());
        assert!(with(&|m| m.name = "a\nb".into()).is_err());
        assert!(with(&|m| m.name = "a".repeat(MAX_MONITOR_NAME + 1)).is_err());
        let twice = HostMsg::Monitors {
            list: vec![monitor(1), monitor(1)],
            current: None,
        };
        assert!(twice.encode().is_err());
        let missing = HostMsg::Monitors {
            list: vec![monitor(1)],
            current: Some(4),
        };
        assert!(missing.encode().is_err());
        for (rate, channels, config) in [
            (7999, 2, 0),
            (48_000, 0, 0),
            (48_000, 9, 0),
            (48_000, 2, 65),
        ] {
            let format = SoundFormat {
                codec: SoundCodec::Pcm16,
                rate,
                channels,
                config: vec![0; config],
            };
            assert!(HostMsg::SoundFormat(format).encode().is_err());
        }
    }

    /// Decodes `body` as every kind of message. What decodes must encode
    /// and come back the same.
    fn decode_everything(body: &[u8]) {
        for kind in (0..=16).chain([host_kind::VIDEO, 255]) {
            if let Ok(Some(msg)) = ViewerMsg::decode(kind, body) {
                // All events of a message may have been unknown.
                if msg != ViewerMsg::Input(vec![]) {
                    let (kind, body) = split(&msg.encode().unwrap(), Stream::FromViewer);
                    assert_eq!(ViewerMsg::decode(kind, &body), Ok(Some(msg)));
                }
            }
            if let Ok(Some(msg)) = HostMsg::decode(kind, body) {
                let (kind, body) = split(&msg.encode().unwrap(), Stream::HostControl);
                assert_eq!(HostMsg::decode(kind, &body), Ok(Some(msg)));
            }
            if let Ok(Some(MediaMsg::Video(h, payload))) = MediaMsg::decode(kind, body) {
                assert!(h.encode(payload.len()).is_ok());
            }
        }
    }

    #[test]
    fn cut_changed_and_random_bytes_never_panic() {
        let mut frames: Vec<Vec<u8>> = Vec::new();
        frames.extend(viewer_messages().iter().map(|m| m.encode().unwrap()));
        frames.extend(host_messages().iter().map(|m| m.encode().unwrap()));
        let mut picture = video().encode(3).unwrap().to_vec();
        picture.extend([1, 2, 3]);
        frames.push(picture);
        // xorshift: the same bytes on every run.
        let mut seed = 0x9E37_79B9_7F4A_7C15_u64;
        let mut random = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        for frame in frames {
            let body = &frame[HEADER_LEN..];
            for cut in 0..body.len().min(80) {
                decode_everything(&body[..cut]);
            }
            for _ in 0..200 {
                let mut changed = body[..body.len().min(400)].to_vec();
                for _ in 0..1 + random() % 4 {
                    if !changed.is_empty() {
                        let i = random() as usize % changed.len();
                        changed[i] = random() as u8;
                    }
                }
                decode_everything(&changed);
            }
        }
        for _ in 0..20_000 {
            let len = random() as usize % 64;
            let body: Vec<u8> = (0..len).map(|_| random() as u8).collect();
            decode_everything(&body);
            let head: [u8; HEADER_LEN] = random().to_be_bytes()[..HEADER_LEN].try_into().unwrap();
            for stream in [Stream::FromViewer, Stream::HostControl, Stream::HostMedia] {
                if let Ok(h) = FrameHeader::decode(head, stream) {
                    assert!(h.len <= VIDEO_FIELDS + MAX_VIDEO_PAYLOAD);
                }
            }
        }
    }

    #[test]
    fn a_missing_field_is_always_noticed() {
        // Messages of fixed size: every shorter body is an error.
        for msg in viewer_messages() {
            let (kind, body) = split(&msg.encode().unwrap(), Stream::FromViewer);
            if matches!(msg, ViewerMsg::Clipboard(_)) || body.len() > 1000 {
                continue;
            }
            for cut in 0..body.len() {
                assert!(ViewerMsg::decode(kind, &body[..cut]).is_err(), "{msg:?}");
            }
        }
    }

    #[test]
    fn names_are_stable_and_values_do_not_repeat() {
        fn check(all: &[(u8, &'static str)]) {
            let numbers: BTreeSet<_> = all.iter().map(|(n, _)| n).collect();
            let names: BTreeSet<_> = all.iter().map(|(_, s)| s).collect();
            assert_eq!((numbers.len(), names.len()), (all.len(), all.len()));
            for (_, name) in all {
                assert!(name
                    .bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'));
            }
        }
        macro_rules! values {
            ($t:ident) => {{
                let all: Vec<_> = $t::ALL.iter().map(|v| (v.to_wire(), v.as_str())).collect();
                check(&all);
                for v in $t::ALL {
                    assert_eq!($t::from_wire(v.to_wire()), *v);
                }
                assert_eq!($t::from_wire(250).as_str(), "unknown");
            }};
        }
        values!(VideoCodec);
        values!(SoundCodec);
        values!(Refusal);
        values!(EndReason);
        values!(HostState);
        values!(QualityMode);
        assert_eq!(Refusal::SwitchedOff.to_string(), "switched_off");
        assert_eq!(HostState::ProtectedHidden.as_str(), "protected_hidden");
        assert!(!HostState::Other(9).takes_input());
    }

    #[test]
    fn magic_versions_and_ids() {
        assert_eq!(check_magic(*b"NXS1"), MagicCheck::Ok);
        assert_eq!(check_magic(*b"NXS2"), MagicCheck::OtherVersion);
        assert_eq!(check_magic(*b"NXF1"), MagicCheck::Foreign);
        let r = |min, max| VersionRange { min, max };
        assert_eq!(r(1, 3).common(r(2, 5)), Some(3));
        assert_eq!(r(1, 1).common(r(2, 5)), None);
        assert_eq!(r(4, 5).common(r(1, 3)), None);
        assert!(SessionId::from_random([0; 16]).is_none());
        assert_eq!(format!("{:?}", id()), "SessionId(redacted)");
        let mut other = [7; 16];
        other[15] = 8;
        assert_ne!(SessionId::from_random(other), Some(id()));
        assert_eq!(
            choose(&[SoundCodec::Opus, SoundCodec::AacLc], &caps().sound),
            Some(SoundCodec::Opus),
            "the host's order"
        );
        assert_eq!(choose(&[VideoCodec::H264], &[]), None);
    }
}
