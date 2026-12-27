//! What VoiceOver is told about things GPUI only draws.
//!
//! GPUI exposes nothing by itself: an element is in the accessibility tree when
//! it has an id, unique among its siblings, and a role. Text that is worth
//! building only for VoiceOver is guarded by `Window::is_a11y_active`.

use gpui::accesskit::Live;
use gpui::{App, ClickEvent, Role, SharedString, Window, prelude::*};

pub trait Spoken: StatefulInteractiveElement + Sized {
    /// Plain text.
    fn says(self, text: impl Into<SharedString>) -> Self {
        self.role(Role::Label).aria_value(text)
    }

    /// Text that is read out whenever it changes. Nothing while it is empty.
    fn announces(self, text: impl Into<SharedString>) -> Self {
        let text = text.into();
        if text.is_empty() { self } else { self.says(text).live() }
    }

    /// Reads the element's value out whenever it appears or changes. Only the
    /// value: macOS is told nothing about an element with just a label.
    fn live(self) -> Self {
        self.a11y_synthetic_children(|node| node.parent_node().set_live(Live::Polite))
    }

    /// A control that can't be used now.
    fn dimmed(self, dimmed: bool) -> Self {
        if !dimmed {
            return self;
        }
        self.a11y_synthetic_children(|node| node.parent_node().set_disabled())
    }

    /// Hides what is inside from VoiceOver, for a control drawn within the
    /// element that already speaks for it. Needs an id.
    fn unspoken(self) -> Self {
        self.role(Role::Group).a11y_synthetic_children(|node| node.parent_node().set_hidden())
    }

    /// For an element that has the keyboard while one of its children is said to
    /// be focused (`aria_active_descendant`). VoiceOver sees its children, but
    /// no group around them to step into. GPUI needs a node here to find the
    /// focus, and its `role` refuses this one. Needs an id.
    fn passes_focus(self) -> Self {
        self.role(Role::Group)
            .a11y_synthetic_children(|node| node.parent_node().set_role(Role::GenericContainer))
    }

    /// A button whose shortcut is `key` (glyphs, or nothing).
    fn button(self, name: &str, key: &str) -> Self {
        let label = if key.is_empty() { name.to_string() } else { format!("{name}, {key}") };
        self.role(Role::Button).aria_label(label)
    }
}

impl<E: StatefulInteractiveElement> Spoken for E {}

/// Gets a window that is being opened ready for VoiceOver, Voice Control and
/// the like, so that it is not empty when they first look. Call it before the
/// first frame.
pub fn wake(window: &Window) {
    #[cfg(target_os = "macos")]
    {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        if let Ok(handle) = HasWindowHandle::window_handle(window)
            && let RawWindowHandle::AppKit(handle) = handle.as_raw()
        {
            // SAFETY: the view of a window that is open.
            unsafe { quarter_platform::wake_accessibility(handle.ns_view) };
        }
    }
    #[cfg(not(target_os = "macos"))]
    let _ = window;
}

/// Tells VoiceOver that a panel being opened has the keyboard, without which it
/// stays at the first element and follows no focus in there. Goes with `wake`.
pub fn wake_panel(window: &Window, cx: &mut App) {
    wake(window);
    #[cfg(target_os = "macos")]
    {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        let handle = window.window_handle();
        cx.spawn(async move |cx| {
            let view = handle.update(cx, |_, window, _| {
                match HasWindowHandle::window_handle(window).map(|h| h.as_raw()) {
                    Ok(RawWindowHandle::AppKit(handle)) => Some(handle.ns_view),
                    _ => None,
                }
            });
            if let Ok(Some(view)) = view {
                // SAFETY: the view of a window that was open just now, on the
                // thread that closes windows.
                unsafe { quarter_platform::report_key_window(view) };
            }
        })
        .detach();
    }
    #[cfg(not(target_os = "macos"))]
    let _ = cx;
}

/// Whether VoiceOver is on.
pub fn voice_over_running() -> bool {
    #[cfg(target_os = "macos")]
    return quarter_platform::voice_over_running();
    #[cfg(not(target_os = "macos"))]
    false
}

/// For the button that opens a menu or popover. Those open on mouse down, so
/// the button has no click to offer VoiceOver; given one, GPUI presses the
/// mouse there.
pub fn press(_: &ClickEvent, _: &mut Window, _: &mut App) {}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Context, FocusHandle, Render, TestAppContext, VisualTestContext, Window, div};
    use gpui_kit::component::button::Button;
    use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};

    struct Host {
        focus: FocusHandle,
        status: &'static str,
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().size_full().child(div().id("status").announces(self.status)).child(
                Button::new("choice")
                    .track_focus(&self.focus)
                    .role(Role::ComboBox)
                    .accessibility_label("Round to")
                    .accessibility_value("15 min")
                    .label("15 min")
                    .on_click(press)
                    .dropdown_menu(|menu, _, _| {
                        menu.item(PopupMenuItem::new("5 min")).item(PopupMenuItem::new("30 min"))
                    }),
            )
        }
    }

    fn tree(cx: &mut VisualTestContext) -> serde_json::Value {
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        let json = cx.update(|window, _| window.debug_a11y_tree_json()).unwrap();
        serde_json::from_str(&json).unwrap()
    }

    fn open(cx: &mut TestAppContext) -> &mut VisualTestContext {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::kit::bind_keys(cx);
        });
        let (_, cx) = cx.add_window_view(|window, cx| {
            let focus = cx.focus_handle();
            focus.focus(window, cx);
            Host { focus, status: "Saved" }
        });
        cx.simulate_accessibility_activation();
        cx
    }

    fn node<'a>(tree: &'a serde_json::Value, role: &str) -> &'a serde_json::Value {
        let nodes = tree["nodes"].as_object().unwrap();
        &nodes.values().find(|n| n["aria"]["role"] == role).unwrap()["aria"]
    }

    /// macOS reads out a change of value, never one of just the label.
    #[gpui::test]
    fn announcements_and_choices_have_a_value(cx: &mut TestAppContext) {
        let cx = open(cx);
        let tree = tree(cx);
        assert_eq!(node(&tree, "Label")["value"], "Saved");
        assert_eq!(node(&tree, "ComboBox")["label"], "Round to");
        assert_eq!(node(&tree, "ComboBox")["value"], "15 min");
    }

    /// Guards the patch in vendor/gpui-component.
    #[gpui::test]
    fn arrow_keys_in_a_menu_move_voiceover(cx: &mut TestAppContext) {
        let cx = open(cx);
        let at = gpui::point(gpui::px(20.), gpui::px(10.));
        cx.simulate_mouse_down(at, gpui::MouseButton::Left, Default::default());
        cx.simulate_mouse_up(at, gpui::MouseButton::Left, Default::default());
        for item in ["5 min", "30 min"] {
            cx.simulate_keystrokes("down");
            let tree = tree(cx);
            let focused = tree["active_descendant_focus"].as_str().expect("an item is current");
            assert_eq!(tree["nodes"][focused]["aria"]["label"], item);
        }
    }

    /// A search field whose rows are picked with the arrow keys.
    struct Picker {
        input: gpui::Entity<crate::text_input::TextInput>,
    }

    impl Render for Picker {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let lent = self.input.read(cx).focus_lent();
            div()
                .id("picker")
                .passes_focus()
                .when(lent, |d| d.track_focus(&gpui::Focusable::focus_handle(&self.input, cx)))
                .child(self.input.clone())
                .child(
                    div()
                        .id("row")
                        .role(Role::ListBoxOption)
                        .aria_label("Fix login")
                        .when(lent, |d| d.aria_active_descendant()),
                )
        }
    }

    /// VoiceOver reads a field's text for ↑ ↓ ("new line") while it is focused.
    #[gpui::test]
    fn arrow_keys_take_voiceover_to_the_row_and_typing_back(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::kit::bind_keys(cx);
        });
        let (view, cx) = cx.add_window_view(|window, cx| {
            let colors = crate::task_view::input_colors(&crate::theme::Theme::for_appearance(
                gpui::WindowAppearance::Light,
            ));
            let input = cx.new(|cx| crate::text_input::TextInput::new("Search", colors, cx));
            gpui::Focusable::focus_handle(&input, cx).focus(window, cx);
            Picker { input }
        });
        cx.simulate_accessibility_activation();
        let input = view.read_with(cx, |v, _| v.input.clone());
        assert!(tree(cx)["active_descendant_focus"].is_null());

        input.update(cx, |i, cx| i.lend_focus(cx));
        let tree_now = tree(cx);
        let row = tree_now["active_descendant_focus"].as_str().expect("the row is focused");
        assert_eq!(tree_now["nodes"][row]["aria"]["label"], "Fix login");

        cx.simulate_input("a");
        assert_eq!(input.read_with(cx, |i, _| i.text().to_string()), "a");
        assert!(tree(cx)["active_descendant_focus"].is_null());
    }

    struct Tabs {
        focus: FocusHandle,
    }

    impl Render for Tabs {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            use gpui_kit::component::tab::{Tab, TabBar};
            div().id("tab-bar").passes_focus().track_focus(&self.focus).child(
                TabBar::new("tabs").underline().selected_index(1).children(
                    ["General", "Time"].into_iter().enumerate().map(|(ix, name)| {
                        Tab::new().label(name).when(ix == 1, |t| t.aria_active_descendant())
                    }),
                ),
            )
        }
    }

    /// Settings' tab bar has the keyboard; VoiceOver goes to the open tab.
    #[gpui::test]
    fn the_open_tab_is_focused_with_the_tab_bar(cx: &mut TestAppContext) {
        cx.update(gpui_kit::init);
        let (_, cx) = cx.add_window_view(|window, cx| {
            let focus = cx.focus_handle();
            focus.focus(window, cx);
            Tabs { focus }
        });
        cx.simulate_accessibility_activation();
        let tree = tree(cx);
        let tab = tree["active_descendant_focus"].as_str().unwrap_or_else(|| panic!("{tree:#}"));
        assert_eq!(tree["nodes"][tab]["aria"]["label"], "Time");
    }
}
