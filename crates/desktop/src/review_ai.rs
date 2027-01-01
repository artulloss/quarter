//! Conversational time review: what the AI is told about the day, how its
//! task references are resolved, and how an approved plan is applied.
//!
//! The AI only ever proposes [`timeedit::Op`]s. `timeedit::plan` validates
//! them and computes the result; storage applies it by superseding the
//! originals (kept, restorable with ⌘Z) and inserting replacements.

use gpui::Context;
use quarter_core::search::FuzzyIndex;
use quarter_core::timeedit::{self, Entry, Extra, Offer, Op, OpTime, Plan, TaskRef};
use quarter_core::{
    Clock, HOUR, MINUTE, Millis, ProjectId, SECOND, Span, TaskId, TimerState, format, now_ms,
};
use quarter_platform::utc_offset_secs;
use quarter_storage::{EditInput, SessionRecord, Store, SubmitStatus, Undo};

use crate::model::AppModel;

/// Why a plan is refused when its entries are no longer as previewed.
pub(crate) const CHANGED_MEANWHILE: &str =
    "Some entries were submitted or changed meanwhile, so nothing was changed";

/// Most tasks listed for the AI besides the day's own.
const CANDIDATE_TASKS: usize = 60;

/// Local midnight (as UTC millis) of the day containing `ts`.
pub fn day_start(ts: Millis) -> Millis {
    let off = Millis::from(utc_offset_secs(ts)) * SECOND;
    let local = ts + off;
    let midnight_local = local - local.rem_euclid(24 * HOUR);
    // Re-evaluate the offset at midnight (DST changes happen at night).
    midnight_local - Millis::from(utc_offset_secs(midnight_local - off)) * SECOND
}

/// Local midnight starting `day`, a day number (days since 1970-01-01).
pub fn midnight(day: i64) -> Millis {
    // Noon UTC can fall on the next day in far-eastern time zones, so go by the
    // offset instead.
    let wall = day * 24 * HOUR;
    let guess = wall - Millis::from(utc_offset_secs(wall)) * SECOND;
    wall - Millis::from(utc_offset_secs(guess)) * SECOND
}

fn utc_offset_ms(ts: Millis) -> Millis {
    Millis::from(utc_offset_secs(ts)) * SECOND
}

const CLOCK: Clock<'static> = Clock { utc_offset_ms: &utc_offset_ms };

/// Local midnight ending the day that starts at `day`, 23 to 25 hours later.
fn next_day(clock: &Clock<'_>, day: Millis) -> Millis {
    clock.midnight(day + 36 * HOUR)
}

/// What the clock shows at `ts`, counted from the midnight starting `day`:
/// past 24 h on the day after.
fn since_midnight(clock: &Clock<'_>, day: Millis, ts: Millis) -> Millis {
    let next = next_day(clock, day);
    match ts {
        _ if ts < day => ts - day,
        _ if ts < next => clock.face(ts),
        _ => 24 * HOUR + clock.face(ts),
    }
}

/// Where each of `kept`, which is `all` with some left out, stands in `all`,
/// counted from 1.
fn positions<T: PartialEq>(kept: &[Extra<T>], all: &[Extra<T>]) -> Vec<usize> {
    let mut rest = all.iter().zip(1..);
    kept.iter().filter_map(|k| rest.find(|(e, _)| *e == k).map(|(_, n)| n)).collect()
}

/// Local midnight starting the week that contains `ts`; weeks start on
/// Monday, or on Sunday when `monday_first` is false.
pub fn week_start(ts: Millis, monday_first: bool) -> Millis {
    let day = day_start(ts);
    let off = Millis::from(utc_offset_secs(day)) * SECOND;
    let days = (day + off).div_euclid(24 * HOUR);
    // 1970-01-01 was a Thursday; 0 = Sunday.
    let weekday = (days + 4).rem_euclid(7);
    let back = if monday_first { (weekday + 6) % 7 } else { weekday };
    // Aim at midday so 23- and 25-hour (DST) days can't land on the wrong day.
    day_start(day - back * 24 * HOUR + 12 * HOUR)
}

/// Local midnight starting the week after the one starting at `start`.
pub fn next_week(start: Millis) -> Millis {
    day_start(start + 7 * 24 * HOUR + 12 * HOUR)
}

/// Local midnight starting the week before the one starting at `start`.
pub fn prev_week(start: Millis, monday_first: bool) -> Millis {
    week_start(start - 12 * HOUR, monday_first)
}

/// The line naming the entry the person has selected, if it is among `entries`.
fn selected_line(entries: &[Entry], selected: Option<i64>) -> Option<String> {
    let id = selected.filter(|&id| entries.iter().any(|e| e.id == id))?;
    Some(format!(
        "SELECTED: entry {id}. \"this\" or \"it\" most likely means that entry, but the request \
         may be about any entry.\n"
    ))
}

/// Most notes of what happened before that the AI is told.
const NOTES_TOLD: usize = 5;

/// Something that already happened in this chat.
#[derive(Debug, PartialEq)]
pub enum Note {
    /// A proposal was applied: what was asked, and the reply that said what it does.
    Applied {
        asked: String,
        reply: String,
        /// Extras offered with it that weren't ticked.
        left_out: Vec<String>,
    },
    Undone(String),
    Redone(String),
}

impl Note {
    /// The note for an undo or redo; `None` if nothing changed.
    pub fn from_undo(undo: &Undo) -> Option<Self> {
        match undo {
            Undo::Undone(summary) => Some(Self::Undone(summary.clone())),
            Undo::Redone(summary) => Some(Self::Redone(summary.clone())),
            Undo::Nothing | Undo::Blocked(_) | Undo::Changed(_) => None,
        }
    }

    /// The note as one line.
    fn line(&self) -> String {
        let line = |text: &str| text.split_whitespace().collect::<Vec<_>>().join(" ");
        match self {
            Self::Applied { asked, reply, left_out } => {
                let mut said = format!("- asked \"{}\", applied: {}", line(asked), line(reply));
                if !left_out.is_empty() {
                    let left: Vec<String> =
                        left_out.iter().map(|l| format!("“{}”", line(l))).collect();
                    said.push_str(&format!(" (offered but left out: {})", left.join(", ")));
                }
                said.push('\n');
                said
            }
            Self::Undone(summary) => format!("- the person then undid: {}\n", line(summary)),
            Self::Redone(summary) => format!("- the person then redid: {}\n", line(summary)),
        }
    }
}

/// The part of the instructions about what happened before, oldest first.
fn earlier(notes: &[Note]) -> Option<String> {
    let latest = &notes[notes.len().saturating_sub(NOTES_TOLD)..];
    (!latest.is_empty()).then(|| {
        let mut s = String::from(
            "\nEARLIER (oldest first): what already happened. ENTRIES shows the result, so \
             don't repeat an applied edit. What was left out or undone was NOT done: propose it \
             only if the person asks for it.\n",
        );
        s.extend(latest.iter().map(Note::line));
        s
    })
}

/// What an AI edit is about, by the local midnight that starts it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Day(Millis),
    Week(Millis),
}

impl Scope {
    pub fn start(self) -> Millis {
        match self {
            Scope::Day(start) | Scope::Week(start) => start,
        }
    }

    /// From its first midnight to the one that ends it.
    pub fn range(self) -> (Millis, Millis) {
        match self {
            Scope::Day(start) => (start, day_end(start)),
            Scope::Week(start) => (start, next_week(start)),
        }
    }

    pub fn days(self) -> u8 {
        match self {
            Scope::Day(_) => 1,
            Scope::Week(_) => 7,
        }
    }
}

/// The entries under review.
pub struct Reviewed {
    pub scope: Scope,
    pub entries: Vec<Entry>,
    pub running: Option<(TaskId, Millis)>,
    /// See [`timeedit::Context::neighbours`].
    pub neighbours: Vec<Span>,
}

/// What is under review of `scope`: of the loaded `sessions`, and the timer.
fn reviewed(scope: Scope, sessions: &[SessionRecord], state: TimerState) -> Reviewed {
    let (start, end) = scope.range();
    let mut entries: Vec<Entry> = sessions
        .iter()
        .map(|s| (s, s.span()))
        .filter(|(s, span)| !s.status.gone() && span.start >= start && span.start < end)
        .map(|(s, _)| review_entry(s))
        .collect();
    entries.sort_by_key(|e| e.started_at);
    // Wherever it started: an edit must not run into it.
    let running = match state {
        TimerState::Running(a) => Some((a.task_id, a.started_at)),
        _ => None,
    };
    Reviewed { scope, entries, running, neighbours: Vec::new() }
}

/// Whether `plan` newly takes up time the timer running `since` has.
fn runs_into_timer(plan: &Plan, since: Millis) -> bool {
    // It has no end yet.
    plan.in_the_way(&[Span::new(since, Millis::MAX / 4)]).is_some()
}

/// Live entries outside `scope` that an edit of it could run into: those that
/// reach into it, and those that start within a day after it. Read from the
/// store, as the loaded week ends where they may begin.
fn neighbours(store: &Store, scope: Scope) -> Vec<Span> {
    let (start, end) = scope.range();
    // Unread, they are still checked for before anything is saved.
    let near = store.sessions_overlapping(start, day_end(end)).unwrap_or_default();
    let spans = near.iter().map(SessionRecord::span);
    spans.filter(|s| s.start < start || s.start >= end).collect()
}

/// The entry that stands where `plan` newly puts time, as things are now.
fn in_the_way(store: &Store, plan: &Plan) -> quarter_storage::Result<Option<Span>> {
    let from = plan.created.iter().map(|c| c.started_at).min();
    let to = plan.created.iter().map(|c| c.ended_at).max();
    let (Some(from), Some(to)) = (from, to) else { return Ok(None) };
    let mut near = store.sessions_overlapping(from, to)?;
    near.retain(|s| !plan.superseded.contains(&s.id));
    Ok(plan.in_the_way(&near.iter().map(SessionRecord::span).collect::<Vec<_>>()))
}

/// How the refusal ends when an entry is in the way of a preview.
const IN_THE_WAY: &str = "is in the way, so nothing was changed";

/// Whether `error` says the preview no longer fits what is recorded.
pub(crate) fn outdated_preview(error: &str) -> bool {
    error == CHANGED_MEANWHILE || error.ends_with(IN_THE_WAY)
}

/// The heading of the instructions: what is under review, and which dates its
/// operations may name.
fn under_review(scope: Scope) -> String {
    // Midday is on the same date however the clocks changed.
    let date = |midnight: Millis| {
        let noon = midnight + 12 * HOUR;
        format::local_date(noon, utc_offset_secs(noon))
    };
    let (start, end) = scope.range();
    match scope {
        Scope::Day(_) => format!(
            "DAY UNDER REVIEW: {} (times below are local, 24-hour).\n\
             \"date\" is the day of an operation's times: leave it null. Only this day can be \
             changed here. If the request names another day or the week, or an entry that is not \
             listed here, set \"needs_week\" to true with no operations or extras: the app asks \
             again with the whole week. Otherwise set it to false.\n",
            date(start)
        ),
        Scope::Week(_) => format!(
            "WEEK UNDER REVIEW: {} to {} (times below are local, 24-hour).\n\
             \"date\" (YYYY-MM-DD) is the day of an operation's times; only the dates under \
             ENTRIES are allowed. remove_range, move_range and add need one, and cover that day \
             only: repeat them for each day. In split and set_times, null means the day the entry \
             is on when the operation applies (after an earlier one moved it, the new day); \
             another date in set_times moves the entry there. Other operations need no date; one \
             given must be the entry's own. merge only joins entries of one day.\n\
             Set \"needs_week\" to false and \"extras\" to []. If asked about a day outside this \
             week, say in \"reply\" that it isn't on screen.\n",
            date(start),
            date(end - 24 * HOUR)
        ),
    }
}

/// The lines for the entries, each with its start: a week's under their dates,
/// all of which are listed.
fn entry_list(scope: Scope, rows: &[(Millis, String)]) -> String {
    let lines = |from: Millis, to: Millis| {
        let on = rows.iter().filter(|(at, _)| (from..to).contains(at));
        let lines: String = on.map(|(_, line)| line.as_str()).collect();
        if lines.is_empty() { "(none)\n".to_string() } else { lines }
    };
    match scope {
        Scope::Day(_) => {
            let all: String = rows.iter().map(|(_, line)| line.as_str()).collect();
            if all.is_empty() { "(none)\n".to_string() } else { all }
        }
        Scope::Week(start) => {
            let (mut out, mut day) = (String::new(), start);
            for _ in 0..scope.days() {
                let next = day_end(day);
                let number = format::local_days(day + 12 * HOUR, utc_offset_secs(day + 12 * HOUR));
                out.push_str(&format!(
                    "{} ({}):\n{}",
                    format::iso_date(number),
                    format::day_label(number),
                    lines(day, next)
                ));
                day = next;
            }
            out
        }
    }
}

/// The session as an edit sees it.
fn review_entry(s: &SessionRecord) -> Entry {
    let span = s.span();
    Entry {
        id: s.id,
        task_id: s.task_id,
        started_at: span.start,
        ended_at: span.end(),
        billable_ms: s.billable_ms,
        edited: s.edited || s.placed,
        placed: s.placed,
        note: s.note.clone(),
        billable: s.billable,
        locked: locked(s.status),
        remote: matches!(
            s.status,
            SubmitStatus::Sent | SubmitStatus::Edited | SubmitStatus::UpdateFailed
        ),
    }
}

/// Sent entries can be edited (storage turns that into remote
/// updates/deletions); ones with a request pending can't.
pub fn locked(status: SubmitStatus) -> bool {
    !(status.local()
        || matches!(status, SubmitStatus::Sent | SubmitStatus::Edited | SubmitStatus::UpdateFailed))
}

/// Local midnight ending the day that starts at `day`.
pub(crate) fn day_end(day: Millis) -> Millis {
    next_day(&CLOCK, day)
}

/// What the AI is told about an entry it must leave alone.
fn lock_note(status: SubmitStatus) -> &'static str {
    match status {
        _ if !locked(status) => "",
        SubmitStatus::Conflict => " LOCKED (conflict)",
        _ => " LOCKED (being submitted)",
    }
}

impl Reviewed {
    /// The timer as the AI is told of it: one that started by the end of what
    /// is under review.
    fn timer_within(&self) -> Option<(TaskId, Millis)> {
        let end = self.scope.range().1;
        self.running.filter(|&(_, since)| since < end)
    }
}

impl AppModel {
    /// Entries of the local day starting at `start`, without neighbours: for
    /// edits that only take up time those entries had.
    pub fn review_day(&self, start: Millis) -> Reviewed {
        self.loaded(Scope::Day(start))
    }

    /// What the AI reviews and may change, with its neighbours.
    pub fn review(&self, scope: Scope) -> Reviewed {
        Reviewed { neighbours: neighbours(&self.store, scope), ..self.loaded(scope) }
    }

    /// Entries that start within `scope` (discarded ones excluded; ones with a
    /// request queued or in flight included but locked), at their recorded
    /// times or the ones set by hand ([`SessionRecord::span`]).
    fn loaded(&self, scope: Scope) -> Reviewed {
        reviewed(scope, &self.sessions, self.state())
    }

    /// The projects worked on in what is under review, each once.
    pub(crate) fn projects_of(&self, review: &Reviewed) -> Vec<ProjectId> {
        let timer = review.timer_within().map(|(t, _)| t);
        let tasks = review.entries.iter().map(|e| e.task_id).chain(timer);
        let mut projects = Vec::new();
        for project in tasks.filter_map(|t| self.task(t)).map(|t| t.project_id) {
            if !projects.contains(&project) {
                projects.push(project);
            }
        }
        projects
    }

    pub fn task_label(&self, id: TaskId) -> (String, String) {
        if let Some(t) = self.task(id) {
            return (t.name.clone(), t.project.clone());
        }
        self.sessions
            .iter()
            .find(|s| s.task_id == id)
            .map(|s| (s.task_name.clone(), s.project.clone()))
            .unwrap_or_else(|| ("Unknown task".into(), String::new()))
    }

    /// Resolves an AI task reference: a known id, or the best fuzzy match.
    pub fn resolve_task(&self, r: &TaskRef) -> Option<TaskId> {
        match r {
            TaskRef::Id(id) => self.task(*id).map(|t| t.id),
            TaskRef::Query(q) => {
                let tasks = &self.catalog.tasks;
                let mut index = FuzzyIndex::new(tasks);
                let mut hits = Vec::new();
                index.search(q, &mut hits);
                hits.first().map(|h| tasks[h.index as usize].id)
            }
        }
    }

    /// Runs `f` with what planning an edit of `review` needs.
    pub(crate) fn edit_context<R>(
        &self,
        review: &Reviewed,
        f: impl FnOnce(&timeedit::Context<'_>) -> R,
    ) -> R {
        let resolve = |r: &TaskRef| self.resolve_task(r);
        f(&timeedit::Context {
            entries: &review.entries,
            neighbours: &review.neighbours,
            day_start: review.scope.start(),
            days: review.scope.days(),
            running: review.running,
            twelve_hour: self.settings.twelve_hour,
            merge: self.settings.merge_rule(),
            resolve: &resolve,
        })
    }

    /// Plans `ops`: moments, or as [`timeedit::parse_proposal`] gives them.
    pub fn plan_edit<T: OpTime>(
        &self,
        review: &Reviewed,
        ops: &[Op<T>],
    ) -> Result<Plan, Vec<String>> {
        self.edit_context(review, |ctx| timeedit::plan(ctx, ops))
    }

    /// A proposal as it can be offered, the plan of its operations alone, and
    /// where each extra offered stands in `extras`, counted from 1.
    pub(crate) fn offer_edit<T: OpTime + PartialEq>(
        &self,
        review: &Reviewed,
        ops: &[Op<T>],
        extras: &[Extra<T>],
    ) -> Result<(Offer<T>, Plan, Vec<usize>), Vec<String>> {
        self.edit_context(review, |ctx| {
            let offer = Offer::new(ctx, ops.to_vec(), extras.to_vec())?;
            let plan = offer.plan(ctx, &[])?;
            let numbers = positions(offer.extras(), extras);
            Ok((offer, plan, numbers))
        })
    }

    /// The entry as an edit sees it now; `None` if it is gone or discarded.
    pub(crate) fn entry_now(&self, id: i64) -> Option<Entry> {
        let s = self.store.session(id).ok().flatten()?;
        (!s.status.gone()).then(|| review_entry(&s))
    }

    /// Applies an approved plan. `Err` when an entry changed meanwhile.
    pub fn apply_time_edit(
        &mut self,
        request: &str,
        summary: &str,
        plan: &Plan,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let input = EditInput {
            request,
            summary,
            superseded: &plan.superseded,
            created: &plan.created,
            provider: self.provider_key(),
            rounding: self.settings.rounding,
            align_ms: self.settings.align_minutes * MINUTE,
            utc_offset_ms: &utc_offset_ms,
            now: now_ms(),
            release: self.settings.auto_submit,
            expect_remote: Some(&plan.remote),
        };
        // The preview would overwrite what changed since it was made.
        let stale = plan.stale(|id| self.entry_now(id));
        // Nor into the timer, which may have been started since.
        let timer = self.state().running().map(|a| a.started_at);
        let timer = timer.filter(|&since| !stale && runs_into_timer(plan, since));
        // Nor may it run into what was recorded, or read, since.
        let taken = match stale || timer.is_some() {
            true => None,
            false => in_the_way(&self.store, plan)
                .map_err(|e| format!("could not save the edit: {e}"))?,
        };
        let result = match stale || timer.is_some() || taken.is_some() {
            true => Ok(None),
            false => self.store.apply_edit(&input),
        };
        self.reload_sessions();
        self.pump_outbox(cx); // auto-submit: changes to sent entries go out
        cx.notify();
        match result {
            Ok(Some(_)) => Ok(()),
            Ok(None) => Err(match taken {
                _ if let Some(since) = timer => {
                    let day = format::local_day_label(since, utc_offset_secs(since));
                    let at = self.settings.time(since);
                    format!("The running timer (started {at} on {day}) {IN_THE_WAY}")
                }
                Some(span) => {
                    let noon = day_start(span.start) + 12 * HOUR;
                    let day = format::local_day_label(noon, utc_offset_secs(noon));
                    let time =
                        |t| format::local_time(t, utc_offset_secs(t), self.settings.twelve_hour);
                    let (from, to) = (time(span.start), time(span.end()));
                    format!("An entry at {from}–{to} on {day} {IN_THE_WAY}")
                }
                None => CHANGED_MEANWHILE.into(),
            }),
            Err(e) => Err(format!("could not save the edit: {e}")),
        }
    }

    /// Undoes the latest time edit: what happened (`None`: it failed), and a
    /// message for the footer.
    pub(crate) fn undo_time_edit(&mut self, cx: &mut Context<Self>) -> (Option<Undo>, String) {
        let result = self.store.undo_last_edit(now_ms());
        self.after_undo(result, "undo", cx)
    }

    /// Applies the latest undone time edit again; returns as
    /// [`Self::undo_time_edit`].
    pub(crate) fn redo_time_edit(&mut self, cx: &mut Context<Self>) -> (Option<Undo>, String) {
        let result = self.store.redo_last_edit();
        self.after_undo(result, "redo", cx)
    }

    fn after_undo(
        &mut self,
        result: quarter_storage::Result<Undo>,
        verb: &str,
        cx: &mut Context<Self>,
    ) -> (Option<Undo>, String) {
        self.reload_sessions();
        self.pump_outbox(cx); // submitted edits: the reversal goes out
        cx.notify();
        let web = self.provider.as_ref().map_or("the provider", |p| p.web_name());
        let message = match &result {
            Ok(Undo::Nothing) => format!("Nothing to {verb}"),
            Ok(Undo::Undone(s)) => format!("Undid: {s}"),
            Ok(Undo::Redone(s)) => format!("Redid: {s}"),
            Ok(Undo::Blocked(s)) => blocked_message(verb, s, web),
            Ok(Undo::Changed(s)) => {
                format!("Can't {verb} “{s}”: its entries were changed in {web} since")
            }
            Err(e) => format!("Could not {verb}: {e}"),
        };
        (result.ok(), message)
    }

    /// The instructions for the time-review assistant, describing what is under
    /// review, which entry the person has selected and what happened before in
    /// the chat.
    pub fn review_instructions(
        &self,
        review: &Reviewed,
        selected: Option<i64>,
        notes: &[Note],
    ) -> String {
        let start = review.scope.start();
        let week = matches!(review.scope, Scope::Week(_));
        // The midnight a time is counted from: in a week, that of its own day.
        let base = |ts: Millis| if week { day_start(ts) } else { start };
        let t = |from: Millis, ts: Millis| timeedit::clock(since_midnight(&CLOCK, base(from), ts));
        let mut s = String::from(INSTRUCTIONS);
        s.push_str("\n\n");
        s.push_str(&under_review(review.scope));
        if self.settings.twelve_hour {
            s.push_str(
                "In \"reply\", write times as 12-hour with AM/PM (2:05 PM). Operations \
                 still use 24-hour \"HH:MM\".\n",
            );
        }
        let now = now_ms();
        let (from, to) = review.scope.range();
        if (from..to).contains(&now) {
            let date = match week {
                true => format!("{} ", format::local_date(now, utc_offset_secs(now))),
                false => String::new(),
            };
            s.push_str(&format!("Current time: {date}{}\n", t(now, now)));
        }
        s.push_str(&format!(
            "Rounding: billable time is rounded to {} minutes unless overridden.\n\
             The person sees each entry's start as its \"listed as\" time when one is given \
             (the start submitted to the time tracker), so they may refer to an entry by \
             either time. Operations always use the recorded times.\n\nENTRIES:\n",
            self.settings.rounding.increment_ms / MINUTE
        ));
        let mut rows = Vec::new();
        let mut listed: Vec<TaskId> = Vec::new();
        for e in &review.entries {
            let (name, project) = self.task_label(e.task_id);
            // The list shows the aligned (submitted) start, so the person may
            // refer to the entry by that time rather than the recorded one.
            let shown = self
                .sessions
                .iter()
                .find(|x| x.id == e.id)
                .map(|x| x.submit_start)
                .filter(|&ss| ss != e.started_at)
                .map(|ss| format!(" (listed as {})", t(e.started_at, ss)))
                .unwrap_or_default();
            let non_billable = self.sessions.iter().any(|x| x.id == e.id && !x.billable);
            let lock = self.sessions.iter().find(|x| x.id == e.id).map(|x| lock_note(x.status));
            let row = format!(
                "- entry {}: {}–{}{} ({} min) task_id={} \"{}\" [{}] billable {} min{}{}{}{}\n",
                e.id,
                t(e.started_at, e.started_at),
                t(e.started_at, e.ended_at),
                shown,
                (e.ended_at - e.started_at) / MINUTE,
                e.task_id.0,
                name,
                project,
                e.billable_ms / MINUTE,
                if e.edited { " (set by hand)" } else { "" },
                if non_billable { " NON-BILLABLE" } else { "" },
                if e.note.is_empty() { String::new() } else { format!(" note: \"{}\"", e.note) },
                lock.unwrap_or_default(),
            );
            rows.push((e.started_at, row));
            if !listed.contains(&e.task_id) {
                listed.push(e.task_id);
            }
        }
        s.push_str(&entry_list(review.scope, &rows));
        if let Some((task, since)) = review.timer_within() {
            let (name, _) = self.task_label(task);
            let date = match week {
                true => format!("{} ", format::local_date(since, utc_offset_secs(since))),
                false => String::new(),
            };
            s.push_str(&format!(
                "- RUNNING TIMER since {date}{} on task_id={} \"{name}\" (cannot be edited)\n",
                t(since, since),
                task.0
            ));
        }
        if let Some(line) = selected_line(&review.entries, selected) {
            s.push_str(&line);
        }
        if let Some(earlier) = earlier(notes) {
            s.push_str(&earlier);
        }
        s.push_str("\nTASKS (task_id \"name\" [project]):\n");
        let others = self.catalog.tasks.iter().filter(|t| t.mine && !listed.contains(&t.id));
        let ids = listed.clone().into_iter().chain(others.map(|t| t.id).take(CANDIDATE_TASKS));
        for id in ids {
            let (name, project) = self.task_label(id);
            s.push_str(&format!("- {} \"{name}\" [{project}]\n", id.0));
        }
        s.push_str(
            "For any other task, leave task_id null and put words from its name (and \
             project) in task_query.\n",
        );
        s
    }
}

const INSTRUCTIONS: &str = "\
You help a person correct their recorded work time in a time tracker. You never \
change anything yourself: you propose operations, the app validates them and shows \
a preview, and the person approves or asks for changes.

Reply with JSON: {\"reply\": short summary or question (see Wording), \
\"needs_week\": true or false (see below), \"operations\": [...], \"extras\": [...]}. \"operations\" is always the COMPLETE list for everything \
asked so far in this conversation (it replaces your previous proposal), applied in \
order. If the request is unclear or would need guessing, ask in \"reply\" and \
return the previous operations unchanged (or [] if none).

Do what was asked in \"operations\". Anything else you notice that looks wrong \
goes in \"extras\" (at most 3, most serious first): each is {\"label\", \"operations\"}, a short label \
saying what it changes and its own operations, which are applied after the main \
ones and must not depend on other extras. The person ticks the ones they want. \
Never ask \"should I also…?\" for something that fits an extra. Don't invent \
extras: use [] when nothing else looks wrong. Still ask in \"reply\" when the \
request itself is unclear.

Every operation has all fields; use null for fields it does not use. Times are \
\"HH:MM\" (24-hour, local), on the day \"date\" says (see below). An \"end\" after \
midnight is written past 24:00, as ENTRIES does (\"25:00\" is 1:00 the next morning); an \
end before its start is an error. Entry ids come from ENTRIES.
- remove_range {start, end, entries?}: remove that time from whatever overlaps it \
(breaks, lunch, \"carve out 15 minutes at 4:10\"). entries limits it to those ids.
- move_range {start, end, entries?, task_id|task_query, note?}: give that time to \
another task (\"the first 20 minutes of this were really X\").
- add {start, end, task_id|task_query, note}: time that was not tracked; must not \
overlap other entries.
- split {entry, at}: split an entry in two.
- merge {entries, note?}: combine consecutive entries of the SAME task into one (it \
starts at the earliest start and lasts their total time). Gaps between them are not \
added. Only for work fragmented by stopping and restarting the timer: no other entry \
in between, and at most half the rounding interval between their tracked or rounded times.
- set_times {entry, start, end}: change when an entry started and ended (\"the \
meeting was 8:30 to 9:00\"). Always use this to move, extend or shorten an entry, \
never remove + add; must not overlap other entries.
- set_note {entry, note}: replace a description (\"\" clears it).
- set_billable {entry, minutes}: override billable minutes (rounding otherwise \
applies automatically; do not set it just to round).
- set_task {entry, task_id|task_query}
- remove {entry}

Rules: never touch LOCKED entries or the running timer. Prefer the fewest \
operations. When cleaning up descriptions, keep their meaning, fix spelling and \
grammar, make them concise and professional, and never invent work.

Wording of \"reply\" and of each extra's \"label\" (not of entry descriptions): \
simple technical English in the style of ASD-STE100. Short sentences with one idea \
each, active voice, common words, and the same word for the same thing. No filler, \
no \"I\". The preview already shows every change in detail, so \"reply\" says at a \
high level what changed and for which task or day: \"Removed lunch from Website QA.\" \
Never list entries, times, durations or old and new values, and never be so general that the \
edit can't be recognized later (\"Updated your entries.\"). Always say what you could \
not do and why (\"Did not change Standup. It is locked.\"), and any assumption you \
made. A question asks for everything that is missing at once, such as which entry when \
several match, and may give times if they are needed to tell entries apart. Keep \"reply\" to one sentence, two if needed, and under 120 characters.";

/// The edit can't be undone or redone while a request for one of its entries
/// is out, or may have landed.
fn blocked_message(verb: &str, summary: &str, web: &str) -> String {
    format!(
        "Can't {verb} “{summary}” yet: a change to its entries may or may not have reached {web}. \
         Read it back or retry the change in its original account. Deliberately discarding the entry also lets this edit go"
    )
}

#[cfg(test)]
mod blocked_tests {
    use super::*;

    #[test]
    fn a_blocked_undo_says_what_it_waits_for() {
        assert_eq!(
            blocked_message("undo", "Shortened", "Acme"),
            "Can't undo “Shortened” yet: a change to its entries may or may not have reached \
             Acme. Read it back or retry the change in its original account. Deliberately discarding the entry also lets this edit go"
        );
    }
}

#[cfg(test)]
mod tests {
    use quarter_core::format::parse_iso_date;
    use quarter_storage::{ManualEntry, NewSessions};

    use super::*;

    #[test]
    fn weeks_start_on_the_chosen_day() {
        let ts = 1_760_000_000_000;
        for monday_first in [true, false] {
            let start = week_start(ts, monday_first);
            assert_eq!(start, day_start(start));
            assert!(start <= ts && ts < next_week(start));
            let label = format::local_day_label(start + 12 * HOUR, utc_offset_secs(start));
            assert!(label.starts_with(if monday_first { "Mon" } else { "Sun" }), "{label}");
            assert_eq!(next_week(prev_week(start, monday_first)), start);
            assert_eq!(week_start(next_week(start) - 1, monday_first), start);
        }
    }

    #[test]
    fn days_with_a_clock_change_follow_the_clock() {
        // UTC-5 until 2 AM on the day, UTC-4 from then on: 23 hours long.
        let midnight = 20_000 * 24 * HOUR + 5 * HOUR;
        let offset = |t: Millis| if t < midnight + 2 * HOUR { -5 * HOUR } else { -4 * HOUR };
        let clock = Clock { utc_offset_ms: &offset };
        let next = midnight + 23 * HOUR;
        assert_eq!(next_day(&clock, midnight), next);
        assert_eq!(since_midnight(&clock, midnight, midnight + 8 * HOUR), 9 * HOUR);
        assert_eq!(since_midnight(&clock, midnight, next + HOUR), 25 * HOUR);
    }

    #[test]
    fn extras_keep_their_places_in_the_list_when_some_are_left_out() {
        let extra = |label: &str| -> Extra { Extra { label: label.into(), ops: vec![] } };
        let all = [extra("gone"), extra("a"), extra("also gone"), extra("a")];
        assert_eq!(positions(&[extra("a"), extra("a")], &all), [2, 4]);
    }

    /// Monday 28 December 2026, wherever the tests run.
    fn monday() -> Millis {
        midnight(parse_iso_date("2026-12-28").unwrap())
    }

    fn running(since: Millis) -> TimerState {
        TimerState::Running(quarter_core::ActiveTimer { task_id: TaskId(1), started_at: since })
    }

    #[test]
    fn a_timer_started_after_the_day_is_still_checked_but_not_listed() {
        let since = day_end(monday()) + HOUR;
        let review = reviewed(Scope::Day(monday()), &[], running(since));
        assert_eq!(review.running, Some((TaskId(1), since)));
        assert_eq!(review.timer_within(), None);
        let within = reviewed(Scope::Day(monday()), &[], running(monday()));
        assert_eq!(within.timer_within(), Some((TaskId(1), monday())));
    }

    #[test]
    fn a_plan_runs_into_the_timer_only_with_time_it_newly_takes() {
        let at = |hour: i64| monday() + hour * HOUR;
        let entry = Entry {
            id: 1,
            task_id: TaskId(1),
            started_at: at(9),
            ended_at: at(12),
            billable_ms: 3 * HOUR,
            edited: false,
            placed: false,
            note: String::new(),
            billable: true,
            locked: false,
            remote: false,
        };
        let plan = |op: Op| {
            timeedit::plan(
                &timeedit::Context {
                    entries: std::slice::from_ref(&entry),
                    neighbours: &[],
                    day_start: monday(),
                    days: 1,
                    running: None,
                    twelve_hour: false,
                    merge: quarter_core::merge::MergeRule {
                        rounding: Default::default(),
                        align_ms: 0,
                        utc_offset_ms: &utc_offset_ms,
                    },
                    resolve: &|_| Some(TaskId(1)),
                },
                &[op],
            )
            .unwrap()
        };
        let set = |from, to| plan(Op::SetTimes { entry: 1, start: at(from), end: at(to) });
        assert!(runs_into_timer(&set(9, 14), at(13)));
        // It overlapped the timer before; shortening it takes nothing new.
        assert!(!runs_into_timer(&set(9, 11), at(10)));
        assert!(!runs_into_timer(&set(8, 12), at(12)));
    }

    #[test]
    fn what_happened_before_says_that_what_was_left_out_was_not_done() {
        let note = Note::Undone("x".into());
        let said = earlier(std::slice::from_ref(&note)).unwrap();
        assert!(said.contains("What was left out or undone was NOT done"), "{said}");
        assert!(!said.contains("these are done"), "{said}");
    }

    #[test]
    fn a_scope_covers_its_day_or_week() {
        let day = Scope::Day(monday());
        assert_eq!((day.range(), day.days()), ((monday(), day_end(monday())), 1));
        let week = Scope::Week(monday());
        assert_eq!((week.range(), week.days()), ((monday(), next_week(monday())), 7));
    }

    #[test]
    fn the_ai_is_told_what_is_under_review_and_which_dates_it_may_use() {
        assert_eq!(
            under_review(Scope::Day(monday())),
            "DAY UNDER REVIEW: 2026-12-28 (times below are local, 24-hour).\n\
             \"date\" is the day of an operation's times: leave it null. Only this day can be \
             changed here. If the request names another day or the week, or an entry that is not \
             listed here, set \"needs_week\" to true with no operations or extras: the app asks \
             again with the whole week. Otherwise set it to false.\n"
        );
        let week = under_review(Scope::Week(monday()));
        assert!(
            week.starts_with(
                "WEEK UNDER REVIEW: 2026-12-28 to 2027-01-03 (times below are local, 24-hour).\n"
            ),
            "{week}"
        );
        for part in ["only the dates under ENTRIES", "remove_range, move_range and add need one"] {
            assert!(week.contains(part), "{week}");
        }
        assert!(week.contains("null means the day the entry is on"), "{week}");
        assert!(
            week.ends_with(
                "Set \"needs_week\" to false and \"extras\" to []. If asked about a day outside \
                 this week, say in \"reply\" that it isn't on screen.\n"
            ),
            "{week}"
        );
    }

    #[test]
    fn a_weeks_entries_are_listed_by_day_with_every_date() {
        let at = |day: i64, hour: i64| {
            midnight(parse_iso_date("2026-12-28").unwrap() + day) + hour * HOUR
        };
        let rows = [(at(0, 9), "- one\n".to_string()), (at(2, 9), "- two\n".to_string())];
        assert_eq!(
            entry_list(Scope::Week(monday()), &rows),
            "2026-12-28 (Mon 28 Dec):\n- one\n\
             2026-12-29 (Tue 29 Dec):\n(none)\n\
             2026-12-30 (Wed 30 Dec):\n- two\n\
             2026-12-31 (Thu 31 Dec):\n(none)\n\
             2027-01-01 (Fri 1 Jan):\n(none)\n\
             2027-01-02 (Sat 2 Jan):\n(none)\n\
             2027-01-03 (Sun 3 Jan):\n(none)\n"
        );
        assert_eq!(entry_list(Scope::Day(monday()), &rows[..1]), "- one\n");
        assert_eq!(entry_list(Scope::Day(monday()), &[]), "(none)\n");
    }

    /// A store holding half an hour from 00:30 on the day `day` after the
    /// Monday, and the entry's id.
    fn with_entry_on(day: i64) -> (Store, i64) {
        let mut store = Store::open_in_memory().unwrap();
        let id = add_at(&mut store, day);
        (store, id)
    }

    fn add_at(store: &mut Store, day: i64) -> i64 {
        let start = midnight(parse_iso_date("2026-12-28").unwrap() + day) + 30 * MINUTE;
        let entry = ManualEntry {
            task_id: TaskId(1),
            span: Span { start, ms: 30 * MINUTE },
            note: String::new(),
            billable: None,
        };
        store.add_entry(&entry, None, NewSessions::drafts("mock")).unwrap()
    }

    /// Plans an add of 23:00–25:00 on the date, against `scope` as the store
    /// has it around it.
    fn add_late(store: &Store, scope: Scope, date: &str) -> Result<Plan, Vec<String>> {
        let resolve = |_: &TaskRef| Some(TaskId(1));
        let near = neighbours(store, scope);
        let ctx = timeedit::Context {
            entries: &[],
            neighbours: &near,
            day_start: scope.start(),
            days: scope.days(),
            running: None,
            twelve_hour: false,
            merge: quarter_core::MergeRule {
                rounding: Default::default(),
                align_ms: 0,
                utc_offset_ms: &utc_offset_ms,
            },
            resolve: &resolve,
        };
        let op = serde_json::json!({ "op": "add", "date": date, "start": "23:00",
            "end": "25:00", "task_id": 1 });
        let proposal = serde_json::json!({ "operations": [op] });
        timeedit::plan(&ctx, &timeedit::parse_proposal(&proposal).unwrap().ops)
    }

    #[test]
    fn the_next_morning_outside_what_is_reviewed_is_not_overlapped() {
        // A day's chat, then a week's last night, whose next day isn't loaded.
        let (store, _) = with_entry_on(1);
        let why = add_late(&store, Scope::Day(monday()), "2026-12-28").unwrap_err();
        assert!(why[0].contains("overlaps an entry at 00:30–01:00 on Tue 29 Dec"), "{why:?}");
        let (store, _) = with_entry_on(7);
        let why = add_late(&store, Scope::Week(monday()), "2027-01-03").unwrap_err();
        assert!(why[0].contains("00:30–01:00 on Mon 4 Jan"), "{why:?}");
        assert!(add_late(&store, Scope::Week(monday()), "2027-01-02").is_ok());
    }

    #[test]
    fn neighbours_are_what_reaches_in_or_starts_within_a_day_after() {
        let (mut store, _) = with_entry_on(0);
        let next = add_at(&mut store, 1);
        add_at(&mut store, 2);
        add_at(&mut store, -1);
        let found = neighbours(&store, Scope::Day(monday()));
        assert_eq!(found, [store.session(next).unwrap().unwrap().span()]);
    }

    #[test]
    fn an_entry_that_appeared_since_stops_apply() {
        let (mut store, _) = with_entry_on(3);
        let plan = add_late(&store, Scope::Day(monday()), "2026-12-28").unwrap();
        assert_eq!(in_the_way(&store, &plan).unwrap(), None);
        let new = add_at(&mut store, 1);
        let taken = in_the_way(&store, &plan).unwrap();
        assert_eq!(taken, Some(store.session(new).unwrap().unwrap().span()));
    }

    #[test]
    fn midnight_starts_the_numbered_day() {
        for day in 20_400..20_800 {
            let start = midnight(day);
            assert_eq!(quarter_core::format::local_days(start, utc_offset_secs(start)), day);
            assert_eq!(day_start(start), start);
        }
    }

    #[test]
    fn a_conflicting_entry_is_locked_and_named_so() {
        assert!(locked(SubmitStatus::Conflict));
        assert_eq!(lock_note(SubmitStatus::Conflict), " LOCKED (conflict)");
        assert_eq!(lock_note(SubmitStatus::Updating), " LOCKED (being submitted)");
        assert_eq!(lock_note(SubmitStatus::Sent), "");
    }

    #[test]
    fn only_a_listed_selected_entry_is_named() {
        let entry = |id| Entry {
            id,
            task_id: TaskId(1),
            started_at: 0,
            ended_at: HOUR,
            billable_ms: HOUR,
            edited: false,
            placed: false,
            note: String::new(),
            billable: true,
            locked: false,
            remote: false,
        };
        let entries = [entry(3), entry(4)];
        assert_eq!(
            selected_line(&entries, Some(4)).as_deref(),
            Some(
                "SELECTED: entry 4. \"this\" or \"it\" most likely means that entry, but \
                 the request may be about any entry.\n"
            )
        );
        assert_eq!(selected_line(&entries, Some(9)), None);
        assert_eq!(selected_line(&entries, None), None);
    }

    fn applied(n: usize) -> Note {
        Note::Applied { asked: format!("ask {n}"), reply: format!("did {n}"), left_out: Vec::new() }
    }

    #[test]
    fn what_was_applied_is_told_in_order() {
        assert_eq!(earlier(&[]), None);
        let two = [
            applied(1),
            Note::Applied {
                asked: "ask 2".into(),
                reply: "Did\ntwo lines.".into(),
                left_out: vec![],
            },
        ];
        assert_eq!(
            earlier(&two).unwrap(),
            "\nEARLIER (oldest first): what already happened. ENTRIES shows the result, so \
             don't repeat an applied edit. What was left out or undone was NOT done: propose it \
             only if the person asks for it.\n\
             - asked \"ask 1\", applied: did 1\n\
             - asked \"ask 2\", applied: Did two lines.\n"
        );
    }

    #[test]
    fn extras_left_out_are_named() {
        let note = Note::Applied {
            asked: "ask".into(),
            reply: "Did it.".into(),
            left_out: vec!["Fix a\ntypo".into(), "Lunch".into()],
        };
        assert_eq!(
            note.line(),
            "- asked \"ask\", applied: Did it. (offered but left out: “Fix a typo”, “Lunch”)\n"
        );
    }

    #[test]
    fn only_the_latest_five_notes_are_told() {
        let notes: Vec<Note> = (1..=7).map(applied).collect();
        let told = earlier(&notes).unwrap();
        let asked: Vec<usize> = (1..=7).filter(|n| told.contains(&format!("ask {n}"))).collect();
        assert_eq!(asked, [3, 4, 5, 6, 7]);
    }

    #[test]
    fn an_undone_or_redone_edit_is_said_so() {
        let notes: Vec<Note> = [
            Undo::Undone("Took lunch out".into()),
            Undo::Redone("Took lunch out".into()),
            Undo::Nothing,
            Undo::Blocked("Split".into()),
            Undo::Changed("Split".into()),
        ]
        .iter()
        .filter_map(Note::from_undo)
        .collect();
        let told = earlier(&notes).unwrap();
        let lines: Vec<&str> = told.lines().filter(|l| l.starts_with('-')).collect();
        assert_eq!(
            lines,
            ["- the person then undid: Took lunch out", "- the person then redid: Took lunch out",]
        );
    }

    #[test]
    fn day_start_is_local_midnight() {
        let ts = 1_760_000_000_000; // some afternoon
        let start = day_start(ts);
        let off = Millis::from(utc_offset_secs(start)) * SECOND;
        assert_eq!((start + off).rem_euclid(24 * HOUR), 0);
        assert!(start <= ts && ts - start < 25 * HOUR);
    }
}
