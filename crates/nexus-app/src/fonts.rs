//! Font loader. The theme fonts are bundled in
//! `crates/nexus-app/assets/fonts/` (SIL OFL 1.1, from google/fonts) and
//! embedded at build time by `build.rs`, which includes only the files that
//! exist: if one is missing the build still works and that text falls back
//! to egui's default font (Ubuntu-Light). All five files are variable
//! fonts; each theme face picks its weight on the `wght` axis.
//!
//! Three font families per theme: egui's `Proportional` (body text) and
//! two named ones, [`TITLE`] and [`STRONG`] (semibold). Each lists the
//! theme face first and egui's default fonts after it, so glyphs a theme
//! font lacks still render.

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
/// Returns the definitions and the faces whose file was missing.
pub fn definitions(
    theme: &Theme,
    available: &[(&str, &'static [u8])],
) -> (FontDefinitions, Vec<&'static str>) {
    let mut defs = FontDefinitions::default();
    let fallback = defs
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default();
    let mut missing = Vec::new();
    let roles = [
        (FontFamily::Proportional, theme.fonts.body),
        (strong(), theme.fonts.strong),
        (title(), theme.fonts.title),
    ];
    for (family, face) in roles {
        let mut list = fallback.clone();
        match available.iter().find(|(stem, _)| *stem == face.file) {
            Some((_, bytes)) => {
                let name = face_name(face);
                defs.font_data
                    .entry(name.clone())
                    .or_insert_with(|| Arc::new(face_data(bytes, face)));
                list.insert(0, name);
            }
            None => missing.push(face.file),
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

    #[test]
    fn missing_files_fall_back_to_egui_fonts() {
        let theme = ThemeId::OroArcano.theme();
        let (defs, missing) = definitions(&theme, &[]);
        assert_eq!(missing, ["Cinzel-Variable", "Inter-Variable"]);
        let default = FontDefinitions::default();
        let proportional = &default.families[&FontFamily::Proportional];
        assert_eq!(&defs.families[&FontFamily::Proportional], proportional);
        assert_eq!(&defs.families[&title()], proportional);
        assert_eq!(&defs.families[&strong()], proportional);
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
            // The theme face comes first, egui's fonts after it.
            let title_list = &defs.families[&title()];
            assert_eq!(title_list[0], face_name(theme.fonts.title));
            assert!(title_list.len() > 1);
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
}
