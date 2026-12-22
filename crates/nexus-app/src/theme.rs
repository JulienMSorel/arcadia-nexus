//! The three window themes (HANDOFF section 2, mockups `Main.dc.html`,
//! `Grafito.dc.html`, `Claro.dc.html`): colour tokens, corner radius, type
//! sizes and the font files each one wants. Pure data plus the WCAG
//! contrast check every text/background pair must pass (4.5:1).
//!
//! Colours come straight from the mockups, with one exception: in Claro
//! the vermilion `#e23d12` reaches only 4.28:1 under white text and less
//! as text on the light greys, so Claro keeps `#e23d12` for decoration
//! (selected border, nav bar, icon) and uses a slightly darker vermilion
//! for the primary button (`#d6390f`, 4.72:1) and for text in the accent
//! colour (`#c4340d`).

/// An sRGB colour, `0xRRGGBB`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgb(pub u32);

impl Rgb {
    pub fn r(self) -> u8 {
        (self.0 >> 16) as u8
    }
    pub fn g(self) -> u8 {
        (self.0 >> 8) as u8
    }
    pub fn b(self) -> u8 {
        self.0 as u8
    }

    /// `#rrggbb`.
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn hex(self) -> String {
        format!("#{:06x}", self.0 & 0xff_ffff)
    }

    /// WCAG 2 relative luminance (0 = black, 1 = white).
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn luminance(self) -> f64 {
        fn channel(c: u8) -> f64 {
            let c = f64::from(c) / 255.0;
            if c <= 0.04045 {
                c / 12.92
            } else {
                ((c + 0.055) / 1.055).powf(2.4)
            }
        }
        0.2126 * channel(self.r()) + 0.7152 * channel(self.g()) + 0.0722 * channel(self.b())
    }

    /// This colour laid over `under` with `alpha` (0..=1), as the mockups'
    /// `rgba(...)` tints are.
    pub fn over(self, under: Rgb, alpha: f64) -> Rgb {
        let mix = |a: u8, b: u8| -> u32 {
            (f64::from(a) * alpha + f64::from(b) * (1.0 - alpha)).round() as u32
        };
        Rgb(mix(self.r(), under.r()) << 16
            | mix(self.g(), under.g()) << 8
            | mix(self.b(), under.b()))
    }
}

/// WCAG 2 contrast ratio between two colours (1 to 21).
#[cfg_attr(not(test), allow(dead_code))]
pub fn contrast(a: Rgb, b: Rgb) -> f64 {
    let (la, lb) = (a.luminance(), b.luminance());
    let (hi, lo) = if la >= lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

/// The least contrast any text may have (WCAG AA, normal text).
#[cfg_attr(not(test), allow(dead_code))]
pub const MIN_TEXT_CONTRAST: f64 = 4.5;

/// Which theme. The id is what `config.toml` stores (`theme = "..."`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThemeId {
    OroArcano,
    Grafito,
    Claro,
}

impl ThemeId {
    pub const ALL: [ThemeId; 3] = [ThemeId::OroArcano, ThemeId::Grafito, ThemeId::Claro];

    /// The `config.toml` value.
    pub fn id(self) -> &'static str {
        match self {
            ThemeId::OroArcano => "oro_arcano",
            ThemeId::Grafito => "grafito",
            ThemeId::Claro => "claro",
        }
    }

    /// The theme named in the config; unknown or empty values (a newer
    /// app's theme, a typo) give the default, Oro arcano.
    pub fn from_config(value: &str) -> ThemeId {
        ThemeId::ALL
            .into_iter()
            .find(|t| t.id() == value.trim())
            .unwrap_or(ThemeId::OroArcano)
    }

    /// i18n key of the theme's name (`theme.*`).
    pub fn name_key(self) -> &'static str {
        match self {
            ThemeId::OroArcano => "theme.arcane",
            ThemeId::Grafito => "theme.graphite",
            ThemeId::Claro => "theme.light",
        }
    }

    /// i18n key of the theme's one-line description.
    pub fn description_key(self) -> &'static str {
        match self {
            ThemeId::OroArcano => "theme.arcane.description",
            ThemeId::Grafito => "theme.graphite.description",
            ThemeId::Claro => "theme.light.description",
        }
    }

    pub fn theme(self) -> Theme {
        match self {
            ThemeId::OroArcano => ORO_ARCANO,
            ThemeId::Grafito => GRAFITO,
            ThemeId::Claro => CLARO,
        }
    }
}

/// One face of a (variable) font file in `crates/nexus-app/assets/fonts/`
/// (see [`crate::fonts`]): the file stem and the `wght` axis value.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Face {
    pub file: &'static str,
    pub weight: f32,
}

/// The faces a theme wants, all bundled (see `fonts`); Inter backs up
/// glyphs a face lacks.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ThemeFonts {
    /// Titles: the brand name in the nav and the screen headings.
    pub title: Face,
    /// Body text.
    pub body: Face,
    /// Semibold body text (names, buttons, active nav item).
    pub strong: Face,
}

const fn face(file: &'static str, weight: f32) -> Face {
    Face { file, weight }
}

/// Every colour and size the window uses for one theme.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Theme {
    pub id: ThemeId,
    pub dark: bool,
    /// Window background (list and detail columns).
    pub bg: Rgb,
    /// Title bar.
    pub title_bar: Rgb,
    /// Left navigation column.
    pub nav: Rgb,
    /// Cards, device rows, the status band.
    pub surface: Rgb,
    /// Active nav item and selected device row.
    pub selected: Rgb,
    /// Icon tiles, secondary buttons, hovered items.
    pub raised: Rgb,
    /// Lines and borders.
    pub border: Rgb,
    pub text: Rgb,
    pub text_muted: Rgb,
    /// Decorative accent: selected border, nav bar, icons.
    pub accent: Rgb,
    /// Text in the accent colour (brand name in the nav, links).
    pub accent_text: Rgb,
    /// Primary button fill and its text.
    pub button: Rgb,
    pub on_button: Rgb,
    /// Online dot and "Direct" text.
    pub ok: Rgb,
    /// Online dot of a guest.
    pub guest: Rgb,
    /// Offline dot.
    pub offline: Rgb,
    /// Problem dot (coordinator not answering).
    pub warn: Rgb,
    /// Text of the "Revoke" and "Remove" buttons (Invites), and their
    /// border.
    pub danger: Rgb,
    pub danger_border: Rgb,
    /// Opacity of the accent tint behind the detail icon.
    pub tint_alpha: f64,
    /// Corner radius of cards, rows, buttons (px).
    pub radius: u8,
    /// Brand name in the nav: size (px) and letter spacing (em).
    pub brand_size: f32,
    pub title_spacing_em: f32,
    pub fonts: ThemeFonts,
}

/// Type sizes shared by every theme (px), from the mockups.
pub mod size {
    pub const TITLE_BAR: f32 = 13.0;
    pub const H1: f32 = 26.0;
    pub const H2: f32 = 22.0;
    pub const BODY: f32 = 14.0;
    pub const DETAIL: f32 = 13.5;
    pub const SMALL: f32 = 12.5;
    pub const CARD_TITLE: f32 = 13.0;
    pub const STATUS: f32 = 15.0;
}

/// Layout sizes shared by every theme (px), from the mockups.
pub mod layout {
    pub const WINDOW_W: f32 = 1200.0;
    pub const WINDOW_H: f32 = 780.0;
    /// A guest's simple view (mockup `Invitado.dc.html`).
    pub const GUEST_W: f32 = 900.0;
    pub const GUEST_H: f32 = 620.0;
    pub const TITLE_BAR_H: f32 = 36.0;
    pub const NAV_W: f32 = 220.0;
    pub const LIST_W: f32 = 390.0;
    pub const ROW_ICON: f32 = 36.0;
    pub const DETAIL_ICON: f32 = 52.0;
    pub const DOT: f32 = 9.0;
    pub const BUTTON_H: f32 = 40.0;
}

pub const ORO_ARCANO: Theme = Theme {
    id: ThemeId::OroArcano,
    dark: true,
    bg: Rgb(0x17131f),
    title_bar: Rgb(0x100d16),
    nav: Rgb(0x130f1b),
    surface: Rgb(0x211a2c),
    selected: Rgb(0x2a2237),
    raised: Rgb(0x2a2237),
    border: Rgb(0x352b44),
    text: Rgb(0xece9f2),
    text_muted: Rgb(0xa9a2b6),
    accent: Rgb(0xe2b33c),
    accent_text: Rgb(0xe2b33c),
    button: Rgb(0xe2b33c),
    on_button: Rgb(0x1a1408),
    ok: Rgb(0x5fd08f),
    guest: Rgb(0xc49bf0),
    offline: Rgb(0x6c6478),
    warn: Rgb(0xe8845c),
    danger: Rgb(0xf0a39a),
    danger_border: Rgb(0x4a3340),
    tint_alpha: 0.14,
    radius: 8,
    brand_size: 15.0,
    title_spacing_em: 0.06,
    fonts: ThemeFonts {
        title: face("Cinzel-Variable", 700.0),
        body: face("Inter-Variable", 400.0),
        strong: face("Inter-Variable", 600.0),
    },
};

pub const GRAFITO: Theme = Theme {
    id: ThemeId::Grafito,
    dark: true,
    bg: Rgb(0x121518),
    title_bar: Rgb(0x0c0e10),
    nav: Rgb(0x0f1214),
    surface: Rgb(0x1a1f24),
    selected: Rgb(0x1f2a34),
    raised: Rgb(0x222930),
    border: Rgb(0x2c343c),
    text: Rgb(0xe8edf1),
    text_muted: Rgb(0x9aa6b1),
    accent: Rgb(0x5aa9e6),
    accent_text: Rgb(0x5aa9e6),
    button: Rgb(0x5aa9e6),
    on_button: Rgb(0x06121c),
    ok: Rgb(0x4cc38a),
    guest: Rgb(0xb08cf0),
    offline: Rgb(0x5d6873),
    warn: Rgb(0xe0875a),
    danger: Rgb(0xf0998c),
    danger_border: Rgb(0x4a3234),
    tint_alpha: 0.14,
    radius: 6,
    brand_size: 16.0,
    title_spacing_em: 0.0,
    fonts: ThemeFonts {
        title: face("SpaceGrotesk-Variable", 700.0),
        body: face("Inter-Variable", 400.0),
        strong: face("Inter-Variable", 600.0),
    },
};

pub const CLARO: Theme = Theme {
    id: ThemeId::Claro,
    dark: false,
    bg: Rgb(0xffffff),
    title_bar: Rgb(0xf3f1ef),
    nav: Rgb(0xf7f5f3),
    surface: Rgb(0xffffff),
    selected: Rgb(0xfbe9e3),
    raised: Rgb(0xf3f1ef),
    border: Rgb(0xe2ddd8),
    text: Rgb(0x141110),
    text_muted: Rgb(0x5e5853),
    accent: Rgb(0xe23d12),
    accent_text: Rgb(0xc4340d),
    button: Rgb(0xd6390f),
    on_button: Rgb(0xffffff),
    ok: Rgb(0x1d7d46),
    guest: Rgb(0x6a3fc0),
    offline: Rgb(0x8a837d),
    warn: Rgb(0xb4561c),
    danger: Rgb(0xb42318),
    danger_border: Rgb(0xefc4bd),
    tint_alpha: 0.08,
    radius: 4,
    brand_size: 20.0,
    title_spacing_em: 0.0,
    fonts: ThemeFonts {
        title: face("SofiaSansCondensed-Variable", 700.0),
        body: face("InstrumentSans-Variable", 400.0),
        strong: face("InstrumentSans-Variable", 600.0),
    },
};

impl Theme {
    /// The accent tint behind the detail panel's icon.
    pub fn tint(&self) -> Rgb {
        self.accent.over(self.bg, self.tint_alpha)
    }

    /// The fill of a chosen port chip (Invites): the accent tint over a
    /// card, as the mockup's `rgba(226,179,60,.14)`.
    pub fn chip_on(&self) -> Rgb {
        self.accent.over(self.surface, self.tint_alpha)
    }

    /// The background of the guest's "only this port" note: the guest
    /// colour at 8 % over the window, as the mockup's
    /// `rgba(196,155,240,.08)`.
    pub fn note_bg(&self) -> Rgb {
        self.guest.over(self.bg, 0.08)
    }

    /// The fill of the button that says yes to deleting: the danger
    /// colour over the dialog, as the mockup's `#4a3340`.
    pub fn danger_fill(&self) -> Rgb {
        self.danger.over(self.surface, 0.22)
    }

    /// Every text colour on every background the window draws it on
    /// (`what`, text, background). The UI uses no other combination; the
    /// unit test checks each one reaches [`MIN_TEXT_CONTRAST`].
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn text_pairs(&self) -> Vec<(&'static str, Rgb, Rgb)> {
        vec![
            ("title bar text", self.text, self.title_bar),
            ("title bar buttons", self.text_muted, self.title_bar),
            ("brand name in nav", self.accent_text, self.nav),
            ("nav item", self.text_muted, self.nav),
            ("nav item hovered", self.text, self.raised),
            ("nav item active", self.text, self.selected),
            ("status band title", self.text, self.surface),
            ("status band lines", self.text_muted, self.surface),
            ("screen title", self.text, self.bg),
            ("group heading and subtitles", self.text_muted, self.bg),
            ("device name", self.text, self.surface),
            ("device subtitle", self.text_muted, self.surface),
            ("selected device name", self.text, self.selected),
            ("selected device subtitle", self.text_muted, self.selected),
            ("hovered device subtitle", self.text_muted, self.raised),
            ("primary button", self.on_button, self.button),
            ("secondary button", self.text, self.raised),
            ("card value", self.text, self.surface),
            ("card label", self.text_muted, self.surface),
            ("direct path", self.ok, self.surface),
            ("link", self.accent_text, self.surface),
            ("link on background", self.accent_text, self.bg),
            ("tooltip", self.text, self.surface),
            // The "Join a network" window (P2-05).
            ("valid invite code line", self.ok, self.bg),
            ("text in a field", self.text, self.title_bar),
            ("field label and hint", self.text_muted, self.bg),
            ("revoke and remove buttons", self.danger, self.surface),
            (
                "revoke and remove buttons hovered",
                self.danger,
                self.raised,
            ),
            (
                "revoke button on the new invite",
                self.danger,
                self.selected,
            ),
            ("chosen port chip", self.text, self.chip_on()),
            ("port chip not chosen", self.text_muted, self.raised),
            (
                "time left of the new invite",
                self.accent_text,
                self.selected,
            ),
            ("invite code", self.text, self.title_bar),
            ("port error", self.warn, self.surface),
            ("option card text", self.text_muted, self.selected),
            // The Minecraft screens (P2-06).
            ("server online line", self.ok, self.surface),
            ("message of the day", self.text_muted, self.title_bar),
            ("server address", self.text, self.title_bar),
            ("player chip", self.text, self.raised),
            ("leave the network link", self.danger, self.bg),
            ("guest header", self.text_muted, self.bg),
            ("guest header name", self.text, self.bg),
            ("guest note", self.text_muted, self.note_bg()),
            ("guest note highlight", self.text, self.note_bg()),
            ("remove access button", self.danger, self.surface),
            // The Files screen (P3-03).
            ("tab not active", self.text_muted, self.title_bar),
            ("tab active", self.text, self.raised),
            ("tab active (Claro)", self.text, self.surface),
            ("field hint", self.text_muted, self.title_bar),
            ("read and write badge", self.accent_text, self.surface),
            ("recommended", self.accent_text, self.selected),
            ("recommended, hovered card", self.accent_text, self.raised),
            ("stop sharing button", self.danger, self.raised),
            ("button that is off", self.text_muted, self.raised),
            // The explorer (P3-04).
            ("mode of the open folder", self.accent_text, self.tint()),
            ("yes to deleting", self.text, self.danger_fill()),
            ("transfer name", self.text, self.nav),
            ("transfer details", self.text_muted, self.nav),
            ("clear finished link", self.accent_text, self.nav),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contrast_matches_known_values() {
        assert!((contrast(Rgb(0x000000), Rgb(0xffffff)) - 21.0).abs() < 1e-9);
        assert!((contrast(Rgb(0x777777), Rgb(0x777777)) - 1.0).abs() < 1e-9);
        // Known WCAG values: #767676 on white is 4.54:1.
        let grey = contrast(Rgb(0x767676), Rgb(0xffffff));
        assert!((grey - 4.54).abs() < 0.01, "{grey}");
        // Order does not matter.
        assert_eq!(
            contrast(Rgb(0xe23d12), Rgb(0xffffff)),
            contrast(Rgb(0xffffff), Rgb(0xe23d12))
        );
        // The reason Claro's button is darker than the mockup's vermilion.
        assert!(contrast(Rgb(0xffffff), Rgb(0xe23d12)) < MIN_TEXT_CONTRAST);
    }

    #[test]
    fn every_text_pair_of_every_theme_reaches_4_5_to_1() {
        let mut failures = Vec::new();
        for id in ThemeId::ALL {
            let theme = id.theme();
            assert_eq!(theme.id, id);
            for (what, text, bg) in theme.text_pairs() {
                let ratio = contrast(text, bg);
                if ratio < MIN_TEXT_CONTRAST {
                    failures.push(format!(
                        "{}: {what} {} on {} is {ratio:.2}:1",
                        id.id(),
                        text.hex(),
                        bg.hex()
                    ));
                }
            }
        }
        assert!(failures.is_empty(), "{failures:#?}");
    }

    #[test]
    fn themes_keep_the_mockup_colours() {
        assert_eq!(ORO_ARCANO.bg.hex(), "#17131f");
        assert_eq!(ORO_ARCANO.accent.hex(), "#e2b33c");
        assert_eq!(GRAFITO.bg.hex(), "#121518");
        assert_eq!(GRAFITO.accent.hex(), "#5aa9e6");
        assert_eq!(CLARO.bg.hex(), "#ffffff");
        assert_eq!(CLARO.accent.hex(), "#e23d12");
        // Invites: the mockup's "Revocar"/"Quitar" colours.
        assert_eq!(ORO_ARCANO.danger.hex(), "#f0a39a");
        assert_eq!(ORO_ARCANO.danger_border.hex(), "#4a3340");
        assert_eq!(ORO_ARCANO.chip_on(), Rgb(0x3c2f2e));
        assert_eq!([ORO_ARCANO.radius, GRAFITO.radius, CLARO.radius], [8, 6, 4]);
        assert_eq!(
            [ORO_ARCANO.dark, GRAFITO.dark, CLARO.dark],
            [true, true, false]
        );
        // rgba(226,179,60,.14) over #17131f.
        assert_eq!(ORO_ARCANO.tint(), Rgb(0x332923));
        // The guest note: rgba(196,155,240,.08) over #17131f.
        assert_eq!(ORO_ARCANO.note_bg(), Rgb(0x251e30));
    }

    #[test]
    fn theme_ids_round_trip_through_the_config() {
        for id in ThemeId::ALL {
            assert_eq!(ThemeId::from_config(id.id()), id);
            assert!(nexus_core::config::THEMES.contains(&id.id()));
        }
        assert_eq!(
            ThemeId::from_config(nexus_core::config::DEFAULT_THEME),
            ThemeId::OroArcano
        );
        assert_eq!(ThemeId::from_config(" claro "), ThemeId::Claro);
        assert_eq!(ThemeId::from_config("aurora"), ThemeId::OroArcano);
        assert_eq!(ThemeId::from_config(""), ThemeId::OroArcano);
    }

    #[test]
    fn fonts_are_named_per_theme() {
        assert_eq!(ORO_ARCANO.fonts.title, face("Cinzel-Variable", 700.0));
        assert_eq!(GRAFITO.fonts.title, face("SpaceGrotesk-Variable", 700.0));
        assert_eq!(
            CLARO.fonts.title,
            face("SofiaSansCondensed-Variable", 700.0)
        );
        assert_eq!(CLARO.fonts.body, face("InstrumentSans-Variable", 400.0));
        assert_eq!(GRAFITO.fonts.strong, face("Inter-Variable", 600.0));
    }
}
