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
//! Past activity is guessed again with what is known now ([`reguess`]), so
//! each answer the user gives also corrects the other suggestions. Ranges
//! already answered are cut out ([`without_settled`]).
//!
//! These are hints, never facts: activity is not proof of billable work.
//! Every suggestion has to be confirmed by the user before anything changes.

use super::assoc::{Association, score};
use super::guess::{Carryover, GuessSource, decide};
use super::rank::MIN_CONFIDENCE;
use super::timeline::{ActivityState, Interval};
use super::{ContextKey, ContextKind, Target};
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

/// The project behind a target; `None` for an unknown task.
fn project_in(
    target: Target,
    project_of: &impl Fn(TaskId) -> Option<ProjectId>,
) -> Option<ProjectId> {
    match target {
        Target::Project(p) => Some(p),
        Target::Task(t) => project_of(t),
    }
}

/// Marked wrong and not pinned since. Scoring alone would let a link that was
/// confirmed often enough survive "Not this".
fn blocked(a: &Association) -> bool {
    a.wrong_block && !a.pinned
}

/// `intervals` with the guesses that today's links would make, by start.
/// `links` returns the associations of some keys; `carry` is whether projects
/// are carried over at all.
///
/// A carried guess is only ever kept, while the activity it came from still
/// points at the same project. Intervals stored without one never gain one:
/// they were not cut where a carried guess ends.
pub fn reguess(
    intervals: &[Interval],
    links: impl Fn(&[ContextKey]) -> Vec<Association>,
    project_of: impl Fn(TaskId) -> Option<ProjectId>,
    carry: bool,
    now: Millis,
) -> Vec<Interval> {
    let mut out = intervals.to_vec();
    out.sort_by_key(|i| i.start);
    let mut last = Carryover::default();
    for i in &mut out {
        if i.state == ActivityState::Idle {
            last.clear();
            continue;
        }
        let keys = &i.context.keys;
        let all = links(keys);
        let usable: Vec<_> = all.iter().filter(|a| !blocked(a)).cloned().collect();
        let exact = decide(keys, &score(keys, &usable, now), &usable, None, now);
        let guess = match exact {
            Some(guess) => {
                if let Some(project) = project_in(guess.target, &project_of) {
                    last.note(project, &guess, i.end);
                }
                Some(guess)
            }
            None if carry && i.source == GuessSource::Carry => {
                // With the blocked links: they rule the carried project out.
                decide(keys, &[], &all, Some(&last), i.start)
                    .filter(|g| Some(g.target) == i.suggestion)
            }
            None => None,
        };
        (i.suggestion, i.confidence, i.source) = guess
            .map_or((None, 0.0, GuessSource::Exact), |g| (Some(g.target), g.confidence, g.source));
    }
    out
}

/// A range the user has answered a suggestion of `project` for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settled {
    pub project: ProjectId,
    pub start: Millis,
    pub end: Millis,
}

/// Removes settled ranges; what is left must reach `min_ms`.
pub fn without_settled(
    suggestions: Vec<ReviewSuggestion>,
    settled: &[Settled],
    min_ms: Millis,
) -> Vec<ReviewSuggestion> {
    let mut settled = settled.to_vec();
    settled.sort_by_key(|r| r.start);
    let mut out = Vec::new();
    for s in suggestions {
        let mut cursor = s.start;
        let mut keep = |start, end| {
            if end - start >= min_ms {
                out.push(ReviewSuggestion { start, end, ..s.clone() });
            }
        };
        let ranges = settled.iter().filter(|r| r.project == s.project);
        for r in ranges.filter(|r| r.end > s.start && r.start < s.end) {
            keep(cursor, r.start);
            cursor = cursor.max(r.end);
        }
        keep(cursor, s.end);
    }
    out
}

/// What a suggestion is based on.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Evidence {
    /// Links that made the guess.
    pub supporting: Vec<(ContextKey, Target)>,
    /// Non-App keys of contexts the project was only carried into.
    pub carried: Vec<ContextKey>,
}

/// The links behind `s`: every target of its project that the activity's keys
/// point at. An app counts only where nothing else does. `intervals` as
/// returned by [`reguess`].
pub fn evidence(
    s: &ReviewSuggestion,
    intervals: &[Interval],
    links: impl Fn(&[ContextKey]) -> Vec<Association>,
    project_of: impl Fn(TaskId) -> Option<ProjectId>,
    now: Millis,
) -> Evidence {
    let ours = |target| project_in(target, &project_of) == Some(s.project);
    let mut out = Evidence::default();
    for i in intervals.iter().filter(|i| {
        i.state == ActivityState::Active
            && i.start < s.end
            && i.end > s.start
            && i.suggestion.is_some_and(ours)
    }) {
        let keys = &i.context.keys;
        if i.source == GuessSource::Carry {
            // Carried guesses never say that tracked time is wrong.
            let counts = s.kind == SuggestionKind::Untracked;
            for key in keys.iter().filter(|k| counts && k.kind != ContextKind::App) {
                if !out.carried.contains(key) {
                    out.carried.push(key.clone());
                }
            }
            continue;
        }
        let mut found: Vec<_> = links(keys)
            .into_iter()
            .filter(|a| ours(a.target) && !blocked(a) && a.strength(now) > 0.0)
            .filter_map(|a| Some((keys.iter().position(|k| *k == a.key)?, a.target)))
            .collect();
        found.sort_unstable();
        let is_app = |n: usize| keys[n].kind == ContextKind::App;
        if found.iter().any(|(n, _)| !is_app(*n)) {
            found.retain(|(n, _)| !is_app(*n));
        }
        for (n, target) in found {
            let link = (keys[n].clone(), target);
            if !out.supporting.contains(&link) {
                out.supporting.push(link);
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::{Association, Context, ContextKey, ContextKind, Feedback, GuessSource};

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

    const NOW: Millis = 24 * 60 * MINUTE;
    const ON_WSP: Target = Target::Project(WSP);

    fn host(v: &str) -> ContextKey {
        ContextKey::new(ContextKind::Host, v)
    }

    fn link(key: &ContextKey, target: Target, feedback: &[Feedback]) -> Association {
        let mut a = Association::new(key.clone(), target, NOW);
        feedback.iter().for_each(|f| a.apply(*f, NOW));
        a
    }

    fn confirmed(key: &ContextKey, target: Target) -> Association {
        link(key, target, &[Feedback::Confirmed; 2])
    }

    fn lookup(links: &[Association]) -> impl Fn(&[ContextKey]) -> Vec<Association> + '_ {
        |keys| links.iter().filter(|a| keys.contains(&a.key)).cloned().collect()
    }

    fn again(intervals: &[Interval], links: &[Association]) -> Vec<Interval> {
        reguess(intervals, lookup(links), project_of, true, NOW)
    }

    fn carried(a: i64, b: i64, label: &str) -> Interval {
        Interval { source: GuessSource::Carry, ..iv(a, b, Some(ON_WSP), 0.5, label) }
    }

    fn untracked(a: i64, b: i64) -> ReviewSuggestion {
        ReviewSuggestion {
            start: a * MINUTE,
            end: b * MINUTE,
            target: ON_WSP,
            project: WSP,
            confidence: 0.5,
            label: String::new(),
            kind: SuggestionKind::Untracked,
        }
    }

    #[test]
    fn a_new_link_gives_old_activity_a_guess() {
        let ivs = [iv(0, 20, None, 0.0, "wsp.local")];
        let out = again(&ivs, &[confirmed(&host("wsp.local"), ON_WSP)]);
        assert_eq!((out[0].suggestion, out[0].source), (Some(ON_WSP), GuessSource::Exact));
        assert!(out[0].confidence >= MIN_CONFIDENCE);
    }

    #[test]
    fn a_wrong_link_no_longer_guesses() {
        let ivs = [iv(0, 20, Some(ON_WSP), 0.6, "wsp.local")];
        let mut feedback = vec![Feedback::Confirmed; 5];
        feedback.push(Feedback::Wrong);
        let wrong = link(&host("wsp.local"), ON_WSP, &feedback);
        assert!(wrong.strength(NOW) > 0.0, "the score alone would let it through");
        let out = again(&ivs, &[wrong]);
        assert_eq!((out[0].suggestion, out[0].confidence), (None, 0.0));
    }

    #[test]
    fn a_pinned_link_still_guesses() {
        let mut pinned = link(&host("wsp.local"), ON_WSP, &[Feedback::Wrong]);
        pinned.pinned = true;
        let out = again(&[iv(0, 20, None, 0.0, "wsp.local")], &[pinned]);
        assert_eq!(out[0].suggestion, Some(ON_WSP));
        assert!(out[0].confidence >= MIN_CONFIDENCE);
    }

    #[test]
    fn a_carried_guess_needs_its_origin() {
        let ivs = [iv(0, 20, Some(ON_WSP), 0.6, "wsp.local"), carried(20, 23, "other.example")];
        let good = confirmed(&host("wsp.local"), ON_WSP);
        let out = again(&ivs, std::slice::from_ref(&good));
        assert_eq!((out[1].suggestion, out[1].source), (Some(ON_WSP), GuessSource::Carry));

        let wrong = link(&host("wsp.local"), ON_WSP, &[Feedback::Confirmed, Feedback::Wrong]);
        assert_eq!(again(&ivs, &[wrong])[1].suggestion, None);
        // "Not this" where it was carried to, carrying off, or idle between.
        let here = link(&host("other.example"), ON_WSP, &[Feedback::Wrong]);
        assert_eq!(again(&ivs, &[good.clone(), here])[1].suggestion, None);
        let links = [good];
        let off = reguess(&ivs, lookup(&links), project_of, false, NOW);
        assert_eq!(off[1].suggestion, None);
        let idle = Interval { state: ActivityState::Idle, ..iv(20, 21, None, 0.0, "") };
        let ivs = [ivs[0].clone(), idle.clone(), carried(21, 23, "other.example")];
        let out = again(&ivs, &links);
        assert_eq!((&out[1], out[2].suggestion), (&idle, None));
    }

    #[test]
    fn unrecognized_activity_never_gains_a_carried_guess() {
        let ivs = [iv(0, 20, None, 0.0, "wsp.local"), iv(20, 80, None, 0.0, "other.example")];
        let out = again(&ivs, &[confirmed(&host("wsp.local"), ON_WSP)]);
        assert_eq!((out[0].suggestion, out[1].suggestion), (Some(ON_WSP), None));
    }

    #[test]
    fn a_settled_range_is_cut_out() {
        let cut = |project, a, b| {
            let settled = Settled { project, start: a * MINUTE, end: b * MINUTE };
            without_settled(vec![untracked(0, 60)], &[settled], MIN_SUGGESTION)
        };
        assert_eq!(cut(WSP, 0, 40), [untracked(40, 60)]);
        assert_eq!(cut(WSP, 20, 40), [untracked(0, 20), untracked(40, 60)]);
        assert_eq!(cut(WSP, 0, 50), []);
        assert_eq!(cut(AMG, 0, 40), [untracked(0, 60)]);
    }

    fn evidence_of(interval: Interval, links: &[Association]) -> Evidence {
        // Activity outside the suggestion, and for another project, says nothing.
        let ivs = [
            interval,
            iv(0, 20, Some(Target::Project(AMG)), 0.6, "amg.local"),
            iv(60, 80, Some(ON_WSP), 0.6, "later.example"),
        ];
        evidence(&untracked(0, 20), &ivs, lookup(links), project_of, NOW)
    }

    #[test]
    fn evidence_names_the_links_behind_it() {
        let path = ContextKey::new(ContextKind::Path, "wsp.local/admin");
        let app = ContextKey::new(ContextKind::App, "browser");
        let task = Target::Task(TaskId(10));
        let keys = [path.clone(), host("wsp.local"), app];
        let mut links: Vec<_> =
            keys.iter().flat_map(|k| [confirmed(k, ON_WSP), confirmed(k, task)]).collect();
        links.push(confirmed(&path, Target::Project(AMG)));
        links.push(confirmed(&host("later.example"), ON_WSP));
        links.push(confirmed(&host("amg.local"), ON_WSP));
        let mut interval = iv(0, 20, Some(ON_WSP), 0.6, "wsp.local");
        interval.context.keys = keys.to_vec();
        let found = evidence_of(interval, &links);
        let [path, host, _] = keys;
        assert_eq!(
            found.supporting,
            [(path.clone(), ON_WSP), (path, task), (host.clone(), ON_WSP), (host, task)]
        );
        assert_eq!(found.carried, []);
    }

    #[test]
    fn an_app_is_evidence_only_alone() {
        let app = ContextKey::new(ContextKind::App, "browser");
        let mut interval = iv(0, 20, Some(ON_WSP), 0.6, "wsp.local");
        interval.context.keys.push(app.clone());
        let found = evidence_of(interval, &[confirmed(&app, ON_WSP)]);
        assert_eq!(found.supporting, [(app, ON_WSP)]);
    }

    #[test]
    fn carried_evidence_is_the_stretchs_own_context() {
        let mut interval = carried(0, 20, "other.example");
        interval.context.keys.push(ContextKey::new(ContextKind::App, "browser"));
        let found = evidence_of(interval, &[confirmed(&host("other.example"), ON_WSP)]);
        assert_eq!(found, Evidence { supporting: vec![], carried: vec![host("other.example")] });
    }

    #[test]
    fn carried_contexts_are_no_evidence_that_time_is_misfiled() {
        let ivs = [iv(0, 20, Some(ON_WSP), 0.6, "wsp.local"), carried(20, 23, "other.example")];
        let links = [confirmed(&host("wsp.local"), ON_WSP)];
        let kind = SuggestionKind::Misclassified { tracked: AMG, task: TaskId(20) };
        let s = ReviewSuggestion { kind, ..untracked(0, 23) };
        let found = evidence(&s, &ivs, lookup(&links), project_of, NOW);
        assert_eq!(found.supporting, [(host("wsp.local"), ON_WSP)]);
        assert_eq!(found.carried, []);
    }
}
