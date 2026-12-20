//! What a context points at: an exact match of something learned, else the
//! project recognized just before it (*carryover*).
//!
//! Much activity says nothing by itself: a terminal, a search, a new site. It
//! mostly belongs to whatever came before, so for a few minutes the last
//! recognized project stands in. That is a weaker hint than a match, so every
//! guess remembers its [`GuessSource`].

use super::rank::{MIN_CONFIDENCE, best_target};
use super::{ActivityState, Association, ContextKey, Interval, Scored, Target, TrackedSpan};
use crate::{MINUTE, Millis, ProjectId, TaskId};

/// How long the last recognized project stands in for what follows.
pub const CARRY_MS: Millis = 3 * MINUTE;
/// A carried guess keeps this share of the original confidence.
pub const CARRY_FACTOR: f64 = 0.8;

/// How a guess was made.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum GuessSource {
    /// Something learned or pinned about this very context.
    #[default]
    Exact,
    /// The project recognized shortly before.
    Carry,
}

impl GuessSource {
    pub fn as_str(self) -> &'static str {
        match self {
            GuessSource::Exact => "exact",
            GuessSource::Carry => "carry",
        }
    }

    pub fn parse(s: &str) -> Self {
        if s == "carry" { GuessSource::Carry } else { GuessSource::Exact }
    }
}

/// What a context points at, confidently enough to use.
#[derive(Clone, Debug, PartialEq)]
pub struct Guess {
    pub target: Target,
    pub confidence: f64,
    pub source: GuessSource,
    /// The key it was recognized by; for a carried guess, one of an earlier
    /// context.
    pub key: ContextKey,
}

/// The last recognized project.
#[derive(Clone, Debug, Default)]
pub struct Carryover {
    last: Option<(Guess, Millis)>,
}

impl Carryover {
    /// `guess`, which belongs to `project`, was made at `at`. Carried guesses
    /// are ignored, so carryover never extends itself.
    pub fn note(&mut self, project: ProjectId, guess: &Guess, at: Millis) {
        if guess.source == GuessSource::Carry {
            return;
        }
        let carried = Guess {
            target: Target::Project(project),
            confidence: guess.confidence * CARRY_FACTOR,
            source: GuessSource::Carry,
            key: guess.key.clone(),
        };
        self.last = Some((carried, at));
    }

    /// The carried guess at `at`, if it is recent and confident enough.
    pub fn guess(&self, at: Millis) -> Option<Guess> {
        let (guess, since) = self.last.as_ref()?;
        ((0..=CARRY_MS).contains(&(at - since)) && guess.confidence >= MIN_CONFIDENCE)
            .then(|| guess.clone())
    }

    pub fn clear(&mut self) {
        self.last = None;
    }
}

/// What a context with `keys` points at: the best of `scored` if confident,
/// else what is carried over. A pin on the context, or "Not this" for the
/// carried project, rules the latter out.
pub fn decide(
    keys: &[ContextKey],
    scored: &[Scored],
    assocs: &[Association],
    carry: Option<&Carryover>,
    at: Millis,
) -> Option<Guess> {
    if let Some((target, confidence)) = best_target(scored) {
        let key = scored[0].best.key.clone();
        return Some(Guess { target, confidence, source: GuessSource::Exact, key });
    }
    let guess = carry?.guess(at)?;
    let ruled_out = assocs
        .iter()
        .filter(|a| keys.contains(&a.key))
        .any(|a| a.pinned || (a.wrong_block && a.target == guess.target));
    (!ruled_out).then_some(guess)
}

/// Time guessed right and wrong.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tally {
    pub right: Millis,
    pub wrong: Millis,
}

impl Tally {
    /// The share that was right; `None` without any guess.
    pub fn precision(self) -> Option<f64> {
        let all = self.right + self.wrong;
        (all > 0).then(|| self.right as f64 / all as f64)
    }
}

/// How the guesses made at the time compare with what was tracked.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Accuracy {
    pub exact: Tally,
    pub carry: Tally,
    /// Time without a guess.
    pub silent: Millis,
}

/// Compares the guesses in `intervals` with the project tracked meanwhile.
/// Untracked time is left out. Where sessions overlap, any of them will do.
pub fn accuracy(
    intervals: &[Interval],
    tracked: &[TrackedSpan],
    project_of: impl Fn(TaskId) -> Option<ProjectId>,
) -> Accuracy {
    let mut out = Accuracy::default();
    for iv in intervals.iter().filter(|i| i.state == ActivityState::Active) {
        let guess = match iv.suggestion {
            Some(Target::Project(p)) => Some(p),
            Some(Target::Task(t)) => project_of(t),
            None => None,
        };
        let spans: Vec<_> =
            tracked.iter().filter(|s| s.start < iv.end && s.end > iv.start).collect();
        // Between two cuts, the same sessions run throughout.
        let mut cuts: Vec<Millis> = spans
            .iter()
            .flat_map(|s| [s.start, s.end])
            .chain([iv.start, iv.end])
            .map(|t| t.clamp(iv.start, iv.end))
            .collect();
        cuts.sort_unstable();
        cuts.dedup();
        for piece in cuts.windows(2) {
            let (from, to) = (piece[0], piece[1]);
            let mut running = spans.iter().filter(|s| s.start <= from && s.end >= to).peekable();
            if running.peek().is_none() {
                continue;
            }
            let tally = match iv.source {
                GuessSource::Exact => &mut out.exact,
                GuessSource::Carry => &mut out.carry,
            };
            match guess {
                None => out.silent += to - from,
                Some(p) if running.any(|s| s.project == p) => tally.right += to - from,
                Some(_) => tally.wrong += to - from,
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::{Context, ContextKind, score};

    const NOW: Millis = 1_800_000_000_000;
    const WSP: Target = Target::Project(ProjectId(1));
    const AMG: Target = Target::Project(ProjectId(2));

    fn host(v: &str) -> ContextKey {
        ContextKey::new(ContextKind::Host, v)
    }

    fn exact(target: Target, confidence: f64) -> Guess {
        Guess { target, confidence, source: GuessSource::Exact, key: host("wsp.local") }
    }

    fn carrying(project: u32, confidence: f64) -> Carryover {
        let mut carry = Carryover::default();
        let project = ProjectId(project);
        carry.note(project, &exact(Target::Project(project), confidence), NOW);
        carry
    }

    #[test]
    fn an_exact_match_wins_over_a_carried_one() {
        let key = host("wsp.local");
        let mut a = Association::new(key.clone(), WSP, NOW);
        a.positive = 3;
        a.last_confirmed = Some(NOW);
        let keys = [key.clone()];
        let scored = score(&keys, std::slice::from_ref(&a), NOW);
        let g = decide(&keys, &scored, &[a], Some(&carrying(2, 0.9)), NOW).unwrap();
        assert_eq!((g.target, g.source, g.key), (WSP, GuessSource::Exact, key));
        assert_eq!(g.confidence, scored[0].score);
    }

    #[test]
    fn unrecognized_context_takes_the_last_project_for_three_minutes() {
        let carry = carrying(1, 0.5);
        let g = decide(&[], &[], &[], Some(&carry), NOW + CARRY_MS).unwrap();
        assert_eq!((g.target, g.source), (WSP, GuessSource::Carry));
        assert!((g.confidence - 0.4).abs() < 1e-9);
        assert_eq!(g.key, host("wsp.local"));
        assert_eq!(decide(&[], &[], &[], Some(&carry), NOW + CARRY_MS + 1), None);
        assert_eq!(decide(&[], &[], &[], None, NOW), None);
    }

    #[test]
    fn a_carried_guess_does_not_extend_itself() {
        let mut carry = carrying(1, 0.9);
        let g = carry.guess(NOW + 2 * MINUTE).unwrap();
        carry.note(ProjectId(1), &g, NOW + 2 * MINUTE);
        assert_eq!(carry.guess(NOW + 4 * MINUTE), None);
    }

    #[test]
    fn weak_matches_do_not_carry() {
        assert_eq!(carrying(1, 0.35).guess(NOW), None);
    }

    #[test]
    fn a_clock_set_back_carries_nothing() {
        assert_eq!(carrying(1, 0.5).guess(NOW - 1), None);
    }

    #[test]
    fn clearing_ends_it() {
        let mut carry = carrying(1, 0.5);
        carry.clear();
        assert_eq!(carry.guess(NOW), None);
    }

    #[test]
    fn pins_and_not_this_stop_carrying() {
        let here = host("other.example");
        let keys = [here.clone()];
        let carry = carrying(1, 0.5);
        let guess = |a: Association| decide(&keys, &[], &[a], Some(&carry), NOW);

        let pinned = |key: &ContextKey| Association {
            pinned: true,
            ..Association::new(key.clone(), Target::Task(TaskId(9)), NOW)
        };
        let blocked = |key: &ContextKey, target| Association {
            wrong_block: true,
            ..Association::new(key.clone(), target, NOW)
        };
        assert_eq!(guess(pinned(&here)), None);
        assert_eq!(guess(blocked(&here, WSP)), None);
        // Neither says anything elsewhere, or about another project.
        assert!(guess(pinned(&host("wsp.local"))).is_some());
        assert!(guess(blocked(&host("wsp.local"), WSP)).is_some());
        assert!(guess(blocked(&here, AMG)).is_some());
    }

    fn interval(a: i64, b: i64, guess: Option<(u32, GuessSource)>) -> Interval {
        Interval {
            start: a * MINUTE,
            end: b * MINUTE,
            state: ActivityState::Active,
            context: Context::default(),
            suggestion: guess.map(|(p, _)| Target::Project(ProjectId(p))),
            confidence: 0.5,
            source: guess.map_or(GuessSource::Exact, |(_, s)| s),
        }
    }

    fn span(a: i64, b: i64, project: u32) -> TrackedSpan {
        let (start, end) = (a * MINUTE, b * MINUTE);
        TrackedSpan { start, end, task: TaskId(project * 10), project: ProjectId(project) }
    }

    fn project_of(t: TaskId) -> Option<ProjectId> {
        Some(ProjectId(t.0 / 10))
    }

    #[test]
    fn accuracy_compares_guesses_with_tracked_projects() {
        use GuessSource::{Carry, Exact};
        let mut task = interval(10, 20, Some((1, Exact)));
        task.suggestion = Some(Target::Task(TaskId(15)));
        let intervals = [
            interval(0, 10, Some((1, Exact))),
            task,
            interval(20, 30, Some((2, Exact))),
            interval(30, 33, Some((1, Carry))),
            interval(33, 60, None),
            // Untracked: nothing to compare with.
            interval(60, 90, Some((1, Exact))),
            Interval { state: ActivityState::Idle, ..interval(40, 50, None) },
        ];
        let a = accuracy(&intervals, &[span(0, 60, 1)], project_of);
        assert_eq!(a.exact, Tally { right: 20 * MINUTE, wrong: 10 * MINUTE });
        assert_eq!(a.carry, Tally { right: 3 * MINUTE, wrong: 0 });
        assert_eq!(a.silent, 27 * MINUTE);
        assert!((a.exact.precision().unwrap() - 2.0 / 3.0).abs() < 1e-9);
        assert_eq!(Tally::default().precision(), None);
    }

    #[test]
    fn overlapping_sessions_count_activity_once() {
        let intervals = [interval(0, 10, Some((1, GuessSource::Exact)))];
        let a = accuracy(&intervals, &[span(0, 10, 1), span(0, 10, 2)], project_of);
        assert_eq!(a.exact, Tally { right: 10 * MINUTE, wrong: 0 });
        // Only while both run is either right.
        let a = accuracy(&intervals, &[span(0, 4, 1), span(0, 10, 2)], project_of);
        assert_eq!(a.exact, Tally { right: 4 * MINUTE, wrong: 6 * MINUTE });
    }

    #[test]
    fn sources_round_trip_and_unknown_ones_are_exact() {
        for s in [GuessSource::Exact, GuessSource::Carry] {
            assert_eq!(GuessSource::parse(s.as_str()), s);
        }
        assert_eq!(GuessSource::parse("something"), GuessSource::Exact);
    }
}
