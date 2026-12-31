//! Noticing work without a timer, or on another project than the timer's.
//!
//! [`Detector`] turns context observations into *stretches* of active,
//! untracked time and says when one is worth a reminder: at most once per
//! project, until something is tracked or the user takes a break. While a
//! timer runs ([`Detector::tracking`]), its own project counts as already
//! reminded of, so only a full stretch on another one is worth a reminder, or
//! on another task of the same project as told by its page ([`other_tasks`]). [`blend`] and [`suggestion`] reduce a stretch to the task or
//! project it looks like, with the scores and the confidence threshold the
//! picker uses.
//!
//! Time counts from input to input, so leaving the Mac adds nothing, however
//! long it takes to notice.

use std::collections::HashMap;

use super::assoc::{Scored, TargetScores};
use super::guess::{CARRY_FACTOR, CARRY_MS};
use super::rank::MIN_CONFIDENCE;
use super::{Context, SmartOrder, Target};
use crate::{MINUTE, Millis, ProjectId, SECOND, Task, TaskId};

/// Silence longer than this does not count as active time.
const GAP: Millis = 60 * SECOND;
/// Silence, or time in excluded apps, that ends a stretch.
const END: Millis = 2 * MINUTE;
/// Observations further apart than this are not connected.
const LOST: Millis = 3 * MINUTE;
/// A break this long allows reminding of the same project again.
const BREAK: Millis = 5 * MINUTE;
/// Input must be this recent when a reminder fires.
const RECENT: Millis = 30 * SECOND;
/// A segment is cut at this much active time, so that [`Detector::trim`] can
/// drop the older part of a long stay in one context.
const SEGMENT: Millis = MINUTE;

/// What was in front.
#[derive(Clone, Copy, Debug)]
pub enum Seen<'a> {
    Active(&'a Context),
    /// An excluded app, site or workspace.
    Excluded,
    /// One of Quarter's own windows.
    OwnApp,
}

/// Why a stretch is not due.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wait {
    /// No active, untracked time since the last break or reminder.
    NoStretch,
    /// Quarter or something excluded is in front.
    NotInFront,
    /// No input just now.
    NoInput,
    /// Not enough active time yet.
    TooShort,
}

/// Consecutive active time in one context.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Segment {
    pub context: Context,
    pub start: Millis,
    pub active: Millis,
}

#[derive(Clone, Copy, Debug)]
struct Last {
    at: Millis,
    /// When the last input happened.
    input: Millis,
    active: bool,
}

/// What is reminded of once: a project, or while it is tracked, another task
/// of it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Topic {
    pub project: ProjectId,
    /// Only for another task of the tracked project.
    pub other_task: Option<TaskId>,
}

impl From<ProjectId> for Topic {
    fn from(project: ProjectId) -> Self {
        Self { project, other_task: None }
    }
}

#[derive(Debug, Default)]
pub struct Detector {
    last: Option<Last>,
    /// Outlives a stretch, to measure breaks.
    last_input: Option<Millis>,
    excluded_since: Option<Millis>,
    /// The current stretch, without the part before its last reminder.
    segments: Vec<Segment>,
    /// There is a stretch, even if a reminder has used up its segments.
    open: bool,
    /// What was reminded of since the last tracking or break.
    reminded: Vec<Topic>,
    /// A timer is running: breaks re-arm nothing.
    tracking: bool,
}

impl Detector {
    /// For use while a task of `project` is tracked.
    pub fn tracking(project: ProjectId) -> Self {
        Self { reminded: vec![project.into()], tracking: true, ..Self::default() }
    }

    /// Takes an observation made at `at`, `idle` after the last input. True
    /// when the stretch ended, so a shown reminder must be withdrawn.
    pub fn observe(&mut self, at: Millis, idle: Millis, seen: Seen<'_>) -> bool {
        let had_stretch = self.open;
        let mut ended = false;
        if self.last.is_some_and(|l| at < l.at || at - l.at > LOST) {
            self.end();
            ended = true;
        }
        let input = (at - idle.max(0)).max(self.last.map_or(Millis::MIN, |l| l.input));

        if let (Some(last), Some(segment)) = (self.last, self.segments.last_mut())
            && last.active
        {
            // After a long silence, only what followed it counts.
            let from = if last.at - last.input > GAP { last.at } else { last.input };
            segment.active += (input - from).max(0);
        }

        match seen {
            Seen::Excluded => {
                let since = *self.excluded_since.get_or_insert(at);
                ended |= at - since >= END;
            }
            Seen::Active(_) | Seen::OwnApp => self.excluded_since = None,
        }
        ended |= at - input >= END;
        if ended {
            self.segments.clear();
            self.open = false;
        }
        // A clock set back says nothing about a break.
        if !self.tracking
            && (self.last_input.is_some_and(|l| input - l >= BREAK) || at - input >= BREAK)
        {
            self.reminded.clear();
        }
        self.last_input = Some(input);

        if let Seen::Active(context) = seen {
            match self.segments.last() {
                None if idle < GAP => {
                    // The input may have been in what was in front before.
                    let before = self.last.filter(|l| !l.active).map_or(input, |l| l.at);
                    self.push(context, input.max(before));
                }
                Some(s) if s.active >= SEGMENT || !s.context.same_as(context) => {
                    self.push(context, input);
                }
                _ => {}
            }
        }
        self.last = Some(Last { at, input, active: matches!(seen, Seen::Active(_)) });
        ended && had_stretch
    }

    fn push(&mut self, context: &Context, start: Millis) {
        self.segments.push(Segment { context: context.clone(), start, active: 0 });
        self.open = true;
    }

    fn end(&mut self) {
        self.last = None;
        self.excluded_since = None;
        self.segments.clear();
        self.open = false;
    }

    /// Asleep, locked, paused, or what was seen must be forgotten: the
    /// stretch is over. Whether to remind again still depends on the break.
    pub fn away(&mut self) {
        self.end();
    }

    /// The stretch's segments when it has `delay` of active time and the user
    /// is still at it. After a reminder, see [`Self::skip_reminded`].
    pub fn due(&self, at: Millis, delay: Millis) -> Option<&[Segment]> {
        self.wait(at, delay).is_none().then_some(&self.segments[..])
    }

    /// Why [`Self::due`] has nothing; `None` when it does.
    pub fn wait(&self, at: Millis, delay: Millis) -> Option<Wait> {
        let Some(last) = self.last else { return Some(Wait::NoStretch) };
        if !last.active {
            Some(Wait::NotInFront)
        } else if self.segments.is_empty() {
            Some(Wait::NoStretch)
        } else if at - last.input > RECENT {
            Some(Wait::NoInput)
        } else if self.active() < delay {
            Some(Wait::TooShort)
        } else {
            None
        }
    }

    /// The current stretch, without the part before its last reminder.
    pub fn segments(&self) -> &[Segment] {
        &self.segments
    }

    /// Active time in [`Self::segments`].
    pub fn active(&self) -> Millis {
        self.segments.iter().map(|s| s.active).sum()
    }

    /// What was reminded of since the last tracking or break; while tracking,
    /// the tracked project is the first.
    pub fn reminded_topics(&self) -> &[Topic] {
        &self.reminded
    }

    /// Due but unrecognized: drops the oldest segments while the rest still
    /// covers `delay`, so they neither dilute nor extend what comes next.
    pub fn trim(&mut self, delay: Millis) {
        let mut rest: Millis = self.segments.iter().map(|s| s.active).sum();
        let mut drop = 0;
        for s in &self.segments {
            rest -= s.active;
            if rest < delay || drop + 1 == self.segments.len() {
                break;
            }
            drop += 1;
        }
        self.segments.drain(..drop);
    }

    /// A reminder was shown for `topic`: what led to it is used up.
    pub fn reminded(&mut self, topic: impl Into<Topic>) {
        self.reminded.push(topic.into());
        self.segments.clear();
    }

    /// Whether `topic` was reminded of since the last tracking or break.
    pub fn has_reminded(&self, topic: Topic) -> bool {
        self.reminded.contains(&topic)
    }

    /// Whether anything was.
    pub fn has_reminded_any(&self) -> bool {
        !self.reminded.is_empty()
    }

    /// After a reminder, drops everything before the switch to something
    /// else recognized, so that only time since then counts. `looks` has what
    /// each segment looks like.
    pub fn skip_reminded(&mut self, looks: &[Option<Topic>]) {
        if !self.has_reminded_any() {
            return;
        }
        let known = |t: &Option<Topic>| t.is_some_and(|t| self.has_reminded(t));
        let after = looks.iter().rposition(known).map_or(0, |i| i + 1);
        let switch = looks[after..].iter().position(Option::is_some);
        let drop = switch.map_or(looks.len(), |i| after + i);
        self.segments.drain(..drop.min(self.segments.len()));
    }
}

/// What a stretch looks like.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Suggestion {
    /// `None` when only the project is recognized.
    pub task: Option<TaskId>,
    pub project: ProjectId,
}

/// A task's page says which task the work is about: where a later segment
/// looks like the same project, that task counts there too, a little less.
pub fn follow_pages(scores: &mut [TargetScores], project_of: impl Fn(TaskId) -> Option<ProjectId>) {
    let mut last: Option<(Scored, ProjectId)> = None;
    for s in scores {
        if let Some(page) = s.page() {
            let Target::Task(task) = page.target else { continue };
            let carried = Scored { score: page.score * CARRY_FACTOR, ..page.clone() };
            last = project_of(task).map(|project| (carried, project));
        } else if let Some((page, project)) = &last {
            s.follow_page(page, *project);
        }
    }
}

/// For each segment, the other task of the `tracked` project it is about: the
/// one whose page is open, or was at most [`CARRY_MS`] ago if the segment looks
/// like that project. After that, work on the project counts for the tracked
/// task again, so a glance at another task's page does not.
pub fn other_tasks(
    segments: &[Segment],
    scores: &[TargetScores],
    (tracked, project): (TaskId, ProjectId),
    project_of: impl Fn(TaskId) -> Option<ProjectId>,
) -> Vec<Option<TaskId>> {
    // The task of the last page, and when the page was left.
    let mut last: Option<(TaskId, Option<Millis>)> = None;
    let other = |(segment, scores): (&Segment, &TargetScores)| {
        if let Some(page) = scores.page() {
            let task = match page.target {
                Target::Task(t) if t != tracked && project_of(t) == Some(project) => Some(t),
                _ => None,
            };
            last = task.map(|t| (t, None));
            return task;
        }
        let (task, left) = last.as_mut()?;
        let left = *left.get_or_insert(segment.start);
        let recent = segment.start - left < CARRY_MS;
        (recent && supports(scores, tracked, project)).then_some(*task)
    };
    segments.iter().zip(scores).map(other).collect()
}

/// Combines the scores of each segment (one entry per segment, in order),
/// weighted by active time. Segments without identifiers count neither for
/// nor against a match.
pub fn blend(segments: &[Segment], scores: &[TargetScores]) -> TargetScores {
    let keyed = || segments.iter().zip(scores).filter(|(s, _)| !s.context.keys.is_empty());
    let total: Millis = keyed().map(|(s, _)| s.active).sum();
    if total <= 0 {
        return TargetScores::default();
    }
    // Per target: the sum, and its largest part, which gives the reason.
    let mut sums: HashMap<Target, (Scored, f64)> = HashMap::new();
    for (segment, scores) in keyed() {
        let weight = segment.active as f64 / total as f64;
        for scored in scores.tasks.values().chain(scores.projects.values()) {
            let part = scored.score * weight;
            let (sum, largest) = sums
                .entry(scored.target)
                .or_insert_with(|| (Scored { score: 0.0, ..scored.clone() }, part));
            sum.score += part;
            if part > *largest {
                *largest = part;
                sum.best = scored.best.clone();
            }
        }
    }
    TargetScores::from_scored(sums.into_values().map(|(sum, _)| sum).collect())
}

/// The confident match in a Smart order over `tasks`, if there is one.
pub fn suggestion(order: &SmartOrder, tasks: &[Task]) -> Option<Suggestion> {
    if let Some((project, _)) = &order.project {
        return Some(Suggestion { task: None, project: *project });
    }
    order
        .order
        .iter()
        .filter_map(|&i| tasks.get(i as usize))
        .find(|t| order.reasons.contains_key(&t.id))
        .map(|t| Suggestion { task: Some(t.id), project: t.project_id })
}

/// Whether a context may well belong to the task being tracked, even if it
/// looks more like something else.
pub fn supports(scores: &TargetScores, task: TaskId, project: ProjectId) -> bool {
    let confident = |s: Option<&Scored>| s.is_some_and(|s| s.score >= MIN_CONFIDENCE);
    confident(scores.tasks.get(&task)) || confident(scores.projects.get(&project))
}

/// The context with the most active time among those with identifiers.
pub fn dominant(segments: &[Segment]) -> Option<&Context> {
    let time = |context: &Context| -> Millis {
        segments.iter().filter(|s| s.context.same_as(context)).map(|s| s.active).sum()
    };
    segments
        .iter()
        .map(|s| &s.context)
        .filter(|c| !c.keys.is_empty())
        .max_by_key(|context| time(context))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::context::assoc::Match;
    use crate::context::{ContextKey, ContextKind, Reason};
    use crate::{HOUR, SECOND};

    const DELAY: Millis = 3 * MINUTE;
    const STEP: Millis = 10 * SECOND;

    fn ctx(name: &str) -> Context {
        Context {
            app: "browser".into(),
            keys: vec![ContextKey::new(ContextKind::Host, name)],
            ..Context::default()
        }
    }

    fn keyless() -> Context {
        Context { app: "chat".into(), ..Context::default() }
    }

    /// Constant input in `seen`, observed every 10 s over `[from, to]`.
    fn work(d: &mut Detector, from: Millis, to: Millis, seen: Seen<'_>) {
        for at in (from..=to).step_by(STEP as usize) {
            d.observe(at, 0, seen);
        }
    }

    /// No input after `from`, observed every 10 s over `(from, to]`. Returns
    /// when the stretch was reported ended.
    fn silence(d: &mut Detector, from: Millis, to: Millis, seen: Seen<'_>) -> Option<Millis> {
        let mut ended = None;
        for at in (from + STEP..=to).step_by(STEP as usize) {
            if d.observe(at, at - from, seen) {
                ended = Some(at);
            }
        }
        ended
    }

    fn start(d: &Detector, at: Millis) -> Option<Millis> {
        d.due(at, DELAY).map(|s| s[0].start)
    }

    fn page_of(task: u32) -> TargetScores {
        let key = ContextKey::task_page("teamwork", "42");
        let best = Match { key, score: 1.0, pinned: false };
        let target = Target::Task(TaskId(task));
        TargetScores::from_scored(vec![Scored { target, score: 1.0, best }])
    }

    fn learned(project: u32, score: f64) -> TargetScores {
        let key = ContextKey::new(ContextKind::Workspace, "theme");
        let best = Match { key, score, pinned: false };
        let target = Target::Project(ProjectId(project));
        TargetScores::from_scored(vec![Scored { target, score, best }])
    }

    #[test]
    fn a_task_page_names_the_task_for_later_work_on_its_project() {
        // Task 10 belongs to project 1.
        let follow = |mut scores: Vec<TargetScores>| {
            follow_pages(&mut scores, |t| (t == TaskId(10)).then_some(ProjectId(1)));
            scores.iter().map(|s| s.tasks.get(&TaskId(10)).map(|s| s.score)).collect::<Vec<_>>()
        };
        let scores = vec![
            learned(1, 0.9),
            page_of(10),
            learned(1, 0.9),
            learned(2, 0.9),
            learned(1, 0.1),
            TargetScores::default(),
        ];
        assert_eq!(follow(scores), [None, Some(1.0), Some(CARRY_FACTOR), None, None, None]);
        assert_eq!(follow(vec![page_of(11), learned(1, 0.9)]), [None, None]);
    }

    #[test]
    fn a_task_page_reminds_after_the_delay_and_only_once() {
        let page = Context {
            app: "browser".into(),
            keys: vec![ContextKey::task_page("teamwork", "42")],
            ..Context::default()
        };
        let mut d = Detector::default();
        work(&mut d, 0, DELAY - STEP, Seen::Active(&page));
        assert_eq!(start(&d, DELAY - STEP), None, "not before the delay");
        // The rest of the time in an app that says nothing.
        work(&mut d, DELAY, DELAY, Seen::Active(&keyless()));
        assert_eq!(start(&d, DELAY), Some(0), "from when the page was opened");
        d.reminded(ProjectId(1));
        work(&mut d, DELAY + STEP, 3 * DELAY, Seen::Active(&page));
        let looks = vec![Some(ProjectId(1).into()); d.segments().len()];
        d.skip_reminded(&looks);
        assert_eq!(d.wait(3 * DELAY, DELAY), Some(Wait::NoStretch));
        // The same while the task is tracked.
        let mut d = Detector::tracking(ProjectId(1));
        work(&mut d, 0, DELAY, Seen::Active(&page));
        assert!(supports(&page_of(10), TaskId(10), ProjectId(1)));
        d.skip_reminded(&vec![Some(ProjectId(1).into()); d.segments().len()]);
        assert_eq!(d.wait(DELAY, DELAY), Some(Wait::NoStretch));
    }

    /// While task 10 of project 1 is tracked: what each segment is about, for
    /// pages of tasks 10 and 11 (project 1) and 20 (project 2), and an editor
    /// learned for project 1.
    fn topics(d: &Detector) -> Vec<Option<Topic>> {
        let scores: Vec<_> = d
            .segments()
            .iter()
            .map(|s| match s.context.keys.first().map(|k| k.value.as_str()) {
                Some("editor") => learned(1, 0.9),
                Some(page) => page_of(page.parse().unwrap()),
                None => TargetScores::default(),
            })
            .collect();
        let project_of = |t: TaskId| Some(ProjectId(t.0 / 10));
        let tracked = (TaskId(10), ProjectId(1));
        let others = other_tasks(d.segments(), &scores, tracked, project_of);
        let topic = |(scores, other): (&TargetScores, Option<TaskId>)| {
            let page = scores.page().map(|p| p.target);
            let project = match page {
                Some(Target::Task(t)) => project_of(t)?,
                _ if supports(scores, tracked.0, tracked.1) => ProjectId(1),
                _ => return None,
            };
            Some(Topic { project, other_task: other })
        };
        scores.iter().zip(others).map(topic).collect()
    }

    /// As [`watch`], while task 10 is tracked.
    fn watch_pages(d: &mut Detector, from: Millis, length: Millis, on: &Context) -> Option<Millis> {
        (from..=from + length).step_by(STEP as usize).find_map(|at| {
            d.observe(at, 0, Seen::Active(on));
            d.due(at, DELAY)?;
            d.skip_reminded(&topics(d));
            start(d, at)
        })
    }

    #[test]
    fn another_task_of_the_tracked_project_is_due_after_the_delay_and_once() {
        let mut d = Detector::tracking(ProjectId(1));
        let (own, other, third) = (ctx("10"), ctx("11"), ctx("12"));
        assert_eq!(watch_pages(&mut d, 0, HOUR, &own), None, "the tracked task's page");
        let from = HOUR + STEP;
        assert_eq!(watch_pages(&mut d, from, DELAY - STEP, &other), None, "not before the delay");
        assert_eq!(watch_pages(&mut d, from + DELAY, 0, &other), Some(from));
        d.reminded(Topic { project: ProjectId(1), other_task: Some(TaskId(11)) });
        let from = from + DELAY + STEP;
        assert_eq!(watch_pages(&mut d, from, HOUR, &other), None, "only once");
        let from = from + HOUR + STEP;
        assert_eq!(watch_pages(&mut d, from, DELAY, &third), Some(from));
    }

    #[test]
    fn work_right_after_another_tasks_page_counts_for_it_but_a_glance_does_not() {
        const LONG: Millis = 5 * MINUTE;
        let (page, editor) = (ctx("11"), ctx("editor"));
        let due = |on_page: Millis| {
            let mut d = Detector::tracking(ProjectId(1));
            work(&mut d, 0, on_page, Seen::Active(&page));
            (on_page + STEP..=HOUR).step_by(STEP as usize).find_map(|at| {
                d.observe(at, 0, Seen::Active(&editor));
                d.due(at, LONG)?;
                d.skip_reminded(&topics(&d));
                d.due(at, LONG).map(|s| s[0].start)
            })
        };
        assert_eq!(due(3 * MINUTE), Some(0), "from when the page was opened");
        assert_eq!(due(MINUTE), None);
        // Back on the tracked task's page, the editor is about that one.
        let mut d = Detector::tracking(ProjectId(1));
        work(&mut d, 0, MINUTE, Seen::Active(&page));
        work(&mut d, MINUTE + STEP, 2 * MINUTE, Seen::Active(&ctx("10")));
        assert_eq!(watch_pages(&mut d, 2 * MINUTE + STEP, HOUR, &editor), None);
    }

    #[test]
    fn wait_says_why_a_stretch_is_not_due() {
        let (mut d, a) = (Detector::default(), ctx("a"));
        let check = |d: &Detector, at, wait| {
            assert_eq!(d.wait(at, DELAY), wait);
            assert_eq!(d.due(at, DELAY).is_some(), wait.is_none());
        };
        check(&d, 0, Some(Wait::NoStretch));
        work(&mut d, 0, MINUTE, Seen::Active(&a));
        check(&d, MINUTE, Some(Wait::TooShort));
        assert_eq!(d.active(), MINUTE);
        work(&mut d, MINUTE + STEP, DELAY, Seen::Active(&a));
        check(&d, DELAY, None);
        check(&d, DELAY + RECENT + 1, Some(Wait::NoInput));
        d.observe(DELAY + STEP, 0, Seen::OwnApp);
        check(&d, DELAY + STEP, Some(Wait::NotInFront));
        d.observe(DELAY + 2 * STEP, 0, Seen::Active(&a));
        d.reminded(ProjectId(1));
        check(&d, DELAY + 2 * STEP, Some(Wait::NoStretch));
        assert_eq!(d.reminded_topics(), [ProjectId(1).into()]);
    }

    #[test]
    fn fires_after_three_active_minutes_from_the_first_input() {
        let (mut d, a) = (Detector::default(), ctx("a"));
        work(&mut d, 0, 170 * SECOND, Seen::Active(&a));
        assert_eq!(start(&d, 170 * SECOND), None);
        work(&mut d, 180 * SECOND, 180 * SECOND, Seen::Active(&a));
        assert_eq!(start(&d, 180 * SECOND), Some(0));
    }

    #[test]
    fn one_input_then_leaving_never_fires() {
        let (mut d, a) = (Detector::default(), ctx("a"));
        d.observe(0, 0, Seen::Active(&a));
        assert_eq!(silence(&mut d, 0, HOUR, Seen::Active(&a)), Some(120 * SECOND));
        assert_eq!(start(&d, HOUR), None);
    }

    #[test]
    fn gaps_over_a_minute_do_not_count() {
        let (mut d, a) = (Detector::default(), ctx("a"));
        work(&mut d, 0, 60 * SECOND, Seen::Active(&a));
        assert_eq!(silence(&mut d, 60 * SECOND, 150 * SECOND, Seen::Active(&a)), None);
        work(&mut d, 160 * SECOND, 260 * SECOND, Seen::Active(&a));
        assert_eq!(start(&d, 260 * SECOND), None);
        work(&mut d, 270 * SECOND, 270 * SECOND, Seen::Active(&a));
        assert_eq!(start(&d, 270 * SECOND), Some(0));
    }

    #[test]
    fn needs_recent_input() {
        let (mut d, a) = (Detector::default(), ctx("a"));
        work(&mut d, 0, DELAY, Seen::Active(&a));
        d.observe(DELAY + 30 * SECOND, 30 * SECOND, Seen::Active(&a));
        assert!(d.due(DELAY + 30 * SECOND, DELAY).is_some());
        d.observe(DELAY + 31 * SECOND, 31 * SECOND, Seen::Active(&a));
        assert!(d.due(DELAY + 31 * SECOND, DELAY).is_none());
    }

    #[test]
    fn sixty_second_polls_still_reach_the_delay() {
        let (mut d, a) = (Detector::default(), ctx("a"));
        for at in (0..=240).step_by(60) {
            d.observe(at * SECOND, 5 * SECOND, Seen::Active(&a));
        }
        assert!(d.due(240 * SECOND, DELAY).is_some());
    }

    #[test]
    fn excluded_time_never_counts_and_ends_the_stretch_after_two_minutes() {
        let (mut d, a) = (Detector::default(), ctx("a"));
        work(&mut d, 0, 60 * SECOND, Seen::Active(&a));
        work(&mut d, 70 * SECOND, 180 * SECOND, Seen::Excluded);
        assert_eq!(start(&d, 180 * SECOND), None);
        assert!(d.observe(190 * SECOND, 0, Seen::Excluded));
        work(&mut d, 200 * SECOND, 380 * SECOND, Seen::Active(&a));
        assert_eq!(start(&d, 380 * SECOND), Some(200 * SECOND));
    }

    #[test]
    fn a_stretch_never_starts_inside_excluded_time() {
        let (mut d, a) = (Detector::default(), ctx("a"));
        work(&mut d, 0, 60 * SECOND, Seen::Excluded);
        // The last input was still in the excluded app.
        d.observe(61 * SECOND, 20 * SECOND, Seen::Active(&a));
        work(&mut d, 70 * SECOND, 300 * SECOND, Seen::Active(&a));
        assert_eq!(start(&d, 300 * SECOND), Some(60 * SECOND));
    }

    #[test]
    fn own_windows_pause_without_ending() {
        let (mut d, a) = (Detector::default(), ctx("a"));
        work(&mut d, 0, 60 * SECOND, Seen::Active(&a));
        for at in (70..=210).step_by(10) {
            assert!(!d.observe(at * SECOND, 0, Seen::OwnApp));
        }
        work(&mut d, 220 * SECOND, 270 * SECOND, Seen::Active(&a));
        assert_eq!(start(&d, 270 * SECOND), None);
        work(&mut d, 280 * SECOND, 340 * SECOND, Seen::Active(&a));
        assert_eq!(start(&d, 340 * SECOND), Some(0));
        d.observe(350 * SECOND, 0, Seen::OwnApp);
        assert_eq!(start(&d, 350 * SECOND), None, "never over Quarter's own windows");
    }

    #[test]
    fn away_and_clock_going_back_restart() {
        let (mut d, a) = (Detector::default(), ctx("a"));
        work(&mut d, HOUR, HOUR + 2 * MINUTE, Seen::Active(&a));
        d.away();
        let back = HOUR + 2 * MINUTE + STEP;
        work(&mut d, back, back + DELAY, Seen::Active(&a));
        assert_eq!(start(&d, back + DELAY), Some(back));

        let mut d = Detector::default();
        work(&mut d, HOUR, HOUR + 2 * MINUTE, Seen::Active(&a));
        assert!(d.observe(MINUTE, 0, Seen::Active(&a)));
        work(&mut d, MINUTE + STEP, MINUTE + DELAY - STEP, Seen::Active(&a));
        assert_eq!(start(&d, MINUTE + DELAY - STEP), None);
        work(&mut d, MINUTE + DELAY, MINUTE + DELAY, Seen::Active(&a));
        assert_eq!(start(&d, MINUTE + DELAY), Some(MINUTE));
    }

    /// What hosts a and b look like; anything else is unrecognized.
    fn topic(context: &Context) -> Option<Topic> {
        match context.keys.first()?.value.as_str() {
            "a" => Some(ProjectId(1).into()),
            "b" => Some(ProjectId(2).into()),
            _ => None,
        }
    }

    /// Where a reminder would start from, not repeating a project.
    fn ready(d: &mut Detector, at: Millis) -> Option<Millis> {
        let looks: Vec<_> = d.due(at, DELAY)?.iter().map(|s| topic(&s.context)).collect();
        d.skip_reminded(&looks);
        start(d, at)
    }

    /// Works in `context` from `from` for `length`, checking at every
    /// observation as the app does. Returns the first reminder's start.
    fn watch(d: &mut Detector, from: Millis, length: Millis, context: &Context) -> Option<Millis> {
        (from..=from + length).step_by(STEP as usize).find_map(|at| {
            d.observe(at, 0, Seen::Active(context));
            ready(d, at)
        })
    }

    #[test]
    fn reminds_once_until_tracked_or_a_five_minute_break() {
        let (mut d, a) = (Detector::default(), ctx("a"));
        let mut at = DELAY;
        work(&mut d, 0, at, Seen::Active(&a));
        d.reminded(ProjectId(1));
        assert_eq!(ready(&mut d, at), None);

        // (break, due again after it)
        for (pause, again) in [(3 * MINUTE, false), (5 * MINUTE, true)] {
            silence(&mut d, at, at + pause, Seen::Active(&a));
            let from = at + pause + STEP;
            at = from + DELAY;
            work(&mut d, from, at, Seen::Active(&a));
            assert_eq!(ready(&mut d, at).is_some(), again);
        }
        d.reminded(ProjectId(1));

        // Locked for over five minutes: nothing is observed meanwhile.
        d.away();
        let from = at + 6 * MINUTE;
        at = from + DELAY;
        work(&mut d, from, at, Seen::Active(&a));
        assert!(ready(&mut d, at).is_some());
        d.reminded(ProjectId(1));

        let mut d = Detector::default();
        let from = at + STEP;
        work(&mut d, from, from + DELAY, Seen::Active(&a));
        assert_eq!(start(&d, from + DELAY), Some(from));
    }

    #[test]
    fn another_project_is_reminded_of_after_the_full_delay() {
        let (mut d, a, b) = (Detector::default(), ctx("a"), ctx("b"));
        assert_eq!(watch(&mut d, 0, DELAY, &a), Some(0));
        d.reminded(ProjectId(1));
        // Still in A, then something unrecognized: quiet, and not counted.
        assert_eq!(watch(&mut d, DELAY + STEP, HOUR, &a), None);
        let other = DELAY + HOUR + 2 * STEP;
        assert_eq!(watch(&mut d, other, 10 * MINUTE, &ctx("other")), None);
        let switch = other + 10 * MINUTE + STEP;
        assert_eq!(watch(&mut d, switch, DELAY - STEP, &b), None);
        assert_eq!(watch(&mut d, switch + DELAY, 0, &b), Some(switch));
        d.reminded(ProjectId(2));

        // Back and forth: each was reminded of once.
        let mut at = switch + DELAY + STEP;
        for context in [&a, &b, &a, &b] {
            assert_eq!(watch(&mut d, at, 2 * DELAY, context), None);
            at += 2 * DELAY + STEP;
        }
    }

    #[test]
    fn returning_to_a_reminded_project_restarts_the_delay() {
        let (mut d, a, b) = (Detector::default(), ctx("a"), ctx("b"));
        assert_eq!(watch(&mut d, 0, DELAY, &a), Some(0));
        d.reminded(ProjectId(1));
        assert_eq!(watch(&mut d, DELAY + STEP, 2 * MINUTE, &b), None);
        assert_eq!(watch(&mut d, 6 * MINUTE, MINUTE, &a), None);
        let back = 7 * MINUTE + STEP;
        assert_eq!(watch(&mut d, back, DELAY, &b), Some(back));
    }

    #[test]
    fn a_stretch_still_ends_right_after_a_reminder() {
        let (mut d, a) = (Detector::default(), ctx("a"));
        work(&mut d, 0, DELAY, Seen::Active(&a));
        d.reminded(ProjectId(1));
        let ended = silence(&mut d, DELAY, DELAY + 4 * MINUTE, Seen::Active(&a));
        assert_eq!(ended, Some(DELAY + 2 * MINUTE), "the shown reminder must be withdrawn");
    }

    #[test]
    fn while_tracking_only_another_project_is_due() {
        let (a, b) = (ctx("a"), ctx("b"));
        let mut d = Detector::tracking(ProjectId(1));
        assert_eq!(watch(&mut d, 0, HOUR, &a), None);
        let switch = HOUR + STEP;
        // A glance elsewhere does not add up with a later one.
        assert_eq!(watch(&mut d, switch, 2 * MINUTE, &b), None);
        assert_eq!(watch(&mut d, switch + 2 * MINUTE + STEP, STEP, &a), None);
        let switch = switch + 3 * MINUTE;
        assert_eq!(watch(&mut d, switch, DELAY, &b), Some(switch));
        d.reminded(ProjectId(2));

        // A break re-arms neither project while the same task is tracked.
        let at = switch + DELAY;
        silence(&mut d, at, at + 10 * MINUTE, Seen::Active(&b));
        let at = at + 10 * MINUTE + STEP;
        assert_eq!(watch(&mut d, at, HOUR, &b), None);
        assert_eq!(watch(&mut d, at + HOUR + STEP, HOUR, &a), None);
    }

    #[test]
    fn a_context_shared_with_the_tracked_project_supports_it() {
        let (task, project) = (TaskId(2), ProjectId(7));
        assert!(supports(&scores(PROJECT, 0.3), task, project));
        assert!(supports(&scores(Target::Task(task), 0.3), task, project));
        assert!(!supports(&scores(PROJECT, 0.29), task, project));
        assert!(!supports(&scores(PROJECT, 0.9), task, ProjectId(8)));
        assert!(!supports(&TargetScores::default(), task, project));
    }

    #[test]
    fn trim_drops_old_unrecognized_time() {
        let (a, b) = (ctx("a"), ctx("b"));
        let mut d = Detector::default();
        work(&mut d, 0, HOUR, Seen::Active(&a));
        work(&mut d, HOUR + STEP, HOUR + STEP + DELAY, Seen::Active(&b));
        d.trim(DELAY);
        let left = d.due(HOUR + STEP + DELAY, DELAY).unwrap();
        assert!(left.iter().all(|s| s.context.same_as(&b)));
        assert_eq!(left[0].start, HOUR + STEP);

        // One minute of B is not enough alone: A stays, but not all of it.
        let mut d = Detector::default();
        work(&mut d, 0, HOUR, Seen::Active(&a));
        work(&mut d, HOUR + STEP, HOUR + STEP + MINUTE, Seen::Active(&b));
        d.trim(DELAY);
        let left = d.due(HOUR + STEP + MINUTE, DELAY).unwrap();
        assert!(left[0].context.same_as(&a));
        assert!(left[0].start >= HOUR - DELAY, "{}", left[0].start);
    }

    fn segment(context: Context, minutes: Millis) -> Segment {
        Segment { context, start: 0, active: minutes * MINUTE }
    }

    fn scores(target: Target, score: f64) -> TargetScores {
        let best = Match { key: ContextKey::new(ContextKind::Host, "a"), score, pinned: false };
        TargetScores::from_scored(vec![Scored { target, score, best }])
    }

    const PROJECT: Target = Target::Project(ProjectId(7));

    #[test]
    fn brief_matches_are_diluted() {
        let segments = [segment(ctx("a"), 1), segment(ctx("b"), 9)];
        let out = blend(&segments, &[scores(PROJECT, 0.6), TargetScores::default()]);
        assert!((out.projects[&ProjectId(7)].score - 0.06).abs() < 1e-9);
    }

    #[test]
    fn keyless_time_is_neutral() {
        let segments = [segment(keyless(), 2), segment(ctx("a"), 1)];
        let out = blend(&segments, &[TargetScores::default(), scores(PROJECT, 0.6)]);
        assert!((out.projects[&ProjectId(7)].score - 0.6).abs() < 1e-9);
        assert!(blend(&[segment(keyless(), 2)], &[TargetScores::default()]).is_empty());
    }

    #[test]
    fn dominant_context_is_the_longest_with_keys() {
        let segments = [
            segment(keyless(), 9),
            segment(ctx("a"), 2),
            segment(ctx("b"), 3),
            segment(ctx("a"), 2),
        ];
        assert!(dominant(&segments).unwrap().same_as(&ctx("a")));
        assert!(dominant(&segments[..1]).is_none());
    }

    fn tasks() -> Vec<Task> {
        [(1, 9), (2, 7)]
            .map(|(id, project)| Task {
                id: TaskId(id),
                project_id: ProjectId(project),
                name: String::new(),
                project: String::new(),
                client: String::new(),
                mine: false,
                pending: false,
            })
            .to_vec()
    }

    fn reason() -> Reason {
        let key = ContextKey::new(ContextKind::Host, "a");
        Reason { key, score: 0.6, via_project: false, pinned: false, source: Default::default() }
    }

    #[test]
    fn suggests_first_promoted_task_and_its_project() {
        let order = SmartOrder {
            order: vec![1, 0],
            reasons: [(TaskId(2), reason())].into(),
            project: None,
        };
        let expected = Suggestion { task: Some(TaskId(2)), project: ProjectId(7) };
        assert_eq!(suggestion(&order, &tasks()), Some(expected));
    }

    #[test]
    fn project_only_when_order_has_a_project() {
        let order = SmartOrder {
            order: vec![1, 0],
            reasons: [(TaskId(2), reason())].into(),
            project: Some((ProjectId(3), reason())),
        };
        let expected = Suggestion { task: None, project: ProjectId(3) };
        assert_eq!(suggestion(&order, &tasks()), Some(expected));
    }

    #[test]
    fn nothing_confident_is_none() {
        assert_eq!(suggestion(&SmartOrder::most_recent(&tasks()), &tasks()), None);
    }
}
