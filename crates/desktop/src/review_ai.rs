//! Conversational time review: what the AI is told about the day, how its
//! task references are resolved, and how an approved plan is applied.
//!
//! The AI only ever proposes [`timeedit::Op`]s. `timeedit::plan` validates
//! them and computes the result; storage applies it by superseding the
//! originals (kept, restorable with ⌘Z) and inserting replacements.

use gpui::Context;
use quarter_core::search::FuzzyIndex;
use quarter_core::timeedit::{self, Entry, Plan, TaskRef};
use quarter_core::{HOUR, MINUTE, Millis, SECOND, TaskId, TimerState, format, now_ms};
use quarter_platform::utc_offset_secs;
use quarter_storage::{EditInput, SubmitStatus, Undo};

use crate::model::AppModel;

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

/// The day under review.
pub struct Day {
    pub start: Millis,
    pub entries: Vec<Entry>,
    pub running: Option<(TaskId, Millis)>,
}

/// Sent entries can be edited (storage turns that into remote
/// updates/deletions); ones with a request pending can't.
pub fn locked(status: SubmitStatus) -> bool {
    !(status.local()
        || matches!(status, SubmitStatus::Sent | SubmitStatus::Edited | SubmitStatus::UpdateFailed))
}

impl AppModel {
    /// Entries recorded on the local day starting at `start` (discarded ones
    /// excluded; ones with a request queued or in flight included but locked).
    pub fn review_day(&self, start: Millis) -> Day {
        let end = start + 24 * HOUR;
        let mut entries: Vec<Entry> = self
            .sessions
            .iter()
            .filter(|s| s.started_at >= start && s.started_at < end)
            .filter(|s| !s.status.gone())
            .map(|s| Entry {
                id: s.id,
                task_id: s.task_id,
                started_at: s.started_at,
                ended_at: s.ended_at,
                billable_ms: s.billable_ms,
                edited: s.edited,
                note: s.note.clone(),
                locked: locked(s.status),
                remote: matches!(
                    s.status,
                    SubmitStatus::Sent | SubmitStatus::Edited | SubmitStatus::UpdateFailed
                ),
            })
            .collect();
        entries.sort_by_key(|e| e.started_at);
        let running = match self.state() {
            TimerState::Running(a) if a.started_at < end => Some((a.task_id, a.started_at)),
            _ => None,
        };
        Day { start, entries, running }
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

    pub fn plan_edit(&self, day: &Day, ops: &[timeedit::Op]) -> Result<Plan, Vec<String>> {
        let resolve = |r: &TaskRef| self.resolve_task(r);
        let ctx = timeedit::Context {
            entries: &day.entries,
            day_start: day.start,
            running: day.running,
            twelve_hour: self.settings.twelve_hour,
            merge: self.settings.merge_rule(),
            resolve: &resolve,
        };
        timeedit::plan(&ctx, ops)
    }

    /// Applies an approved plan. `Err` when an entry changed meanwhile.
    pub fn apply_time_edit(
        &mut self,
        request: &str,
        summary: &str,
        plan: &Plan,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        let offset = |ts: Millis| Millis::from(utc_offset_secs(ts)) * SECOND;
        let input = EditInput {
            request,
            summary,
            superseded: &plan.superseded,
            created: &plan.created,
            provider: self.provider_key(),
            rounding: self.settings.rounding,
            align_ms: self.settings.align_minutes * MINUTE,
            utc_offset_ms: &offset,
            now: now_ms(),
            release: self.settings.auto_submit,
            expect_remote: Some(&plan.remote),
        };
        let result = self.store.apply_edit(&input);
        self.reload_sessions();
        self.pump_outbox(cx); // auto-submit: changes to sent entries go out
        cx.notify();
        match result {
            Ok(Some(_)) => Ok(()),
            Ok(None) => {
                Err("Some entries were submitted or changed meanwhile, so nothing was changed; \
                     ask again for a fresh preview"
                    .into())
            }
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
        let message = match &result {
            Ok(Undo::Nothing) => format!("Nothing to {verb}"),
            Ok(Undo::Undone(s)) => format!("Undid: {s}"),
            Ok(Undo::Redone(s)) => format!("Redid: {s}"),
            Ok(Undo::Blocked(s)) => {
                format!("Can't {verb} “{s}” while it is being submitted; try again in a moment")
            }
            Err(e) => format!("Could not {verb}: {e}"),
        };
        (result.ok(), message)
    }

    /// The instructions for the time-review assistant, describing the day.
    pub fn review_instructions(&self, day: &Day) -> String {
        let off = utc_offset_secs(day.start + 12 * HOUR);
        let t = |ts: Millis| timeedit::clock(ts - day.start);
        let mut s = String::from(INSTRUCTIONS);
        s.push_str(&format!(
            "\n\nDAY UNDER REVIEW: {} (times below are local, 24-hour).\n",
            format::local_date(day.start + 12 * HOUR, off)
        ));
        if self.settings.twelve_hour {
            s.push_str(
                "In \"reply\", write times as 12-hour with AM/PM (2:05 PM). Operations \
                 still use 24-hour \"HH:MM\".\n",
            );
        }
        let now = now_ms();
        if now >= day.start && now < day.start + 24 * HOUR {
            s.push_str(&format!("Current time: {}\n", t(now)));
        }
        s.push_str(&format!(
            "Rounding: billable time is rounded to {} minutes unless overridden.\n\
             The person sees each entry's start as its \"listed as\" time when one is given \
             (the start submitted to the time tracker), so they may refer to an entry by \
             either time. Operations always use the recorded times.\n\nENTRIES:\n",
            self.settings.rounding.increment_ms / MINUTE
        ));
        if day.entries.is_empty() {
            s.push_str("(none)\n");
        }
        let mut listed: Vec<TaskId> = Vec::new();
        for e in &day.entries {
            let (name, project) = self.task_label(e.task_id);
            // The list shows the aligned (submitted) start, so the person may
            // refer to the entry by that time rather than the recorded one.
            let shown = self
                .sessions
                .iter()
                .find(|x| x.id == e.id)
                .map(|x| x.submit_start)
                .filter(|&ss| ss != e.started_at)
                .map(|ss| format!(" (listed as {})", t(ss)))
                .unwrap_or_default();
            let non_billable = self.sessions.iter().any(|x| x.id == e.id && !x.billable);
            s.push_str(&format!(
                "- entry {}: {}–{}{} ({} min) task_id={} \"{}\" [{}] billable {} min{}{}{}{}\n",
                e.id,
                t(e.started_at),
                t(e.ended_at),
                shown,
                (e.ended_at - e.started_at) / MINUTE,
                e.task_id.0,
                name,
                project,
                e.billable_ms / MINUTE,
                if e.edited { " (set by hand)" } else { "" },
                if non_billable { " NON-BILLABLE" } else { "" },
                if e.note.is_empty() { String::new() } else { format!(" note: \"{}\"", e.note) },
                if e.locked { " LOCKED (being submitted)" } else { "" },
            ));
            if !listed.contains(&e.task_id) {
                listed.push(e.task_id);
            }
        }
        if let Some((task, start)) = day.running {
            let (name, _) = self.task_label(task);
            s.push_str(&format!(
                "- RUNNING TIMER since {} on task_id={} \"{name}\" (cannot be edited)\n",
                t(start),
                task.0
            ));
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

Reply with JSON: {\"reply\": short plain-language summary or question, \
\"operations\": [...]}. \"operations\" is always the COMPLETE list for everything \
asked so far in this conversation (it replaces your previous proposal), applied in \
order. If the request is unclear or would need guessing, ask in \"reply\" and \
return the previous operations unchanged (or [] if none).

Every operation has all fields; use null for fields it does not use. Times are \
\"HH:MM\" (24-hour, local) on the day under review. Entry ids come from ENTRIES.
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
grammar, make them concise and professional, and never invent work. Keep \"reply\" \
to one or two sentences and mention anything you could not do.";

#[cfg(test)]
mod tests {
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
    fn day_start_is_local_midnight() {
        let ts = 1_760_000_000_000; // some afternoon
        let start = day_start(ts);
        let off = Millis::from(utc_offset_secs(start)) * SECOND;
        assert_eq!((start + off).rem_euclid(24 * HOUR), 0);
        assert!(start <= ts && ts - start < 25 * HOUR);
    }
}
