//! Names from another device are untrusted text. Here they become
//! something safe to look at: nothing invisible, nothing that changes the
//! direction of the text, and the end of the name (where the real
//! extension is) always in sight.

use nexus_core::files::{EntryKind, RelPath, MAX_NAME_UNITS};

use crate::i18n::Texts;

/// Between the parts of a path on the screen.
pub const STEP: &str = " › ";

/// Characters that are invisible, reorder the text or draw nothing: with
/// them `factura\u{202e}fdp.exe` could pass for `facturaexe.pdf`.
fn is_deceptive(c: char) -> bool {
    c.is_control()
        || matches!(c,
            '\u{ad}'
            | '\u{34f}'
            | '\u{61c}'
            | '\u{115f}'..='\u{1160}'
            | '\u{17b4}'..='\u{17b5}'
            | '\u{180b}'..='\u{180f}'
            | '\u{200b}'..='\u{200f}'
            | '\u{2028}'..='\u{202e}'
            | '\u{2060}'..='\u{206f}'
            | '\u{2800}'
            | '\u{3164}'
            | '\u{feff}'
            | '\u{ffa0}'
            | '\u{fff0}'..='\u{fffb}'
            | '\u{1d173}'..='\u{1d17a}'
            | '\u{e0000}'..='\u{e0fff}')
}

/// The name as the window shows it: deceptive characters are spelled out
/// (`[U+202E]`), every kind of space is an ordinary one.
pub fn show(name: &str) -> String {
    let mut out = String::with_capacity(name.len());
    for c in name.chars() {
        if is_deceptive(c) {
            out.push_str(&format!("[U+{:04X}]", c as u32));
        } else if c.is_whitespace() {
            out.push(' ');
        } else {
            out.push(c);
        }
    }
    out
}

/// The last characters that must stay in sight: the extension and a bit
/// before it.
fn tail_chars(chars: &[char]) -> usize {
    let after_dot = chars.iter().rev().position(|c| *c == '.');
    match after_dot {
        Some(n) if n <= 12 => n + 4,
        _ => 8,
    }
}

/// Shortens a shown name in the middle until it `fits`, so `….exe` never
/// disappears past the edge.
pub fn elide(shown: &str, fits: impl Fn(&str) -> bool) -> String {
    if fits(shown) {
        return shown.to_string();
    }
    let chars: Vec<char> = shown.chars().collect();
    let tail = tail_chars(&chars).min(chars.len());
    let end: String = chars[chars.len() - tail..].iter().collect();
    let cut = |head: usize| {
        let start: String = chars[..head].iter().collect();
        format!("{}…{end}", start.trim_end())
    };
    let (mut low, mut high) = (0, chars.len() - tail);
    while low < high {
        let mid = (low + high).div_ceil(2);
        if fits(&cut(mid)) {
            low = mid;
        } else {
            high = mid - 1;
        }
    }
    cut(low)
}

/// A shown name for running text (notes, questions): at most `max`
/// characters.
pub fn short(name: &str, max: usize) -> String {
    elide(&show(name), |s| s.chars().count() <= max)
}

/// "Proyectos › Arcadia".
pub fn trail(share: &str, path: &RelPath) -> String {
    let mut out = show(share);
    for part in path.parts() {
        out.push_str(STEP);
        out.push_str(&show(part));
    }
    out
}

/// Which icon a file gets. By the real extension, the text after the last
/// dot of the untouched name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Look {
    Folder,
    Video,
    Text,
    Other,
}

pub fn look(name: &str, kind: EntryKind) -> Look {
    if kind == EntryKind::Dir {
        return Look::Folder;
    }
    let ext = name
        .rsplit_once('.')
        .map(|(_, e)| e.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "mp4" | "mkv" | "avi" | "mov" | "webm" | "m4v" | "wmv" | "mpg" | "mpeg" => Look::Video,
        "txt" | "md" | "log" | "csv" | "json" | "toml" | "ini" | "cfg" | "xml" | "yml" | "yaml"
        | "pdf" | "doc" | "docx" | "odt" | "rtf" => Look::Text,
        _ => Look::Other,
    }
}

fn units(text: &str) -> usize {
    text.encode_utf16().count()
}

/// "foto (restaurado).jpg"; from the second try on "foto (restaurado
/// 2).jpg". A folder and a dot file keep their whole name in front. A name
/// that would be too long is shortened.
pub fn restored(t: &Texts, name: &str, kind: EntryKind, n: u32) -> String {
    let dot = name
        .rfind('.')
        .filter(|at| kind == EntryKind::File && *at > 0 && name.len() - at <= 32);
    let (stem, ext) = name.split_at(dot.unwrap_or(name.len()));
    let with = |stem: &str| {
        let key = if n < 2 {
            "files.trash.restored_name"
        } else {
            "files.trash.restored_name.again"
        };
        let start = t.tf(key, &[("name", stem), ("n", &n.to_string())]);
        format!("{start}{ext}")
    };
    let mut stem = stem;
    while units(&with(stem)) > MAX_NAME_UNITS {
        match stem.char_indices().next_back() {
            Some((at, _)) => stem = &stem[..at],
            None => break,
        }
    }
    with(stem)
}

/// Where a trashed item goes when its old place is taken: next to it,
/// under the restored name. `None` if even that path is not allowed.
pub fn restored_path(t: &Texts, path: &RelPath, kind: EntryKind, n: u32) -> Option<RelPath> {
    let name = restored(t, path.name()?, kind, n);
    path.parent()?.join(&name).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::i18n::Lang;
    use nexus_core::files::validate_name;

    #[test]
    fn nothing_hides_the_real_extension() {
        assert_eq!(show("notas de música.txt"), "notas de música.txt");
        // Right-to-left override: would read "facturaexe.pdf".
        assert_eq!(show("factura\u{202e}fdp.exe"), "factura[U+202E]fdp.exe");
        for c in [
            '\u{200b}',
            '\u{200e}',
            '\u{200f}',
            '\u{202a}',
            '\u{2066}',
            '\u{2069}',
            '\u{61c}',
            '\u{feff}',
            '\u{2028}',
            '\u{ad}',
            '\u{3164}',
            '\u{e0041}',
            '\u{7}',
            '\u{85}',
        ] {
            let shown = show(&format!("a{c}b.txt"));
            assert!(!shown.contains(c), "{:04x}", c as u32);
            assert!(
                shown.starts_with("a[U+") && shown.ends_with("]b.txt"),
                "{shown}"
            );
        }
        // Odd spaces are spaces (macOS puts one in screenshot names).
        assert_eq!(show("a\u{202f}b\u{a0}c\u{3000}d"), "a b c d");
        assert_eq!(show("日本語.txt"), "日本語.txt");
    }

    #[test]
    fn a_long_name_loses_its_middle_not_its_end() {
        let fits = |n: usize| move |s: &str| s.chars().count() <= n;
        assert_eq!(elide("notas.txt", fits(20)), "notas.txt");
        assert_eq!(elide("una-foto-muy-larga.jpg", fits(14)), "una-fo…rga.jpg");
        // Spaces cannot push the extension out of sight.
        let trick = format!("foto.jpg{}.exe", " ".repeat(200));
        assert_eq!(elide(&trick, fits(20)), "foto.jpg…   .exe");
        assert!(short(&trick, 40).ends_with(".exe"));
        // No extension, or one too long to be one: the last characters.
        assert!(elide(&"x".repeat(100), fits(20)).ends_with("xxxxxxxx"));
        // Not even the end fits: it is still what shows.
        assert_eq!(elide("documento.pdf", fits(2)), "…nto.pdf");
        assert_eq!(elide("ñandú-ñandú-ñandú.png", fits(12)), "ñand…ndú.png");
    }

    #[test]
    fn a_trail_reads_like_a_path() {
        let path = RelPath::parse("Arcadia/tex\u{202e}turas").unwrap();
        assert_eq!(
            trail("Proyectos", &path),
            "Proyectos › Arcadia › tex[U+202E]turas"
        );
        assert_eq!(trail("Proyectos", &RelPath::root()), "Proyectos");
    }

    #[test]
    fn icons_follow_the_real_extension() {
        assert_eq!(look("video.MP4", EntryKind::File), Look::Video);
        assert_eq!(look("notas.txt", EntryKind::File), Look::Text);
        assert_eq!(look("notas.txt.exe", EntryKind::File), Look::Other);
        assert_eq!(look("mp4", EntryKind::File), Look::Other);
        assert_eq!(look("peli.mp4", EntryKind::Dir), Look::Folder);
    }

    #[test]
    fn restored_names_keep_the_extension() {
        let (es, en) = (Texts::new(Lang::Es), Texts::new(Lang::En));
        let file = |t: &Texts, name: &str, n| restored(t, name, EntryKind::File, n);
        assert_eq!(file(&es, "boceto.psd", 1), "boceto (restaurado).psd");
        assert_eq!(file(&en, "boceto.psd", 1), "boceto (restored).psd");
        assert_eq!(file(&es, "boceto.psd", 2), "boceto (restaurado 2).psd");
        assert_eq!(file(&en, "sin-extension", 3), "sin-extension (restored 3)");
        assert_eq!(file(&es, ".gitignore", 1), ".gitignore (restaurado)");
        assert_eq!(
            restored(&es, "v1.0", EntryKind::Dir, 1),
            "v1.0 (restaurado)"
        );
        for name in ["ñ".repeat(255), format!("{}.jpg", "😀".repeat(125))] {
            for n in [1, 12] {
                let new = file(&es, &name, n);
                assert!(validate_name(&new).is_ok(), "{new}");
                assert_ne!(new, name);
            }
        }
    }

    #[test]
    fn it_is_restored_next_to_the_old_place() {
        let es = Texts::new(Lang::Es);
        let at = |p: &str, kind, n| {
            restored_path(&es, &RelPath::parse(p).unwrap(), kind, n).map(|p| p.to_string())
        };
        assert_eq!(
            at("Arcadia/a.txt", EntryKind::File, 1).as_deref(),
            Some("Arcadia/a (restaurado).txt")
        );
        assert_eq!(
            at("música", EntryKind::Dir, 2).as_deref(),
            Some("música (restaurado 2)")
        );
        assert_eq!(at("", EntryKind::Dir, 1), None);
    }
}
