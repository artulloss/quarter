//! The single-timer state machine.
//!
//! [`Tracker`] owns the only timer state in the application. Every transition is
//! a pure function of `(state, input, now)` and returns a [`TimerChange`]: the
//! session that was closed (if any) plus the new state. The storage layer applies
//! a `TimerChange` in one transaction, so "close previous session + start next
//! session" is atomic on disk as well as in memory.
//!
//! Time model
//! ----------
//! * Running timers store a *start timestamp*, never an incrementing counter.
//!   Elapsed time is always `now - started_at`.
//! * System sleep ends the running session at the moment of sleep
//!   ([`EndReason::SystemSleep`]) and moves the tracker to `Suspended`. On wake a
//!   new session for the same task starts at the wake timestamp. Sleep time is
//!   therefore never counted as worked time.
//! * Wall-clock adjustments (NTP, manual changes) are reconciled with
//!   [`reconcile_end`]: if a monotonic measurement of the session is available
//!   and disagrees with the wall clock by more than a tolerance, the monotonic
//!   duration wins. Time zones do not matter because everything is UTC.

use crate::{Millis, RoundingPolicy, SECOND, TaskId};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ActiveTimer {
    pub task_id: TaskId,
    pub started_at: Millis,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum TimerState {
    #[default]
    Idle,
    Running(ActiveTimer),
    /// The machine went to sleep while `task_id` was being tracked. The
    /// session up to `since` has already been recorded.
    Suspended {
        task_id: TaskId,
        since: Millis,
    },
}

impl TimerState {
    pub fn running(&self) -> Option<ActiveTimer> {
        match self {
            TimerState::Running(active) => Some(*active),
            _ => None,
        }
    }

    pub fn task_id(&self) -> Option<TaskId> {
        match self {
            TimerState::Idle => None,
            TimerState::Running(a) => Some(a.task_id),
            TimerState::Suspended { task_id, .. } => Some(*task_id),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum EndReason {
    /// The user stopped the timer.
    Stopped,
    /// The user started a different task.
    Switched,
    /// The system went to sleep.
    SystemSleep,
    /// Never recorded: the user added the entry with these times.
    Manual,
}

impl EndReason {
    pub fn as_str(self) -> &'static str {
        match self {
            EndReason::Stopped => "stopped",
            EndReason::Switched => "switched",
            EndReason::SystemSleep => "sleep",
            EndReason::Manual => "manual",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "stopped" => EndReason::Stopped,
            "switched" => EndReason::Switched,
            "sleep" => EndReason::SystemSleep,
            "manual" => EndReason::Manual,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Session {
    pub task_id: TaskId,
    pub started_at: Millis,
    pub ended_at: Millis,
    /// `ended_at - started_at`, never rounded.
    pub actual_ms: Millis,
    /// Billable duration produced by the configured [`RoundingPolicy`].
    pub rounded_ms: Millis,
    pub end_reason: EndReason,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiscardReason {
    /// Shorter than [`TrackerConfig::min_session_ms`] (e.g. an accidental
    /// double selection). Zero-length sessions always fall in this bucket.
    TooShort,
    /// The end timestamp is before the start timestamp and no monotonic
    /// measurement was available to recover the real duration.
    ClockWentBackwards,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClosedSession {
    Recorded(Session),
    Discarded { task_id: TaskId, started_at: Millis, ended_at: Millis, reason: DiscardReason },
}

/// The outcome of a state transition. Apply atomically.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TimerChange {
    pub closed: Option<ClosedSession>,
    pub state: TimerState,
}

impl TimerChange {
    pub fn recorded(&self) -> Option<&Session> {
        match &self.closed {
            Some(ClosedSession::Recorded(s)) => Some(s),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TimerError {
    /// `stop`/`suspend` called while nothing is running.
    NotRunning,
    /// `resume` called while not suspended.
    NotSuspended,
    /// `start` called for the task that is already running; nothing changed.
    AlreadyTracking,
}

impl std::fmt::Display for TimerError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            TimerError::NotRunning => "no timer is running",
            TimerError::NotSuspended => "timer is not suspended",
            TimerError::AlreadyTracking => "task is already being tracked",
        })
    }
}

impl std::error::Error for TimerError {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TrackerConfig {
    pub rounding: RoundingPolicy,
    /// Sessions shorter than this are discarded instead of recorded.
    /// Values below 1 ms are treated as 1 ms so zero-length sessions can never
    /// be stored.
    pub min_session_ms: Millis,
}

impl Default for TrackerConfig {
    fn default() -> Self {
        Self { rounding: RoundingPolicy::default(), min_session_ms: 5 * SECOND }
    }
}

#[derive(Debug)]
pub struct Tracker {
    state: TimerState,
    config: TrackerConfig,
}

impl Tracker {
    pub fn new(config: TrackerConfig, restored: TimerState) -> Self {
        Self { state: restored, config }
    }

    pub fn state(&self) -> TimerState {
        self.state
    }

    pub fn config(&self) -> &TrackerConfig {
        &self.config
    }

    /// Applies to sessions closed from now on; recorded sessions keep the
    /// rounding they were recorded with.
    pub fn set_config(&mut self, config: TrackerConfig) {
        self.config = config;
    }

    /// Elapsed milliseconds of the running session, clamped at zero.
    pub fn elapsed(&self, now: Millis) -> Option<Millis> {
        self.state.running().map(|a| (now - a.started_at).max(0))
    }

    /// Starts tracking `task_id`. If another task is running it is closed with
    /// [`EndReason::Switched`] in the same change.
    pub fn start(&mut self, task_id: TaskId, now: Millis) -> Result<TimerChange, TimerError> {
        let closed = match self.state {
            TimerState::Running(active) if active.task_id == task_id => {
                return Err(TimerError::AlreadyTracking);
            }
            TimerState::Running(active) => Some(self.close(active, now, EndReason::Switched)),
            TimerState::Idle | TimerState::Suspended { .. } => None,
        };
        Ok(self.commit(closed, TimerState::Running(ActiveTimer { task_id, started_at: now })))
    }

    /// Stops the running (or suspended) timer.
    pub fn stop(&mut self, now: Millis) -> Result<TimerChange, TimerError> {
        let closed = match self.state {
            TimerState::Idle => return Err(TimerError::NotRunning),
            TimerState::Running(active) => Some(self.close(active, now, EndReason::Stopped)),
            // The pre-sleep portion was already recorded at suspend time.
            TimerState::Suspended { .. } => None,
        };
        Ok(self.commit(closed, TimerState::Idle))
    }

    /// The system is about to sleep: record the session up to `now`.
    pub fn suspend(&mut self, now: Millis) -> Result<TimerChange, TimerError> {
        let TimerState::Running(active) = self.state else {
            return Err(TimerError::NotRunning);
        };
        let closed = self.close(active, now, EndReason::SystemSleep);
        let state = TimerState::Suspended { task_id: active.task_id, since: now };
        Ok(self.commit(Some(closed), state))
    }

    /// The system woke up: continue the suspended task as a new session.
    pub fn resume(&mut self, now: Millis) -> Result<TimerChange, TimerError> {
        let TimerState::Suspended { task_id, .. } = self.state else {
            return Err(TimerError::NotSuspended);
        };
        Ok(self.commit(None, TimerState::Running(ActiveTimer { task_id, started_at: now })))
    }

    fn commit(&mut self, closed: Option<ClosedSession>, state: TimerState) -> TimerChange {
        self.state = state;
        TimerChange { closed, state }
    }

    fn close(&self, active: ActiveTimer, ended_at: Millis, end_reason: EndReason) -> ClosedSession {
        let ActiveTimer { task_id, started_at } = active;
        if ended_at < started_at {
            let reason = DiscardReason::ClockWentBackwards;
            return ClosedSession::Discarded { task_id, started_at, ended_at, reason };
        }
        let actual_ms = ended_at - started_at;
        if actual_ms < self.config.min_session_ms.max(1) {
            let reason = DiscardReason::TooShort;
            return ClosedSession::Discarded { task_id, started_at, ended_at, reason };
        }
        ClosedSession::Recorded(Session {
            task_id,
            started_at,
            ended_at,
            actual_ms,
            rounded_ms: self.config.rounding.apply(actual_ms),
            end_reason,
        })
    }
}

/// Chooses the end timestamp for a session given the wall clock and, when the
/// session was started in this process, a monotonic measurement of how long it
/// has been running. Returns `(end, clock_adjustment_detected)`.
///
/// If the two disagree by more than `tolerance_ms`, the wall clock was adjusted
/// while the session ran (or the machine slept without us being notified — the
/// monotonic clock Rust uses on macOS does not advance during sleep). In both
/// cases `started_at + monotonic` is the more trustworthy end time.
pub fn reconcile_end(
    started_at: Millis,
    wall_now: Millis,
    monotonic_elapsed_ms: Option<Millis>,
    tolerance_ms: Millis,
) -> (Millis, bool) {
    match monotonic_elapsed_ms {
        Some(mono) => {
            let mono_end = started_at.saturating_add(mono.max(0));
            if (wall_now - mono_end).abs() > tolerance_ms {
                (mono_end, true)
            } else {
                (wall_now, false)
            }
        }
        None => (wall_now, false),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{HOUR, MINUTE};

    const T1: TaskId = TaskId(1);
    const T2: TaskId = TaskId(2);
    const T0: Millis = 1_764_000_000_000; // arbitrary fixed instant

    fn tracker() -> Tracker {
        Tracker::new(TrackerConfig::default(), TimerState::Idle)
    }

    #[test]
    fn start_from_idle_runs_without_closing_anything() {
        let mut t = tracker();
        let change = t.start(T1, T0).unwrap();
        assert_eq!(change.closed, None);
        assert_eq!(t.state(), TimerState::Running(ActiveTimer { task_id: T1, started_at: T0 }));
        assert_eq!(t.elapsed(T0 + 90 * SECOND), Some(90 * SECOND));
    }

    #[test]
    fn stop_records_actual_and_rounded() {
        let mut t = tracker();
        t.start(T1, T0).unwrap();
        let change = t.stop(T0 + 52 * MINUTE).unwrap();
        let s = change.recorded().unwrap();
        assert_eq!(s.actual_ms, 52 * MINUTE);
        assert_eq!(s.rounded_ms, 45 * MINUTE);
        assert_eq!(s.end_reason, EndReason::Stopped);
        assert_eq!(change.state, TimerState::Idle);
        assert_eq!(t.state(), TimerState::Idle);
    }

    #[test]
    fn switching_closes_previous_and_starts_next_atomically() {
        let mut t = tracker();
        t.start(T1, T0).unwrap();
        let change = t.start(T2, T0 + HOUR).unwrap();
        let s = change.recorded().unwrap();
        assert_eq!((s.task_id, s.started_at, s.ended_at), (T1, T0, T0 + HOUR));
        assert_eq!(s.end_reason, EndReason::Switched);
        assert_eq!(
            change.state,
            TimerState::Running(ActiveTimer { task_id: T2, started_at: T0 + HOUR })
        );
    }

    #[test]
    fn only_one_timer_can_be_active() {
        let mut t = tracker();
        for (i, task) in [T1, T2, T1, T2].into_iter().enumerate() {
            t.start(task, T0 + i as i64 * MINUTE).unwrap();
            assert_eq!(t.state().task_id(), Some(task));
        }
    }

    #[test]
    fn reselecting_running_task_is_a_noop() {
        let mut t = tracker();
        t.start(T1, T0).unwrap();
        assert_eq!(t.start(T1, T0 + HOUR), Err(TimerError::AlreadyTracking));
        assert_eq!(t.state().running().unwrap().started_at, T0);
    }

    #[test]
    fn zero_and_short_sessions_are_discarded() {
        let mut t = tracker();
        t.start(T1, T0).unwrap();
        let change = t.start(T2, T0).unwrap(); // zero-length
        assert!(matches!(
            change.closed,
            Some(ClosedSession::Discarded { reason: DiscardReason::TooShort, .. })
        ));
        let change = t.stop(T0 + 4_999).unwrap();
        assert!(change.recorded().is_none());
        assert_eq!(t.state(), TimerState::Idle);
    }

    #[test]
    fn min_session_of_zero_still_rejects_zero_length() {
        let config = TrackerConfig { min_session_ms: 0, ..Default::default() };
        let mut t = Tracker::new(config, TimerState::Idle);
        t.start(T1, T0).unwrap();
        assert!(t.stop(T0).unwrap().recorded().is_none());
        t.start(T1, T0).unwrap();
        assert_eq!(t.stop(T0 + 1).unwrap().recorded().unwrap().actual_ms, 1);
    }

    #[test]
    fn invalid_transitions_are_rejected_without_changing_state() {
        let mut t = tracker();
        assert_eq!(t.stop(T0), Err(TimerError::NotRunning));
        assert_eq!(t.suspend(T0), Err(TimerError::NotRunning));
        assert_eq!(t.resume(T0), Err(TimerError::NotSuspended));
        assert_eq!(t.state(), TimerState::Idle);
        t.start(T1, T0).unwrap();
        assert_eq!(t.resume(T0), Err(TimerError::NotSuspended));
        assert!(t.state().running().is_some());
    }

    #[test]
    fn clock_going_backwards_never_records_negative_time() {
        let mut t = tracker();
        t.start(T1, T0).unwrap();
        assert_eq!(t.elapsed(T0 - HOUR), Some(0));
        let change = t.stop(T0 - HOUR).unwrap();
        assert!(matches!(
            change.closed,
            Some(ClosedSession::Discarded { reason: DiscardReason::ClockWentBackwards, .. })
        ));
    }

    #[test]
    fn sleep_splits_the_session_and_excludes_sleep_time() {
        let mut t = tracker();
        t.start(T1, T0).unwrap();
        let sleep = t.suspend(T0 + 40 * MINUTE).unwrap();
        let s = sleep.recorded().unwrap();
        assert_eq!((s.actual_ms, s.end_reason), (40 * MINUTE, EndReason::SystemSleep));
        assert_eq!(sleep.state, TimerState::Suspended { task_id: T1, since: T0 + 40 * MINUTE });

        let wake = t.resume(T0 + 3 * HOUR).unwrap();
        assert_eq!(wake.closed, None);
        assert_eq!(
            wake.state,
            TimerState::Running(ActiveTimer { task_id: T1, started_at: T0 + 3 * HOUR })
        );
        let s = t.stop(T0 + 3 * HOUR + 20 * MINUTE).unwrap();
        assert_eq!(s.recorded().unwrap().actual_ms, 20 * MINUTE);
    }

    #[test]
    fn stop_or_switch_while_suspended() {
        let mut t = tracker();
        t.start(T1, T0).unwrap();
        t.suspend(T0 + HOUR).unwrap();
        let stop = t.stop(T0 + 2 * HOUR).unwrap();
        assert_eq!(stop.closed, None);
        assert_eq!(t.state(), TimerState::Idle);

        t.start(T1, T0).unwrap();
        t.suspend(T0 + HOUR).unwrap();
        let switch = t.start(T2, T0 + 2 * HOUR).unwrap();
        assert_eq!(switch.closed, None);
        assert_eq!(t.state().task_id(), Some(T2));
    }

    #[test]
    fn restored_state_continues_from_stored_timestamp() {
        let restored = TimerState::Running(ActiveTimer { task_id: T1, started_at: T0 });
        let mut t = Tracker::new(TrackerConfig::default(), restored);
        assert_eq!(t.elapsed(T0 + 2 * HOUR), Some(2 * HOUR));
        assert_eq!(t.stop(T0 + 2 * HOUR).unwrap().recorded().unwrap().actual_ms, 2 * HOUR);
    }

    #[test]
    fn reconcile_prefers_monotonic_when_wall_clock_jumped() {
        let tol = 60 * SECOND;
        // Agreement within tolerance: keep wall clock.
        assert_eq!(reconcile_end(T0, T0 + HOUR + 500, Some(HOUR), tol), (T0 + HOUR + 500, false));
        // Wall clock jumped forward 2h: trust monotonic.
        assert_eq!(reconcile_end(T0, T0 + 3 * HOUR, Some(HOUR), tol), (T0 + HOUR, true));
        // Wall clock jumped backwards: trust monotonic.
        assert_eq!(reconcile_end(T0, T0 - HOUR, Some(HOUR), tol), (T0 + HOUR, true));
        // No monotonic anchor (e.g. restored after restart): wall clock.
        assert_eq!(reconcile_end(T0, T0 + 5 * HOUR, None, tol), (T0 + 5 * HOUR, false));
    }

    #[test]
    fn end_reason_round_trips() {
        for r in [EndReason::Stopped, EndReason::Switched, EndReason::SystemSleep] {
            assert_eq!(EndReason::parse(r.as_str()), Some(r));
        }
        assert_eq!(EndReason::parse("bogus"), None);
    }
}
