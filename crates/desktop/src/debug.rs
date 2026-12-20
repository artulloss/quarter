//! Support for the Debug tab in Settings (`QUARTER_DEBUG=1`; see
//! `debug_view.rs`): a short in-memory log of what context awareness and the
//! reminders did, and what the last test action led to.
//!
//! Holds sanitized contexts only, like everything behind `normalize`. Without
//! the variable nothing is recorded.

use std::collections::{BTreeMap, VecDeque};
use std::sync::OnceLock;

use quarter_core::context::guess::Accuracy;
use quarter_core::context::normalize::Blank;
use quarter_core::{Millis, now_ms};

use crate::model::AppModel;

/// The oldest entries go first beyond this many.
const LOG_ENTRIES: usize = 200;

/// Whether `QUARTER_DEBUG` is set.
pub fn enabled() -> bool {
    static ENABLED: OnceLock<bool> = OnceLock::new();
    *ENABLED.get_or_init(|| std::env::var_os("QUARTER_DEBUG").is_some())
}

/// The latest observation, for display.
#[derive(Clone, Copy, Debug)]
pub struct Observed {
    pub at: Millis,
    pub idle: Millis,
    /// What was in front when it was not a usable context.
    pub instead: Option<&'static str>,
}

#[derive(Default)]
pub struct DebugState {
    log: VecDeque<(Millis, String)>,
    pub observed: Option<Observed>,
    /// How often activity had no identifiers, and why.
    pub blanks: BTreeMap<Blank, u32>,
    /// Measured when the tab opens.
    pub accuracy: Option<Accuracy>,
    /// Outcome of the last action in the tab: (text, is_error).
    pub result: Option<(String, bool)>,
}

impl DebugState {
    fn push(&mut self, at: Millis, text: String) {
        if self.log.len() == LOG_ENTRIES {
            self.log.pop_back();
        }
        self.log.push_front((at, text));
    }

    /// Newest first.
    pub fn entries(&self) -> impl Iterator<Item = &(Millis, String)> {
        self.log.iter()
    }

    /// Drops everything that may name a context the user wants forgotten.
    pub fn clear(&mut self) {
        *self = Self::default();
    }
}

impl AppModel {
    /// Adds to the log when the Debug tab is available.
    pub(crate) fn debug_log(&mut self, text: impl FnOnce() -> String) {
        if enabled() {
            self.debug.push(now_ms(), text());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn log_keeps_the_newest_entries_first() {
        let mut d = DebugState::default();
        for i in 0..LOG_ENTRIES as Millis + 5 {
            d.push(i, format!("e{i}"));
        }
        assert_eq!(d.entries().count(), LOG_ENTRIES);
        assert_eq!(d.entries().next().unwrap().1, "e204");
        assert_eq!(d.entries().last().unwrap().1, "e5");
        d.clear();
        assert_eq!(d.entries().count(), 0);
    }
}
