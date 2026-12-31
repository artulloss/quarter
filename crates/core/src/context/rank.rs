//! Picker ordering.
//!
//! *Most Recent* is the catalog's own order (most recently tracked first), untouched. *Smart*
//! promotes a few tasks the current context points at with enough confidence, non-App pins first,
//! and leaves every other task in the Most Recent order. Both the combined score and at least one
//! direct task or unscaled project signal must clear the confidence threshold. Without a confident
//! match the result is exactly the Most Recent order, so Smart never shuffles the list on a hunch.
//!
//! A project-level association (a site that belongs to a project, but to no task in particular)
//! promotes the project's recently used tasks, ordered by recency and frequency. When none of them
//! has been used, the project itself is suggested instead. A non-App pinned project suggestion
//! stays above learned task promotions unless a task with a non-App pinned match was promoted.
//! A task whose own page was open goes above even those.

use std::collections::HashMap;

use super::assoc::{Match, Scored, TargetScores};
use super::guess::{Guess, GuessSource};
use super::{ContextKey, ContextKind, Target};
use crate::{Millis, ProjectId, Task, TaskId};

/// Promotion requires this combined score and at least one direct task or
/// unscaled project score at this level. Also the threshold for best_target.
pub const MIN_CONFIDENCE: f64 = 0.3;
/// A project-level match counts this much for each of its tasks.
const PROJECT_FACTOR: f64 = 0.85;
/// At most this many tasks move up.
pub const MAX_PROMOTED: usize = 5;
const DAY: f64 = 86_400_000.0;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Ordering {
    /// The existing order: most recently tracked first.
    #[default]
    MostRecent,
    /// Context, recency and frequency.
    Smart,
}

impl Ordering {
    pub fn key(self) -> &'static str {
        match self {
            Ordering::MostRecent => "recent",
            Ordering::Smart => "smart",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        [Ordering::MostRecent, Ordering::Smart].into_iter().find(|o| o.key() == s)
    }

    pub fn label(self) -> &'static str {
        match self {
            Ordering::MostRecent => "Most Recent",
            Ordering::Smart => "Smart",
        }
    }
}

/// How a task has been used lately.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Usage {
    pub last_used: Millis,
    /// Sessions in the recent window (e.g. 30 days).
    pub count: u32,
}

/// Why something was suggested: shown next to it.
#[derive(Clone, Debug, PartialEq)]
pub struct Reason {
    pub key: ContextKey,
    pub score: f64,
    /// The association was with the project, not this task.
    pub via_project: bool,
    pub pinned: bool,
    /// Whether the context matched, or the project was carried over. Then
    /// `key` belongs to an earlier context, and feedback must not touch it.
    pub source: GuessSource,
}

impl Reason {
    fn from(s: &Scored, via_project: bool) -> Self {
        Self {
            key: s.best.key.clone(),
            score: s.score,
            via_project,
            pinned: s.best.pinned,
            source: GuessSource::Exact,
        }
    }

    /// Short text for the row, e.g. "wsp.local".
    pub fn label(&self) -> String {
        if self.source == GuessSource::Carry {
            return format!("just now: {}", self.key.label());
        }
        let pin = if self.pinned { "Pinned · " } else { "" };
        format!("{pin}{}", self.key.label())
    }
}

/// The picker's order for an empty query.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SmartOrder {
    /// Indices into the task slice it was computed from.
    pub order: Vec<u32>,
    /// Promoted tasks and why.
    pub reasons: HashMap<TaskId, Reason>,
    /// A project to suggest (shown above the tasks) when the context points
    /// at a project but at none of its recent tasks.
    pub project: Option<(ProjectId, Reason)>,
}

impl SmartOrder {
    /// The order with nothing promoted.
    pub fn most_recent(tasks: &[Task]) -> Self {
        Self { order: (0..tasks.len() as u32).collect(), ..Self::default() }
    }

    pub fn promoted(&self) -> usize {
        self.reasons.len()
    }

    /// The same order over a newer task list: tasks are matched by id, new
    /// ones go after the known ones in their own order. Keeps the list
    /// still while the picker is open.
    pub fn remap(&self, old: &[Task], new: &[Task]) -> Self {
        let pos: HashMap<TaskId, u32> =
            new.iter().enumerate().map(|(i, t)| (t.id, i as u32)).collect();
        let mut seen = vec![false; new.len()];
        let mut order = Vec::with_capacity(new.len());
        for &i in &self.order {
            if let Some(&j) = old.get(i as usize).and_then(|t| pos.get(&t.id)) {
                seen[j as usize] = true;
                order.push(j);
            }
        }
        order.extend((0..new.len() as u32).filter(|&j| !seen[j as usize]));
        let reasons = self
            .reasons
            .iter()
            .filter(|(id, _)| pos.contains_key(id))
            .map(|(k, v)| (*k, v.clone()))
            .collect();
        Self { order, reasons, project: self.project.clone() }
    }
}

fn recency(usage: Option<&Usage>, now: Millis) -> f64 {
    usage.map_or(0.0, |u| 0.5f64.powf(((now - u.last_used) as f64 / DAY).max(0.0) / 7.0))
}

fn frequency(usage: Option<&Usage>) -> f64 {
    usage.map_or(0.0, |u| u.count as f64 / (u.count as f64 + 5.0))
}

fn priority_pinned(m: &Match) -> bool {
    m.pinned && m.key.kind != ContextKind::App
}

/// What goes above anything learned: a non-App pin, and above that the task's
/// own page.
fn priority(m: &Match) -> u8 {
    if m.is_page() { 2 } else { u8::from(priority_pinned(m)) }
}

/// Orders `tasks` (given in Most Recent order) for the current context.
pub fn smart_order(
    tasks: &[Task],
    usage: &HashMap<TaskId, Usage>,
    scores: &TargetScores,
    now: Millis,
) -> SmartOrder {
    if scores.is_empty() {
        return SmartOrder::most_recent(tasks);
    }
    // (rank, index, reason, priority)
    let mut picks: Vec<(f64, u32, Reason, u8)> = Vec::new();
    for (i, task) in tasks.iter().enumerate() {
        let direct = scores.tasks.get(&task.id);
        let project = scores.projects.get(&task.project_id);
        let d = direct.map_or(0.0, |s| s.score);
        let p = project.map_or(0.0, |s| s.score * PROJECT_FACTOR);
        let ctx = 1.0 - (1.0 - d) * (1.0 - p);
        // Paired task/project learning must not turn two weak signals into a promotion.
        let project_score = project.map_or(0.0, |s| s.score);
        if ctx < MIN_CONFIDENCE || (d < MIN_CONFIDENCE && project_score < MIN_CONFIDENCE) {
            continue;
        }
        let used = usage.get(&task.id);
        // A project-level match alone only vouches for tasks actually used.
        if d < MIN_CONFIDENCE && used.is_none() {
            continue;
        }
        let reason = match (direct, project) {
            (Some(_), Some(ps)) if p > d => Reason::from(ps, true),
            (Some(ds), _) => Reason::from(ds, false),
            (None, Some(ps)) => Reason::from(ps, true),
            (None, None) => continue,
        };
        let rank = 0.75 * ctx + 0.15 * recency(used, now) + 0.10 * frequency(used);
        let first = [direct, project].into_iter().flatten().map(|s| priority(&s.best)).max();
        picks.push((rank, i as u32, Reason { score: ctx, ..reason }, first.unwrap_or(0)));
    }
    // Either match can carry a non-App pin, regardless of the displayed reason.
    picks.sort_by(|a, b| b.3.cmp(&a.3).then(b.0.total_cmp(&a.0)).then(a.1.cmp(&b.1)));
    picks.truncate(MAX_PROMOTED);

    let mut order: Vec<u32> = picks.iter().map(|p| p.1).collect();
    let promoted: std::collections::HashSet<u32> = order.iter().copied().collect();
    order.extend((0..tasks.len() as u32).filter(|i| !promoted.contains(i)));
    let pinned_pick = picks.iter().any(|p| p.3 > 0);
    let reasons: HashMap<TaskId, Reason> =
        picks.into_iter().map(|(_, i, r, _)| (tasks[i as usize].id, r)).collect();

    let project = scores
        .projects
        .iter()
        .filter(|(pid, s)| {
            s.score >= MIN_CONFIDENCE
                && !reasons
                    .keys()
                    .any(|t| tasks.iter().any(|x| x.id == *t && x.project_id == **pid))
        })
        .max_by(|a, b| {
            priority_pinned(&a.1.best)
                .cmp(&priority_pinned(&b.1.best))
                .then(a.1.score.total_cmp(&b.1.score))
                .then(b.0.cmp(a.0))
        })
        // Keep an unused non-App pinned project above learned task promotions.
        .filter(|(_, s)| reasons.is_empty() || (priority_pinned(&s.best) && !pinned_pick))
        .map(|(pid, s)| (*pid, Reason::from(s, false)));
    SmartOrder { order, reasons, project }
}

/// The order for a context that points at nothing itself, with the project
/// carried over from an earlier one: as if it matched, but saying so.
pub fn promote_carried(
    tasks: &[Task],
    usage: &HashMap<TaskId, Usage>,
    guess: &Guess,
    now: Millis,
) -> SmartOrder {
    let best = Match { key: guess.key.clone(), score: guess.confidence, pinned: false };
    let scored = Scored { target: guess.target, score: guess.confidence, best };
    let mut order = smart_order(tasks, usage, &TargetScores::from_scored(vec![scored]), now);
    let reasons = order.reasons.values_mut().chain(order.project.as_mut().map(|(_, r)| r));
    for reason in reasons {
        reason.source = GuessSource::Carry;
    }
    order
}

/// The best target for a context, if confident: for activity intervals and
/// Review Time. A task when one stands out, else its project.
pub fn best_target(scored: &[Scored]) -> Option<(Target, f64)> {
    scored.first().filter(|s| s.score >= MIN_CONFIDENCE).map(|s| (s.target, s.score))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::assoc::{Association, score};

    const NOW: Millis = 1_800_000_000_000;

    fn task(id: u32, project: u32) -> Task {
        Task {
            id: TaskId(id),
            project_id: ProjectId(project),
            name: format!("t{id}"),
            project: format!("p{project}"),
            client: String::new(),
            mine: false,
            pending: false,
        }
    }

    fn tasks() -> Vec<Task> {
        // Most Recent order as storage returns it.
        vec![task(1, 9), task(2, 9), task(3, 7), task(4, 7), task(5, 8)]
    }

    fn scores(assocs: &[Association], keys: &[ContextKey]) -> TargetScores {
        TargetScores::from_scored(score(keys, assocs, NOW))
    }

    fn assoc(key: &ContextKey, target: Target, pos: u32) -> Association {
        let mut a = Association::new(key.clone(), target, NOW);
        a.positive = pos;
        a.last_confirmed = Some(NOW);
        a
    }

    fn ids(t: &[Task], o: &SmartOrder) -> Vec<u32> {
        o.order.iter().map(|&i| t[i as usize].id.0).collect()
    }

    fn used(pairs: &[(u32, Millis, u32)]) -> HashMap<TaskId, Usage> {
        pairs
            .iter()
            .map(|&(t, last, count)| (TaskId(t), Usage { last_used: last, count }))
            .collect()
    }

    fn carried(project: u32, confidence: f64) -> Guess {
        Guess {
            target: Target::Project(ProjectId(project)),
            confidence,
            source: GuessSource::Carry,
            key: ContextKey::new(ContextKind::Host, "wsp.local"),
        }
    }

    #[test]
    fn a_task_page_seen_part_of_the_time_ranks_above_pins() {
        let t = tasks();
        let page = ContextKey::task_page("teamwork", "42");
        let host = ContextKey::new(ContextKind::Host, "wsp.local");
        let part = |target, score, key: &ContextKey, pinned| Scored {
            target,
            score,
            best: Match { key: key.clone(), score, pinned },
        };
        let task = part(Target::Task(TaskId(5)), 0.5, &page, false);
        let usage = used(&[(3, NOW, 50)]);
        let order = |project| {
            let scores = TargetScores::from_scored(vec![task.clone(), project]);
            smart_order(&t, &usage, &scores, NOW)
        };
        let learned = order(part(Target::Project(ProjectId(7)), 0.9, &host, false));
        assert_eq!(ids(&t, &learned)[0], 5, "above what was learned");
        assert_eq!(learned.reasons[&TaskId(5)].label(), "task page");
        let pinned = order(part(Target::Project(ProjectId(7)), 0.9, &host, true));
        assert_eq!(ids(&t, &pinned)[0], 5, "above a pin");
        assert!(pinned.project.is_none());
    }

    #[test]
    fn a_carried_project_promotes_its_used_tasks_and_says_so() {
        let t = tasks();
        let o = promote_carried(&t, &used(&[(4, NOW, 3)]), &carried(7, 0.5), NOW);
        assert_eq!(ids(&t, &o), [4, 1, 2, 3, 5]);
        let reason = &o.reasons[&TaskId(4)];
        assert_eq!((reason.source, reason.via_project), (GuessSource::Carry, true));
        assert_eq!(reason.label(), "just now: wsp.local");
        assert!(o.project.is_none());
    }

    #[test]
    fn a_carried_project_without_used_tasks_is_suggested_itself() {
        let o = promote_carried(&tasks(), &HashMap::new(), &carried(7, 0.5), NOW);
        let (project, reason) = o.project.unwrap();
        assert_eq!((project, reason.source), (ProjectId(7), GuessSource::Carry));
        assert!(o.reasons.is_empty());
    }

    #[test]
    fn paired_learning_promotes_task_and_breaks_target_ties_project_first() {
        let t = tasks();
        let k = ContextKey::new(ContextKind::Host, "studio.example");
        let a =
            [assoc(&k, Target::Task(TaskId(4)), 1), assoc(&k, Target::Project(ProjectId(7)), 1)];
        let scored = score(std::slice::from_ref(&k), &a, NOW);
        assert_eq!(best_target(&scored), Some((Target::Project(ProjectId(7)), scored[0].score)));
        let s = TargetScores::from_scored(scored);
        let o = smart_order(&t, &HashMap::new(), &s, NOW);
        assert_eq!(ids(&t, &o), [4, 1, 2, 3, 5]);
        assert!(
            (o.reasons[&TaskId(4)].score - (1.0 - 0.66 * (1.0 - 0.34 * PROJECT_FACTOR))).abs()
                < 1e-9
        );
        assert!(!o.reasons[&TaskId(4)].via_project);
    }

    #[test]
    fn pinned_project_keeps_its_used_task_usable_and_other_project_task_below_threshold() {
        let t = tasks();
        let k = ContextKey::new(ContextKind::Host, "studio.example");
        let mut pin = assoc(&k, Target::Project(ProjectId(7)), 0);
        pin.pinned = true;
        for id in [1, 4] {
            let mut a = vec![pin.clone(), assoc(&k, Target::Task(TaskId(id)), 100)];
            if id == 1 {
                a.push(assoc(&k, Target::Project(ProjectId(9)), 100));
            }
            let scored = score(std::slice::from_ref(&k), &a, NOW);
            assert_eq!(best_target(&scored).unwrap().0, Target::Project(ProjectId(7)));
            let o = smart_order(&t, &used(&[(4, NOW, 1)]), &TargetScores::from_scored(scored), NOW);
            assert_eq!(ids(&t, &o), [4, 1, 2, 3, 5]);
            assert!(!o.reasons.contains_key(&TaskId(1)));
            assert!(o.reasons[&TaskId(4)].via_project);
        }
    }

    #[test]
    fn unused_pinned_project_stays_above_learned_task_promotions() {
        let t = tasks();
        let keys = [
            ContextKey::new(ContextKind::Path, "code.example/team/tool"),
            ContextKey::new(ContextKind::Repository, "team/tool"),
            ContextKey::new(ContextKind::Workspace, "tool"),
        ];
        let mut pin = assoc(&keys[2], Target::Project(ProjectId(7)), 0);
        pin.pinned = true;
        let mut a = vec![pin];
        for k in &keys {
            a.extend([
                assoc(k, Target::Task(TaskId(1)), 3),
                assoc(k, Target::Project(ProjectId(9)), 3),
            ]);
        }
        let o = smart_order(&t, &HashMap::new(), &scores(&a, &keys), NOW);
        assert!(o.reasons.contains_key(&TaskId(1)));
        assert_eq!(o.project.unwrap().0, ProjectId(7));
    }

    #[test]
    fn app_pin_does_not_suppress_workspace_learning() {
        let app = ContextKey::new(ContextKind::App, "com.example.editor");
        let ws = ContextKey::new(ContextKind::Workspace, "tool");
        let mut pin = assoc(&app, Target::Project(ProjectId(7)), 0);
        pin.pinned = true;
        let mut a = vec![
            assoc(&ws, Target::Task(TaskId(1)), 3),
            assoc(&ws, Target::Project(ProjectId(9)), 3),
        ];
        let alone = score(std::slice::from_ref(&ws), &a, NOW);
        a.push(pin);
        let together = score(&[app, ws], &a, NOW);
        assert_eq!(best_target(&together), best_target(&alone));
        for s in alone {
            assert_eq!(together.iter().find(|x| x.target == s.target).unwrap().score, s.score);
        }
    }

    #[test]
    fn pinned_priority_uses_both_matches_even_when_reason_is_unpinned() {
        let t = tasks();
        let k = ContextKey::new(ContextKind::Host, "shared.example");
        let a: Vec<_> = [7, 8]
            .into_iter()
            .map(|p| {
                let mut a = assoc(&k, Target::Project(ProjectId(p)), 0);
                a.pinned = true;
                a
            })
            .collect();
        let mut s = scores(&a, std::slice::from_ref(&k));
        for (id, value) in [(4, 0.8), (1, 0.99)] {
            let mut direct =
                score(std::slice::from_ref(&k), &[assoc(&k, Target::Task(TaskId(id)), 3)], NOW)
                    .remove(0);
            direct.score = value;
            s.tasks.insert(TaskId(id), direct);
        }
        let o = smart_order(&t, &HashMap::new(), &s, NOW);
        assert_eq!(o.order[0], 3);
        assert!(!o.reasons[&TaskId(4)].pinned);
        assert!(o.project.is_none());
    }

    #[test]
    fn app_pins_do_not_get_priority_over_specific_learning() {
        let t = vec![task(4, 7), task(1, 9)];
        let app = ContextKey::new(ContextKind::App, "com.example.editor");
        let ws = ContextKey::new(ContextKind::Workspace, "tool");
        for (target, used_task) in [
            (Target::Project(ProjectId(7)), false),
            (Target::Project(ProjectId(7)), true),
            (Target::Task(TaskId(4)), false),
        ] {
            let mut pin = assoc(&app, target, 0);
            pin.pinned = true;
            let mut a = vec![pin];
            for k in [&app, &ws] {
                a.extend([
                    assoc(k, Target::Task(TaskId(1)), 3),
                    assoc(k, Target::Project(ProjectId(9)), 3),
                ]);
            }
            let mut usage = HashMap::new();
            if used_task {
                // As stored: a start confirms the task and its project on every key.
                a[0].positive = 1;
                a.extend([
                    assoc(&ws, Target::Task(TaskId(4)), 1),
                    assoc(&ws, Target::Project(ProjectId(7)), 1),
                    assoc(&app, Target::Task(TaskId(4)), 1),
                ]);
                usage = used(&[(4, NOW, 1), (1, NOW, 3)]);
            }
            let o = smart_order(&t, &usage, &scores(&a, &[app.clone(), ws.clone()]), NOW);
            assert_eq!(ids(&t, &o)[0], 1);
            assert!(o.project.is_none());
        }
    }

    #[test]
    fn app_pin_still_works_when_app_is_the_only_key() {
        let t = vec![task(4, 7), task(1, 9)];
        let app = ContextKey::new(ContextKind::App, "com.example.editor");
        for target in [Target::Project(ProjectId(7)), Target::Task(TaskId(4))] {
            let mut pin = assoc(&app, target, 0);
            pin.pinned = true;
            let a = [
                pin,
                assoc(&app, Target::Task(TaskId(1)), 3),
                assoc(&app, Target::Project(ProjectId(9)), 3),
            ];
            let o = smart_order(&t, &HashMap::new(), &scores(&a, std::slice::from_ref(&app)), NOW);
            match target {
                Target::Project(p) => assert_eq!(o.project.unwrap().0, p),
                Target::Task(id) => {
                    assert_eq!(ids(&t, &o)[0], id.0);
                    assert!(o.reasons[&id].pinned);
                }
            }
        }
    }

    #[test]
    fn no_context_keeps_most_recent_order_exactly() {
        let t = tasks();
        let o = smart_order(&t, &HashMap::new(), &TargetScores::default(), NOW);
        assert_eq!(ids(&t, &o), [1, 2, 3, 4, 5]);
        assert!(o.reasons.is_empty() && o.project.is_none());
    }

    #[test]
    fn task_association_is_promoted_with_a_reason() {
        let t = tasks();
        let k = ContextKey::new(ContextKind::Workspace, "wsp-theme");
        let s = scores(&[assoc(&k, Target::Task(TaskId(4)), 3)], std::slice::from_ref(&k));
        let o = smart_order(&t, &HashMap::new(), &s, NOW);
        assert_eq!(ids(&t, &o), [4, 1, 2, 3, 5]);
        assert_eq!(o.reasons[&TaskId(4)].label(), "wsp-theme");
        assert!(!o.reasons[&TaskId(4)].via_project);
    }

    #[test]
    fn project_association_promotes_used_tasks_by_recency() {
        let t = tasks();
        let k = ContextKey::new(ContextKind::Host, "wsp.local");
        let s = scores(&[assoc(&k, Target::Project(ProjectId(7)), 3)], std::slice::from_ref(&k));
        let u = used(&[(3, NOW - 5 * DAY as Millis, 1), (4, NOW - 60_000, 1), (1, NOW, 9)]);
        let o = smart_order(&t, &u, &s, NOW);
        assert_eq!(ids(&t, &o), [4, 3, 1, 2, 5], "more recent task of the project first");
        assert!(o.reasons[&TaskId(3)].via_project);
        assert!(o.project.is_none());
    }

    #[test]
    fn project_without_used_tasks_is_suggested_itself() {
        let t = tasks();
        let k = ContextKey::new(ContextKind::Host, "amgardens.org");
        let s = scores(&[assoc(&k, Target::Project(ProjectId(8)), 3)], std::slice::from_ref(&k));
        let o = smart_order(&t, &HashMap::new(), &s, NOW);
        assert_eq!(ids(&t, &o), [1, 2, 3, 4, 5]);
        assert_eq!(o.project.as_ref().map(|p| p.0), Some(ProjectId(8)));
    }

    #[test]
    fn weak_or_generic_signals_promote_nothing() {
        let t = tasks();
        // Paired learning of an app-level key stays below the threshold.
        let k = ContextKey::new(ContextKind::App, "com.example.editor");
        let s = scores(
            &[assoc(&k, Target::Task(TaskId(5)), 2), assoc(&k, Target::Project(ProjectId(8)), 2)],
            std::slice::from_ref(&k),
        );
        let o = smart_order(&t, &used(&[(5, NOW, 1)]), &s, NOW);
        assert_eq!(ids(&t, &o), [1, 2, 3, 4, 5]);
        assert!(o.reasons.is_empty() && o.project.is_none());
        // A host shared by three projects is too ambiguous.
        let h = ContextKey::new(ContextKind::Host, "shared.example");
        let a: Vec<_> = [(7, 3), (8, 5), (9, 1)]
            .iter()
            .flat_map(|&(p, t)| {
                [
                    assoc(&h, Target::Project(ProjectId(p)), 100),
                    assoc(&h, Target::Task(TaskId(t)), 100),
                ]
            })
            .collect();
        let o = smart_order(&t, &used(&[(1, NOW, 1), (3, NOW, 1)]), &scores(&a, &[h]), NOW);
        assert_eq!(ids(&t, &o), [1, 2, 3, 4, 5]);
        assert!(o.reasons.is_empty() && o.project.is_none());
    }

    #[test]
    fn workspace_pin_beats_paired_learning_across_code_host_keys() {
        let t = tasks();
        let keys = [
            ContextKey::new(ContextKind::Path, "code.example/team/tool"),
            ContextKey::new(ContextKind::Repository, "team/tool"),
            ContextKey::new(ContextKind::Workspace, "tool"),
        ];
        let mut pin = assoc(&keys[2], Target::Project(ProjectId(7)), 0);
        pin.pinned = true;
        let mut a = vec![pin];
        for k in &keys {
            for target in [Target::Project(ProjectId(9)), Target::Task(TaskId(1))] {
                let learned = assoc(k, target, 100);
                assert!(learned.strength(NOW) > 0.95);
                a.push(learned);
            }
        }
        let scored = score(&keys, &a, NOW);
        assert_eq!(best_target(&scored).unwrap().0, Target::Project(ProjectId(7)));
        let o = smart_order(
            &t,
            &used(&[(1, NOW, 10), (4, NOW, 1)]),
            &TargetScores::from_scored(scored),
            NOW,
        );
        assert_eq!(o.order[0], 3);
        assert!(o.reasons.contains_key(&TaskId(4)));
    }

    #[test]
    fn promotion_is_capped() {
        let t: Vec<Task> = (1..=12).map(|i| task(i, 1)).collect();
        let k = ContextKey::new(ContextKind::Host, "big.example");
        let s = scores(&[assoc(&k, Target::Project(ProjectId(1)), 5)], std::slice::from_ref(&k));
        let u: HashMap<_, _> = (1..=12)
            .map(|i| (TaskId(i), Usage { last_used: NOW - i as Millis, count: 1 }))
            .collect();
        let o = smart_order(&t, &u, &s, NOW);
        assert_eq!(o.promoted(), MAX_PROMOTED);
    }

    #[test]
    fn remap_keeps_order_and_appends_new_tasks() {
        let old = tasks();
        let k = ContextKey::new(ContextKind::Workspace, "x");
        let s = scores(&[assoc(&k, Target::Task(TaskId(5)), 3)], std::slice::from_ref(&k));
        let o = smart_order(&old, &HashMap::new(), &s, NOW);
        // Task 2 disappeared, 6 is new, and the catalog reordered itself.
        let new = vec![task(6, 9), task(3, 7), task(1, 9), task(5, 8), task(4, 7)];
        let r = o.remap(&old, &new);
        assert_eq!(ids(&new, &r), [5, 1, 3, 4, 6]);
        assert!(r.reasons.contains_key(&TaskId(5)));
    }
}
