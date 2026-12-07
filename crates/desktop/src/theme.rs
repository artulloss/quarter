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
    pub accent: Hsla,
    pub tracking: Hsla,
    pub tracking_bg: Hsla,
    pub kbd_bg: Hsla,
    pub selection: Hsla,
    pub danger: Hsla,
}

/// The system UI font. Key hints use symbols the system font lacks (↵ ⇥ ⌫ …);
/// gpui-ce's fallback does not always find them, so name a font that has them.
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
    gpui::rgb_to_hsla(color)
}

impl Theme {
    pub fn for_appearance(appearance: WindowAppearance) -> Self {
        match appearance {
            WindowAppearance::Dark | WindowAppearance::VibrantDark => Self::dark(),
            WindowAppearance::Light | WindowAppearance::VibrantLight => Self::light(),
        }
    }

    fn dark() -> Self {
        Self {
            bg: c(rgb(0x1c1c1f)),
            surface: c(rgb(0x232327)),
            border: c(rgba(0xffffff14)),
            text: c(rgb(0xececf0)),
            muted: c(rgb(0x9a9aa2)),
            faint: c(rgb(0x6c6c74)),
            row_selected: c(rgba(0xffffff14)),
            row_hover: c(rgba(0xffffff0a)),
            accent: c(rgb(0x4c9bff)),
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
            muted: c(rgb(0x6e6e76)),
            faint: c(rgb(0x9b9ba2)),
            row_selected: c(rgba(0x0000000d)),
            row_hover: c(rgba(0x00000008)),
            accent: c(rgb(0x0a6cff)),
            tracking: c(rgb(0x18a34a)),
            tracking_bg: c(rgba(0x18a34a1a)),
            kbd_bg: c(rgba(0x0000000d)),
            selection: c(rgba(0x0a6cff40)),
            danger: c(rgb(0xd92d20)),
        }
    }

    /// A stable, muted per-client tint for row badges.
    pub fn badge(&self, key: &str) -> (Hsla, Hsla) {
        let hash = key.bytes().fold(2166136261u32, |h, b| (h ^ b as u32).wrapping_mul(16777619));
        let hue = (hash % 360) as f32 / 360.0;
        let dark = self.bg.lightness < 0.5;
        let fg = gpui::hsla(hue, 0.55, if dark { 0.72 } else { 0.38 }, 1.0);
        let bg = gpui::hsla(hue, 0.5, 0.5, if dark { 0.18 } else { 0.14 });
        (fg, bg)
    }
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
