//! Remembered context → project/task associations and their scores.
//!
//! Deterministic, no model: an association's *strength* grows with explicit
//! confirmations (the user started that task while in that context) and, a
//! little, with repeated observations; rejections pull it down; it fades with
//! time since it was last confirmed. Derived tracked activity also supports
//! projects (never tasks); explicit Wrong feedback blocks that support. A pin wins.
//!
//! Scoring a context then weighs each key by its *specificity* (a repository
//! says more than a site, a site more than an app) and by how *exclusive*
//! the association is among targets of the same kind for the same key, and
//! combines the keys of one context as independent evidence (noisy-or), so
//! two agreeing signals score higher than either alone.
//!
//! A task's own page is certain rather than learned: [`add_page`] adds it
//! while scoring, and it silences everything else in its context.

use std::collections::HashMap;

use super::rank::MIN_CONFIDENCE;
use super::{ContextKey, ContextKind, Target};
use crate::{Millis, ProjectId, TaskId};

const DAY: f64 = 86_400_000.0;
/// Strength halves every this many days without a confirmation.
pub const HALF_LIFE_DAYS: f64 = 30.0;
/// Observations count for little, and only up to this many.
const MAX_OBSERVATIONS: u32 = 20;
const W_POSITIVE: f64 = 2.0;
const W_OBSERVATION: f64 = 0.25;
const W_NEGATIVE: f64 = 2.5;
/// Evidence at which strength is one half.
const SATURATION: f64 = 3.0;
/// Unpinned associations under a pin keep this share.
const UNDER_PIN: f64 = 0.2;

/// One remembered association.
#[derive(Clone, Debug, PartialEq)]
pub struct Association {
    pub key: ContextKey,
    pub target: Target,
    pub positive: u32,
    pub negative: u32,
    pub observations: u32,
    /// Last explicit confirmation (start from the picker, accepted
    /// suggestion, pin).
    pub last_confirmed: Option<Millis>,
    /// Last time it was touched in any way.
    pub last_seen: Millis,
    pub pinned: bool,
    /// Ephemeral, already age-decayed project evidence from tracked activity.
    pub tracked_support: f64,
    pub wrong_block: bool,
}

/// A feedback event to apply to the associations of some keys.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Feedback {
    /// The user chose this target in this context.
    Confirmed,
    /// The context was seen shortly before the user chose this target
    /// (reinforces existing associations only).
    Observed,
    /// The suggestion was passed over for another project.
    Rejected,
    /// The user said explicitly that this is wrong.
    Wrong,
}

impl Association {
    pub fn new(key: ContextKey, target: Target, now: Millis) -> Self {
        Self {
            key,
            target,
            positive: 0,
            negative: 0,
            observations: 0,
            last_confirmed: None,
            last_seen: now,
            pinned: false,
            tracked_support: 0.0,
            wrong_block: false,
        }
    }

    /// Applies one feedback event.
    pub fn apply(&mut self, feedback: Feedback, now: Millis) {
        self.last_seen = now;
        match feedback {
            Feedback::Confirmed => {
                self.positive += 1;
                self.last_confirmed = Some(now);
                if W_POSITIVE * self.positive as f64 > W_NEGATIVE * self.negative as f64 {
                    self.wrong_block = false;
                }
            }
            Feedback::Observed => self.observations = (self.observations + 1).min(10_000),
            Feedback::Rejected => self.negative += 1,
            Feedback::Wrong => {
                self.negative += 3;
                self.wrong_block = true;
                self.pinned = false;
            }
        }
    }

    /// Raw evidence before decay (≥ 0).
    fn evidence(&self) -> f64 {
        let support = W_POSITIVE * self.positive as f64
            + W_OBSERVATION * self.observations.min(MAX_OBSERVATIONS) as f64;
        (support - W_NEGATIVE * self.negative as f64).max(0.0)
    }

    /// How much this association is believed, in `[0, 1)`; 1 when pinned.
    pub fn strength(&self, now: Millis) -> f64 {
        if self.pinned {
            return 1.0;
        }
        if self.key.kind == ContextKind::Task {
            // Certain, unless the user said "Not this".
            return if self.wrong_block { 0.0 } else { 1.0 };
        }
        let since = self.last_confirmed.unwrap_or(self.last_seen);
        let age_days = ((now - since) as f64 / DAY).max(0.0);
        let decay = 0.5f64.powf(age_days / HALF_LIFE_DAYS);
        let e = self.evidence();
        let explicit = e / (e + SATURATION) * decay;
        let support = W_POSITIVE * self.positive as f64
            + W_OBSERVATION * self.observations.min(MAX_OBSERVATIONS) as f64;
        let unabsorbed = (W_NEGATIVE * self.negative as f64 - support).clamp(0.0, 1.0);
        let t = if self.wrong_block { 0.0 } else { (self.tracked_support - unabsorbed).max(0.0) };
        let time = t / (t + SATURATION);
        1.0 - (1.0 - explicit) * (1.0 - time)
    }
}

/// Adds that `key`, a task's own page, is about `task`, unless the user has
/// said "Not this" there. Never stored: the address says it every time.
pub fn add_page(assocs: &mut Vec<Association>, key: &ContextKey, task: TaskId, now: Millis) {
    let target = Target::Task(task);
    if !assocs.iter().any(|a| a.key == *key && a.target == target) {
        assocs.push(Association::new(key.clone(), target, now));
    }
}

/// How much a key of this kind can say about a project on its own.
pub fn specificity(kind: ContextKind) -> f64 {
    match kind {
        ContextKind::Task | ContextKind::Path | ContextKind::Repository => 1.0,
        ContextKind::Workspace => 0.95,
        ContextKind::Host => 0.85,
        ContextKind::Title => 0.6,
        ContextKind::App => 0.35,
    }
}

/// The evidence one key contributes to one target.
#[derive(Clone, Debug, PartialEq)]
pub struct Match {
    pub key: ContextKey,
    pub score: f64,
    pub pinned: bool,
}

impl Match {
    /// The target's own page was open.
    pub fn is_page(&self) -> bool {
        self.key.kind == ContextKind::Task
    }
}

/// A target's combined score for a context.
#[derive(Clone, Debug, PartialEq)]
pub struct Scored {
    pub target: Target,
    /// In `[0, 1]`.
    pub score: f64,
    /// The key that contributed most: shown as the reason.
    pub best: Match,
}

/// Scores every target that `keys` have associations with. `assocs` may
/// contain associations for other keys; they are ignored. Best first;
/// ties prefer projects, then lower ids, so activity attribution stays at
/// project level when a task and its project have equal evidence.
///
/// Next to a task's own page, no other key counts.
pub fn score(keys: &[ContextKey], assocs: &[Association], now: Millis) -> Vec<Scored> {
    let page = keys.iter().find(|k| {
        k.kind == ContextKind::Task && assocs.iter().any(|a| a.key == **k && a.strength(now) > 0.0)
    });
    let keys = page.map_or(keys, std::slice::from_ref);
    let context_pin =
        assocs.iter().any(|a| a.pinned && a.key.kind != ContextKind::App && keys.contains(&a.key));
    let mut by_target: HashMap<Target, (f64, Match)> = HashMap::new();
    for key in keys {
        let same: Vec<&Association> = assocs.iter().filter(|a| a.key == *key).collect();
        if same.is_empty() {
            continue;
        }
        let any_pin = context_pin || same.iter().any(|a| a.pinned);
        let strengths: Vec<f64> = same
            .iter()
            .map(|a| {
                let s = a.strength(now);
                if any_pin && !a.pinned { s * UNDER_PIN } else { s }
            })
            .collect();
        let mut totals = [0.0; 2];
        for (a, s) in same.iter().zip(&strengths) {
            totals[usize::from(matches!(a.target, Target::Task(_)))] += s;
        }
        for (a, s) in same.iter().zip(&strengths) {
            if *s <= 0.0 {
                continue;
            }
            // Exclusivity is within kind; pin suppression above spans both kinds.
            let total = totals[usize::from(matches!(a.target, Target::Task(_)))];
            let share = s / total;
            let contribution = (s * share * specificity(key.kind)).clamp(0.0, 1.0);
            if contribution <= 0.0 {
                continue;
            }
            let m = Match { key: key.clone(), score: contribution, pinned: a.pinned };
            let entry = by_target.entry(a.target).or_insert((1.0, m.clone()));
            entry.0 *= 1.0 - contribution;
            if contribution > entry.1.score {
                entry.1 = m;
            }
        }
    }
    let mut out: Vec<Scored> = by_target
        .into_iter()
        .map(|(target, (miss, best))| Scored { target, score: 1.0 - miss, best })
        .collect();
    out.sort_by(|a, b| b.score.total_cmp(&a.score).then(a.target.cmp(&b.target)));
    out
}

/// Context scores per task and per project, ready for ranking.
#[derive(Clone, Debug, Default)]
pub struct TargetScores {
    pub tasks: HashMap<TaskId, Scored>,
    pub projects: HashMap<ProjectId, Scored>,
}

impl TargetScores {
    pub fn from_scored(scored: Vec<Scored>) -> Self {
        let mut out = Self::default();
        for s in scored {
            match s.target {
                Target::Task(t) => {
                    out.tasks.insert(t, s);
                }
                Target::Project(p) => {
                    out.projects.insert(p, s);
                }
            }
        }
        out
    }

    pub fn is_empty(&self) -> bool {
        self.tasks.is_empty() && self.projects.is_empty()
    }

    /// The task whose own page was open, if any.
    pub fn page(&self) -> Option<&Scored> {
        self.tasks.values().find(|s| s.best.is_page())
    }

    /// Adds a task whose page was open a moment ago, if this context looks
    /// like the task's `project`: it says which of its tasks. Whether it did.
    pub fn follow_page(&mut self, page: &Scored, project: ProjectId) -> bool {
        let Target::Task(task) = page.target else { return false };
        let same = self.projects.get(&project).is_some_and(|s| s.score >= MIN_CONFIDENCE);
        let better = self.tasks.get(&task).is_some_and(|s| s.score >= page.score);
        if !same || better || self.page().is_some() {
            return false;
        }
        self.tasks.insert(task, page.clone());
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: Millis = 1_800_000_000_000;

    fn key(kind: ContextKind, v: &str) -> ContextKey {
        ContextKey::new(kind, v)
    }

    fn assoc(k: &ContextKey, target: Target, pos: u32, neg: u32) -> Association {
        let mut a = Association::new(k.clone(), target, NOW);
        a.positive = pos;
        a.negative = neg;
        a.last_confirmed = (pos > 0).then_some(NOW);
        a
    }

    const WSP: Target = Target::Project(ProjectId(1));
    const AMG: Target = Target::Project(ProjectId(2));
    const THEME: Target = Target::Task(TaskId(10));

    #[test]
    fn a_task_page_outweighs_everything_learned_or_pinned() {
        let page = ContextKey::task_page("teamwork", "42");
        let host = key(ContextKind::Host, "pm.example.com");
        let mut pinned = assoc(&host, AMG, 50, 0);
        pinned.pinned = true;
        let mut assocs = vec![pinned, assoc(&host, WSP, 50, 0)];
        let keys = [page.clone(), host];
        add_page(&mut assocs, &page, TaskId(10), NOW);
        add_page(&mut assocs, &page, TaskId(10), NOW);
        assert_eq!(assocs.len(), 3, "added once");
        let scored = score(&keys, &assocs, NOW);
        assert_eq!(scored.len(), 1);
        assert_eq!((scored[0].target, scored[0].score), (THEME, 1.0));
        assert!(scored[0].best.is_page());
        // Certain at any age.
        assert_eq!(score(&keys, &assocs, NOW + 365 * DAY as i64)[0].score, 1.0);
    }

    #[test]
    fn not_this_on_a_task_page_leaves_it_to_the_other_keys() {
        let page = ContextKey::task_page("teamwork", "42");
        let host = key(ContextKind::Host, "pm.example.com");
        let mut wrong = Association::new(page.clone(), THEME, NOW);
        wrong.apply(Feedback::Wrong, NOW);
        let mut assocs = vec![wrong, assoc(&host, WSP, 5, 0)];
        add_page(&mut assocs, &page, TaskId(10), NOW);
        let scored = score(&[page, host], &assocs, NOW);
        assert_eq!(scored.iter().map(|s| s.target).collect::<Vec<_>>(), [WSP]);
    }

    #[test]
    fn small_time_does_not_erase_rejections_or_revive_old_choices() {
        let k = key(ContextKind::Host, "studio.example");
        let mut a = assoc(&k, WSP, 3, 3);
        a.tracked_support = 0.34;
        assert!(a.strength(NOW) * 0.85 < 0.1);
        let mut old = assoc(&k, WSP, 20, 0);
        old.last_confirmed = Some(NOW - 90 * DAY as i64);
        let before = old.strength(NOW);
        old.tracked_support = 0.34;
        assert!(old.strength(NOW) - before < 0.1);
    }

    #[test]
    fn task_and_project_do_not_dilute_each_other() {
        let k = key(ContextKind::Host, "studio.example");
        let assocs = [assoc(&k, WSP, 1, 0), assoc(&k, THEME, 1, 0)];
        let both = score(std::slice::from_ref(&k), &assocs, NOW);
        for a in &assocs {
            let alone = score(std::slice::from_ref(&k), std::slice::from_ref(a), NOW);
            let combined = both.iter().find(|s| s.target == a.target).unwrap();
            assert_eq!(combined.score, alone[0].score);
            assert!(combined.score >= super::super::rank::MIN_CONFIDENCE);
        }
    }

    #[test]
    fn tasks_still_share_with_tasks() {
        let k = key(ContextKind::Host, "studio.example");
        let a = assoc(&k, THEME, 1, 0);
        let alone = score(std::slice::from_ref(&k), std::slice::from_ref(&a), NOW);
        let shared =
            score(std::slice::from_ref(&k), &[a, assoc(&k, Target::Task(TaskId(11)), 1, 0)], NOW);
        assert_eq!(shared.len(), 2);
        assert!((shared[0].score - alone[0].score / 2.0).abs() < 1e-9);
    }

    #[test]
    fn pins_suppress_both_kinds_without_cross_kind_dilution() {
        let k = key(ContextKind::Host, "studio.example");
        for (pin, learned) in [(WSP, THEME), (THEME, WSP)] {
            let mut pinned = assoc(&k, pin, 0, 0);
            pinned.pinned = true;
            let scored =
                score(std::slice::from_ref(&k), &[pinned, assoc(&k, learned, 100, 0)], NOW);
            assert_eq!(scored[0].target, pin);
            assert!((scored[0].score - 0.85).abs() < 1e-9);
            assert!(scored[1].score < 0.2);
        }
    }

    #[test]
    fn pins_on_different_keys_keep_full_strength_and_unrelated_pins_are_ignored() {
        let host = key(ContextKind::Host, "studio.example");
        let path = key(ContextKind::Path, "studio.example/tool");
        let mut a = assoc(&host, WSP, 0, 0);
        a.pinned = true;
        let mut b = assoc(&path, AMG, 0, 0);
        b.pinned = true;
        let scored = score(&[host.clone(), path.clone()], &[a.clone(), b], NOW);
        assert!((scored.iter().find(|s| s.target == WSP).unwrap().score - 0.85).abs() < 1e-9);
        assert_eq!(scored[0].score, 1.0);
        let learned = assoc(&path, THEME, 1, 0);
        let scored = score(std::slice::from_ref(&path), &[a, learned], NOW);
        assert!((scored[0].score - 0.4).abs() < 1e-9);
    }

    #[test]
    fn confirmations_grow_strength_and_rejections_reduce_it() {
        let k = key(ContextKind::Host, "wsp.local");
        let one = assoc(&k, WSP, 1, 0).strength(NOW);
        let three = assoc(&k, WSP, 3, 0).strength(NOW);
        let rejected = assoc(&k, WSP, 3, 2).strength(NOW);
        assert!(one > 0.3 && one < three && three < 1.0);
        assert!(rejected < three);
        assert_eq!(assoc(&k, WSP, 1, 1).strength(NOW), 0.0);
    }

    #[test]
    fn strength_decays_with_time_since_confirmation() {
        let k = key(ContextKind::Host, "wsp.local");
        let mut a = assoc(&k, WSP, 3, 0);
        let fresh = a.strength(NOW);
        a.last_confirmed = Some(NOW - 30 * DAY as Millis);
        assert!((a.strength(NOW) - fresh / 2.0).abs() < 1e-9);
    }

    #[test]
    fn observations_alone_stay_weak() {
        let k = key(ContextKind::Host, "wsp.local");
        let mut a = Association::new(k, WSP, NOW);
        a.observations = 1000;
        assert!(a.strength(NOW) < 0.65);
    }

    #[test]
    fn pins_win_over_learned_associations() {
        let k = key(ContextKind::Host, "wsp.local");
        let mut pinned = assoc(&k, AMG, 0, 0);
        pinned.pinned = true;
        let scored = score(std::slice::from_ref(&k), &[assoc(&k, WSP, 8, 0), pinned], NOW);
        assert_eq!(scored[0].target, AMG);
        assert!(scored[0].best.pinned);
        assert!(scored[0].score > 0.7);
        assert!(scored[1].score < 0.2);
    }

    #[test]
    fn ambiguous_keys_score_lower_than_exclusive_ones() {
        let k = key(ContextKind::Host, "shared.example");
        let exclusive = score(std::slice::from_ref(&k), &[assoc(&k, WSP, 3, 0)], NOW);
        let shared =
            score(std::slice::from_ref(&k), &[assoc(&k, WSP, 3, 0), assoc(&k, AMG, 3, 0)], NOW);
        assert_eq!(shared.len(), 2);
        assert!(shared[0].score < exclusive[0].score * 0.6);
        // Equal evidence: deterministic order by target.
        assert_eq!(shared[0].target, WSP);
    }

    #[test]
    fn specific_keys_outweigh_general_ones() {
        let repo = key(ContextKind::Repository, "acme/wsp-theme");
        let app = key(ContextKind::App, "com.example.editor");
        let r = score(std::slice::from_ref(&repo), &[assoc(&repo, WSP, 2, 0)], NOW)[0].score;
        let a = score(std::slice::from_ref(&app), &[assoc(&app, WSP, 2, 0)], NOW)[0].score;
        assert!(r > 2.0 * a);
    }

    #[test]
    fn corroborating_keys_combine() {
        let host = key(ContextKind::Host, "wsp.local");
        let ws = key(ContextKind::Workspace, "wsp-theme");
        let assocs = [assoc(&host, WSP, 1, 0), assoc(&ws, WSP, 1, 0), assoc(&ws, THEME, 1, 0)];
        let one = score(std::slice::from_ref(&host), &assocs, NOW)[0].score;
        let both = score(&[host.clone(), ws.clone()], &assocs, NOW);
        let wsp = both.iter().find(|s| s.target == WSP).unwrap();
        assert!(wsp.score > one);
        // Unrelated keys are ignored.
        assert!(score(&[key(ContextKind::Host, "other")], &assocs, NOW).is_empty());
    }

    #[test]
    fn wrong_feedback_unpins_and_outweighs_confirmations() {
        let k = key(ContextKind::Host, "wsp.local");
        let mut a = assoc(&k, WSP, 2, 0);
        a.pinned = true;
        a.apply(Feedback::Wrong, NOW);
        assert!(!a.pinned);
        assert_eq!(a.strength(NOW), 0.0);
        a.apply(Feedback::Confirmed, NOW + 1);
        a.apply(Feedback::Confirmed, NOW + 2);
        a.apply(Feedback::Confirmed, NOW + 3);
        a.apply(Feedback::Confirmed, NOW + 4);
        assert!(a.strength(NOW + 4) > 0.0);
    }
}
