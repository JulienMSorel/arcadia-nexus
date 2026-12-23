//! Mouse and keyboard: events, the mouse position, which keys are down,
//! and how many events the host takes.
//!
//! Keys travel as **scancodes** (the physical key), so the host's keyboard
//! layout decides the character, as if one sat in front of it. Characters
//! that no key gives (an input method, an emoji) travel as text.
//!
//! Every pointer event says its monitor and position. After a monitor
//! change, events that were made for the old picture are not applied to
//! the new one.

use std::collections::BTreeSet;

use super::wire::Monitor;
use super::{Bucket, INPUT_BURST, INPUT_EVENTS_PER_SEC, MAX_TEXT_INPUT, MAX_WHEEL};

/// The byte a keyboard sends before the scancode of some keys.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum KeyPrefix {
    None = 0,
    /// Arrows, right Ctrl and Alt, Windows keys, ...
    E0 = 1,
    /// Only Pause (E1 1D).
    E1 = 2,
}

impl KeyPrefix {
    pub(super) fn from_wire(v: u8) -> Option<Self> {
        [KeyPrefix::None, KeyPrefix::E0, KeyPrefix::E1]
            .into_iter()
            .find(|p| *p as u8 == v)
    }
}

/// A physical key: a set 1 scancode, 1..=0x7F, as Windows reports it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Key {
    prefix: KeyPrefix,
    code: u8,
}

impl Key {
    pub fn new(code: u8, prefix: KeyPrefix) -> Option<Self> {
        (1..=0x7F).contains(&code).then_some(Self { prefix, code })
    }

    pub fn code(self) -> u8 {
        self.code
    }

    pub fn prefix(self) -> KeyPrefix {
        self.prefix
    }

    /// Ctrl, Shift, Alt or a Windows key.
    pub fn is_modifier(self) -> bool {
        match self.prefix {
            KeyPrefix::None => matches!(self.code, 0x1D | 0x2A | 0x36 | 0x38),
            KeyPrefix::E0 => matches!(self.code, 0x1D | 0x38 | 0x5B | 0x5C),
            KeyPrefix::E1 => false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
#[repr(u8)]
pub enum MouseButton {
    Left = 1,
    Right = 2,
    Middle = 3,
    Back = 4,
    Forward = 5,
}

impl MouseButton {
    pub const ALL: [MouseButton; 5] = [
        MouseButton::Left,
        MouseButton::Right,
        MouseButton::Middle,
        MouseButton::Back,
        MouseButton::Forward,
    ];

    pub(super) fn from_wire(v: u8) -> Option<Self> {
        Self::ALL.into_iter().find(|b| *b as u8 == v)
    }
}

/// A point of a monitor: 0 is the first pixel, 65535 the last one, so
/// every value is inside.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PointerPos {
    pub monitor: u32,
    pub x: u16,
    pub y: u16,
}

impl PointerPos {
    /// From a point of the picture as it is drawn (`width` x `height`,
    /// any scale). Points outside go to the nearest edge.
    pub fn from_view(monitor: u32, x: f32, y: f32, width: f32, height: f32) -> Self {
        let part = |v: f32, size: f32| {
            let last = size - 1.0;
            // NaN and an empty picture give 0.
            if last > 0.0 && v > 0.0 {
                (f64::from(v / last).min(1.0) * 65535.0).round() as u16
            } else {
                0
            }
        };
        Self {
            monitor,
            x: part(x, width),
            y: part(y, height),
        }
    }

    /// The physical pixel on the host's virtual desktop.
    pub fn to_pixel(self, monitor: &Monitor) -> (i32, i32) {
        let part = |v: u16, size: u32| {
            let last = u64::from(size.saturating_sub(1));
            ((u64::from(v) * last + 32767) / 65535) as i32
        };
        (
            monitor.x.saturating_add(part(self.x, monitor.width)),
            monitor.y.saturating_add(part(self.y, monitor.height)),
        )
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InputEvent {
    /// `down` again while it is down is a repeat.
    Key {
        key: Key,
        down: bool,
    },
    /// Characters without a key; no control characters.
    Text(String),
    Move(PointerPos),
    Button {
        button: MouseButton,
        down: bool,
        at: PointerPos,
    },
    /// 120 per notch; `dy` up and `dx` right are positive.
    Wheel {
        dx: i16,
        dy: i16,
        at: PointerPos,
    },
    /// The viewer lost the focus: let go of everything.
    ReleaseAll,
}

impl InputEvent {
    /// A wheel event within the limits.
    pub fn wheel(dx: i32, dy: i32, at: PointerPos) -> Self {
        let cap = |v: i32| v.clamp(-i32::from(MAX_WHEEL), i32::from(MAX_WHEEL)) as i16;
        InputEvent::Wheel {
            dx: cap(dx),
            dy: cap(dy),
            at,
        }
    }

    /// Text events for characters without a key, cut to the limit between
    /// characters. Control characters are left out: those are keys.
    pub fn text(text: &str) -> Vec<Self> {
        let mut parts: Vec<String> = Vec::new();
        for c in text.chars().filter(|c| !c.is_control()) {
            match parts.last_mut() {
                Some(part) if part.len() + c.len_utf8() <= MAX_TEXT_INPUT => part.push(c),
                _ => parts.push(c.into()),
            }
        }
        parts.into_iter().map(InputEvent::Text).collect()
    }

    fn pointer(&self) -> Option<PointerPos> {
        match self {
            InputEvent::Move(at) | InputEvent::Button { at, .. } | InputEvent::Wheel { at, .. } => {
                Some(*at)
            }
            _ => None,
        }
    }
}

/// Of several mouse moves in a row only the last one matters.
pub fn merge_moves(events: Vec<InputEvent>) -> Vec<InputEvent> {
    let mut out: Vec<InputEvent> = Vec::with_capacity(events.len());
    for event in events {
        if let (InputEvent::Move(_), Some(last @ InputEvent::Move(_))) = (&event, out.last_mut()) {
            *last = event;
        } else {
            out.push(event);
        }
    }
    out
}

/// Something to let go of, without moving the mouse.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Release {
    Key(Key),
    Button(MouseButton),
}

/// The keys and buttons that are down because of the session.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PressedKeys {
    keys: BTreeSet<Key>,
    buttons: BTreeSet<MouseButton>,
}

impl PressedKeys {
    pub fn is_empty(&self) -> bool {
        self.keys.is_empty() && self.buttons.is_empty()
    }

    /// Notes an event. `false`: it changes nothing and must not be
    /// injected (letting go of a key the session did not press could be
    /// one that the person at the host holds down).
    pub fn note(&mut self, event: &InputEvent) -> bool {
        match event {
            InputEvent::Key { key, down: true } => {
                self.keys.insert(*key);
                true
            }
            InputEvent::Key { key, down: false } => self.keys.remove(key),
            InputEvent::Button {
                button, down: true, ..
            } => self.buttons.insert(*button),
            InputEvent::Button {
                button,
                down: false,
                ..
            } => self.buttons.remove(button),
            _ => true,
        }
    }

    /// Everything to let go of, and forgets it: buttons, then keys, then
    /// modifiers.
    pub fn release_all(&mut self) -> Vec<Release> {
        let keys = std::mem::take(&mut self.keys);
        let (modifiers, plain): (Vec<_>, Vec<_>) = keys.into_iter().partition(|k| k.is_modifier());
        std::mem::take(&mut self.buttons)
            .into_iter()
            .map(Release::Button)
            .chain(plain.into_iter().chain(modifiers).map(Release::Key))
            .collect()
    }
}

/// What the host does with an event.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Verdict {
    Inject,
    Drop,
    /// Let go of these instead.
    Release(Vec<Release>),
}

/// The host's filter: pressed keys, the shown monitor and the event rate.
#[derive(Debug, Clone)]
pub struct InputFilter {
    pressed: PressedKeys,
    bucket: Bucket,
}

impl InputFilter {
    pub fn new(now: u64) -> Self {
        Self {
            pressed: PressedKeys::default(),
            bucket: Bucket::new(INPUT_EVENTS_PER_SEC, INPUT_BURST, now),
        }
    }

    /// `monitor` is the one being shown. Letting go is never refused for
    /// the rate or the monitor, so nothing stays stuck; it is limited by
    /// the presses that were let through.
    pub fn check(&mut self, event: &InputEvent, monitor: Option<u32>, now: u64) -> Verdict {
        let stale = event
            .pointer()
            .is_some_and(|at| Some(at.monitor) != monitor);
        match event {
            InputEvent::ReleaseAll => return Verdict::Release(self.release_all()),
            InputEvent::Key { down: false, .. } => {
                return if self.pressed.note(event) {
                    Verdict::Inject
                } else {
                    Verdict::Drop
                };
            }
            InputEvent::Button {
                button,
                down: false,
                ..
            } => {
                return match (self.pressed.note(event), stale) {
                    (false, _) => Verdict::Drop,
                    (true, false) => Verdict::Inject,
                    (true, true) => Verdict::Release(vec![Release::Button(*button)]),
                };
            }
            _ => {}
        }
        if !stale && self.bucket.take(now) && self.pressed.note(event) {
            Verdict::Inject
        } else {
            Verdict::Drop
        }
    }

    pub fn release_all(&mut self) -> Vec<Release> {
        self.pressed.release_all()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(code: u8) -> Key {
        Key::new(code, KeyPrefix::None).unwrap()
    }

    fn press(code: u8, down: bool) -> InputEvent {
        InputEvent::Key {
            key: key(code),
            down,
        }
    }

    fn at(monitor: u32) -> PointerPos {
        PointerPos {
            monitor,
            x: 1,
            y: 2,
        }
    }

    fn button(down: bool, monitor: u32) -> InputEvent {
        InputEvent::Button {
            button: MouseButton::Left,
            down,
            at: at(monitor),
        }
    }

    #[test]
    fn scancodes_are_checked() {
        assert!(Key::new(0, KeyPrefix::None).is_none());
        assert!(Key::new(0x80, KeyPrefix::E0).is_none());
        assert!(Key::new(0x7F, KeyPrefix::E1).is_some());
        assert!(key(0x1D).is_modifier());
        assert!(!key(0x5B).is_modifier());
        assert!(Key::new(0x5B, KeyPrefix::E0).unwrap().is_modifier());
    }

    #[test]
    fn positions_hit_every_pixel() {
        for (width, height) in [(1920u32, 1080u32), (16384, 1), (3, 2)] {
            let m = Monitor {
                id: 7,
                x: -1920,
                y: 100,
                width,
                height,
                primary: false,
                name: String::new(),
            };
            for px in (0..width).step_by(width as usize / 3) {
                let p = PointerPos::from_view(7, px as f32, 0.0, width as f32, height as f32);
                assert_eq!(p.to_pixel(&m), (px as i32 - 1920, 100), "{px} of {width}");
            }
            let end = PointerPos {
                monitor: 7,
                x: u16::MAX,
                y: u16::MAX,
            };
            assert_eq!(end.to_pixel(&m), (width as i32 - 1921, height as i32 + 99));
        }
    }

    #[test]
    fn positions_outside_go_to_the_edge() {
        let p = PointerPos::from_view(1, -5.0, 9999.0, 800.0, 600.0);
        assert_eq!((p.x, p.y), (0, u16::MAX));
        let odd = PointerPos::from_view(1, f32::NAN, f32::INFINITY, 0.0, f32::NAN);
        assert_eq!((odd.x, odd.y), (0, 0));
        let p = PointerPos::from_view(1, f32::INFINITY, 1.0, 800.0, 1.0);
        assert_eq!((p.x, p.y), (u16::MAX, 0));
    }

    #[test]
    fn wheel_is_capped_and_moves_merge() {
        assert_eq!(
            InputEvent::wheel(-99999, 120, at(1)),
            InputEvent::Wheel {
                dx: -MAX_WHEEL,
                dy: 120,
                at: at(1)
            }
        );
        let events = vec![
            InputEvent::Move(at(1)),
            InputEvent::Move(at(2)),
            button(true, 2),
            InputEvent::Move(at(3)),
            InputEvent::Move(at(4)),
        ];
        assert_eq!(
            merge_moves(events),
            [
                InputEvent::Move(at(2)),
                button(true, 2),
                InputEvent::Move(at(4))
            ]
        );
    }

    #[test]
    fn long_text_is_cut_between_characters() {
        let events = InputEvent::text(&format!("a\r\n{}", "🎮".repeat(100)));
        let texts: Vec<&str> = events
            .iter()
            .map(|e| match e {
                InputEvent::Text(t) => t.as_str(),
                other => panic!("{other:?}"),
            })
            .collect();
        assert_eq!(texts.len(), 2);
        assert!(texts.iter().all(|t| t.len() <= MAX_TEXT_INPUT));
        assert_eq!(texts.concat(), format!("a{}", "🎮".repeat(100)));
        assert!(InputEvent::text("\n").is_empty());
    }

    #[test]
    fn pressed_keys_are_released_once_modifiers_last() {
        let mut p = PressedKeys::default();
        assert!(p.note(&press(0x1D, true))); // Ctrl
        assert!(p.note(&press(0x2E, true))); // C
        assert!(p.note(&press(0x2E, true)), "a repeat goes through");
        assert!(p.note(&button(true, 1)));
        assert!(!p.note(&button(true, 1)), "a button does not repeat");
        assert!(p.note(&press(0x10, true)));
        assert!(p.note(&press(0x10, false)));
        assert!(!p.note(&press(0x10, false)), "already up");
        assert_eq!(
            p.release_all(),
            [
                Release::Button(MouseButton::Left),
                Release::Key(key(0x2E)),
                Release::Key(key(0x1D))
            ]
        );
        assert!(p.is_empty());
        assert!(p.release_all().is_empty());
    }

    #[test]
    fn too_many_events_are_dropped_but_never_a_release() {
        let mut f = InputFilter::new(0);
        assert_eq!(f.check(&press(0x1E, true), None, 0), Verdict::Inject);
        let injected = (0..5000)
            .filter(|_| f.check(&InputEvent::Move(at(1)), Some(1), 0) == Verdict::Inject)
            .count() as u64;
        assert_eq!(injected, INPUT_BURST - 1);
        assert_eq!(f.check(&press(0x1F, true), None, 0), Verdict::Drop);
        // The dropped press is not remembered; the real one is let go.
        assert_eq!(f.check(&press(0x1F, false), None, 0), Verdict::Drop);
        assert_eq!(f.check(&press(0x1E, false), None, 0), Verdict::Inject);
        let later = (0..5000)
            .filter(|_| f.check(&InputEvent::Move(at(1)), Some(1), 1000) == Verdict::Inject)
            .count() as u64;
        assert_eq!(later, INPUT_EVENTS_PER_SEC);
    }

    #[test]
    fn events_for_another_monitor_are_dropped() {
        let mut f = InputFilter::new(0);
        for event in [
            InputEvent::Move(at(1)),
            button(true, 1),
            InputEvent::wheel(0, 120, at(1)),
        ] {
            assert_eq!(f.check(&event, Some(2), 0), Verdict::Drop);
            assert_eq!(f.check(&event, None, 0), Verdict::Drop);
        }
        assert!(f.release_all().is_empty());
        // A button that is down is let go wherever the release points.
        assert_eq!(f.check(&button(true, 2), Some(2), 0), Verdict::Inject);
        assert_eq!(
            f.check(&button(false, 1), Some(2), 0),
            Verdict::Release(vec![Release::Button(MouseButton::Left)])
        );
        assert_eq!(f.check(&button(true, 2), Some(2), 0), Verdict::Inject);
        assert_eq!(
            f.check(&InputEvent::ReleaseAll, Some(2), 0),
            Verdict::Release(vec![Release::Button(MouseButton::Left)])
        );
    }
}
