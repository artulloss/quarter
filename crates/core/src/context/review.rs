//! Activity timeline × tracked time → suggestions for Review Time.
//!
//! Stretches of activity whose context confidently points at a project are
//! joined (across short gaps) into blocks, then compared with the time that
//! was tracked:
//!
//! * no session covers part of a block → *untracked* time ("you appear to
//!   have worked on WSP between 2:15 and 3:00 PM without a timer");
//! * a session for another project covers it → possibly *misclassified*.
//!
//! A project carried over from an earlier context (see [`super::guess`]) only
//! supports the first: it is too weak to say that tracked time is wrong.
//!
//! These are hints, never facts: activity is not proof of billable work.
//! Every suggestion has to be confirmed by the user before anything changes.

use super::Target;
use super::guess::GuessSource;
use super::rank::MIN_CONFIDENCE;
use super::timeline::{ActivityState, Interval};
use crate::{MINUTE, Millis, ProjectId, TaskId};

/// Activity of the same project closer than this is one block.
pub const JOIN_GAP: Millis = 5 * MINUTE;
/// Shorter suggestions are not worth the user's attention.
pub const MIN_SUGGESTION: Millis = 15 * MINUTE;

/// A stretch of tracked time (a session, or the running timer).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TrackedSpan {
    pub start: Millis,
    pub end: Millis,
    pub task: TaskId,
    pub project: ProjectId,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SuggestionKind {
    /// Nothing was tracked.
    Untracked,
    /// Time was tracked on this other project.
    Misclassified { tracked: ProjectId, task: TaskId },
}

#[derive(Clone, Debug, PartialEq)]
pub struct ReviewSuggestion {
    pub start: Millis,
    pub end: Millis,
    /// The task when the whole block pointed at one, else the project.
    pub target: Target,
    pub project: ProjectId,
    /// Time-weighted average confidence of the activity, in `[0, 1]`.
    pub confidence: f64,
    /// The context seen most in the block, e.g. "wsp.local".
    pub label: String,
    pub kind: SuggestionKind,
}

struct Block {
    start: Millis,
    end: Millis,
    project: ProjectId,
    /// The task the first matched part points at (`Some(None)`: only a
    /// project); `None` while everything is carried over, which says nothing
    /// about tasks.
    task: Option<Option<TaskId>>,
    mixed_tasks: bool,
    weighted: f64,
    active: Millis,
    /// (label, ms) of the longest-seen context.
    label: (String, Millis),
}

/// Suggestions from `intervals` (any order) against `tracked`. `project_of`
/// resolves a task to its project; unknown targets are skipped.
pub fn suggest(
    intervals: &[Interval],
    tracked: &[TrackedSpan],
    project_of: impl Fn(TaskId) -> Option<ProjectId>,
    min_ms: Millis,
) -> Vec<ReviewSuggestion> {
    let matched = intervals.iter().filter(|i| i.source != GuessSource::Carry);
    let mut out = compare(intervals.iter(), tracked, &project_of, min_ms);
    out.retain(|s| s.kind == SuggestionKind::Untracked);
    out.extend(
        compare(matched, tracked, &project_of, min_ms)
            .into_iter()
            .filter(|s| s.kind != SuggestionKind::Untracked),
    );
    out.sort_by_key(|s| s.start);
    out
}

/// Both kinds of suggestions, whatever the guesses are based on.
fn compare<'a>(
    intervals: impl Iterator<Item = &'a Interval>,
    tracked: &[TrackedSpan],
    project_of: &impl Fn(TaskId) -> Option<ProjectId>,
    min_ms: Millis,
) -> Vec<ReviewSuggestion> {
    let mut pieces: Vec<&Interval> = intervals
        .filter(|i| {
            i.state == ActivityState::Active
                && i.suggestion.is_some()
                && i.confidence >= MIN_CONFIDENCE
                && !i.is_empty()
        })
        .collect();
    pieces.sort_by_key(|i| i.start);

    let mut blocks: Vec<Block> = Vec::new();
    for i in pieces {
        let (project, task) = match i.suggestion {
            Some(Target::Project(p)) => (p, None),
            Some(Target::Task(t)) => match project_of(t) {
                Some(p) => (p, Some(t)),
                None => continue,
            },
            None => continue,
        };
        let task = (i.source != GuessSource::Carry).then_some(task);
        let len = i.len();
        match blocks.last_mut() {
            Some(b) if b.project == project && i.start - b.end <= JOIN_GAP => {
                b.end = b.end.max(i.end);
                if b.task.is_none() {
                    b.task = task;
                } else if task.is_some() && b.task != task {
                    b.mixed_tasks = true;
                }
                b.weighted += i.confidence * len as f64;
                b.active += len;
                if len > b.label.1 {
                    b.label = (i.context.label.clone(), len);
                }
            }
            _ => blocks.push(Block {
                start: i.start,
                end: i.end,
                project,
                task,
                mixed_tasks: false,
                weighted: i.confidence * len as f64,
                active: len,
                label: (i.context.label.clone(), len),
            }),
        }
    }

    let mut spans: Vec<TrackedSpan> = tracked.iter().copied().filter(|s| s.end > s.start).collect();
    spans.sort_by_key(|s| s.start);

    let mut out = Vec::new();
    for b in blocks {
        let target = match (b.task.flatten(), b.mixed_tasks) {
            (Some(t), false) => Target::Task(t),
            _ => Target::Project(b.project),
        };
        let confidence = if b.active > 0 { b.weighted / b.active as f64 } else { 0.0 };
        let make = |start, end, kind| ReviewSuggestion {
            start,
            end,
            target,
            project: b.project,
            confidence,
            label: b.label.0.clone(),
            kind,
        };
        // Walk the block, splitting it at tracked spans.
        let mut cursor = b.start;
        for s in spans.iter().filter(|s| s.end > b.start && s.start < b.end) {
            let (from, to) = (s.start.max(b.start), s.end.min(b.end));
            if from > cursor && from - cursor >= min_ms {
                out.push(make(cursor, from, SuggestionKind::Untracked));
            }
            if s.project != b.project && to - from >= min_ms {
                out.push(make(
                    from,
                    to,
                    SuggestionKind::Misclassified { tracked: s.project, task: s.task },
                ));
            }
            cursor = cursor.max(to);
        }
        if b.end > cursor && b.end - cursor >= min_ms {
            out.push(make(cursor, b.end, SuggestionKind::Untracked));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::{Context, ContextKey, ContextKind, GuessSource};

    const WSP: ProjectId = ProjectId(1);
    const AMG: ProjectId = ProjectId(2);

    fn iv(
        start_min: i64,
        end_min: i64,
        target: Option<Target>,
        conf: f64,
        label: &str,
    ) -> Interval {
        Interval {
            start: start_min * MINUTE,
            end: end_min * MINUTE,
            state: ActivityState::Active,
            context: Context {
                app: "a".into(),
                app_name: "A".into(),
                keys: vec![ContextKey::new(ContextKind::Host, label)],
                label: label.into(),
            },
            suggestion: target,
            confidence: conf,
            source: GuessSource::Exact,
        }
    }

    fn project_of(t: TaskId) -> Option<ProjectId> {
        match t.0 {
            10 | 11 => Some(WSP),
            20 => Some(AMG),
            _ => None,
        }
    }

    fn span(a: i64, b: i64, task: u32, project: ProjectId) -> TrackedSpan {
        TrackedSpan { start: a * MINUTE, end: b * MINUTE, task: TaskId(task), project }
    }

    fn mins(s: &ReviewSuggestion) -> (i64, i64) {
        (s.start / MINUTE, s.end / MINUTE)
    }

    #[test]
    fn untracked_activity_is_suggested() {
        let p = Some(Target::Project(WSP));
        let ivs = [iv(0, 20, p, 0.6, "wsp.local"), iv(22, 45, p, 0.8, "wsp-theme")];
        let out = suggest(&ivs, &[], project_of, MIN_SUGGESTION);
        assert_eq!(out.len(), 1);
        assert_eq!(mins(&out[0]), (0, 45), "joined across a 2 min gap");
        assert_eq!(out[0].kind, SuggestionKind::Untracked);
        assert_eq!(out[0].label, "wsp-theme");
        assert!((out[0].confidence - (0.6 * 20.0 + 0.8 * 23.0) / 43.0).abs() < 1e-9);
    }

    #[test]
    fn carried_guesses_count_as_untracked_but_never_as_misfiled() {
        let p = Some(Target::Project(WSP));
        let carried =
            |a, b| Interval { source: GuessSource::Carry, ..iv(a, b, p, 0.5, "other.example") };
        let ivs = [iv(0, 20, p, 0.6, "wsp.local"), carried(20, 40)];
        let out = suggest(&ivs, &[], project_of, MIN_SUGGESTION);
        assert_eq!(out.iter().map(mins).collect::<Vec<_>>(), [(0, 40)]);
        assert_eq!(out[0].kind, SuggestionKind::Untracked);

        let elsewhere = [span(0, 40, 20, AMG)];
        let out = suggest(&ivs, &elsewhere, project_of, MIN_SUGGESTION);
        assert_eq!(out.iter().map(mins).collect::<Vec<_>>(), [(0, 20)]);
        assert!(matches!(out[0].kind, SuggestionKind::Misclassified { .. }));
        assert!(suggest(&[carried(0, 40)], &elsewhere, project_of, MIN_SUGGESTION).is_empty());
    }

    #[test]
    fn carried_guesses_leave_the_task_alone() {
        let task = |a, b| iv(a, b, Some(Target::Task(TaskId(10))), 0.6, "wsp.local");
        let carried = |a, b| Interval {
            source: GuessSource::Carry,
            ..iv(a, b, Some(Target::Project(WSP)), 0.5, "other.example")
        };
        for ivs in [
            vec![task(0, 20), carried(20, 22), task(22, 40)],
            vec![carried(0, 2), task(2, 40)],
            vec![task(0, 38), carried(38, 40)],
        ] {
            let out = suggest(&ivs, &[], project_of, MIN_SUGGESTION);
            assert_eq!((out.len(), mins(&out[0])), (1, (0, 40)));
            assert_eq!(out[0].target, Target::Task(TaskId(10)));
        }
        let out = suggest(&[carried(0, 20)], &[], project_of, MIN_SUGGESTION);
        assert_eq!(out[0].target, Target::Project(WSP));
    }

    #[test]
    fn tracked_time_is_subtracted() {
        let p = Some(Target::Project(WSP));
        let ivs = [iv(0, 120, p, 0.7, "wsp.local")];
        let tracked = [span(30, 60, 10, WSP)];
        let out = suggest(&ivs, &tracked, project_of, MIN_SUGGESTION);
        assert_eq!(out.iter().map(mins).collect::<Vec<_>>(), [(0, 30), (60, 120)]);
        assert!(out.iter().all(|s| s.kind == SuggestionKind::Untracked));
    }

    #[test]
    fn time_tracked_on_another_project_may_be_misclassified() {
        let ivs = [iv(0, 40, Some(Target::Project(WSP)), 0.7, "wsp.local")];
        let tracked = [span(0, 40, 20, AMG)];
        let out = suggest(&ivs, &tracked, project_of, MIN_SUGGESTION);
        assert_eq!(out.len(), 1);
        assert_eq!(out[0].kind, SuggestionKind::Misclassified { tracked: AMG, task: TaskId(20) });
    }

    #[test]
    fn weak_idle_short_and_far_apart_activity_is_ignored() {
        let p = Some(Target::Project(WSP));
        let mut idle = iv(0, 60, p, 0.9, "x");
        idle.state = ActivityState::Idle;
        let ivs = [
            idle,
            iv(60, 120, p, 0.1, "weak"),
            iv(120, 130, p, 0.9, "short"),
            iv(140, 150, p, 0.9, "far"),
            iv(150, 200, None, 0.0, "none"),
        ];
        assert!(suggest(&ivs, &[], project_of, MIN_SUGGESTION).is_empty());
    }

    #[test]
    fn one_task_throughout_suggests_the_task() {
        let t = Some(Target::Task(TaskId(10)));
        let out = suggest(&[iv(0, 30, t, 0.8, "a")], &[], project_of, MIN_SUGGESTION);
        assert_eq!(out[0].target, Target::Task(TaskId(10)));
        // Two tasks of the project: the project.
        let ivs = [iv(0, 20, t, 0.8, "a"), iv(20, 40, Some(Target::Task(TaskId(11))), 0.8, "b")];
        let out = suggest(&ivs, &[], project_of, MIN_SUGGESTION);
        assert_eq!(out[0].target, Target::Project(WSP));
    }
}
