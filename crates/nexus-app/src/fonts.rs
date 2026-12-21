//! Font loader. The window uses only the five bundled theme fonts in
//! `crates/nexus-app/assets/fonts/` (SIL OFL 1.1, from google/fonts),
//! embedded at build time by `build.rs`; egui's own default fonts are not
//! built in. All five files are variable fonts; each theme face picks its
//! weight on the `wght` axis.
//!
//! Families per theme: egui's `Proportional` (body text) and `Monospace`
//! (egui's own uses; the body face), and two named ones, [`TITLE`] and
//! [`STRONG`] (semibold). Each lists the theme face first and Inter after
//! it, so a glyph the theme face lacks (arrows, "≈") still renders.

use eframe::egui::epaint::text::{
    FontData, FontDefinitions, FontFamily, FontTweak, VariationCoords,
};
use std::sync::Arc;

use crate::theme::{Face, Theme};

include!(concat!(env!("OUT_DIR"), "/embedded_fonts.rs"));

/// Family of titles (brand name, screen headings).
pub const TITLE: &str = "title";
/// Family of semibold text.
pub const STRONG: &str = "strong";

/// The fallback after every theme face: the widest of the bundled fonts.
const FALLBACK: Face = Face {
    file: "Inter-Variable",
    weight: 400.0,
};

pub fn title() -> FontFamily {
    FontFamily::Name(TITLE.into())
}

pub fn strong() -> FontFamily {
    FontFamily::Name(STRONG.into())
}

/// The bytes of a bundled font file (by file stem), if it was there at
/// build time.
#[cfg(test)]
pub fn embedded(stem: &str) -> Option<&'static [u8]> {
    EMBEDDED
        .iter()
        .find(|(name, _)| *name == stem)
        .map(|(_, bytes)| *bytes)
}

/// The font set for `theme`, from the files in `available` (stem, bytes).
/// Returns the definitions and the files that were missing (their text
/// then uses the fallback, or draws boxes if every file is missing).
pub fn definitions(
    theme: &Theme,
    available: &[(&str, &'static [u8])],
) -> (FontDefinitions, Vec<&'static str>) {
    let mut defs = FontDefinitions::empty();
    let mut missing = Vec::new();
    let mut add = |defs: &mut FontDefinitions, face: Face| -> Option<String> {
        match available.iter().find(|(stem, _)| *stem == face.file) {
            Some((_, bytes)) => {
                let name = face_name(face);
                defs.font_data
                    .entry(name.clone())
                    .or_insert_with(|| Arc::new(face_data(bytes, face)));
                Some(name)
            }
            None => {
                missing.push(face.file);
                None
            }
        }
    };
    let fallback = add(&mut defs, FALLBACK);
    let roles = [
        (FontFamily::Proportional, theme.fonts.body),
        (FontFamily::Monospace, theme.fonts.body),
        (strong(), theme.fonts.strong),
        (title(), theme.fonts.title),
    ];
    for (family, face) in roles {
        let mut list: Vec<String> = add(&mut defs, face).into_iter().collect();
        if let Some(fallback) = &fallback {
            if !list.contains(fallback) {
                list.push(fallback.clone());
            }
        }
        defs.families.insert(family, list);
    }
    missing.sort_unstable();
    missing.dedup();
    (defs, missing)
}

/// The font set for `theme` from the bundled files.
pub fn for_theme(theme: &Theme) -> (FontDefinitions, Vec<&'static str>) {
    definitions(theme, EMBEDDED)
}

fn face_name(face: Face) -> String {
    format!("{}@{}", face.file, face.weight)
}

fn face_data(bytes: &'static [u8], face: Face) -> FontData {
    FontData::from_static(bytes).tweak(FontTweak {
        coords: VariationCoords::new([("wght", face.weight)]),
        ..FontTweak::default()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::ThemeId;
    use eframe::egui::epaint::text::{FontId, Fonts, TextOptions};
    use std::collections::BTreeMap;

    #[test]
    fn missing_files_leave_empty_families_without_panicking() {
        let theme = ThemeId::OroArcano.theme();
        let (defs, missing) = definitions(&theme, &[]);
        assert_eq!(missing, ["Cinzel-Variable", "Inter-Variable"]);
        assert!(defs.font_data.is_empty());
        for family in [
            FontFamily::Proportional,
            FontFamily::Monospace,
            title(),
            strong(),
        ] {
            assert_eq!(defs.families[&family], Vec::<String>::new());
        }
        // Only the title file: titles use it, the rest has nothing.
        let cinzel = embedded("Cinzel-Variable").unwrap();
        let (defs, missing) = definitions(&theme, &[("Cinzel-Variable", cinzel)]);
        assert_eq!(missing, ["Inter-Variable"]);
        assert_eq!(defs.families[&title()], ["Cinzel-Variable@700"]);
    }

    #[test]
    fn every_theme_face_is_bundled_with_a_weight_axis() {
        for id in ThemeId::ALL {
            let theme = id.theme();
            let (defs, missing) = for_theme(&theme);
            assert!(missing.is_empty(), "{}: missing {missing:?}", id.id());
            for face in [theme.fonts.title, theme.fonts.body, theme.fonts.strong] {
                let data = &defs.font_data[&face_name(face)];
                let wght = data
                    .variation_axes()
                    .into_iter()
                    .find(|a| a.tag == "wght")
                    .unwrap_or_else(|| panic!("{} has no wght axis", face.file));
                assert!(
                    wght.range.contains(face.weight),
                    "{} weight {} outside {:?}",
                    face.file,
                    face.weight,
                    wght.range
                );
            }
            // The theme face comes first, Inter after it, nothing else.
            let title_list = &defs.families[&title()];
            assert_eq!(
                title_list,
                &[face_name(theme.fonts.title), face_name(FALLBACK)]
            );
            assert_eq!(
                defs.families[&FontFamily::Monospace][0],
                face_name(theme.fonts.body)
            );
            assert!(defs.font_data.len() <= 4);
        }
    }

    #[test]
    fn body_and_strong_share_the_file_but_not_the_weight() {
        let theme = ThemeId::Claro.theme();
        let (defs, _) = for_theme(&theme);
        let body = &defs.font_data[&face_name(theme.fonts.body)];
        let strong = &defs.font_data[&face_name(theme.fonts.strong)];
        assert_eq!(body.bytes().len(), strong.bytes().len());
        assert_ne!(body.tweak, strong.tweak);
        assert!(embedded("InstrumentSans-Variable").is_some());
        assert!(embedded("NoSuchFont").is_none());
    }

    /// Every character the window can show from the i18n files, plus the
    /// ones the code draws itself, has a glyph in every family of every
    /// theme: no missing boxes.
    #[test]
    fn every_window_text_has_glyphs_in_every_theme() {
        let mut text = String::new();
        for json in [
            include_str!("../../../i18n/en.json"),
            include_str!("../../../i18n/es.json"),
        ] {
            let map: BTreeMap<String, String> = serde_json::from_str(json).unwrap();
            for (key, value) in map {
                let window = [
                    "app.",
                    "nav.",
                    "settings.",
                    "theme.",
                    "devices.",
                    "invites.",
                    "tray.",
                    "service.",
                    "join.",
                    "uninstall.",
                    "minecraft.",
                    "files.",
                ];
                if window.iter().any(|p| key.starts_with(p)) {
                    text.push_str(&value);
                }
            }
        }
        // Drawn by the code: line ends, separators, no-break space, and
        // what device names and paths commonly hold.
        text.push_str(
            "…·—–≈→←↑↓“”›\u{a0}ñÑáéíóúüÁÉÍÓÚ¿¡°±×%#@&_\\/:;|<>[]{}()'\"`~^*+=!?$€0123456789",
        );
        text.push_str("abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ");
        let chars: String = {
            let mut c: Vec<char> = text.chars().filter(|c| !c.is_control()).collect();
            c.sort_unstable();
            c.dedup();
            c.into_iter().collect()
        };
        for id in ThemeId::ALL {
            let (defs, _) = for_theme(&id.theme());
            let mut fonts = Fonts::new(TextOptions::default(), defs);
            for family in [
                FontFamily::Proportional,
                FontFamily::Monospace,
                title(),
                strong(),
            ] {
                let font = FontId::new(14.0, family.clone());
                let lacking: String = chars
                    .chars()
                    .filter(|c| !fonts.has_glyph(&font, *c))
                    .collect();
                assert!(
                    lacking.is_empty(),
                    "{} {family:?} lacks {lacking:?}",
                    id.id()
                );
            }
        }
    }
}
