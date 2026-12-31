//! The selection across time edits: what an edit replaced passes it on, and
//! undo and redo give it back, so that "this" goes on meaning the same work.

use quarter_core::Span;
use quarter_storage::Undo;

use super::*;
use crate::review_ai::{Note, Scope};

/// What was selected before an edit that replaced it, and what was after.
#[derive(Clone, Copy)]
pub(super) struct Moved {
    before: i64,
    /// `None`: nothing was left to select.
    after: Option<i64>,
}

/// What an undo or redo does to the selection.
#[derive(Debug, PartialEq)]
enum Back {
    Stay,
    Select(i64),
    /// The selected entry is gone and nothing remembered takes its place.
    Lost,
}

/// `moved` is what the edit did to the selection, if it replaced the selected
/// entry. A selection the person has moved elsewhere since, or discarded, is
/// theirs to keep. `listed` are the entries on screen now, discarded ones
/// among them; `held_gone`, that the selected one was such already.
fn back(
    moved: Option<Moved>,
    undo: bool,
    selected: Option<i64>,
    held_gone: bool,
    listed: &[SessionRecord],
) -> Back {
    // A discarded entry can still be selected (⌫ restores it), unlike one this
    // very undo or redo took away.
    let there = selected
        .is_some_and(|id| listed.iter().any(|s| s.id == id && (held_gone || !s.status.gone())));
    if let Some(moved) = moved {
        let before = Some(moved.before);
        let (from, to) = if undo { (moved.after, before) } else { (before, moved.after) };
        if (!there || selected == from && !held_gone)
            && let Some(to) = to.filter(|&id| listed.iter().any(|s| s.id == id && !s.status.gone()))
        {
            return Back::Select(to);
        }
    }
    if there { Back::Stay } else { Back::Lost }
}

/// The entry with most of the time `held` had, one of its task before others:
/// for edits the selection of which wasn't remembered.
fn overlapping(entries: &[SessionRecord], task: TaskId, held: Span) -> Option<i64> {
    let shared = |s: &SessionRecord| {
        let span = s.span();
        span.end().min(held.end()) - span.start.max(held.start)
    };
    entries
        .iter()
        .filter(|s| !s.status.gone() && shared(s) > 0)
        .max_by_key(|s| (s.task_id == task, shared(s)))
        .map(|s| s.id)
}

/// Of the entries an edit created, the first that came from `selected`.
fn replacement(created: &[NewEntry], selected: i64) -> Option<&NewEntry> {
    created.iter().filter(|c| c.sources.contains(&selected)).min_by_key(|c| c.started_at)
}

impl HistoryView {
    /// The entries an edit's work can be found among: the week's, after the
    /// timeline's own, which may reach in from before.
    fn listed(&self, cx: &App) -> Vec<SessionRecord> {
        let day = if self.in_timeline() { self.timeline.entries.as_slice() } else { &[] };
        day.iter().chain(self.sessions(cx)).cloned().collect()
    }

    /// The first entry of `day` left on screen.
    pub(super) fn first_on(&self, day: Millis, cx: &App) -> Option<i64> {
        let entries = self.listed(cx).into_iter();
        let mut left = entries.filter(|s| !s.status.gone() && day_start(s.span().start) == day);
        left.next().map(|s| s.id)
    }

    /// The entry an edit just made of `task` starting at `start`.
    fn entry_from_edit(&self, task: TaskId, start: Millis, cx: &App) -> Option<i64> {
        let made = self.listed(cx).into_iter().find(|s| {
            s.task_id == task && s.span().start == start && s.from_edit && !s.status.gone()
        });
        made.map(|s| s.id)
    }

    /// After an applied edit replaced or removed the selected entry: what came
    /// from it is selected, else an entry of `day`, so that the selection
    /// doesn't wander to another. Remembered for undo and redo.
    pub(super) fn select_after_edit(
        &mut self,
        selected: Option<i64>,
        plan: &Plan,
        day: Millis,
        cx: &mut Context<Self>,
    ) {
        self.timeline_reload(cx);
        let Some(before) = selected.filter(|id| plan.superseded.contains(id)) else { return };
        let after = replacement(&plan.created, before)
            .and_then(|piece| self.entry_from_edit(piece.task_id, piece.started_at, cx))
            .or_else(|| self.first_on(day, cx));
        if after.is_some() {
            self.selected = after;
        }
        if let Some((edit, _)) = self.model.read(cx).store.last_edit().ok().flatten() {
            self.moved.insert(edit, Moved { before, after });
        }
    }

    /// After ⌘Z or ⇧⌘Z: tells an open chat, so that the AI isn't told an undone
    /// edit still stands, and gives the selection back. `edit` is the one that
    /// was undone or redone, `held` the selected entry as it was until then.
    pub(super) fn follow_undo(
        &mut self,
        outcome: Option<Undo>,
        edit: Option<i64>,
        held: Option<SessionRecord>,
        cx: &mut Context<Self>,
    ) {
        let Some(note) = outcome.as_ref().and_then(Note::from_undo) else { return };
        let undo = matches!(note, Note::Undone(_));
        let chat_day = self.chat.as_mut().and_then(|chat| {
            chat.notes.push(note);
            match chat.scope {
                Scope::Day(day) => Some(day),
                Scope::Week(_) => None,
            }
        });
        let before = self.selected;
        self.timeline_reload(cx);
        let moved = edit.and_then(|edit| self.moved.get(&edit)).copied();
        let held_gone = held.as_ref().is_some_and(|h| h.status.gone());
        let listed = self.listed(cx);
        match back(moved, undo, self.selected, held_gone, &listed) {
            Back::Stay => return,
            Back::Select(id) => self.selected = Some(id),
            Back::Lost => {
                let next = held
                    .as_ref()
                    .and_then(|h| overlapping(&listed, h.task_id, h.span()))
                    .or_else(|| {
                        let day = chat_day.or(held.map(|h| day_start(h.span().start)))?;
                        self.first_on(day, cx)
                    });
                if next.is_some() {
                    self.selected = next;
                }
            }
        }
        self.show_selected(before, cx);
        self.settle_chat_day(cx);
    }

    /// The latest edit not undone.
    pub(super) fn latest_edit(&self, cx: &App) -> Option<i64> {
        self.model.read(cx).store.last_edit().ok().flatten().map(|(id, _)| id)
    }
}

#[cfg(test)]
mod tests {
    use quarter_core::{HOUR, MINUTE, RoundingPolicy, TimerState, Tracker, TrackerConfig, now_ms};
    use quarter_storage::{EditInput, LOCAL_PROVIDER, NewSessions, Store};

    use super::*;

    /// What the table lists, discarded entries among them.
    fn listed(store: &Store, from: Millis) -> Vec<SessionRecord> {
        store.sessions_between(from - HOUR, from + 3 * HOUR).unwrap()
    }

    /// An entry of an hour starting at `from`.
    fn track(store: &mut Store, from: Millis) -> i64 {
        let project = store.create_local_project(&format!("Ops {from}")).unwrap();
        let catalog = store.load_catalog(LOCAL_PROVIDER).unwrap();
        let task = catalog.tasks[catalog.task_indices_in(project)[0] as usize].id;
        let mut tracker = Tracker::new(TrackerConfig::default(), TimerState::Idle);
        let config = NewSessions::drafts(LOCAL_PROVIDER);
        store.apply(&tracker.start(task, from).unwrap(), |_| None, config).unwrap();
        let stop = tracker.stop(from + HOUR).unwrap();
        store.apply(&stop, |_| None, config).unwrap().unwrap()
    }

    /// Splits entry `id` at `at`: what the app remembers of it, with `id`
    /// selected.
    fn split(store: &mut Store, id: i64, at: Millis) -> (i64, Moved) {
        let s = store.session(id).unwrap().unwrap();
        let piece = |started_at, ended_at| NewEntry {
            task_id: s.task_id,
            started_at,
            ended_at,
            note: String::new(),
            billable_ms: None,
            placed: false,
            sources: vec![id],
        };
        let edit = store
            .apply_edit(&EditInput {
                request: "split",
                summary: "Split",
                superseded: &[id],
                created: &[piece(s.started_at, at), piece(at, s.ended_at)],
                provider: LOCAL_PROVIDER,
                rounding: RoundingPolicy::default(),
                align_ms: 0,
                utc_offset_ms: &|_| 0,
                now: now_ms(),
                release: false,
                expect_remote: None,
            })
            .unwrap()
            .unwrap();
        let sessions = store.sessions_between(s.started_at, at).unwrap();
        let first = sessions.iter().find(|x| x.from_edit && !x.status.gone() && x.id != id);
        (edit, Moved { before: id, after: first.map(|x| x.id) })
    }

    #[test]
    fn undo_and_redo_give_the_selection_back() {
        let mut store = Store::open_in_memory().unwrap();
        let t = now_ms() - 3 * HOUR;
        let original = track(&mut store, t);

        let (first, one) = split(&mut store, original, t + 30 * MINUTE);
        let piece = one.after.unwrap();
        let (second, two) = split(&mut store, piece, t + 10 * MINUTE);
        let mut selected = two.after;
        let follow = |store: &Store, moved, undo, selected: &mut Option<i64>| match back(
            Some(moved),
            undo,
            *selected,
            false,
            &listed(store, t),
        ) {
            Back::Select(id) => *selected = Some(id),
            other => assert_eq!(other, Back::Stay),
        };
        // Twice over: rows keep their ids however often it is done.
        for _ in 0..2 {
            for (moved, expected) in [(two, piece), (one, original)] {
                store.undo_last_edit(now_ms()).unwrap();
                follow(&store, moved, true, &mut selected);
                assert_eq!(selected, Some(expected));
            }
            for (moved, expected) in [(one, one.after), (two, two.after)] {
                store.redo_last_edit().unwrap();
                follow(&store, moved, false, &mut selected);
                assert_eq!(selected, expected);
            }
        }
        assert!(second > first);
    }

    #[test]
    fn a_removed_entry_is_selected_again_but_a_choice_made_since_is_kept() {
        let mut store = Store::open_in_memory().unwrap();
        let t = now_ms() - 5 * HOUR;
        let [a, b, c] = [0, 1, 2].map(|n| track(&mut store, t + n * HOUR));
        let all = listed(&store, t);
        // `a` was removed with it selected, and `b` took the selection.
        let moved = Some(Moved { before: a, after: Some(b) });
        assert_eq!(back(moved, true, Some(b), false, &all), Back::Select(a));
        assert_eq!(back(moved, true, Some(c), false, &all), Back::Stay);
        assert_eq!(back(moved, false, Some(a), false, &all[1..]), Back::Select(b));
        // An emptied day: nothing took it, so the removed one may still be
        // held, or nothing.
        let moved = Some(Moved { before: a, after: None });
        assert_eq!(back(moved, true, Some(a), false, &all), Back::Stay);
        assert_eq!(back(moved, true, None, false, &all), Back::Select(a));
        assert_eq!(back(moved, false, Some(a), false, &[]), Back::Lost);
    }

    #[test]
    fn an_edit_that_left_the_selection_alone_leaves_it_alone() {
        let mut store = Store::open_in_memory().unwrap();
        let t = now_ms() - 3 * HOUR;
        let id = track(&mut store, t);
        assert_eq!(back(None, true, Some(id), false, &listed(&store, t)), Back::Stay);
        assert_eq!(back(None, true, Some(id), false, &[]), Back::Lost);
    }

    #[test]
    fn a_discarded_selection_stays_through_the_undo_of_another_edit() {
        let mut store = Store::open_in_memory().unwrap();
        let t = now_ms() - 5 * HOUR;
        let [chosen, other] = [0, 1].map(|n| track(&mut store, t + n * HOUR));
        split(&mut store, other, t + HOUR + 30 * MINUTE);
        store.discard(&[chosen], false).unwrap();
        store.undo_last_edit(now_ms()).unwrap();
        let all = listed(&store, t);
        assert_eq!(back(None, true, Some(chosen), true, &all), Back::Stay);
    }

    #[test]
    fn a_discarded_choice_made_since_a_remembered_edit_is_kept() {
        let mut store = Store::open_in_memory().unwrap();
        let t = now_ms() - 5 * HOUR;
        let [chosen, other] = [0, 1].map(|n| track(&mut store, t + n * HOUR));
        let (_, moved) = split(&mut store, other, t + HOUR + 30 * MINUTE);
        store.discard(&[chosen], false).unwrap();
        store.undo_last_edit(now_ms()).unwrap();
        let all = listed(&store, t);
        assert_eq!(back(Some(moved), true, Some(chosen), true, &all), Back::Stay);
        // Discarding what took a removed entry's place is such a choice too.
        let removed = Some(Moved { before: other, after: Some(chosen) });
        assert_eq!(back(removed, true, Some(chosen), true, &all), Back::Stay);
    }

    #[test]
    fn the_first_piece_of_the_selected_entry_replaces_it() {
        let piece = |started_at, sources: &[i64]| NewEntry {
            task_id: TaskId(1),
            started_at,
            ended_at: started_at + 1,
            note: String::new(),
            billable_ms: None,
            placed: false,
            sources: sources.to_vec(),
        };
        let created = [piece(30, &[4]), piece(10, &[3]), piece(20, &[4, 5])];
        assert_eq!(replacement(&created, 4).map(|p| p.started_at), Some(20));
        assert_eq!(replacement(&created, 5).map(|p| p.started_at), Some(20));
        assert_eq!(replacement(&created, 6), None);
    }
}
