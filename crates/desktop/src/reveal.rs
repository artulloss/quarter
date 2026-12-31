//! Scrolls to the control that gets the keyboard, whether by Tab, an arrow key
//! or VoiceOver. GPUI leaves a focused control out of view.
//!
//! It scrolls in the same frame that first has the control focused. VoiceOver
//! reads where a control is when it gets the focus and is not told when it
//! moves later, so a scroll one frame on leaves its box in the old place.
//!
//! A window keeps one [`Reveal`] (a new one each frame would scroll to the
//! focused control every time), makes its scrolling part with
//! [`Reveal::area`], and puts a [`Reveal::marker`] in each control there.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use gpui::{
    AnyElement, App, Bounds, Element, ElementId, FocusHandle, GlobalElementId, InspectorElementId,
    LayoutId, MouseButton, Pixels, Position, ScrollHandle, Style, Window, point, prelude::*, px,
};

/// Room left between the control and the edge, for its border and so that it
/// is clear there is more.
const MARGIN: Pixels = px(16.);

#[derive(Clone, Default)]
pub struct Reveal(Rc<State>);

#[derive(Default)]
struct State {
    scroll: ScrollHandle,
    page: Cell<usize>,
    /// The control last scrolled to, and which part of it. Each is scrolled to
    /// once, so that the user can scroll away from it.
    shown: RefCell<Option<(FocusHandle, usize)>>,
    /// The control with the keyboard and its layout, found while this frame is
    /// laid out.
    focused: RefCell<Option<(FocusHandle, usize, LayoutId)>>,
    /// A mouse button is down. Scrolling now would move the control from under
    /// the pointer, and the click would miss it.
    pressed: Cell<bool>,
}

impl Reveal {
    /// Makes `area` scroll, with a scroll bar. It starts at the top again when `page` changes.
    pub fn area<E: StatefulInteractiveElement + IntoElement>(
        &self,
        area: E,
        page: usize,
        window: &Window,
    ) -> Area {
        let state = &self.0;
        if state.page.replace(page) != page {
            state.scroll.set_offset(point(px(0.), px(0.)));
            state.shown.take();
        }
        // Coming back to a control scrolls to it again.
        state.shown.borrow_mut().take_if(|(focus, _)| !focus.is_focused(window));
        let (down, up, up_out) = (state.clone(), state.clone(), state.clone());
        let child = area
            .overflow_y_scroll()
            .track_scroll(&state.scroll)
            .capture_any_mouse_down(move |_, _, _| down.pressed.set(true))
            .capture_any_mouse_up(move |_, _, _| up.pressed.set(false))
            .on_mouse_up_out(MouseButton::Left, move |_, _, _| up_out.pressed.set(false))
            .into_any_element();
        Area { state: state.clone(), child, bar: None }
    }

    /// Goes inside a control: when `focus` gets the keyboard, the control is
    /// scrolled into view. In a control that moves through its own items with
    /// the arrow keys, only the current item has a marker, with its index as
    /// `part`.
    pub fn marker(&self, focus: &FocusHandle, part: usize) -> Marker {
        Marker { state: self.0.clone(), focus: focus.clone(), part }
    }

    #[cfg(test)]
    pub fn offset(&self) -> Pixels {
        self.0.scroll.offset().y
    }
}

impl State {
    /// Scrolls to the control that just got the keyboard, if any. Everything
    /// is laid out by now but nothing is placed yet. `area` is the scrolling
    /// part.
    fn scroll_to_focused(&self, area: Bounds<Pixels>, window: &mut Window) {
        let Some((focus, part, layout)) = self.focused.take() else { return };
        let now = Some((focus, part));
        if *self.shown.borrow() == now {
            return;
        }
        self.shown.replace(now);
        if self.pressed.get() {
            return;
        }
        // The layout does not know how far the area is scrolled.
        let offset = self.scroll.offset();
        let control = window.layout_bounds(layout) + offset;
        let by = scroll_by(control.top(), control.bottom(), area.top(), area.bottom());
        if by != px(0.) {
            self.scroll.set_offset(offset + point(px(0.), by));
        }
    }
}

/// The scrolling part of a window. See [`Reveal::area`].
pub struct Area {
    state: Rc<State>,
    child: AnyElement,
    bar: Option<AnyElement>,
}

impl Element for Area {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        self.state.focused.take();
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.state.scroll_to_focused(bounds, window);
        self.child.prepaint(window, cx);
        // Laid out on its own, over the area: a child of it would scroll away.
        let mut bar = crate::scroll::bar(&self.state.scroll, window, cx).into_any_element();
        bar.prepaint_as_root(bounds.origin, bounds.size.into(), window, cx);
        self.bar = Some(bar);
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.child.paint(window, cx);
        if let Some(bar) = &mut self.bar {
            bar.paint(window, cx);
        }
    }
}

/// Covers a control, unseen, to tell where it is. See [`Reveal::marker`].
pub struct Marker {
    state: Rc<State>,
    focus: FocusHandle,
    part: usize,
}

impl Element for Marker {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        let mut style = Style { position: Position::Absolute, ..Default::default() };
        style.inset = gpui::Edges::all(px(0.).into());
        let layout = window.request_layout(style, [], cx);
        if self.focus.is_focused(window) {
            self.state.focused.replace(Some((self.focus.clone(), self.part, layout)));
        }
        (layout, ())
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut Window,
        _: &mut App,
    ) {
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        _: &mut (),
        _: &mut Window,
        _: &mut App,
    ) {
    }
}

/// How far to move the content (down is positive) to bring `top..bottom` into
/// view, moving as little as possible. The top wins if it does not fit.
fn scroll_by(top: Pixels, bottom: Pixels, view_top: Pixels, view_bottom: Pixels) -> Pixels {
    let above = view_top + MARGIN - top;
    let below = view_bottom - MARGIN - bottom;
    if above > px(0.) { above } else { below.min(px(0.)).max(above) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{
        Context, Modifiers, Render, ScrollDelta, ScrollEvent, TestAppContext, VisualTestContext,
        canvas, div, size,
    };

    const ROW: f32 = 40.;

    struct Host {
        reveal: Reveal,
        rows: Vec<FocusHandle>,
        page: usize,
        /// Where the focused row was in each frame drawn, as VoiceOver is told.
        drawn: Rc<RefCell<Vec<f32>>>,
    }

    impl Render for Host {
        fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let rows = self.rows.iter().map(|focus| {
                let (drawn, focused) = (self.drawn.clone(), focus.is_focused(window));
                div()
                    .h(px(ROW))
                    .flex_none()
                    .track_focus(focus)
                    .child(self.reveal.marker(focus, 0))
                    .when(focused, |d| {
                        let log = move |bounds: Bounds<Pixels>, _: &mut Window, _: &mut _| {
                            drawn.borrow_mut().push(bounds.top().into())
                        };
                        d.child(canvas(log, |_, _, _, _| {}).absolute().inset_0())
                    })
            });
            let area = div().id("area").size_full().flex().flex_col().children(rows);
            self.reveal.area(area, self.page, window)
        }
    }

    /// Twenty rows of 40 in a window 200 high.
    fn open(cx: &mut TestAppContext) -> (gpui::Entity<Host>, &mut VisualTestContext) {
        let (view, cx) = cx.add_window_view(|_, cx| Host {
            reveal: Reveal::default(),
            rows: (0..20).map(|_| cx.focus_handle()).collect(),
            page: 0,
            drawn: Rc::default(),
        });
        cx.simulate_resize(size(px(300.), px(200.)));
        cx.run_until_parked();
        (view, cx)
    }

    fn focus(view: &gpui::Entity<Host>, row: usize, cx: &mut VisualTestContext) {
        view.update_in(cx, |v, window, cx| v.rows[row].clone().focus(window, cx));
        cx.run_until_parked();
    }

    fn offset(view: &gpui::Entity<Host>, cx: &mut VisualTestContext) -> f32 {
        view.read_with(cx, |v, _| f32::from(v.reveal.offset()))
    }

    #[gpui::test]
    fn focus_scrolls_to_a_control_out_of_view(cx: &mut TestAppContext) {
        let (view, cx) = open(cx);
        focus(&view, 1, cx);
        assert_eq!(offset(&view, cx), 0., "already in view");
        focus(&view, 10, cx);
        assert_eq!(offset(&view, cx), 200. - 16. - 11. * ROW, "just above the bottom edge");
        focus(&view, 9, cx);
        assert_eq!(offset(&view, cx), 200. - 16. - 11. * ROW, "still in view");
        focus(&view, 19, cx);
        assert_eq!(offset(&view, cx), 200. - 20. * ROW, "no further than the end");
        focus(&view, 0, cx);
        assert_eq!(offset(&view, cx), 0., "around to the start");
    }

    /// VoiceOver reads where a control is when it gets the focus, and is not
    /// told when it moves after that.
    #[gpui::test]
    fn the_first_frame_with_the_focus_is_already_scrolled(cx: &mut TestAppContext) {
        let (view, cx) = open(cx);
        let drawn = view.read_with(cx, |v, _| v.drawn.clone());
        for (row, top) in [(10, 200. - 16. - ROW), (1, 16.), (19, 200. - ROW), (0, 0.)] {
            drawn.borrow_mut().clear();
            focus(&view, row, cx);
            let drawn = drawn.borrow();
            assert!(!drawn.is_empty());
            assert!(drawn.iter().all(|at| *at == top), "row {row}: {drawn:?}, not {top}");
        }
    }

    #[gpui::test]
    fn the_user_can_scroll_away_and_come_back(cx: &mut TestAppContext) {
        let (view, cx) = open(cx);
        focus(&view, 0, cx);
        cx.simulate_event(ScrollEvent {
            position: point(px(50.), px(50.)),
            delta: ScrollDelta::Pixels(point(px(0.), px(-300.))),
            ..Default::default()
        });
        cx.run_until_parked();
        assert_eq!(offset(&view, cx), -300.);
        cx.update(|window, cx| window.blur(cx));
        cx.run_until_parked();
        assert_eq!(offset(&view, cx), -300.);
        focus(&view, 0, cx);
        assert_eq!(offset(&view, cx), 0.);
    }

    #[gpui::test]
    fn a_click_does_not_move_the_control(cx: &mut TestAppContext) {
        let (view, cx) = open(cx);
        // The fifth row ends at the edge.
        let at = point(px(50.), px(190.));
        cx.simulate_mouse_down(at, MouseButton::Left, Modifiers::default());
        cx.run_until_parked();
        assert!(view.update_in(cx, |v, window, _| v.rows[4].is_focused(window)));
        assert_eq!(offset(&view, cx), 0.);
        cx.simulate_mouse_up(at, MouseButton::Left, Modifiers::default());
        cx.run_until_parked();
        assert_eq!(offset(&view, cx), 0.);
        focus(&view, 5, cx);
        assert_eq!(offset(&view, cx), 200. - 16. - 6. * ROW, "the keyboard scrolls again");
    }

    #[gpui::test]
    fn the_scroll_bar_scrolls(cx: &mut TestAppContext) {
        let (view, cx) = open(cx);
        cx.simulate_click(point(px(292.), px(195.)), Modifiers::default());
        cx.run_until_parked();
        assert_eq!(offset(&view, cx), 200. - 20. * ROW);
    }

    #[gpui::test]
    fn another_page_starts_at_the_top(cx: &mut TestAppContext) {
        let (view, cx) = open(cx);
        focus(&view, 10, cx);
        assert_ne!(offset(&view, cx), 0.);
        view.update_in(cx, |v, window, cx| {
            v.page = 1;
            v.rows[0].clone().focus(window, cx);
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(offset(&view, cx), 0.);
    }

    #[test]
    fn a_control_taller_than_the_view_shows_its_top() {
        let by = |top: f32, bottom: f32| scroll_by(px(top), px(bottom), px(0.), px(200.));
        assert_eq!(by(100., 500.), px(-84.));
        assert_eq!(by(-100., 300.), px(116.));
        assert_eq!(by(50., 150.), px(0.));
    }
}
