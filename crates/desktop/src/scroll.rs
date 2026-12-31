//! Scroll bars. GPUI only does the scrolling; nothing shows where you are or
//! that there is more. These follow the system's "Show scroll bars" setting.
//!
//! The mode and colours are given to each bar rather than taken from the kit's
//! theme, so the palette has one without setting the kit up (see `kit`).

use gpui::{App, Div, IntoElement, Window, div, prelude::*, px};
use gpui_kit::base::{Scrollbar, ScrollbarHandle, ScrollbarMode};

use crate::theme::Theme;

/// Like macOS: only while scrolling, or always.
pub fn mode(cx: &App) -> ScrollbarMode {
    if cx.should_auto_hide_scrollbars() { ScrollbarMode::Scrolling } else { ScrollbarMode::Always }
}

/// The bar of the area that `handle` tracks. It goes next to that area, not in
/// it, or it would scroll away; it takes no room.
#[track_caller]
pub fn bar<H: ScrollbarHandle + Clone>(handle: &H, window: &Window, cx: &App) -> Scrollbar {
    let text = Theme::for_appearance(window.appearance()).text;
    let clear = gpui::transparent_black();
    Scrollbar::vertical(handle).mode(mode(cx)).styles(|s| {
        s.track(|t| t.bg(clear))
            .track_hover(|t| t.bg(clear))
            .track_active(|t| t.bg(clear).border_color(clear))
            .thumb(|t| t.bg(text.opacity(0.35)).radius(px(4.)))
            .thumb_hover(|t| t.bg(text.opacity(0.55)).radius(px(4.)))
            .thumb_active(|t| t.bg(text.opacity(0.55)).radius(px(4.)))
    })
}

/// `area`, which fills what is left of a column, with its bar.
#[track_caller]
pub fn with_bar<H: ScrollbarHandle + Clone>(
    area: impl IntoElement,
    handle: &H,
    window: &Window,
    cx: &App,
) -> Div {
    let bar = bar(handle, window, cx);
    div().relative().flex_1().min_h_0().flex().flex_col().child(area).child(bar)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{
        Context, Modifiers, Render, ScrollHandle, TestAppContext, UniformListScrollHandle, point,
        size, uniform_list,
    };

    /// Twenty rows of 40, in an area or in a list.
    struct Host {
        area: ScrollHandle,
        list: Option<UniformListScrollHandle>,
        rows: usize,
    }

    impl Render for Host {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let row = || div().h(px(40.)).flex_none();
            let content = match &self.list {
                Some(list) => {
                    let rows = uniform_list("list", self.rows, move |range, _, _| {
                        range.map(|_| row()).collect::<Vec<_>>()
                    });
                    with_bar(rows.track_scroll(list).flex_1(), list, window, cx)
                }
                None => {
                    let area = div().id("area").flex_1().min_h_0().flex().flex_col();
                    let area = area.overflow_y_scroll().track_scroll(&self.area);
                    with_bar(area.children((0..self.rows).map(|_| row())), &self.area, window, cx)
                }
            };
            div().size_full().flex().flex_col().child(content)
        }
    }

    /// How far a click at the right edge, near the bottom, scrolls.
    fn click_bar(rows: usize, in_list: bool, cx: &mut TestAppContext) -> f32 {
        let list = in_list.then(UniformListScrollHandle::new);
        let host = Host { area: ScrollHandle::new(), list, rows };
        let (view, cx) = cx.add_window_view(|_, _| host);
        cx.simulate_resize(size(px(300.), px(200.)));
        cx.run_until_parked();
        cx.simulate_click(point(px(292.), px(195.)), Modifiers::default());
        cx.run_until_parked();
        // As in the palette, which must not set the kit up.
        assert!(!cx.update(|_, cx| crate::kit::is_ready(cx)));
        view.read_with(cx, |v, _| match &v.list {
            Some(list) => list.offset().y.into(),
            None => v.area.offset().y.into(),
        })
    }

    #[gpui::test]
    fn the_bar_scrolls_an_area_and_a_list_without_the_kit(cx: &mut TestAppContext) {
        assert_eq!(click_bar(20, false, cx), 200. - 20. * 40.);
        assert_eq!(click_bar(20, true, cx), 200. - 20. * 40.);
    }

    #[gpui::test]
    fn no_bar_when_everything_fits(cx: &mut TestAppContext) {
        assert_eq!(click_bar(3, false, cx), 0.);
        assert_eq!(click_bar(3, true, cx), 0.);
    }
}
