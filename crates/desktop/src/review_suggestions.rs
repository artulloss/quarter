//! Review Time's suggestions and the user's answers to them.
//!
//! Suggestions come from the activity timeline, guessed again with what is
//! known now (see `quarter_core::context::review`). They are worked out when
//! Review Time opens, the week changes, time is edited or an answer is given,
//! then kept, so they don't change while being read.
//!
//! * **Apply** moves the suggested range, or adds it as a draft, and confirms
//!   the links behind the guess.
//! * **Dismiss** teaches nothing.
//! * **Reject** marks the links behind the guess as wrong.
//!
//! Every answer also settles its range: it is not suggested for that project
//! again. ⌘Z takes back the latest answer, with what it taught, or the latest
//! time edit, whichever is newer. Answers can be undone until Quarter quits.

use std::cell::RefCell;
use std::collections::HashMap;

use gpui::Context as Cx;
use quarter_core::context::guess::CARRY_MS;
use quarter_core::context::review::MIN_SUGGESTION;
use quarter_core::context::{
    Association, ContextKey, ContextKind, Evidence, Feedback, Interval, ReviewSuggestion, Settled,
    SuggestionKind, Target, TrackedSpan, evidence, reguess, suggest, without_settled,
};
use quarter_core::timeedit::{self, NewEntry, Op, Plan, TaskRef};
use quarter_core::{MergeRule, Millis, ProjectId, RoundingPolicy, Span, TaskId, format, now_ms};
use quarter_storage::{LinkChange, SessionRecord, Store, Undo};

use crate::model::AppModel;
use crate::review_ai::{Reviewed, day_start, locked};

/// The project of a task the catalog no longer has.
const UNKNOWN: ProjectId = ProjectId(u32::MAX);

/// A suggestion as Review Time shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct ReviewItem {
    pub suggestion: ReviewSuggestion,
    /// The task Apply would use; `None` when it can't be applied.
    pub apply_to: Option<TaskId>,
}

#[derive(Default)]
pub struct ReviewState {
    cache: RefCell<Option<(CacheKey, Review)>>,
    /// Answers that can be undone, oldest first.
    answers: Vec<Answer>,
    /// Undone answers that made an edit, for when the edit is redone.
    undone: Vec<Answer>,
}

impl ReviewState {
    /// Works the suggestions out again when they are next shown.
    pub fn refresh(&self) {
        self.cache.replace(None);
    }

    /// Answers can't be undone any more.
    pub fn forget_answers(&mut self) {
        self.answers.clear();
        self.undone.clear();
        self.refresh();
    }
}

/// What the suggestions are kept for.
#[derive(PartialEq)]
struct CacheKey {
    week: (Millis, Millis),
    provider: &'static str,
    sessions: Vec<SessionKey>,
    running: Option<(TaskId, Millis)>,
}

#[derive(PartialEq)]
struct SessionKey {
    id: i64,
    task: TaskId,
    span: Span,
    moved_from: Option<(Millis, Millis)>,
    gone: bool,
    locked: bool,
}

/// The suggestions of a week, and what they are based on.
#[derive(Default)]
struct Review {
    items: Vec<ReviewItem>,
    intervals: Vec<Interval>,
    links: Links,
}

/// Everything learned, by key.
#[derive(Default)]
struct Links(HashMap<ContextKey, Vec<Association>>);

impl Links {
    fn new(all: impl Iterator<Item = Association>) -> Self {
        let mut links = Self::default();
        for a in all {
            links.0.entry(a.key.clone()).or_default().push(a);
        }
        links
    }

    fn add(&mut self, key: &ContextKey, more: Vec<Association>) {
        if !more.is_empty() {
            self.0.insert(key.clone(), more);
        }
    }

    fn of(&self, keys: &[ContextKey]) -> Vec<Association> {
        keys.iter().filter_map(|k| self.0.get(k)).flatten().cloned().collect()
    }
}

/// An answer that can be undone.
struct Answer {
    /// The edit Apply made.
    edit: Option<i64>,
    /// The latest time edit when a Dismiss or Reject was given.
    after_edit: Option<i64>,
    range: Settled,
    /// Row id of the settled range.
    settled: i64,
    links: Vec<LinkChange>,
    summary: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum UndoNext {
    Answer,
    Edit,
}

/// What ⌘Z undoes first, given the latest edit not undone yet.
fn undo_next(last: Option<&Answer>, last_edit: Option<i64>) -> UndoNext {
    match last {
        Some(a) if a.edit.or(a.after_edit) == last_edit => UndoNext::Answer,
        _ => UndoNext::Edit,
    }
}

/// Settles the range of `s` and gives `feedback` (`None`: teaches nothing) on
/// the links behind it. Returns the settled row and the links that changed.
fn record_answer(
    store: &mut Store,
    provider: &str,
    s: &ReviewSuggestion,
    e: &Evidence,
    feedback: Option<Feedback>,
    now: Millis,
) -> Result<(i64, Vec<LinkChange>), String> {
    let project = Target::Project(s.project);
    let mut links: Vec<(ContextKey, Target)> = Vec::new();
    let mut add = |key: &ContextKey, target| {
        if key.kind == ContextKind::Task && target == project {
            return; // a page is about its task only
        }
        let link = (key.clone(), target);
        if !links.contains(&link) {
            links.push(link);
        }
    };
    if let Some(feedback) = feedback {
        for (key, target) in &e.supporting {
            add(key, project);
            if feedback == Feedback::Wrong {
                add(key, *target);
            } else if matches!(s.target, Target::Task(_)) {
                add(key, s.target);
            }
        }
        if feedback == Feedback::Wrong {
            // Wrong here, which says nothing about where it was recognized.
            e.carried.iter().for_each(|key| add(key, project));
        }
    }
    let failed = |e| format!("could not save the answer: {e}");
    let range = Settled { project: s.project, start: s.start, end: s.end };
    let settled = store.settle_review(provider, range).map_err(failed)?;
    let Some(feedback) = feedback else { return Ok((settled, Vec::new())) };
    match store.link_feedback(provider, &links, feedback, now) {
        Ok(changes) => Ok((settled, changes)),
        Err(e) => {
            let _ = store.unsettle_review(settled);
            Err(failed(e))
        }
    }
}

/// Undoes what [`record_answer`] did.
fn take_back(store: &mut Store, provider: &str, a: &Answer) -> Result<(), String> {
    store
        .restore_links(provider, &a.links)
        .and_then(|()| store.unsettle_review(a.settled))
        .map_err(|e| format!("Undo failed: {e}"))
}

/// Does again what [`take_back`] undid.
fn give_again(store: &mut Store, provider: &str, a: &mut Answer) -> Result<(), String> {
    let failed = |e| format!("could not save the answer: {e}");
    a.settled = store.settle_review(provider, a.range).map_err(failed)?;
    let again: Vec<LinkChange> = a
        .links
        .iter()
        .rev()
        .map(|l| LinkChange { before: l.after.clone(), after: l.before.clone(), ..l.clone() })
        .collect();
    store.restore_links(provider, &again).map_err(failed)
}

/// What a Reject that changed `links` did: names the site, else the most
/// specific key.
fn reject_summary(project: &str, links: &[LinkChange]) -> String {
    let keys = || links.iter().map(|l| &l.key);
    let key =
        keys().find(|k| k.kind == ContextKind::Host).or_else(|| keys().min_by_key(|k| k.kind));
    let Some(key) = key else { return "Dismissed (nothing here to unlearn)".into() };
    let app = (key.kind == ContextKind::App)
        .then(|| quarter_platform::context::installed_app_name(&key.value))
        .flatten();
    format!("Won't suggest {project} for {} again", app.as_deref().unwrap_or(key.label()))
}

/// Where an entry moved by hand was recorded: that time was worked and is
/// logged, so it is not untracked.
fn moved_from(s: &SessionRecord) -> Option<(Millis, Millis)> {
    (s.placed && !s.manual()).then_some((s.started_at, s.ended_at))
}

/// [`suggest`] against the time the entries count for ([`SessionRecord::span`])
/// and the `running` timer (task, start, now).
fn suggest_unlogged(
    intervals: &[Interval],
    sessions: &[SessionRecord],
    running: Option<(TaskId, Millis, Millis)>,
    project_of: impl Fn(TaskId) -> Option<ProjectId>,
) -> Vec<ReviewSuggestion> {
    let span = |task, start, end| TrackedSpan {
        start,
        end,
        task,
        project: project_of(task).unwrap_or(UNKNOWN),
    };
    let live = || sessions.iter().filter(|s| !s.status.gone());
    let mut tracked: Vec<TrackedSpan> =
        live().map(|s| span(s.task_id, s.span().start, s.span().end())).collect();
    tracked.extend(running.map(|(task, start, now)| span(task, start, now)));
    let mut found = suggest(intervals, &tracked, &project_of, MIN_SUGGESTION);
    found.retain(|s| s.kind != SuggestionKind::Untracked);
    tracked.extend(
        live().filter_map(|s| moved_from(s).map(|(start, end)| span(s.task_id, start, end))),
    );
    let untracked = suggest(intervals, &tracked, &project_of, MIN_SUGGESTION);
    found.extend(untracked.into_iter().filter(|s| s.kind == SuggestionKind::Untracked));
    found
}

/// The entry of `task` that `s` calls misfiled.
fn misfiled_entry<'a>(
    sessions: &'a [SessionRecord],
    s: &ReviewSuggestion,
    task: TaskId,
) -> Option<&'a SessionRecord> {
    sessions
        .iter()
        .filter(|e| !e.status.gone() && e.task_id == task)
        .find(|e| e.span().start < s.end && e.span().end() > s.start)
}

/// Moves the suggested range of the entries tracked on `from` to `to`.
fn plan_move(
    day: &Reviewed,
    s: &ReviewSuggestion,
    from: TaskId,
    to: TaskId,
    twelve_hour: bool,
) -> Result<Plan, String> {
    let entries: Vec<i64> = day
        .entries
        .iter()
        .filter(|e| e.task_id == from && e.started_at < s.end && e.ended_at > s.start)
        .map(|e| e.id)
        .collect();
    if entries.is_empty() {
        // An empty list would mean every entry.
        return Err("That time is not in an entry that can be changed".into());
    }
    let op =
        Op::MoveRange { start: s.start, end: s.end, entries, task: TaskRef::Id(to), note: None };
    let ctx = timeedit::Context {
        entries: &day.entries,
        neighbours: &day.neighbours,
        day_start: day.scope.start(),
        days: day.scope.days(),
        running: day.running,
        twelve_hour,
        // A move never merges.
        merge: MergeRule {
            rounding: RoundingPolicy::default(),
            align_ms: 0,
            utc_offset_ms: &|_| 0,
        },
        resolve: &|r| match r {
            TaskRef::Id(id) => Some(*id),
            TaskRef::Query(_) => None,
        },
    };
    timeedit::plan(&ctx, &[op]).map_err(|problems| problems.join("; "))
}

/// `to`, if Apply can use it now. `day` is the one the misfiled entry starts on.
fn apply_target(
    to: Option<TaskId>,
    s: &ReviewSuggestion,
    day: Option<&Reviewed>,
    twelve_hour: bool,
) -> Option<TaskId> {
    let to = to?;
    match s.kind {
        SuggestionKind::Untracked => Some(to),
        SuggestionKind::Misclassified { task, .. } => {
            plan_move(day?, s, task, to, twelve_hour).is_ok().then_some(to)
        }
    }
}

impl AppModel {
    /// Untracked or possibly misfiled time in the shown week: untracked
    /// first, then by start. Empty when suggestions or the timeline are off.
    pub fn review_items(&self) -> Vec<ReviewItem> {
        self.with_review(|r| r.items.clone())
    }

    fn with_review<T>(&self, read: impl FnOnce(&Review) -> T) -> T {
        let key = CacheKey {
            week: self.history_week(),
            provider: self.provider_key(),
            sessions: self
                .sessions
                .iter()
                .map(|s| SessionKey {
                    id: s.id,
                    task: s.task_id,
                    span: s.span(),
                    moved_from: moved_from(s),
                    gone: s.status.gone(),
                    locked: locked(s.status),
                })
                .collect(),
            running: self.state().running().map(|a| (a.task_id, a.started_at)),
        };
        let mut cache = self.review.cache.borrow_mut();
        match &mut *cache {
            Some((k, review)) if *k == key => read(review),
            stale => read(&stale.insert((key, self.work_out_review())).1),
        }
    }

    fn work_out_review(&self) -> Review {
        if !self.settings.suggests_in_review() {
            return Review::default();
        }
        let (start, end) = self.history_week();
        let provider = self.provider_key();
        // What is carried into the week was recognized just before it.
        let stored =
            self.store.intervals_between(provider, start - CARRY_MS, end).unwrap_or_default();
        if stored.is_empty() {
            return Review::default();
        }
        let now = now_ms();
        let mut links = Links::new(self.associations().into_iter().map(|r| r.association));
        for key in stored.iter().filter_map(|i| i.context.key(ContextKind::Task)) {
            let key = std::slice::from_ref(key);
            let mut assocs = links.of(key);
            self.add_pages(&mut assocs, key, now);
            links.add(&key[0], assocs);
        }
        let project_of = |t| self.catalog.task(t).map(|t| t.project_id);
        let mut intervals =
            reguess(&stored, |k| links.of(k), project_of, self.settings.smart_matching, now);
        intervals.retain(|i| i.end > start);

        let running = self.state().running().map(|a| (a.task_id, a.started_at, now));
        let mut found = suggest_unlogged(&intervals, &self.sessions, running, project_of);
        found.retain(|s| {
            !matches!(s.kind, SuggestionKind::Misclassified { tracked, .. } if tracked == UNKNOWN)
                && self.catalog.project(s.project).is_some()
                && s.start >= start
        });
        let settled = self.store.settled_reviews(provider, start, end).unwrap_or_default();
        let mut found = without_settled(found, &settled, MIN_SUGGESTION);
        found.sort_by_key(|s| (s.kind != SuggestionKind::Untracked, s.start));
        let items = found
            .into_iter()
            .map(|suggestion| ReviewItem { apply_to: self.apply_to(&suggestion), suggestion })
            .collect();
        Review { items, intervals, links }
    }

    /// The task Apply would use for `s`.
    fn apply_to(&self, s: &ReviewSuggestion) -> Option<TaskId> {
        let to = match s.target {
            Target::Task(t) if self.catalog.task(t).is_some() => Some(t),
            _ => self
                .catalog
                .task_indices_in(s.project)
                .first()
                .map(|&i| self.catalog.tasks[i as usize].id),
        };
        apply_target(to, s, self.misfiled_day(s).as_ref(), self.settings.twelve_hour)
    }

    /// The day on which the entry that `s` calls misfiled starts.
    fn misfiled_day(&self, s: &ReviewSuggestion) -> Option<Reviewed> {
        let SuggestionKind::Misclassified { task, .. } = s.kind else { return None };
        misfiled_entry(&self.sessions, s, task).map(|e| self.review_day(day_start(e.span().start)))
    }

    /// The links behind `s`.
    fn evidence_for(&self, s: &ReviewSuggestion) -> Evidence {
        let project_of = |t| self.catalog.task(t).map(|t| t.project_id);
        self.with_review(|r| evidence(s, &r.intervals, |k| r.links.of(k), project_of, now_ms()))
    }

    /// Moves the suggested time to the suggested project, or adds it as a
    /// draft (an undoable time edit). Only on the user's explicit choice.
    pub fn apply_suggestion(
        &mut self,
        s: &ReviewSuggestion,
        cx: &mut Cx<Self>,
    ) -> Result<String, String> {
        // Planned again: the entry may have changed since it was shown.
        let task = self.apply_to(s).ok_or("This can't be applied right now")?;
        let evidence = self.evidence_for(s);
        let (verb, plan) = match s.kind {
            SuggestionKind::Untracked => {
                let entry = NewEntry {
                    task_id: task,
                    started_at: s.start,
                    ended_at: s.end,
                    note: String::new(),
                    billable_ms: None,
                    placed: false,
                    sources: Vec::new(),
                };
                ("Added", Plan { created: vec![entry], ..Plan::default() })
            }
            SuggestionKind::Misclassified { task: from, .. } => {
                let day = self.misfiled_day(s).ok_or("That entry is gone")?;
                ("Moved", plan_move(&day, s, from, task, self.settings.twelve_hour)?)
            }
        };
        let name = self.task_label(task).0;
        let summary = format!("{verb} {} to {name}", format::hm(s.end - s.start));
        self.apply_time_edit("context suggestion", &summary, &plan, cx)?;
        let edit = self.last_edit();
        self.answer(s, &evidence, Some(Feedback::Confirmed), edit, |_| summary, cx)
    }

    /// Hides the suggestion for good. Teaches nothing.
    pub fn dismiss_suggestion(
        &mut self,
        s: &ReviewSuggestion,
        cx: &mut Cx<Self>,
    ) -> Result<String, String> {
        self.answer(s, &Evidence::default(), None, None, |_| "Dismissed".into(), cx)
    }

    /// Hides the suggestion and marks what led to it as wrong.
    pub fn reject_suggestion(
        &mut self,
        s: &ReviewSuggestion,
        cx: &mut Cx<Self>,
    ) -> Result<String, String> {
        let evidence = self.evidence_for(s);
        let project =
            self.catalog.project(s.project).map_or("this project", |p| &p.name).to_string();
        let summary = |links: &[LinkChange]| reject_summary(&project, links);
        let result = self.answer(s, &evidence, Some(Feedback::Wrong), None, summary, cx);
        self.end_stretch();
        result
    }

    /// Records an answer. `edit` is the one Apply made.
    fn answer(
        &mut self,
        s: &ReviewSuggestion,
        evidence: &Evidence,
        feedback: Option<Feedback>,
        edit: Option<i64>,
        summary: impl FnOnce(&[LinkChange]) -> String,
        cx: &mut Cx<Self>,
    ) -> Result<String, String> {
        let provider = self.provider_key();
        let recorded = record_answer(&mut self.store, provider, s, evidence, feedback, now_ms());
        self.review.refresh();
        cx.notify();
        let (settled, links) = recorded?;
        let summary = summary(&links);
        let after_edit = self.last_edit();
        self.review.answers.push(Answer {
            edit,
            after_edit,
            range: Settled { project: s.project, start: s.start, end: s.end },
            settled,
            links,
            summary: summary.clone(),
        });
        Ok(summary)
    }

    /// The latest time edit that is not undone.
    fn last_edit(&self) -> Option<i64> {
        self.store.last_edit().ok().flatten().map(|(id, _)| id)
    }

    /// ⌘Z in Review Time: takes back the latest answer or time edit. Returns
    /// what happened to the time (`None`: no time edit was touched), and a
    /// message for the footer.
    pub fn undo_review(&mut self, cx: &mut Cx<Self>) -> (Option<Undo>, String) {
        let last = self.review.answers.last();
        if undo_next(last, self.last_edit()) == UndoNext::Edit {
            return self.undo_time_edit(cx);
        }
        let mut edit_undone = None;
        if last.is_some_and(|a| a.edit.is_some()) {
            let (undo, message) = self.undo_time_edit(cx);
            if !matches!(undo, Some(Undo::Undone(_))) {
                return (undo, message); // the time stays, and so does what it taught
            }
            edit_undone = undo;
        }
        let Some(answer) = self.review.answers.pop() else {
            return (edit_undone, "Nothing to undo".into());
        };
        let result = take_back(&mut self.store, self.settings.provider.key(), &answer);
        self.review.refresh();
        self.end_stretch();
        cx.notify();
        let message = match result {
            Ok(()) => format!("Undid: {}", answer.summary),
            Err(e) => return (edit_undone, e),
        };
        if answer.edit.is_some() {
            self.review.undone.push(answer);
        }
        (edit_undone, message)
    }

    /// ⇧⌘Z in Review Time: applies the latest undone time edit again, with
    /// the answer that made it. Returns as [`Self::undo_review`].
    pub fn redo_review(&mut self, cx: &mut Cx<Self>) -> (Option<Undo>, String) {
        let (redo, message) = self.redo_time_edit(cx);
        if !matches!(redo, Some(Undo::Redone(_))) {
            return (redo, message);
        }
        let edit = self.last_edit();
        let Some(i) = self.review.undone.iter().position(|a| a.edit == edit) else {
            return (redo, message);
        };
        let mut answer = self.review.undone.remove(i);
        let result = give_again(&mut self.store, self.settings.provider.key(), &mut answer);
        self.review.answers.push(answer);
        self.review.refresh();
        self.end_stretch();
        cx.notify();
        (redo, result.err().unwrap_or(message))
    }
}

#[cfg(test)]
mod tests {
    use quarter_core::context::{ActivityState, Context, GuessSource};
    use quarter_core::timeedit::Entry;
    use quarter_core::{HOUR, MINUTE, TimerState, Tracker, TrackerConfig};
    use quarter_storage::{EntryEdit, NewSessions};

    use super::*;
    use crate::review_ai::Scope;

    const P: &str = "mock";
    const NOW: Millis = 24 * HOUR;
    const WSP: ProjectId = ProjectId(1);
    const EMDR: ProjectId = ProjectId(2);
    const ON_WSP: Target = Target::Project(WSP);

    fn project_of(t: TaskId) -> Option<ProjectId> {
        Some(ProjectId(t.0 / 10))
    }

    fn host(v: &str) -> ContextKey {
        ContextKey::new(ContextKind::Host, v)
    }

    fn app() -> ContextKey {
        ContextKey::new(ContextKind::App, "browser")
    }

    fn active(from: i64, to: i64, key: &ContextKey) -> Interval {
        Interval {
            start: from * MINUTE,
            end: to * MINUTE,
            state: ActivityState::Active,
            context: Context { keys: vec![key.clone(), app()], ..Context::default() },
            suggestion: Some(ON_WSP),
            confidence: 0.6,
            source: GuessSource::Exact,
        }
    }

    fn suggestion(from: i64, to: i64, kind: SuggestionKind) -> ReviewSuggestion {
        ReviewSuggestion {
            start: from * MINUTE,
            end: to * MINUTE,
            target: ON_WSP,
            project: WSP,
            confidence: 0.6,
            label: String::new(),
            kind,
        }
    }

    fn links(store: &Store) -> Links {
        Links::new(store.all_context_associations(P).unwrap().into_iter().map(|r| r.association))
    }

    /// What would be suggested for `intervals` now, and the evidence for `s`.
    fn suggested(store: &Store, intervals: &[Interval]) -> Vec<ReviewSuggestion> {
        let links = links(store);
        let again = reguess(intervals, |k| links.of(k), project_of, true, NOW);
        let settled = store.settled_reviews(P, 0, NOW).unwrap();
        without_settled(suggest(&again, &[], project_of, MIN_SUGGESTION), &settled, MIN_SUGGESTION)
    }

    fn behind(store: &Store, intervals: &[Interval], s: &ReviewSuggestion) -> Evidence {
        let links = links(store);
        let again = reguess(intervals, |k| links.of(k), project_of, true, NOW);
        evidence(s, &again, |k| links.of(k), project_of, NOW)
    }

    fn confirm(store: &mut Store, key: &ContextKey, target: Target, times: usize) {
        for _ in 0..times {
            let key = std::slice::from_ref(key);
            store.context_feedback(P, key, target, Feedback::Confirmed, NOW).unwrap();
        }
    }

    fn answer(edit: Option<i64>, after_edit: Option<i64>) -> Answer {
        let range = Settled { project: WSP, start: 0, end: 30 * MINUTE };
        Answer { edit, after_edit, range, settled: 1, links: Vec::new(), summary: String::new() }
    }

    #[test]
    fn undo_takes_the_newest_first() {
        let reject = answer(None, Some(3));
        assert_eq!(undo_next(Some(&reject), Some(3)), UndoNext::Answer);
        assert_eq!(undo_next(Some(&reject), Some(4)), UndoNext::Edit);
        assert_eq!(undo_next(Some(&answer(Some(5), Some(3))), Some(5)), UndoNext::Answer);
        assert_eq!(undo_next(Some(&answer(None, None)), None), UndoNext::Answer);
        assert_eq!(undo_next(None, Some(3)), UndoNext::Edit);
    }

    #[test]
    fn reject_blocks_every_target_of_the_project() {
        let mut store = Store::open_in_memory().unwrap();
        let site = host("wsp.local");
        let targets = [ON_WSP, Target::Task(TaskId(10)), Target::Task(TaskId(11))];
        for t in targets {
            confirm(&mut store, &site, t, 5);
        }
        confirm(&mut store, &site, Target::Project(EMDR), 1);
        let intervals = [active(0, 30, &site)];
        let s = suggestion(0, 30, SuggestionKind::Untracked);
        let e = behind(&store, &intervals, &s);
        record_answer(&mut store, P, &s, &e, Some(Feedback::Wrong), NOW).unwrap();
        let rows = store.context_associations(P, &[site]).unwrap();
        let blocked: Vec<_> = rows.iter().filter(|a| a.wrong_block).map(|a| a.target).collect();
        assert_eq!(blocked, targets);
    }

    #[test]
    fn rejecting_hides_other_stretches_with_the_link_until_undone() {
        let mut store = Store::open_in_memory().unwrap();
        let site = host("wsp.local");
        confirm(&mut store, &site, ON_WSP, 5);
        let intervals = [active(0, 30, &site), active(60, 90, &site)];
        let before = suggested(&store, &intervals);
        assert_eq!(before.len(), 2);
        let e = behind(&store, &intervals, &before[0]);
        let (settled, links) =
            record_answer(&mut store, P, &before[0], &e, Some(Feedback::Wrong), NOW).unwrap();
        assert_eq!(suggested(&store, &intervals), []);

        let mut answer = Answer { settled, links, ..answer(None, None) };
        take_back(&mut store, P, &answer).unwrap();
        assert_eq!(suggested(&store, &intervals), before);
        give_again(&mut store, P, &mut answer).unwrap();
        assert_eq!(suggested(&store, &intervals), []);
        take_back(&mut store, P, &answer).unwrap();
        assert_eq!(suggested(&store, &intervals), before);
    }

    #[test]
    fn rejecting_a_bare_app_still_settles_it() {
        let mut store = Store::open_in_memory().unwrap();
        let mut carried = active(0, 30, &app());
        carried.source = GuessSource::Carry;
        let s = suggestion(0, 30, SuggestionKind::Untracked);
        let e = evidence(&s, &[carried], |_| Vec::new(), project_of, NOW);
        let (_, links) = record_answer(&mut store, P, &s, &e, Some(Feedback::Wrong), NOW).unwrap();
        assert_eq!(links, []);
        assert_eq!(store.settled_reviews(P, 0, NOW).unwrap().len(), 1);
        assert_eq!(reject_summary("WSP", &links), "Dismissed (nothing here to unlearn)");
    }

    #[test]
    fn rejecting_a_carried_guess_blocks_the_stretchs_own_context() {
        let mut store = Store::open_in_memory().unwrap();
        let here = host("other.example");
        let s = suggestion(0, 30, SuggestionKind::Untracked);
        let e = Evidence { supporting: Vec::new(), carried: vec![here.clone()] };
        let (_, links) = record_answer(&mut store, P, &s, &e, Some(Feedback::Wrong), NOW).unwrap();
        assert_eq!(links.len(), 1);
        assert!(store.context_associations(P, &[here]).unwrap()[0].wrong_block);
        assert_eq!(reject_summary("WSP", &links), "Won't suggest WSP for other.example again");
    }

    #[test]
    fn apply_confirms_only_what_the_activity_pointed_at() {
        let task = Target::Task(TaskId(10));
        for (target, expected) in [(ON_WSP, vec![ON_WSP]), (task, vec![ON_WSP, task])] {
            let mut store = Store::open_in_memory().unwrap();
            let s = ReviewSuggestion { target, ..suggestion(0, 30, SuggestionKind::Untracked) };
            let e = Evidence {
                supporting: vec![(host("wsp.local"), ON_WSP), (host("wsp.local"), task)],
                carried: vec![host("other.example")],
            };
            let (_, links) =
                record_answer(&mut store, P, &s, &e, Some(Feedback::Confirmed), NOW).unwrap();
            let mut confirmed: Vec<_> = links.iter().map(|l| l.target).collect();
            confirmed.sort_unstable();
            assert_eq!(confirmed, expected);
            assert!(links.iter().all(|l| l.after.as_ref().unwrap().positive == 1));
            assert!(links.iter().all(|l| l.key == host("wsp.local")), "carrying teaches nothing");
            assert_eq!(store.settled_reviews(P, 0, NOW).unwrap().len(), 1);
        }
    }

    #[test]
    fn dismiss_teaches_nothing() {
        let mut store = Store::open_in_memory().unwrap();
        let s = suggestion(0, 30, SuggestionKind::Untracked);
        let e = Evidence {
            supporting: vec![(host("wsp.local"), ON_WSP)],
            carried: vec![host("other.example")],
        };
        let (_, links) = record_answer(&mut store, P, &s, &e, None, NOW).unwrap();
        assert_eq!(links, []);
        assert!(store.all_context_associations(P).unwrap().is_empty());
        let settled = Settled { project: WSP, start: 0, end: 30 * MINUTE };
        assert_eq!(store.settled_reviews(P, 0, NOW).unwrap(), [settled]);
    }

    #[test]
    fn the_message_names_the_site_else_the_most_specific_key() {
        let change = |kind, value: &str| LinkChange {
            key: ContextKey::new(kind, value),
            target: ON_WSP,
            before: None,
            after: None,
        };
        let path = change(ContextKind::Path, "wsp.local/admin");
        let site = change(ContextKind::Host, "wsp.local");
        let folder = change(ContextKind::Workspace, "theme");
        let text = |links: &[LinkChange]| reject_summary("WSP", links);
        assert_eq!(text(&[path.clone(), site]), "Won't suggest WSP for wsp.local again");
        assert_eq!(text(&[folder, path]), "Won't suggest WSP for wsp.local/admin again");
    }

    /// An entry of task 10 recorded from minute 0 to 30, then moved to 60.
    fn moved_entry() -> Vec<SessionRecord> {
        let mut store = Store::open_in_memory().unwrap();
        let span = Span::new(0, 30 * MINUTE);
        let mut timer = Tracker::new(TrackerConfig::default(), TimerState::Idle);
        let new = NewSessions::drafts(P);
        store.apply(&timer.start(TaskId(10), span.start).unwrap(), |_| None, new).unwrap();
        let id = store.apply(&timer.stop(span.end()).unwrap(), |_| None, new).unwrap().unwrap();
        let edit = EntryEdit {
            id,
            start: Some(60 * MINUTE),
            billable_ms: span.ms,
            note: String::new(),
            billable: None,
        };
        store.edit_entries(&[edit], false).unwrap();
        store.recent_sessions(9).unwrap()
    }

    #[test]
    fn a_moved_entry_covers_both_where_it_is_and_where_it_was() {
        let sessions = moved_entry();
        let site = host("wsp.local");
        let intervals = [active(0, 30, &site), active(60, 90, &site)];
        assert_eq!(suggest_unlogged(&intervals, &sessions, None, project_of), []);
    }

    #[test]
    fn time_is_misfiled_where_the_entry_counts() {
        let sessions = moved_entry();
        let at = |from, to| suggestion(from, to, SuggestionKind::Untracked);
        assert!(misfiled_entry(&sessions, &at(60, 90), TaskId(10)).is_some());
        assert_eq!(misfiled_entry(&sessions, &at(0, 30), TaskId(10)), None);
    }

    const TRACKED: TaskId = TaskId(20);

    /// 12:46–13:36 on EMDR, with the suggestion that 12:58–13:19 was WSP.
    fn misfiled(locked: bool) -> (Reviewed, ReviewSuggestion) {
        let entry = Entry {
            id: 1,
            task_id: TRACKED,
            started_at: (12 * 60 + 46) * MINUTE,
            ended_at: (13 * 60 + 36) * MINUTE,
            billable_ms: 0,
            edited: false,
            placed: false,
            note: String::new(),
            billable: true,
            locked,
            remote: false,
        };
        let kind = SuggestionKind::Misclassified { tracked: EMDR, task: TRACKED };
        (
            Reviewed {
                scope: Scope::Day(0),
                entries: vec![entry],
                running: None,
                neighbours: Vec::new(),
            },
            suggestion(12 * 60 + 58, 13 * 60 + 19, kind),
        )
    }

    #[test]
    fn moving_a_range_splits_the_entry() {
        let (day, s) = misfiled(false);
        let plan = plan_move(&day, &s, TRACKED, TaskId(10), false).unwrap();
        assert_eq!(plan.superseded, [1]);
        let mut pieces: Vec<_> = plan
            .created
            .iter()
            .map(|e| (e.started_at / MINUTE - 720, e.ended_at / MINUTE - 720, e.task_id))
            .collect();
        pieces.sort_unstable();
        assert_eq!(pieces, [(46, 58, TRACKED), (58, 79, TaskId(10)), (79, 96, TRACKED)]);
    }

    #[test]
    fn a_locked_or_running_entry_cannot_be_applied() {
        let to = Some(TaskId(10));
        let (day, s) = misfiled(false);
        assert_eq!(apply_target(to, &s, Some(&day), false), to);
        assert_eq!(apply_target(None, &s, Some(&day), false), None);
        let (locked, _) = misfiled(true);
        assert_eq!(apply_target(to, &s, Some(&locked), false), None);
        let running = Reviewed {
            scope: Scope::Day(0),
            entries: Vec::new(),
            running: Some((TRACKED, day.entries[0].started_at)),
            neighbours: Vec::new(),
        };
        assert_eq!(apply_target(to, &s, Some(&running), false), None);
        assert_eq!(apply_target(to, &s, None, false), None);
        // Nothing has to move for untracked time.
        let s = suggestion(0, 30, SuggestionKind::Untracked);
        assert_eq!(apply_target(to, &s, None, false), to);
    }
}
