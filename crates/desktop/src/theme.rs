//! Light/dark colour tokens, picked from the window's system appearance.

use gpui::{Font, FontFallbacks, Hsla, Rgba, WindowAppearance, font, rgb, rgba};

#[derive(Clone, Copy)]
pub struct Theme {
    pub bg: Hsla,
    pub surface: Hsla,
    pub border: Hsla,
    pub text: Hsla,
    pub muted: Hsla,
    pub faint: Hsla,
    pub row_selected: Hsla,
    pub row_hover: Hsla,
    /// The brand blue as text, borders and marks.
    pub accent: Hsla,
    /// The brand blue as a fill behind white text, and that fill under the
    /// pointer and pressed.
    pub accent_fill: Hsla,
    pub accent_fill_hover: Hsla,
    pub accent_fill_active: Hsla,
    pub tracking: Hsla,
    pub tracking_bg: Hsla,
    pub kbd_bg: Hsla,
    pub selection: Hsla,
    pub danger: Hsla,
}

/// The system UI font. Key hints use symbols the system font lacks (↵ ⇥ ⌫ …);
/// gpui's fallback does not always find them, so name a font that has them.
#[cfg(not(target_family = "wasm"))]
pub fn ui_font() -> Font {
    Font {
        fallbacks: Some(FontFallbacks::from_fonts(vec![
            "Lucida Grande".into(),
            "Apple Symbols".into(),
        ])),
        ..font(".SystemUIFont")
    }
}

/// Browsers expose no system fonts, so the web build bundles its own
/// (see [`load_web_fonts`]): Inter for text, DejaVu Sans for key symbols.
#[cfg(target_family = "wasm")]
pub fn ui_font() -> Font {
    Font { fallbacks: Some(FontFallbacks::from_fonts(vec!["DejaVu Sans".into()])), ..font("Inter") }
}

/// Registers the fonts [`ui_font`] names on the web (subsets of Inter and
/// DejaVu Sans in `assets/fonts`, with their licenses).
#[cfg(target_family = "wasm")]
pub fn load_web_fonts(cx: &mut gpui::App) {
    use std::borrow::Cow;
    macro_rules! font_file {
        ($name:literal) => {
            Cow::Borrowed(
                include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/../../assets/fonts/", $name))
                    .as_slice(),
            )
        };
    }
    let fonts = vec![
        font_file!("Inter-Regular.ttf"),
        font_file!("Inter-Medium.ttf"),
        font_file!("Inter-SemiBold.ttf"),
        font_file!("DejaVuSans-Symbols.ttf"),
    ];
    if let Err(e) = cx.text_system().add_fonts(fonts) {
        log::error!("quarter: bundled fonts failed to load: {e}");
    }
}

fn c(color: Rgba) -> Hsla {
    color.into()
}

impl Theme {
    pub fn for_appearance(appearance: WindowAppearance) -> Self {
        match appearance {
            WindowAppearance::Dark | WindowAppearance::VibrantDark => Self::dark(),
            WindowAppearance::Light | WindowAppearance::VibrantLight => Self::light(),
        }
    }

    /// The palette's tokens. What is behind its window shows through its fills
    /// ([`GLASS`]), so text on them is stronger, and chips are opaque to give
    /// their text a background of its own.
    pub fn for_glass(appearance: WindowAppearance) -> Self {
        let t = Self::for_appearance(appearance);
        let chips = Self {
            // On top of the selected row's tint, so chips show on it too.
            kbd_bg: t.bg.blend(t.row_selected).blend(t.kbd_bg),
            tracking_bg: t.bg.blend(t.tracking_bg),
            ..t
        };
        if t.is_dark() {
            Self {
                muted: c(rgb(0xbababf)),
                faint: c(rgb(0xadadb4)),
                accent: c(rgb(0x96c5ff)),
                ..chips
            }
        } else {
            Self {
                muted: c(rgb(0x505058)),
                faint: c(rgb(0x5f5f66)),
                accent: c(rgb(0x004fc4)),
                ..chips
            }
        }
    }

    fn is_dark(&self) -> bool {
        self.bg.l < 0.5
    }

    fn dark() -> Self {
        Self {
            bg: c(rgb(0x1c1c1f)),
            surface: c(rgb(0x232327)),
            border: c(rgba(0xffffff14)),
            text: c(rgb(0xececf0)),
            muted: c(rgb(0xb0b0b8)),
            faint: c(rgb(0x96969e)),
            row_selected: c(rgba(0xffffff14)),
            row_hover: c(rgba(0xffffff0a)),
            accent: c(rgb(0x4c9bff)),
            accent_fill: c(rgb(0x2470e8)),
            accent_fill_hover: c(rgb(0x1f66d6)),
            accent_fill_active: c(rgb(0x1a5cc4)),
            tracking: c(rgb(0x3ccf6e)),
            tracking_bg: c(rgba(0x3ccf6e1f)),
            kbd_bg: c(rgba(0xffffff12)),
            selection: c(rgba(0x4c9bff55)),
            danger: c(rgb(0xff6b6b)),
        }
    }

    fn light() -> Self {
        Self {
            bg: c(rgb(0xffffff)),
            surface: c(rgb(0xf6f6f7)),
            border: c(rgba(0x0000001a)),
            text: c(rgb(0x1d1d1f)),
            muted: c(rgb(0x5a5a62)),
            faint: c(rgb(0x6d6d75)),
            row_selected: c(rgba(0x0000000d)),
            row_hover: c(rgba(0x00000008)),
            accent: c(rgb(0x0061ee)),
            accent_fill: c(rgb(0x0061ee)),
            accent_fill_hover: c(rgb(0x0057d6)),
            accent_fill_active: c(rgb(0x004dbd)),
            tracking: c(rgb(0x117a37)),
            tracking_bg: c(rgba(0x18a34a1a)),
            kbd_bg: c(rgba(0x0000000d)),
            selection: c(rgba(0x0a6cff40)),
            danger: c(rgb(0xbd2419)),
        }
    }

    /// A stable, muted per-client tint for row badges: text and background.
    pub fn badge(&self, key: &str) -> (Hsla, Hsla) {
        let hash = key.bytes().fold(2166136261u32, |h, b| (h ^ b as u32).wrapping_mul(16777619));
        self.badge_hue((hash % 360) as f32 / 360.0)
    }

    fn badge_hue(&self, hue: f32) -> (Hsla, Hsla) {
        let dark = self.is_dark();
        // Opaque, so that neither the row nor the glass behind it matters.
        let bg = self.bg.blend(gpui::hsla(hue, 0.5, 0.5, if dark { 0.18 } else { 0.14 }));
        // Hues differ a lot in brightness at the same lightness (yellow and
        // green against blue), so each moves until it is legible.
        let mut fg = gpui::hsla(hue, 0.55, if dark { 0.72 } else { 0.38 }, 1.0);
        while contrast(fg, bg) < TEXT_CONTRAST && (0.0..1.0).contains(&fg.l) {
            fg.l += if dark { 0.01 } else { -0.01 };
        }
        (fg, bg)
    }
}

/// How opaque the palette's fills are over the blurred desktop. Its text stays
/// legible at this value over any wallpaper; a test checks it.
pub const GLASS: f32 = 0.88;

/// WCAG AA for text of the sizes used here.
const TEXT_CONTRAST: f32 = 4.5;

/// The WCAG contrast ratio of two opaque colours, 1 to 21.
pub(crate) fn contrast(a: Hsla, b: Hsla) -> f32 {
    let luminance = |color: Hsla| {
        let color = Rgba::from(color);
        let linear = |v: f32| {
            if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
        };
        0.2126 * linear(color.r) + 0.7152 * linear(color.g) + 0.0722 * linear(color.b)
    };
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// Single-line text that ends in "…" when it does not fit.
///
/// Use instead of gpui's `.truncate()`: in gpui 0.2.2 a `nowrap` text layout
/// is cached from the unconstrained measurement, so the ellipsis is never
/// applied and the text is just clipped. A one-line clamp re-measures at the
/// real width. The element still needs a constrained width (fixed, or
/// `flex_1().min_w_0()`).
pub trait Ellipsize: gpui::Styled + Sized {
    fn ellipsize(self) -> Self {
        self.overflow_hidden().text_ellipsis().line_clamp(1)
    }
}

impl<T: gpui::Styled> Ellipsize for T {}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use gpui::{black, white};

    /// The least contrast of marks and fills that carry no text.
    const MARK_CONTRAST: f32 = 3.0;

    fn themes() -> [(&'static str, Theme); 2] {
        [("light", Theme::light()), ("dark", Theme::dark())]
    }

    fn check(what: &str, fg: Hsla, bg: Hsla, least: f32) {
        let ratio = contrast(fg, bg);
        assert!(ratio >= least, "{what}: {ratio:.2}:1 is under {least}:1");
    }

    pub(crate) fn check_text(what: &str, fg: Hsla, bg: Hsla) {
        check(what, fg, bg, TEXT_CONTRAST);
    }

    #[test]
    fn contrast_matches_wcag() {
        assert!((contrast(white(), black()) - 21.0).abs() < 0.01);
        assert!((contrast(c(rgb(0x767676)), white()) - 4.54).abs() < 0.01);
        assert!((contrast(white(), c(rgb(0x4c9bff))) - 2.82).abs() < 0.01);
    }

    #[test]
    fn text_is_legible_on_every_window_background() {
        for (mode, t) in themes() {
            for (base_name, base) in [("bg", t.bg), ("surface", t.surface)] {
                let backgrounds = [
                    ("plain", base),
                    ("row_hover", base.blend(t.row_hover)),
                    ("row_selected", base.blend(t.row_selected)),
                    ("tracking_bg", base.blend(t.tracking_bg)),
                ];
                for (bg_name, bg) in backgrounds {
                    for (name, fg) in [
                        ("text", t.text),
                        ("muted", t.muted),
                        ("faint", t.faint),
                        ("accent", t.accent),
                        ("tracking", t.tracking),
                        ("danger", t.danger),
                    ] {
                        // Rows, and so their tints, are only ever on `bg`.
                        if base_name == "surface" && bg_name != "plain" {
                            continue;
                        }
                        let what = format!("{mode} {name} on {base_name} {bg_name}");
                        check_text(&what, fg, bg);
                    }
                }
                let key = base.blend(t.kbd_bg);
                check_text(&format!("{mode} key on {base_name}"), t.muted, key);
            }
        }
    }

    #[test]
    fn muted_and_faint_stay_apart() {
        for (mode, t) in themes() {
            let (muted, faint) = (contrast(t.muted, t.bg), contrast(t.faint, t.bg));
            assert!(muted > faint * 1.25, "{mode}: muted {muted:.2}, faint {faint:.2}");
        }
    }

    #[test]
    fn white_is_legible_on_the_accent_fill() {
        for (mode, t) in themes() {
            for (state, fill) in [
                ("", t.accent_fill),
                (" hover", t.accent_fill_hover),
                (" active", t.accent_fill_active),
            ] {
                check_text(&format!("{mode} white on fill{state}"), white(), fill);
            }
            // Switches, checkboxes and the tab underline are the bare fill.
            for bg in [t.bg, t.surface] {
                check(&format!("{mode} fill"), t.accent_fill, bg, MARK_CONTRAST);
            }
        }
    }

    #[test]
    fn every_badge_hue_is_legible() {
        for appearance in [WindowAppearance::Light, WindowAppearance::Dark] {
            let t = Theme::for_glass(appearance);
            for hue in 0..360 {
                let (fg, bg) = t.badge_hue(hue as f32 / 360.0);
                assert_eq!(bg.a, 1.0);
                check_text(&format!("{appearance:?} badge {hue}"), fg, bg);
                // Still a tint, not black or white.
                assert!((0.2..0.9).contains(&fg.l), "{appearance:?} badge {hue}: {}", fg.l);
            }
        }
    }

    /// Black and white are the extremes: any other wallpaper gives a
    /// background between theirs.
    #[test]
    fn palette_text_is_legible_over_any_wallpaper() {
        for appearance in [WindowAppearance::Light, WindowAppearance::Dark] {
            let t = Theme::for_glass(appearance);
            for wallpaper in [black(), white()] {
                let list = wallpaper.blend(t.bg.opacity(GLASS));
                let footer = list.blend(t.surface.opacity(GLASS));
                let selected = list.blend(t.row_selected);
                let hover = list.blend(t.row_hover);
                // The buttons of a local project's selected row, hovered.
                let button = selected.blend(t.row_hover);
                for (name, fg, bg) in [
                    ("text", t.text, selected),
                    ("muted", t.muted, list),
                    ("muted on hover", t.muted, hover),
                    ("muted on selected", t.muted, selected),
                    ("muted in footer", t.muted, footer),
                    ("faint", t.faint, list),
                    ("faint on hover", t.faint, hover),
                    ("accent", t.accent, list),
                    ("accent button", t.accent, button),
                    ("muted chip", t.muted, t.kbd_bg),
                    ("faint chip", t.faint, t.kbd_bg),
                    ("accent chip", t.accent, t.kbd_bg),
                    ("tracking chip", t.tracking, t.tracking_bg),
                ] {
                    check_text(&format!("{appearance:?} {name}"), fg, bg);
                }
            }
        }
    }
}
