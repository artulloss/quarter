//! Offline release notes, shown once when a newer version is opened.
use crate::{model::AppModel, theme::Theme};
use gpui::{
    Context, Entity, FocusHandle, FontWeight, ScrollHandle, Subscription, Window, div, prelude::*,
    px,
};
use gpui_kit::component::button::{Button, ButtonVariants as _};

pub(crate) const LAST_VERSION: &str = "whats_new.last_version";
const CHANGELOG: &str = include_str!("../../../CHANGELOG.md");

pub(crate) fn should_open(previous: Option<&str>) -> bool {
    previous
        .and_then(quarter_updater::Version::parse)
        .is_none_or(|v| v < crate::update::current_version())
}

fn notes(changelog: &str, version: &str) -> Vec<String> {
    let heading = format!("## {version}");
    changelog
        .lines()
        .skip_while(|line| *line != heading)
        .skip(1)
        .take_while(|line| !line.starts_with("## "))
        .filter_map(|line| line.strip_prefix("- ").map(str::to_owned))
        .collect()
}

pub(crate) struct WhatsNewView {
    focus: FocusHandle,
    scroll: ScrollHandle,
    _release: Subscription,
}

impl WhatsNewView {
    pub(crate) fn new(
        model: Entity<AppModel>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        crate::kit::ensure_init(cx);
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let release = cx.on_release(move |_, cx| {
            model.update(cx, |m, cx| m.whats_new_closed(cx));
        });
        Self { focus, scroll: ScrollHandle::new(), _release: release }
    }
}

impl Render for WhatsNewView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        crate::kit::sync_theme(window.appearance(), cx);
        let theme = Theme::for_appearance(window.appearance());
        let notes = notes(CHANGELOG, env!("CARGO_PKG_VERSION"));
        let body = div()
            .id("release-notes")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .px_6()
            .py_4()
            .flex()
            .flex_col()
            .gap_4()
            .children(notes.into_iter().map(|note| {
                div()
                    .w_full()
                    .flex_none()
                    .flex()
                    .gap_3()
                    .child(div().text_color(theme.accent).child("•"))
                    .child(div().flex_1().min_w_0().whitespace_normal().child(note))
            }));
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.bg)
            .text_color(theme.text)
            .font(crate::theme::ui_font())
            .text_size(px(14.))
            .track_focus(&self.focus)
            .on_key_down(|event, window, _| {
                if matches!(event.keystroke.key.as_str(), "escape" | "enter") {
                    window.remove_window();
                }
            })
            .child(
                div()
                    .px_6()
                    .pt_8()
                    .pb_4()
                    .child(
                        div().text_size(px(28.)).font_weight(FontWeight::BOLD).child("What’s New"),
                    )
                    .child(
                        div()
                            .mt_2()
                            .text_color(theme.muted)
                            .child(format!("Quarter {}", env!("CARGO_PKG_VERSION"))),
                    ),
            )
            .child(
                div().relative().flex_1().min_h_0().flex().flex_col().child(body).child(
                    crate::scroll::bar(&self.scroll, window, cx)
                        .mode(gpui_kit::base::ScrollbarMode::Always),
                ),
            )
            .child(
                div().p_4().border_t_1().border_color(theme.border).flex().justify_end().child(
                    Button::new("done")
                        .label("Done  ↵")
                        .primary()
                        .on_click(|_, window, _| window.remove_window()),
                ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_newer_versions_open() {
        assert!(should_open(None));
        assert!(should_open(Some("0.1.0")));
        assert!(!should_open(Some(env!("CARGO_PKG_VERSION"))));
        assert!(!should_open(Some("99.0.0")));
    }
    #[test]
    fn notes_are_for_the_running_release() {
        let notes = notes(CHANGELOG, env!("CARGO_PKG_VERSION"));
        assert!(!notes.is_empty());
        assert!(notes.iter().all(|note| !note.starts_with("##")));
        assert_eq!(
            super::notes("## Unreleased\n- Future\n## 1.0.0\n- Shipped\n## 0.9.0\n- Old", "1.0.0"),
            ["Shipped"]
        );
    }
}
