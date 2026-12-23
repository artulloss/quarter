//! GPUI Kit (gpui-kit.com), used by Settings, Review Time and the email
//! window: its icons, keys and theme, fitted to Quarter's. The palette does
//! not use it, so that it opens as fast as it can.
//!
//! The windows have no kit `Root`, so kit tooltips, dialogs and notifications
//! do not work there; menus, popovers, switches, tabs, checkboxes and buttons
//! need none.

use std::borrow::Cow;

use gpui::{App, AssetSource, Hsla, KeyBinding, NoAction, SharedString, WindowAppearance, px};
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
            _ => None,
        })
    }

    fn list(&self, _: &str) -> gpui::Result<Vec<SharedString>> {
        Ok(Vec::new())
    }
}

/// Sets the kit up the first time it is needed, so launch and the palette do
/// not pay for it. The kit binds keys for all its components; `keymap::apply`
/// drops those and keeps the ones in [`bind_keys`].
pub fn ensure_init(cx: &mut App) {
    if !cx.has_global::<KitTheme>() {
        gpui_kit::init(cx);
        crate::keymap::apply(cx);
    }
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
    KitTheme::update(cx, |k| {
        let over = |top: Hsla| t.bg.blend(top);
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
        // `accent` is the highlighted menu item, not the brand colour.
        k.accent = t.accent;
        k.accent_foreground = gpui::white();

        k.primary = t.accent;
        k.primary_hover = t.accent.opacity(0.9);
        k.primary_active = t.accent.opacity(0.8);
        k.primary_foreground = gpui::white();
        k.button_primary = k.primary;
        k.button_primary_hover = k.primary_hover;
        k.button_primary_active = k.primary_active;
        k.button_primary_foreground = k.primary_foreground;

        k.button = t.bg;
        k.button_hover = over(t.row_hover);
        k.button_active = over(t.row_selected);
        k.button_foreground = t.text;
        k.secondary = over(t.kbd_bg);
        k.secondary_hover = over(t.row_hover);
        k.secondary_active = over(t.row_selected);
        k.secondary_foreground = t.text;

        k.switch_thumb = gpui::white();
        k.danger = t.danger;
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
