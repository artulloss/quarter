//! Quarter's motion: one curve, and the timings that go with it. Only rare
//! moments move (setup, notices, settings that open more settings); what is
//! used all day, like the palette, does not.
//!
//! The kit's motion follows the system's "Reduce motion" by itself: values
//! then go straight to where they were heading.

use std::time::Duration;

use gpui::App;
use gpui_kit::base::{Easing, Transition};

/// How far something slides as it fades in, in pixels.
pub const SLIDE: f32 = 8.;

/// A fast start that settles slowly.
pub fn ease_out() -> Easing {
    Easing::cubic_bezier(0.23, 1., 0.32, 1.).expect("the curve is valid")
}

/// For what makes room for itself: gentler than `ease_out`, which covers most
/// of the way at once and so reads as a jump over a tall area.
pub fn unfold(ms: u64) -> Transition {
    let easing = Easing::cubic_bezier(0.215, 0.61, 0.355, 1.).expect("the curve is valid");
    Transition::new(Duration::from_millis(ms)).easing(easing)
}

pub fn transition(ms: u64) -> Transition {
    Transition::new(Duration::from_millis(ms)).easing(ease_out())
}

/// Reads the system's "Reduce motion" again. The kit only does so once, when
/// it is set up; before that there is nothing to update.
pub fn refresh_reduced(cx: &mut App) {
    if crate::kit::is_ready(cx) {
        gpui_kit::base::apply_system_reduce_motion(cx);
    }
}
