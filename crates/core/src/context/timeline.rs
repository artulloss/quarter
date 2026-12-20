//! Observations → activity intervals.
//!
//! A [`Consolidator`] turns a stream of observations (one per app switch,
//! plus a low-frequency poll) into consolidated intervals: identical
//! consecutive observations extend the open interval instead of adding
//! records.
//!
//! * Switching context closes the open interval and opens another.
//! * Intervals shorter than `min_ms` (flicking through apps) are dropped;
//!   when such a blip sits between two stretches of the same context, the
//!   first stretch simply continues.
//! * Idle starts when input stopped (backdated), not when it was noticed.
//! * Sleep, lock and pausing ([`Activity::Away`]) close the open interval.
//! * A gap longer than `max_gap_ms` between observations (the app was
//!   suspended, crashed or quit) ends the open interval where it was last
//!   seen rather than stretching it over the gap.
//! * A carried guess (see [`super::guess`]) holds for a few minutes, not for
//!   as long as the context stays: the interval ends when the guess does.
//! * The open interval is handed out for saving every `checkpoint_ms`, so a
//!   crash loses at most that much.
//!
//! Saved intervals are keyed by their start, so a checkpoint of the same
//! interval overwrites the previous one.

use super::{Context, Guess, GuessSource, Target};
use crate::{MINUTE, Millis, SECOND};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActivityState {
    Active,
    /// No keyboard or mouse input for a while.
    Idle,
}

impl ActivityState {
    pub fn as_str(self) -> &'static str {
        match self {
            ActivityState::Active => "active",
            ActivityState::Idle => "idle",
        }
    }

    pub fn parse(s: &str) -> Self {
        if s == "idle" { ActivityState::Idle } else { ActivityState::Active }
    }
}

/// A consolidated stretch of activity. Not proof of work: only a hint for
/// suggestions the user confirms.
#[derive(Clone, Debug, PartialEq)]
pub struct Interval {
    pub start: Millis,
    pub end: Millis,
    pub state: ActivityState,
    /// Empty for idle intervals.
    pub context: Context,
    /// The project or task the context pointed at, if confident.
    pub suggestion: Option<Target>,
    pub confidence: f64,
    /// How the suggestion was made.
    pub source: GuessSource,
}

impl Interval {
    pub fn len(&self) -> Millis {
        self.end - self.start
    }

    pub fn is_empty(&self) -> bool {
        self.end <= self.start
    }

    /// Whether an observation goes on with this interval: the same context,
    /// and if a project is carried over, the same one.
    fn matches(&self, state: ActivityState, ctx: &Context, guess: Option<&Guess>) -> bool {
        let carried = (self.source == GuessSource::Carry).then_some(self.suggestion).flatten();
        let now = guess.filter(|g| g.source == GuessSource::Carry).map(|g| g.target);
        self.state == state && self.context.same_as(ctx) && carried == now
    }
}

/// What the user is doing now.
#[derive(Clone, Debug, PartialEq)]
pub enum Activity {
    Active {
        context: Context,
        suggestion: Option<Guess>,
    },
    /// No input since `since`.
    Idle {
        since: Millis,
    },
    /// Asleep, locked, paused or quitting: nothing is recorded.
    Away,
}

pub struct Consolidator {
    pub min_ms: Millis,
    pub max_gap_ms: Millis,
    pub checkpoint_ms: Millis,
    current: Option<Interval>,
    /// End of `current` when it was last handed out; `None` if never.
    saved_end: Option<Millis>,
    /// The last interval that was kept, and whether the one after it was
    /// a dropped blip that ended right now (so it may continue).
    previous: Option<Interval>,
    bridge_until: Option<Millis>,
}

impl Default for Consolidator {
    fn default() -> Self {
        Self::new(10 * SECOND, 3 * MINUTE, MINUTE)
    }
}

impl Consolidator {
    pub fn new(min_ms: Millis, max_gap_ms: Millis, checkpoint_ms: Millis) -> Self {
        Self {
            min_ms,
            max_gap_ms,
            checkpoint_ms,
            current: None,
            saved_end: None,
            previous: None,
            bridge_until: None,
        }
    }

    pub fn current(&self) -> Option<&Interval> {
        self.current.as_ref()
    }

    /// Records the activity at `at`; returns the intervals to save
    /// (insert or replace by start).
    pub fn update(&mut self, at: Millis, activity: Activity) -> Vec<Interval> {
        let mut out = Vec::new();
        // Missed observations: end where we last saw it.
        if let Some(cur) = &self.current
            && at - cur.end > self.max_gap_ms
        {
            let end = cur.end;
            self.finish(end, &mut out);
        }
        let (state, context, suggestion, start) = match activity {
            Activity::Away => {
                self.finish(at, &mut out);
                self.previous = None;
                return out;
            }
            Activity::Active { context, suggestion } => {
                (ActivityState::Active, context, suggestion, at)
            }
            Activity::Idle { since } => {
                self.take_back(since, &mut out);
                let floor = self.current.as_ref().map_or(since, |c| c.start);
                (ActivityState::Idle, Context::default(), None, since.max(floor).min(at))
            }
        };

        let source = suggestion.as_ref().map_or_else(GuessSource::default, |g| g.source);

        if let Some(cur) = &mut self.current {
            if cur.matches(state, &context, suggestion.as_ref()) {
                cur.end = at;
                if let Some(g) = suggestion {
                    cur.suggestion = Some(g.target);
                    cur.confidence = g.confidence;
                }
                let due = self.saved_end.is_none_or(|s| at - s >= self.checkpoint_ms);
                if cur.len() >= self.min_ms && due {
                    out.push(cur.clone());
                    self.saved_end = Some(at);
                }
                return out;
            }
            self.finish(start, &mut out);
        }

        // A blip between two stretches of the same context: continue the first.
        if let Some(prev) = self.previous.take_if(|p| {
            self.bridge_until.is_some_and(|b| b >= start - self.min_ms)
                && p.matches(state, &context, suggestion.as_ref())
        }) {
            let mut resumed = prev;
            resumed.end = at;
            out.push(resumed.clone());
            self.saved_end = Some(at);
            self.current = Some(resumed);
            self.bridge_until = None;
            return out;
        }
        self.bridge_until = None;
        let (suggestion, confidence) =
            suggestion.map_or((None, 0.0), |g| (Some(g.target), g.confidence));
        self.current =
            Some(Interval { start, end: at, state, context, suggestion, confidence, source });
        self.saved_end = None;
        out
    }

    /// Idle since `since`: if a stay in one context was split because its
    /// carried guess ended, the part before the split was idle from then on
    /// too. It may be saved already, so what replaces it is handed out.
    fn take_back(&mut self, since: Millis, out: &mut Vec<Interval>) {
        let (Some(cur), Some(prev)) = (&self.current, &mut self.previous) else { return };
        if cur.state != ActivityState::Active
            || prev.state != ActivityState::Active
            || prev.end != cur.start
            || since >= prev.end
            || !prev.context.same_as(&cur.context)
        {
            return;
        }
        let start = since.max(prev.start);
        let idle = Interval {
            start,
            end: prev.end,
            state: ActivityState::Idle,
            context: Context::default(),
            suggestion: None,
            confidence: 0.0,
            source: GuessSource::default(),
        };
        prev.end = start;
        if !prev.is_empty() {
            out.push(prev.clone());
        }
        out.push(idle);
    }

    /// Closes the open interval at `end` (e.g. on quit).
    pub fn close(&mut self, end: Millis) -> Vec<Interval> {
        let mut out = Vec::new();
        self.finish(end, &mut out);
        self.previous = None;
        out
    }

    fn finish(&mut self, end: Millis, out: &mut Vec<Interval>) {
        let Some(mut cur) = self.current.take() else { return };
        cur.end = end.max(cur.start);
        if cur.len() >= self.min_ms {
            out.push(cur.clone());
            self.previous = Some(cur);
            self.bridge_until = None;
        } else if self.previous.as_ref().is_some_and(|p| p.end == cur.start) {
            // A dropped blip right after a kept interval: that one may go on.
            self.bridge_until = Some(cur.end);
        } else {
            self.previous = None;
        }
        self.saved_end = None;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ProjectId;
    use crate::context::{ContextKey, ContextKind};
    use crate::context::{Guess, GuessSource};

    fn ctx(label: &str) -> Context {
        Context {
            app: "app".into(),
            app_name: "App".into(),
            keys: vec![ContextKey::new(ContextKind::Host, label)],
            label: label.into(),
        }
    }

    fn active(label: &str) -> Activity {
        Activity::Active { context: ctx(label), suggestion: None }
    }

    const S: Millis = SECOND;

    fn spans(v: &[Interval]) -> Vec<(Millis, Millis, String)> {
        v.iter().map(|i| (i.start / S, i.end / S, i.context.label.clone())).collect()
    }

    #[test]
    fn identical_observations_extend_one_interval() {
        let mut c = Consolidator::new(10 * S, 3 * MINUTE, MINUTE);
        assert!(c.update(0, active("a")).is_empty());
        assert!(c.update(5 * S, active("a")).is_empty(), "too short to save yet");
        assert_eq!(spans(&c.update(15 * S, active("a"))), [(0, 15, "a".into())]);
        assert!(c.update(30 * S, active("a")).is_empty(), "checkpoint not due");
        assert_eq!(spans(&c.update(80 * S, active("a"))), [(0, 80, "a".into())]);
        assert_eq!(c.current().unwrap().start, 0);
    }

    #[test]
    fn switching_closes_and_opens() {
        let mut c = Consolidator::new(10 * S, 3 * MINUTE, MINUTE);
        c.update(0, active("a"));
        c.update(20 * S, active("a"));
        assert_eq!(spans(&c.update(40 * S, active("b"))), [(0, 40, "a".into())]);
        assert_eq!(spans(&c.close(100 * S)), [(40, 100, "b".into())]);
    }

    #[test]
    fn short_blips_are_dropped_and_bridged() {
        let mut c = Consolidator::new(10 * S, 3 * MINUTE, MINUTE);
        c.update(0, active("a"));
        assert_eq!(spans(&c.update(60 * S, active("b"))), [(0, 60, "a".into())]);
        // b lasted 3 s; back to a: a continues from 0.
        assert_eq!(spans(&c.update(63 * S, active("a"))), [(0, 63, "a".into())]);
        assert_eq!(spans(&c.close(120 * S)), [(0, 120, "a".into())]);
    }

    #[test]
    fn short_blip_to_a_third_context_is_just_dropped() {
        let mut c = Consolidator::new(10 * S, 3 * MINUTE, MINUTE);
        c.update(0, active("a"));
        c.update(60 * S, active("b"));
        assert!(c.update(63 * S, active("c")).is_empty(), "b dropped, a already saved");
        assert_eq!(spans(&c.close(90 * S)), [(63, 90, "c".into())]);
    }

    #[test]
    fn idle_is_backdated_to_the_last_input() {
        let mut c = Consolidator::new(10 * S, 3 * MINUTE, MINUTE);
        // Polls keep seeing "a" until the idle threshold passes.
        for t in [0, 60, 120, 180, 240, 300, 360] {
            c.update(t * S, active("a"));
        }
        let out = c.update(400 * S, Activity::Idle { since: 100 * S });
        assert_eq!(spans(&out), [(0, 100, "a".into())]);
        let out = c.update(500 * S, active("a"));
        assert_eq!(out.len(), 1);
        assert_eq!(
            (out[0].start / S, out[0].end / S, out[0].state),
            (100, 500, ActivityState::Idle)
        );
    }

    #[test]
    fn away_closes_and_records_nothing() {
        let mut c = Consolidator::new(10 * S, 3 * MINUTE, MINUTE);
        c.update(0, active("a"));
        assert_eq!(spans(&c.update(30 * S, Activity::Away)), [(0, 30, "a".into())]);
        assert!(c.current().is_none());
        assert!(c.update(40 * S, Activity::Away).is_empty());
        // Returning to the same context after being away starts afresh.
        c.update(50 * S, active("a"));
        assert_eq!(c.current().unwrap().start, 50 * S);
    }

    #[test]
    fn a_long_gap_ends_the_interval_where_it_was_last_seen() {
        let mut c = Consolidator::new(10 * S, 3 * MINUTE, MINUTE);
        c.update(0, active("a"));
        c.update(30 * S, active("a"));
        // No observation for an hour (suspended): a ends at 30 s.
        let out = c.update(3630 * S, active("a"));
        assert_eq!(spans(&out), [(0, 30, "a".into())]);
        assert_eq!(c.current().unwrap().start, 3630 * S);
    }

    #[test]
    fn suggestions_follow_the_latest_observation() {
        let mut c = Consolidator::new(10 * S, 3 * MINUTE, MINUTE);
        c.update(0, active("a"));
        let t = Target::Project(ProjectId(3));
        let out = c.update(20 * S, guessed(t, 0.7, GuessSource::Exact));
        assert_eq!(out[0].suggestion, Some(t));
        assert_eq!(out[0].confidence, 0.7);
    }

    fn guessed(target: Target, confidence: f64, source: GuessSource) -> Activity {
        let key = ContextKey::new(ContextKind::Host, "wsp.local");
        let guess = Guess { target, confidence, source, key };
        Activity::Active { context: ctx("a"), suggestion: Some(guess) }
    }

    /// The last version of every interval, by start.
    fn saved(updates: impl IntoIterator<Item = Interval>) -> Vec<Interval> {
        let map: std::collections::BTreeMap<Millis, Interval> =
            updates.into_iter().map(|i| (i.start, i)).collect();
        map.into_values().collect()
    }

    #[test]
    fn an_interval_ends_when_its_carried_guess_does() {
        let mut c = Consolidator::new(10 * S, 3 * MINUTE, MINUTE);
        let t = Target::Project(ProjectId(3));
        let mut out = Vec::new();
        for at in (0..=600).step_by(30) {
            out.extend(c.update(
                at * S,
                if at <= 180 { guessed(t, 0.4, GuessSource::Carry) } else { active("a") },
            ));
        }
        out.extend(c.close(600 * S));
        let out = saved(out);
        assert_eq!(spans(&out), [(0, 210, "a".into()), (210, 600, "a".into())]);
        assert_eq!((out[0].suggestion, out[0].source), (Some(t), GuessSource::Carry));
        assert_eq!((out[1].suggestion, out[1].source), (None, GuessSource::Exact));
    }

    #[test]
    fn walking_away_takes_back_carried_time_too() {
        let t = Target::Project(ProjectId(3));
        // The last input was at `since`; idle is noticed 5 minutes later.
        for since in [0, 60] {
            let mut c = Consolidator::new(10 * S, 3 * MINUTE, MINUTE);
            let mut out = Vec::new();
            for at in (0..since + 300).step_by(10) {
                let carried = at <= 180;
                out.extend(c.update(
                    at * S,
                    if carried { guessed(t, 0.4, GuessSource::Carry) } else { active("a") },
                ));
            }
            for at in [since + 300, since + 360] {
                out.extend(c.update(at * S, Activity::Idle { since: since * S }));
            }
            out.extend(c.close((since + 400) * S));
            let out = saved(out);
            let active: Vec<_> = out
                .iter()
                .filter(|i| i.state == ActivityState::Active)
                .map(|i| (i.start / S, i.end / S))
                .collect();
            assert_eq!(active, if since == 0 { vec![] } else { vec![(0, since)] });
            let idle: Millis =
                out.iter().filter(|i| i.state == ActivityState::Idle).map(Interval::len).sum();
            assert_eq!(idle, 400 * S, "all of it, once");
        }
    }

    #[test]
    fn carrying_another_project_starts_a_new_interval() {
        let carry = |p| guessed(Target::Project(ProjectId(p)), 0.4, GuessSource::Carry);
        let mut c = Consolidator::new(10 * S, 3 * MINUTE, MINUTE);
        let mut out = c.update(0, carry(1));
        out.extend(c.update(90 * S, carry(1)));
        // Five seconds on project 2's site, then back.
        out.extend(c.update(175 * S, active("b")));
        out.extend(c.update(180 * S, carry(2)));
        out.extend(c.close(210 * S));
        let out: Vec<_> =
            saved(out).iter().map(|i| (i.start / S, i.end / S, i.suggestion)).collect();
        let project = |p| Some(Target::Project(ProjectId(p)));
        assert_eq!(out, [(0, 175, project(1)), (180, 210, project(2))]);
    }

    #[test]
    fn exact_guesses_still_extend_one_interval() {
        let mut c = Consolidator::new(10 * S, 3 * MINUTE, MINUTE);
        let t = Target::Project(ProjectId(3));
        let mut out = c.update(0, guessed(t, 0.7, GuessSource::Exact));
        out.extend(c.update(30 * S, active("a")));
        out.extend(c.update(60 * S, guessed(t, 0.7, GuessSource::Exact)));
        out.extend(c.close(90 * S));
        let out = saved(out);
        assert_eq!(spans(&out), [(0, 90, "a".into())]);
        assert_eq!((out[0].suggestion, out[0].source), (Some(t), GuessSource::Exact));
    }
}
