//! The only keys the probe can press, and mouse positions (pure).
//! There is deliberately no Enter, no Windows key and no text typing.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    /// Harmless character for the probe's own window and the lock screen.
    One,
    Backspace,
    /// Declines a UAC prompt; on the lock screen it only goes back.
    Escape,
    /// Lifts the lock screen's cover when a click did not.
    Space,
}

impl Key {
    /// The Windows virtual-key code.
    pub fn code(self) -> u16 {
        match self {
            Key::One => 0x31,
            Key::Backspace => 0x08,
            Key::Escape => 0x1B,
            Key::Space => 0x20,
        }
    }
}

/// How many characters the probe types on the lock screen. With the space
/// that may lift the cover it stays below 4, the shortest PIN Windows
/// allows: a PIN field submits by itself when it is full, and a wrong PIN
/// would count as an attempt.
pub const LOCK_SCREEN_CHARACTERS: usize = 2;

/// Turns a pixel into the 0-65535 scale `SendInput` uses for the whole
/// virtual screen, which starts at `origin` and is `size` pixels long.
/// Rounds to the middle of the pixel, so Windows gets the same one back.
pub fn absolute(pixel: i32, origin: i32, size: i32) -> i32 {
    let size = i64::from(size.max(1));
    let at = (i64::from(pixel) - i64::from(origin)).clamp(0, size - 1);
    ((at * 65536 + 32768) / size) as i32
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enter_and_windows_key_cannot_be_pressed() {
        for key in [Key::One, Key::Backspace, Key::Escape, Key::Space] {
            assert!(![0x0D, 0x5B, 0x5C].contains(&key.code()));
        }
    }

    #[test]
    fn never_a_whole_pin() {
        const { assert!(LOCK_SCREEN_CHARACTERS + 1 < 4) }
    }

    #[test]
    fn absolute_positions_come_back_to_the_same_pixel() {
        for (origin, size) in [(0, 1920), (0, 2560), (-1920, 5760), (0, 7680)] {
            for pixel in [origin, origin + 1, origin + size / 3, origin + size - 1] {
                let there = absolute(pixel, origin, size);
                assert!((0..=65535).contains(&there));
                let back = (i64::from(there) * i64::from(size) / 65536) as i32 + origin;
                assert_eq!(back, pixel, "{size} px from {origin}");
            }
        }
        // Outside the screen: the nearest edge.
        assert_eq!(absolute(-50, 0, 100), absolute(0, 0, 100));
        assert_eq!(absolute(500, 0, 100), absolute(99, 0, 100));
    }
}
