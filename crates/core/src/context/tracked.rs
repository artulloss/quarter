//! Project evidence derived from active timeline overlap with tracked time.

use std::collections::{BTreeMap, HashMap};

use super::{ActivityState, Association, ContextKey, ContextKind, Interval, Target, TrackedSpan};
use crate::{MINUTE, Millis, ProjectId};

const MIN_TRACKED: Millis = 10 * MINUTE;
const TIME_SCALE: f64 = (60 * MINUTE) as f64;
const MAX_TIME_SUPPORT: f64 = 12.0;
const MAX_DOMINANCE: f64 = 2.0;
const DECAY_WINDOW_MS: f64 = 30.0 * 86_400_000.0;

/// A union of overlapping tracked activity, with age applied per piece.
#[derive(Clone, Debug)]
pub struct TimeEvidence {
    pub key: ContextKey,
    pub project: ProjectId,
    pub millis: Millis,
    pub decayed_millis: f64,
}

/// "Forget": activity before `at` no longer teaches `key` and `project`
/// (`None`: any).
#[derive(Clone, Debug)]
pub struct Cutoff {
    pub key: Option<ContextKey>,
    pub project: Option<ProjectId>,
    pub at: Millis,
}

/// Latest cutoff per key and project, either of which may be "any".
struct CutoffIndex<'a>(HashMap<(Option<&'a ContextKey>, Option<ProjectId>), Millis>);

impl<'a> CutoffIndex<'a> {
    fn new(cutoffs: &'a [Cutoff]) -> Self {
        let mut latest = HashMap::new();
        for c in cutoffs {
            let at = latest.entry((c.key.as_ref(), c.project)).or_insert(c.at);
            *at = c.at.max(*at);
        }
        Self(latest)
    }

    /// Activity before this teaches nothing about `key` and `project`.
    fn before(&self, key: &'a ContextKey, project: ProjectId) -> Millis {
        if self.0.is_empty() {
            return Millis::MIN;
        }
        [(Some(key), Some(project)), (Some(key), None), (None, Some(project)), (None, None)]
            .iter()
            .filter_map(|k| self.0.get(k).copied())
            .max()
            .unwrap_or(Millis::MIN)
    }
}

/// Derives project-only evidence. Callers supply live sessions for one provider.
pub fn derive(intervals: &[Interval], tracked: &[TrackedSpan], now: Millis) -> Vec<TimeEvidence> {
    derive_since(intervals, tracked, now, &[])
}

pub fn derive_since(
    intervals: &[Interval],
    tracked: &[TrackedSpan],
    now: Millis,
    cutoffs: &[Cutoff],
) -> Vec<TimeEvidence> {
    let cutoffs = CutoffIndex::new(cutoffs);
    let mut pieces: BTreeMap<(ContextKey, ProjectId), Vec<(Millis, Millis)>> = BTreeMap::new();
    let mut ordered: Vec<_> = tracked.iter().collect();
    ordered.sort_by_key(|s| s.start);
    let mut activity: Vec<_> =
        intervals.iter().filter(|iv| iv.state == ActivityState::Active).collect();
    activity.sort_by_key(|iv| iv.start);
    let mut active = Vec::new();
    let mut next = 0;
    for iv in activity {
        while next < ordered.len() && ordered[next].start < iv.end {
            active.push(ordered[next]);
            next += 1;
        }
        active.retain(|s| s.end > iv.start);
        for span in &active {
            let start = iv.start.max(span.start);
            let end = iv.end.min(span.end).min(now);
            if end > start {
                // A task's page says what it is: nothing to learn.
                for key in iv.context.keys.iter().filter(|k| k.kind != ContextKind::Task) {
                    let start = start.max(cutoffs.before(key, span.project));
                    if end > start {
                        pieces.entry((key.clone(), span.project)).or_default().push((start, end));
                    }
                }
            }
        }
    }
    pieces
        .into_iter()
        .map(|((key, project), mut spans)| {
            spans.sort_unstable();
            let mut union: Vec<(Millis, Millis)> = Vec::new();
            for (start, end) in spans {
                if let Some(last) = union.last_mut()
                    && start <= last.1
                {
                    last.1 = last.1.max(end);
                } else {
                    union.push((start, end));
                }
            }
            let mut out = TimeEvidence { key, project, millis: 0, decayed_millis: 0.0 };
            for (start, end) in union {
                let ms = end - start;
                out.millis += ms;
                let rate = std::f64::consts::LN_2 / DECAY_WINDOW_MS;
                let fresh = (-(now - end).max(0) as f64 * rate).exp();
                out.decayed_millis += fresh * -(-(ms as f64) * rate).exp_m1() / rate;
            }
            out
        })
        .collect()
}

/// Adds ephemeral evidence without writing association rows. Explicit negative
/// feedback can only be overcome by explicit confirmations, never by time.
pub fn merge(mut rows: Vec<Association>, times: &[TimeEvidence], now: Millis) -> Vec<Association> {
    let rows_blocked: Vec<_> = rows.iter().filter(|a| a.wrong_block).map(|a| a.target).collect();
    for t in times.iter().filter(|t| t.millis >= MIN_TRACKED) {
        let target = Target::Project(t.project);
        let index = rows.iter().position(|a| a.key == t.key && a.target == target);
        let a = match index {
            Some(i) => &mut rows[i],
            None => {
                rows.push(Association::new(t.key.clone(), target, now));
                rows.last_mut().unwrap()
            }
        };
        let blocked = rows_blocked.contains(&target);
        if !blocked {
            let largest = times
                .iter()
                .filter(|other| other.key == t.key)
                .map(|other| other.decayed_millis)
                .fold(0.0_f64, f64::max);
            let runner_up = times
                .iter()
                .filter(|other| other.key == t.key && other.project != t.project)
                .map(|other| other.decayed_millis)
                .fold(0.0_f64, f64::max);
            let dominance = (MAX_DOMINANCE - runner_up / largest.max(1.0)).max(1.0);
            a.tracked_support = MAX_TIME_SUPPORT / MAX_DOMINANCE
                * dominance
                * (t.decayed_millis / largest.max(TIME_SCALE)).powi(2);
        }
    }
    rows
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::{Context, ContextKind, score};
    use crate::{MINUTE, ProjectId, TaskId};

    #[test]
    fn rejected_incidental_projects_do_not_hide_consistent_time() {
        let key = ContextKey::new(ContextKind::Host, "studio.example");
        let times: Vec<_> = [2400, 10, 10]
            .into_iter()
            .enumerate()
            .map(|(i, m)| TimeEvidence {
                key: key.clone(),
                project: ProjectId(i as u32),
                millis: m * MINUTE,
                decayed_millis: (m * MINUTE) as f64,
            })
            .collect();
        let rows = [1, 2]
            .into_iter()
            .map(|i| {
                let mut a = Association::new(key.clone(), Target::Project(ProjectId(i)), 0);
                a.positive = 3;
                a.negative = 3;
                a
            })
            .collect();
        let scores = score(std::slice::from_ref(&key), &merge(rows, &times, 0), 0);
        assert_eq!(scores[0].target, Target::Project(ProjectId(0)));
        assert!(scores[0].score >= 0.45);
    }

    #[test]
    fn wrong_blocks_all_context_keys_and_old_positive_never_hurts() {
        let host = ContextKey::new(ContextKind::Host, "studio.example");
        let workspace = ContextKey::new(ContextKind::Workspace, "studio");
        let target = Target::Project(ProjectId(1));
        let times: Vec<_> = [host.clone(), workspace.clone()]
            .into_iter()
            .map(|key| TimeEvidence {
                key,
                project: ProjectId(1),
                millis: 600 * MINUTE,
                decayed_millis: (600 * MINUTE) as f64,
            })
            .collect();
        let mut wrong = Association::new(host.clone(), target, 0);
        wrong.apply(crate::context::Feedback::Wrong, 0);
        assert!(merge(vec![wrong.clone()], &times, 0).iter().all(|a| a.tracked_support == 0.0));
        for _ in 0..4 {
            wrong.apply(crate::context::Feedback::Confirmed, 0);
        }
        assert!(!wrong.wrong_block);
        let now = 90 * 24 * 60 * MINUTE;
        let alone = merge(vec![], &times, now)[0].strength(now);
        let mut old = Association::new(host, target, 0);
        old.positive = 20;
        old.last_confirmed = Some(0);
        assert!(merge(vec![old], &times, now)[0].strength(now) >= alone);
    }

    #[test]
    #[ignore = "rebuild timing"]
    fn rebuild_timing() {
        let intervals: Vec<_> = (0..10500)
            .map(|i| Interval {
                start: i * MINUTE,
                end: (i + 1) * MINUTE,
                state: ActivityState::Active,
                context: Context {
                    keys: vec![ContextKey::new(ContextKind::Host, "studio.example")],
                    ..Context::default()
                },
                suggestion: None,
                confidence: 0.0,
                source: Default::default(),
            })
            .collect();
        let spans: Vec<_> = (0..600)
            .map(|i| TrackedSpan {
                start: i * 18 * MINUTE,
                end: (i * 18 + 17) * MINUTE,
                project: ProjectId((i % 5) as u32),
                task: TaskId(1),
            })
            .collect();
        let start = std::time::Instant::now();
        let result = derive(&intervals, &spans, 11000 * MINUTE);
        eprintln!("rebuild: {:?}, {} totals", start.elapsed(), result.len());
        assert_eq!(result.len(), 5);
    }

    #[test]
    fn cutoff_keeps_only_new_activity() {
        let key = ContextKey::new(ContextKind::Host, "studio.example");
        let iv = Interval {
            start: 0,
            end: 60 * MINUTE,
            state: ActivityState::Active,
            context: Context { keys: vec![key.clone()], ..Context::default() },
            suggestion: None,
            confidence: 0.0,
            source: Default::default(),
        };
        let span =
            TrackedSpan { start: 0, end: 60 * MINUTE, task: TaskId(1), project: ProjectId(1) };
        let out = derive_since(
            &[iv],
            &[span],
            60 * MINUTE,
            &[Cutoff { key: Some(key), project: Some(ProjectId(1)), at: 45 * MINUTE }],
        );
        assert_eq!(out[0].millis, 15 * MINUTE);
    }

    #[test]
    fn the_latest_matching_cutoff_applies() {
        let key = ContextKey::new(ContextKind::Host, "studio.example");
        let other = ContextKey::new(ContextKind::Host, "other.example");
        let iv = Interval {
            start: 0,
            end: 60 * MINUTE,
            state: ActivityState::Active,
            context: Context { keys: vec![key.clone()], ..Context::default() },
            suggestion: None,
            confidence: 0.0,
            source: Default::default(),
        };
        let span =
            TrackedSpan { start: 0, end: 60 * MINUTE, task: TaskId(1), project: ProjectId(1) };
        let cut = |key: Option<&ContextKey>, project: Option<u32>, at: Millis| Cutoff {
            key: key.cloned(),
            project: project.map(ProjectId),
            at: at * MINUTE,
        };
        let left = |cutoffs: &[Cutoff]| {
            let ivs = std::slice::from_ref(&iv);
            derive_since(ivs, &[span], 60 * MINUTE, cutoffs)
                .first()
                .map_or(0, |t| t.millis / MINUTE)
        };
        // Any key, any project, both or neither; the latest one counts.
        assert_eq!(left(&[cut(None, None, 10)]), 50);
        assert_eq!(left(&[cut(None, None, 10), cut(Some(&key), None, 20)]), 40);
        assert_eq!(left(&[cut(None, Some(1), 30), cut(Some(&key), None, 20)]), 30);
        assert_eq!(left(&[cut(Some(&key), Some(1), 60), cut(None, None, 10)]), 0);
        // Other keys and projects are not affected.
        assert_eq!(left(&[cut(Some(&other), None, 60), cut(Some(&key), Some(2), 60)]), 60);
    }

    #[test]
    fn long_durations_still_discriminate() {
        let key = ContextKey::new(ContextKind::Host, "studio.example");
        for (minutes, minimum) in
            [(vec![2400, 60], 0.45), (vec![240, 15, 15], 0.45), (vec![390, 18, 13, 9], 0.35)]
        {
            let times: Vec<_> = minutes
                .iter()
                .enumerate()
                .map(|(i, m)| TimeEvidence {
                    key: key.clone(),
                    project: ProjectId(i as u32),
                    millis: m * MINUTE,
                    decayed_millis: (m * MINUTE) as f64,
                })
                .collect();
            let mut a = Association::new(key.clone(), Target::Project(ProjectId(0)), 0);
            a.apply(crate::context::Feedback::Rejected, 0);
            let mut rows = vec![a];
            if minutes.len() == 4 {
                rows[0].negative = 0;
                rows[0].positive = 3;
                for project in [1, 2] {
                    let mut other =
                        Association::new(key.clone(), Target::Project(ProjectId(project)), 0);
                    other.positive = 1;
                    rows.push(other);
                }
            }
            let scored = score(std::slice::from_ref(&key), &merge(rows, &times, 0), 0);
            assert_eq!(scored[0].target, Target::Project(ProjectId(0)));
            assert!(scored[0].score >= minimum, "{}", scored[0].score);
        }
    }

    #[test]
    fn duration_scores_respect_ambiguity_and_feedback() {
        let key = ContextKey::new(ContextKind::Host, "studio.example");
        let a = Target::Project(ProjectId(1));
        let b = Target::Project(ProjectId(2));
        let evidence = |minutes, target| TimeEvidence {
            key: key.clone(),
            project: match target {
                Target::Project(p) => p,
                _ => unreachable!(),
            },
            millis: minutes * MINUTE,
            decayed_millis: (minutes * MINUTE) as f64,
        };
        let mut confirmation = Association::new(key.clone(), b, 0);
        confirmation.apply(crate::context::Feedback::Confirmed, 0);
        let rank = |times: &[TimeEvidence], rows: &[Association]| {
            score(std::slice::from_ref(&key), &merge(rows.to_vec(), times, 0), 0)
        };
        let times = [evidence(60, a), evidence(5, b)];
        let scored = rank(&times, &[confirmation.clone()]);
        assert_eq!(scored[0].target, a);
        assert!(scored[0].score > 0.3);
        assert!(rank(&[evidence(5, a)], &[]).is_empty());
        assert!(rank(&[evidence(240, a), evidence(240, b)], &[]).iter().all(|s| s.score < 0.3));
        assert!(
            rank(
                &[evidence(240, a), evidence(12, b), evidence(11, Target::Project(ProjectId(3)))],
                &[]
            )[0]
            .score
                > 0.3
        );
        confirmation.pinned = true;
        assert_eq!(rank(&times, &[confirmation])[0].target, b);
        let mut wrong = Association::new(key.clone(), a, 0);
        wrong.apply(crate::context::Feedback::Wrong, 0);
        assert!(rank(&[evidence(600, a)], &[wrong]).is_empty());
    }

    const PATH: &str = "studio.example/team/tool";

    /// The keys one code-host page has.
    fn page() -> [ContextKey; 4] {
        [
            ContextKey::new(ContextKind::Host, "studio.example"),
            ContextKey::new(ContextKind::Path, PATH),
            ContextKey::new(ContextKind::Repository, "team/tool"),
            ContextKey::new(ContextKind::Workspace, "tool"),
        ]
    }

    /// `hours` tracked on `project` with every one of `keys` in front.
    fn hours(keys: &[ContextKey], project: u32, hours: i64) -> Vec<TimeEvidence> {
        keys.iter()
            .map(|key| TimeEvidence {
                key: key.clone(),
                project: ProjectId(project),
                millis: hours * 60 * MINUTE,
                decayed_millis: (hours * 60 * MINUTE) as f64,
            })
            .collect()
    }

    #[test]
    fn a_pin_beats_hours_of_tracked_time_on_every_key() {
        let keys = page();
        let (pinned, tracked) = (Target::Project(ProjectId(1)), Target::Project(ProjectId(2)));
        let times = hours(&keys, 2, 100);
        assert_eq!(score(&keys, &merge(vec![], &times, 0), 0)[0].target, tracked);
        for key in &keys {
            let mut pin = Association::new(key.clone(), pinned, 0);
            pin.pinned = true;
            let scored = score(&keys, &merge(vec![pin], &times, 0), 0);
            assert_eq!(scored[0].target, pinned, "pin on {key:?}");
            assert!(scored[0].best.pinned);
        }
    }

    #[test]
    fn tracked_time_and_paired_choices_support_each_other() {
        use crate::context::Feedback::Confirmed;
        let key = [ContextKey::new(ContextKind::Host, "studio.example")];
        let (task, project) = (Target::Task(TaskId(1)), Target::Project(ProjectId(1)));
        // A start from the picker confirms the task and its project.
        let choice: Vec<_> = [task, project]
            .into_iter()
            .map(|t| {
                let mut a = Association::new(key[0].clone(), t, 0);
                a.apply(Confirmed, 0);
                a
            })
            .collect();
        let of = |times: &[TimeEvidence], target| {
            let scored = score(&key, &merge(choice.clone(), times, 0), 0);
            scored.iter().find(|s| s.target == target).map_or(0.0, |s| s.score)
        };
        let same = hours(&key, 1, 10);
        let other = hours(&key, 2, 10);
        // Time on the same project strengthens it and leaves the task alone.
        assert!(of(&same, project) > of(&[], project));
        assert_eq!(of(&same, task), of(&[], task));
        // Hours on another project outweigh one choice of this one, but
        // can't dilute the task that was chosen.
        assert!(of(&other, Target::Project(ProjectId(2))) > of(&other, project));
        assert_eq!(of(&other, task), of(&[], task));
    }

    #[test]
    fn overlap_is_unioned_and_idle_and_untracked_are_ignored() {
        let key = ContextKey::new(ContextKind::Host, "studio.example");
        let mut iv = Interval {
            start: 0,
            end: 60 * MINUTE,
            state: ActivityState::Active,
            context: Context { keys: vec![key], ..Context::default() },
            suggestion: None,
            confidence: 0.0,
            source: Default::default(),
        };
        let span =
            TrackedSpan { start: 0, end: 30 * MINUTE, task: TaskId(1), project: ProjectId(1) };
        let times = derive(&[iv.clone()], &[span, span], 60 * MINUTE);
        assert_eq!(times[0].millis, 30 * MINUTE);
        let moved = TrackedSpan { project: ProjectId(2), ..span };
        assert_eq!(derive(&[iv.clone()], &[moved], 60 * MINUTE)[0].project, ProjectId(2));
        let old = derive(&[iv.clone()], &[span], 30 * 24 * 60 * MINUTE);
        assert!(old[0].decayed_millis < old[0].millis as f64 * 0.51);
        assert!(derive(&[iv.clone()], &[], 0).is_empty());
        iv.state = ActivityState::Idle;
        assert!(derive(&[iv], &[span], 0).is_empty());
    }
}
