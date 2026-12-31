//! GPUI Kit (gpui-kit.com), used by Settings, Review Time and the email
//! window: its icons, keys and theme, fitted to Quarter's. The palette does
//! not use it, so that it opens as fast as it can.
//!
//! The windows have no kit `Root`, so kit tooltips, dialogs and notifications
//! do not work there; menus, popovers, switches, tabs, checkboxes and buttons
//! need none.

use std::borrow::Cow;

use gpui::{
    App, AssetSource, Context, Hsla, KeyBinding, NoAction, SharedString, Window, WindowAppearance,
    div, prelude::*, px,
};
use gpui_kit::base::actions::{Cancel, Confirm, SelectDown, SelectUp};
use gpui_kit::component::{Theme as KitTheme, ThemeMode};

use crate::date_popup;
use crate::theme::Theme;

/// The few icons the kit's controls draw here (Lucide, see
/// `assets/icons/LICENSE-LUCIDE`). The kit's own bundle is far larger, and on
/// the web it downloads icons from a CDN.
pub struct Icons;

impl AssetSource for Icons {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        Ok(match path {
            "icons/calendar.svg" => {
                Some(include_bytes!("../../../assets/icons/calendar.svg").as_slice().into())
            }
            "icons/check.svg" => {
                Some(include_bytes!("../../../assets/icons/check.svg").as_slice().into())
            }
            "icons/chevron-down.svg" => {
                Some(include_bytes!("../../../assets/icons/chevron-down.svg").as_slice().into())
            }
            "icons/chevron-left.svg" => {
                Some(include_bytes!("../../../assets/icons/chevron-left.svg").as_slice().into())
            }
            "icons/chevron-right.svg" => {
                Some(include_bytes!("../../../assets/icons/chevron-right.svg").as_slice().into())
            }
            "icons/download.svg" => {
                Some(include_bytes!("../../../assets/icons/download.svg").as_slice().into())
            }
            "icons/plus.svg" => {
                Some(include_bytes!("../../../assets/icons/plus.svg").as_slice().into())
            }
            _ => None,
        })
    }

    fn list(&self, _: &str) -> gpui::Result<Vec<SharedString>> {
        Ok(Vec::new())
    }
}

/// Hover text of a button that shows only a symbol. Works in any window, unlike
/// the kit's tooltips.
pub struct Tip {
    pub text: SharedString,
    pub theme: Theme,
}

impl Render for Tip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded(px(6.))
            .border_1()
            .border_color(self.theme.border)
            .bg(self.theme.surface)
            .text_color(self.theme.text)
            .text_size(px(12.))
            .child(self.text.clone())
    }
}

/// Sets the kit up the first time it is needed, so launch and the palette do
/// not pay for it. The kit binds keys for all its components; `keymap::apply`
/// drops those and keeps the ones in [`bind_keys`].
pub fn ensure_init(cx: &mut App) {
    if !is_ready(cx) {
        gpui_kit::init(cx);
        crate::keymap::apply(cx);
    }
}

pub fn is_ready(cx: &App) -> bool {
    cx.has_global::<KitTheme>()
}

/// The keys of an open dropdown menu or calendar. `keymap::apply` clears every
/// binding, so it adds these back each time.
pub fn bind_keys(cx: &mut App) {
    const MENU: Option<&str> = Some("PopupMenu");
    cx.bind_keys([
        KeyBinding::new("enter", Confirm { secondary: false }, MENU),
        KeyBinding::new("space", Confirm { secondary: false }, MENU),
        KeyBinding::new("escape", Cancel, MENU),
        // Otherwise they would move to another field and leave the menu open.
        KeyBinding::new("tab", Cancel, MENU),
        KeyBinding::new("shift-tab", Cancel, MENU),
        KeyBinding::new("up", SelectUp, MENU),
        KeyBinding::new("down", SelectDown, MENU),
        // ↵ is left to the window, which may have its own use for it.
        KeyBinding::new("space", Confirm { secondary: false }, Some(date_popup::TRIGGER_CONTEXT)),
    ]);
    const DATES: Option<&str> = Some(date_popup::CONTEXT);
    cx.bind_keys([
        KeyBinding::new("escape", Cancel, DATES),
        KeyBinding::new("tab", Cancel, DATES),
        KeyBinding::new("shift-tab", Cancel, DATES),
        // Handled by the popup itself; not the window's, nor the trigger's.
        KeyBinding::new("enter", NoAction, DATES),
        KeyBinding::new("space", NoAction, DATES),
    ]);
}

/// Gives the kit's controls Quarter's colours.
pub fn sync_theme(appearance: WindowAppearance, cx: &mut App) {
    let t = Theme::for_appearance(appearance);
    let dark = matches!(appearance, WindowAppearance::Dark | WindowAppearance::VibrantDark);
    // Loads the kit's defaults for the mode; the update below must be separate.
    KitTheme::change(if dark { ThemeMode::Dark } else { ThemeMode::Light }, None, cx);
    let scrollbar_mode = crate::scroll::mode(cx);
    KitTheme::update(cx, |k| {
        let over = |top: Hsla| t.bg.blend(top);
        // The kit only reads the system's setting once, and shows bars on hover
        // where macOS always does.
        k.scrollbar_mode = scrollbar_mode;
        k.radius = px(6.);
        k.radius_lg = px(8.);

        k.background = t.bg;
        k.foreground = t.text;
        k.border = t.border;
        k.input = t.border;
        k.ring = t.accent;
        k.selection = t.selection;
        k.muted = t.surface;
        k.muted_foreground = t.muted;
        k.popover = t.surface;
        k.popover_foreground = t.text;
        // `accent` is not the brand colour here: it is the highlighted menu
        // item, and also the hover of ghost buttons (at half strength in dark
        // mode). A neutral tint suits both, like the palette's rows.
        k.accent = t.text.opacity(if dark { 0.14 } else { 0.08 });
        k.accent_foreground = t.text;

        // Behind white text, and the bare fill of switches and checkboxes.
        k.primary = t.accent_fill;
        k.primary_hover = t.accent_fill_hover;
        k.primary_active = t.accent_fill_active;
        k.primary_foreground = gpui::white();
        k.button_primary = k.primary;
        k.button_primary_hover = k.primary_hover;
        k.button_primary_active = k.primary_active;
        k.button_primary_foreground = k.primary_foreground;

        k.button = t.bg;
        k.button_hover = over(t.row_hover);
        // Also a pressed ghost button, so stronger than `accent`.
        k.button_active = over(t.text.opacity(0.14));
        k.button_foreground = t.text;
        k.secondary = over(t.kbd_bg);
        k.secondary_hover = over(t.row_hover);
        k.secondary_active = over(t.row_selected);
        k.secondary_foreground = t.text;

        k.switch_thumb = gpui::white();
        k.danger = t.danger;
        // The outline button uses these at 20% and 40%, under `danger` text.
        k.danger_hover = t.danger.opacity(0.6);
        k.danger_active = t.danger.opacity(0.35);
        k.tab_foreground = t.muted;
        k.tab_active_foreground = t.text;
        k.tab_bar = t.bg;

        // Browsers have no system fonts, and GPUI panics laying out text in a
        // family it cannot find. The kit's defaults there are Linux's
        // (`DejaVu Sans Mono` for its text fields), so name the bundled one.
        #[cfg(target_family = "wasm")]
        {
            let family = crate::theme::ui_font().family;
            k.font_family = family.clone();
            k.mono_font_family = family;
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::theme::tests::check_text;

    #[gpui::test]
    fn control_text_is_legible_in_every_state(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            for appearance in [WindowAppearance::Light, WindowAppearance::Dark] {
                sync_theme(appearance, cx);
                let dark = appearance == WindowAppearance::Dark;
                // What the kit draws with: its tokens, which follow the colours.
                let k = cx.global::<KitTheme>();
                let ghost_hover = k.tokens.accent.color.opacity(if dark { 0.5 } else { 1. });
                let highlight = k.popover.blend(k.tokens.accent.color);
                for base in [k.background, k.popover] {
                    let on = |top: Hsla| base.blend(top);
                    for (what, fg, bg) in [
                        ("ghost", k.secondary_foreground, base),
                        ("ghost hover", k.accent_foreground, on(ghost_hover)),
                        ("ghost active", k.secondary_foreground, on(k.button_active)),
                        ("ghost selected", k.secondary_foreground, on(k.secondary_active)),
                        ("default", k.button_foreground, on(k.button)),
                        ("default hover", k.button_foreground, on(k.button_hover)),
                        ("primary", k.button_primary_foreground, on(k.button_primary)),
                        ("primary hover", k.button_primary_foreground, on(k.button_primary_hover)),
                        (
                            "primary active",
                            k.button_primary_foreground,
                            on(k.button_primary_active),
                        ),
                        ("danger outline", k.danger, on(k.danger.opacity(0.1))),
                        ("danger outline hover", k.danger, on(k.danger_hover.opacity(0.2))),
                        ("danger outline active", k.danger, on(k.danger_active.opacity(0.4))),
                        ("menu highlight", k.accent_foreground, highlight),
                    ] {
                        check_text(&format!("{appearance:?} {what}"), fg, bg);
                    }
                }
            }
        });
    }
}
