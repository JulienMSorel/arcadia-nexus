//! Text clipboard: line endings, the size limit, and not sending back what
//! just arrived.
//!
//! Each side has one [`ClipboardSync`]. It remembers the text both sides
//! have (the last one sent or received). Setting the clipboard to a text
//! that arrived makes Windows report a change; that text is the shared
//! one, so it is not sent.

use super::MAX_CLIPBOARD_BYTES;

/// Why a local text is not sent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Skip {
    /// The clipboard is off on one of the sides.
    Off,
    /// Nothing in it (after cutting it at the first NUL).
    Empty,
    /// The other side already has it, or it came from there.
    Same,
    /// Over [`MAX_CLIPBOARD_BYTES`]. Never cut short: half a text pasted
    /// without notice is worse than none.
    TooLarge,
}

#[derive(Debug, Clone, Default)]
pub struct ClipboardSync {
    on: bool,
    shared: Option<String>,
}

impl ClipboardSync {
    pub fn new(on: bool) -> Self {
        Self { on, shared: None }
    }

    /// Off forgets the shared text.
    pub fn set_on(&mut self, on: bool) {
        self.on = on;
        if !on {
            self.shared = None;
        }
    }

    pub fn is_on(&self) -> bool {
        self.on
    }

    /// The local clipboard changed: the text to send, or why not.
    pub fn local_changed(&mut self, text: &str) -> Result<String, Skip> {
        if !self.on {
            return Err(Skip::Off);
        }
        let text = text.split('\0').next().unwrap_or_default();
        if text.is_empty() {
            return Err(Skip::Empty);
        }
        // CRLF becomes one byte, so no text over twice the limit can fit.
        if text.len() > 2 * MAX_CLIPBOARD_BYTES {
            return Err(Skip::TooLarge);
        }
        let text = to_wire(text);
        if text.len() > MAX_CLIPBOARD_BYTES {
            return Err(Skip::TooLarge);
        }
        if self.shared.as_ref() == Some(&text) {
            return Err(Skip::Same);
        }
        self.shared = Some(text.clone());
        Ok(text)
    }

    /// A text arrived: what to put in the Windows clipboard, or `None`
    /// when the clipboard is off or already has it.
    pub fn received(&mut self, text: &str) -> Option<String> {
        if !self.on {
            return None;
        }
        let text = to_wire(text);
        if self.shared.as_ref() == Some(&text) {
            return None;
        }
        let windows = to_windows(&text);
        self.shared = Some(text);
        Some(windows)
    }
}

/// Every line end (`\r\n`, `\r`, `\n`) as `\n`.
pub fn to_wire(text: &str) -> String {
    text.replace("\r\n", "\n").replace('\r', "\n")
}

/// Every line end as `\r\n`, which Windows programs expect.
pub fn to_windows(text: &str) -> String {
    to_wire(text).replace('\n', "\r\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn line_endings() {
        assert_eq!(to_wire("a\r\nb\rc\nd\r\r\n"), "a\nb\nc\nd\n\n");
        assert_eq!(to_windows("a\nb\r\nc"), "a\r\nb\r\nc");
    }

    #[test]
    fn what_arrives_is_not_sent_back() {
        let mut host = ClipboardSync::new(true);
        let mut viewer = ClipboardSync::new(true);
        let sent = viewer.local_changed("uno\r\ndos").unwrap();
        assert_eq!(sent, "uno\ndos");
        let set = host.received(&sent).unwrap();
        assert_eq!(set, "uno\r\ndos");
        // Windows reports the change on the host, more than once.
        assert_eq!(host.local_changed(&set), Err(Skip::Same));
        assert_eq!(host.local_changed(&set), Err(Skip::Same));
        // The host copies something else, then the first text again.
        let other = host.local_changed("tres").unwrap();
        assert_eq!(viewer.received(&other).as_deref(), Some("tres"));
        assert_eq!(viewer.local_changed("tres"), Err(Skip::Same));
        assert_eq!(host.local_changed("uno\r\ndos").unwrap(), "uno\ndos");
        assert!(viewer.received("uno\ndos").is_some());
        assert!(viewer.received("uno\ndos").is_none(), "already there");
    }

    #[test]
    fn off_empty_and_too_large() {
        let mut c = ClipboardSync::new(false);
        assert_eq!(c.local_changed("x"), Err(Skip::Off));
        assert_eq!(c.received("x"), None);
        c.set_on(true);
        assert_eq!(c.local_changed(""), Err(Skip::Empty));
        assert_eq!(c.local_changed("\0hidden"), Err(Skip::Empty));
        assert_eq!(c.local_changed("a\0b").unwrap(), "a");
        let full = "\r\n".repeat(MAX_CLIPBOARD_BYTES);
        assert_eq!(c.local_changed(&full).unwrap().len(), MAX_CLIPBOARD_BYTES);
        let over = "x".repeat(MAX_CLIPBOARD_BYTES + 1);
        assert_eq!(c.local_changed(&over), Err(Skip::TooLarge));
        assert_eq!(
            c.local_changed(&"x".repeat(2 * MAX_CLIPBOARD_BYTES + 1)),
            Err(Skip::TooLarge)
        );
        c.set_on(false);
        c.set_on(true);
        assert!(c.local_changed(&full).is_ok(), "off forgets the text");
    }
}
