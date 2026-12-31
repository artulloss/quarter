//! Review Time as a day: entries where their submitted time is, side by side
//! where they overlap. Times are set by dragging, or with the keys.
//!
//! What is moved here is kept in [`Drafts`] until it is saved as a whole (⌘S);
//! the table shows it too. Nothing reaches the database, and so the provider,
//! before that.
//!
//! The axis is elapsed time since local midnight, labelled with the local
//! clock, so days on which the clock changes are an hour shorter or longer.
//! A day shows everything that reaches into it, but an entry starts on its
//! day: it can only be moved within it, and only its end can be the next day.

use std::collections::BTreeMap;
use std::time::Duration;

use gpui::{
    AnyElement, App, Context, CursorStyle, DispatchPhase, FontWeight, Hsla, MouseButton,
    MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, Point, Role, ScrollHandle, Window,
    canvas, div, point, prelude::*, px, relative,
};
use quarter_core::span::{MAX_LENGTH, lanes};
use quarter_core::{Clock, HOUR, MINUTE, Millis, Snap, Span, TaskId, TimerState, format, now_ms};
use quarter_platform::utc_offset_secs;
use quarter_storage::{EntryEdit, LOCAL_PROVIDER, SessionRecord, SubmitStatus};

use super::editor::Target;
use super::{
    DiscardTimes, EndEarlier, EndLater, GAP, HistoryView, MoveEarlier, MoveLater, NextDay, PAD_X,
    PrevDay, SaveTimes, StartEarlier, StartLater, View, key_button, next_day, spoken_list,
    status_style, utc_offset_ms,
};
use crate::a11y::Spoken as _;
use crate::review_ai::{Scope, day_start, week_start};
use crate::theme::{Ellipsize as _, Theme};

const HOUR_HEIGHT: f32 = 64.;
/// Room for the hours' labels.
pub(super) const GUTTER: f32 = 64.;
/// Shortest an entry is drawn, so that its name can be read. Entries it would
/// cover go beside it.
pub(super) const MIN_HEIGHT: f32 = 17.;
/// From here on there is room for a second line, and for the description.
pub(super) const TWO_LINES: f32 = 34.;
pub(super) const THREE_LINES: f32 = 52.;
/// How close to an entry's top or bottom a drag changes its start or end.
const EDGE: f32 = 5.;
/// Movement that makes a press a drag.
const SLOP: f32 = 3.;
/// Dragging this close to the top or bottom scrolls.
const SCROLL_EDGE: f32 = 28.;
/// Most steps that can be undone.
const MAX_UNDO: usize = 200;

pub(super) fn height(ms: Millis) -> f32 {
    ms as f32 / HOUR as f32 * HOUR_HEIGHT
}

pub(super) fn time_at(y: f32) -> Millis {
    (f64::from(y / HOUR_HEIGHT) * HOUR as f64) as Millis
}

// ---- Changes not saved yet -------------------------------------------------------

/// An entry's saved values, as a change not saved yet was made from: saving
/// that must not overwrite others made since. Its status is not one of them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Saved {
    task: TaskId,
    /// The submitted time.
    span: Span,
    note: String,
    pub billable: bool,
}

impl Saved {
    pub fn of(s: &SessionRecord) -> Self {
        Self { task: s.task_id, span: s.submitted(), note: s.note.clone(), billable: s.billable }
    }

    /// Why times set from these can't be saved over `now`. Saving them leaves
    /// the description and whether it is billable alone.
    fn overtaken(&self, now: &Now) -> Option<Why> {
        match now {
            Now::Saved(now) => {
                (now.task != self.task || now.span != self.span).then_some(Why::Changed)
            }
            Now::Discarded => Some(Why::Discarded),
            Now::Replaced => Some(Why::Replaced),
        }
    }
}

/// What has become of an entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Now {
    Saved(Saved),
    /// Still there to be restored, but nothing may be saved over it.
    Discarded,
    Replaced,
}

impl Now {
    /// `s` as the store has it (`None`: superseded).
    pub fn of(s: Option<&SessionRecord>) -> Self {
        match s {
            None => Self::Replaced,
            Some(s) if s.status.gone() => Self::Discarded,
            Some(s) => Self::Saved(Saved::of(s)),
        }
    }
}

/// Why something not saved can't be.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Why {
    Changed,
    Replaced,
    Discarded,
}

impl Why {
    pub fn words(self) -> &'static str {
        match self {
            Why::Changed => "changed meanwhile",
            Why::Replaced => "replaced",
            Why::Discarded => "discarded",
        }
    }
}

/// What [`Drafts::drop_changed`] let go of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Lost {
    why: Why,
    /// Changes not saved, not only steps to undo.
    unsaved: bool,
}

impl Lost {
    fn notice(self) -> String {
        let why = self.why.words();
        if self.unsaved {
            format!("An entry with unsaved times was {why}; they are gone")
        } else {
            format!("An entry was {why}; undo no longer brings back its earlier times")
        }
    }
}

/// Times changed in the timeline and not saved, by entry.
#[derive(Default)]
pub(super) struct Drafts {
    spans: BTreeMap<i64, Span>,
    undo: Vec<BTreeMap<i64, Span>>,
    redo: Vec<BTreeMap<i64, Span>>,
    /// The saved values of the entries in any of the above.
    made_from: BTreeMap<i64, Saved>,
}

impl Drafts {
    pub fn span(&self, id: i64) -> Option<Span> {
        self.spans.get(&id).copied()
    }

    pub fn len(&self) -> usize {
        self.spans.len()
    }

    /// `None`: back to the times it has.
    fn set(&mut self, id: i64, span: Option<Span>) {
        if self.span(id) == span {
            return;
        }
        self.remember();
        match span {
            Some(span) => self.spans.insert(id, span),
            None => self.spans.remove(&id),
        };
    }

    /// What changes to `id` are made from now.
    pub fn made_from(&mut self, id: i64, saved: Saved) {
        self.made_from.insert(id, saved);
    }

    /// Drops what is kept for entries that were overtaken (see
    /// [`Saved::overtaken`]). `now` tells what has become of one, if it can.
    fn drop_changed<E>(&mut self, now: impl Fn(i64) -> Result<Now, E>) -> Option<Lost> {
        let mut lost: Option<Lost> = None;
        for (id, was) in self.made_from.clone() {
            let Some(why) = now(id).ok().and_then(|now| was.overtaken(&now)) else { continue };
            let unsaved = self.spans.contains_key(&id);
            let steps = self.undo.iter().chain(&self.redo).any(|s| s.contains_key(&id));
            if unsaved || (steps && !lost.is_some_and(|l| l.unsaved)) {
                lost = Some(Lost { why, unsaved });
            }
            self.forget(id);
        }
        lost
    }

    fn remember(&mut self) {
        if self.undo.len() == MAX_UNDO {
            self.undo.remove(0);
        }
        self.undo.push(self.spans.clone());
        self.redo.clear();
    }

    /// What there is, to tell whether it changed.
    pub fn contents(&self) -> String {
        format!("{:?}", self.spans)
    }

    /// All were saved: undoing gives the entries the times they had, to be
    /// saved again.
    fn saved(&mut self, before: BTreeMap<i64, Span>) {
        *self = Self { undo: vec![before], ..Self::default() };
    }

    /// Like [`Self::saved`], for one entry saved in the editor.
    pub fn saved_one(&mut self, id: i64, before: Span) {
        self.forget(id);
        self.remember();
        if let Some(spans) = self.undo.last_mut() {
            spans.insert(id, before);
        }
    }

    /// Drops all of them; undoing brings them back.
    fn discard(&mut self) {
        self.remember();
        self.spans.clear();
    }

    /// The entry was saved on its own: no step may bring its change back.
    pub fn forget(&mut self, id: i64) {
        self.made_from.remove(&id);
        for spans in self.undo.iter_mut().chain(&mut self.redo).chain([&mut self.spans]) {
            spans.remove(&id);
        }
        // Steps that only changed this entry would now do nothing.
        self.undo.dedup();
        self.redo.dedup();
        self.undo.pop_if(|last| *last == self.spans);
        self.redo.pop_if(|last| *last == self.spans);
    }

    /// Forgets the steps to undo and redo, and keeps what is not saved: ⌘Z is
    /// for something else now.
    pub fn end_steps(&mut self) {
        self.undo.clear();
        self.redo.clear();
        self.made_from.retain(|id, _| self.spans.contains_key(id));
    }

    /// Whether there was a step to take back.
    pub fn undo(&mut self) -> bool {
        let Some(spans) = self.undo.pop() else { return false };
        self.redo.push(std::mem::replace(&mut self.spans, spans));
        true
    }

    pub fn redo(&mut self) -> bool {
        let Some(spans) = self.redo.pop() else { return false };
        self.undo.push(std::mem::replace(&mut self.spans, spans));
        true
    }
}

// ---- Dragging --------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Grab {
    Move(i64),
    Start(i64),
    End(i64),
    /// An empty place: a new entry from where it was pressed.
    New,
}

impl Grab {
    fn entry(self) -> Option<i64> {
        match self {
            Grab::Move(id) | Grab::Start(id) | Grab::End(id) => Some(id),
            Grab::New => None,
        }
    }
}

struct Drag {
    grab: Grab,
    /// The entry's saved values when it was pressed.
    was: Option<Saved>,
    /// The entry's times when it was pressed.
    from: Span,
    /// The time at the pointer when it was pressed.
    pressed: Millis,
    /// The pointer, in the window, when it was pressed and now.
    origin: Point<Pixels>,
    pointer: Point<Pixels>,
    /// It moved far enough to be more than a click.
    moved: bool,
    /// ⌥ is held: to the minute.
    exact: bool,
    /// The times it stands for now.
    span: Span,
    /// The pointer is at an edge and the timeline scrolls by itself.
    scrolling: bool,
}

/// The times a drag from `pressed` to `at` gives an entry on `day`.
fn dragged(
    grab: Grab,
    from: Span,
    pressed: Millis,
    at: Millis,
    snap: &Snap<'_>,
    day: (Millis, Millis),
) -> Span {
    let moved = at - pressed;
    match grab {
        Grab::Move(_) => {
            let last = (day.1 - snap.align_ms).max(day.0);
            snap.move_to(from, (from.start + moved).clamp(day.0, last))
        }
        Grab::Start(_) => {
            let to = snap.drag_start(from, (from.start + moved).clamp(day.0, from.end()));
            // The rounded length may reach over midnight.
            if to.start >= day.0 { to } else { snap.step_length(to, false, true) }
        }
        Grab::End(_) => {
            snap.drag_end(from, (from.end() + moved).clamp(from.start, from.start + MAX_LENGTH))
        }
        Grab::New => {
            // It starts on this day.
            let last = (day.1 - snap.align_ms).max(day.0);
            let anchor = Span::new(snap.start(pressed).clamp(day.0, last), 0);
            if at < anchor.start {
                dragged(Grab::Start(0), anchor, anchor.start, at.max(day.0), snap, day)
            } else {
                snap.drag_end(anchor, at)
            }
        }
    }
}

/// Scrolls `span` of `day` into view, no further than needed.
pub(super) fn reveal_in(scroll: &ScrollHandle, day: Millis, span: Span) {
    let top = height(span.start - day).max(0.);
    let bottom = top + height(span.ms).max(MIN_HEIGHT);
    let (offset, room) = (-f32::from(scroll.offset().y), f32::from(scroll.bounds().size.height));
    const MARGIN: f32 = 12.;
    let to = if top - MARGIN < offset || bottom - top + 2. * MARGIN > room {
        top - MARGIN
    } else if bottom + MARGIN > offset + room {
        bottom + MARGIN - room
    } else {
        return;
    };
    scroll.set_offset(point(px(0.), px(-to.max(0.))));
}

/// The day the timeline opens on, if not the selection's: a day chat's, while
/// it is loaded. A week chat has none of its own.
fn opening_day(chat: Option<Scope>, (start, end): (Millis, Millis)) -> Option<Millis> {
    match chat? {
        Scope::Day(day) => (start..end).contains(&day).then_some(day),
        Scope::Week(_) => None,
    }
}

/// Where the timeline on `day` goes when an edit, undo or redo has left `after`
/// selected, which starts on the day `starts`: there, if the selection changed.
/// An entry that only reaches into `day` is another day's, and a day outside
/// the loaded `week` is left alone.
fn day_to_follow(
    before: Option<i64>,
    after: Option<i64>,
    starts: Option<Millis>,
    day: Millis,
    (week, week_end): (Millis, Millis),
) -> Option<Millis> {
    let loaded = |d: &Millis| (week..week_end).contains(d);
    starts.filter(|&starts| before != after && starts != day && loaded(&starts))
}

/// The day shown, and what is going on in it.
pub(super) struct Timeline {
    /// Local midnight.
    pub day: Millis,
    /// Everything that reaches into the day, oldest first.
    pub entries: Vec<SessionRecord>,
    scroll: ScrollHandle,
    drag: Option<Drag>,
}

impl Timeline {
    pub fn new() -> Self {
        Self {
            day: day_start(now_ms()),
            entries: Vec::new(),
            scroll: ScrollHandle::new(),
            drag: None,
        }
    }

    /// The time at a height in the window.
    fn time(&self, y: Pixels) -> Millis {
        let y = f32::from(y - self.scroll.bounds().top() - self.scroll.offset().y);
        self.day + time_at(y)
    }
}

/// What the edit keys do to the selected entry.
#[derive(Clone, Copy)]
enum Nudge {
    Move,
    Start,
    End,
}

impl HistoryView {
    pub(super) fn in_timeline(&self) -> bool {
        self.view == View::Timeline
    }

    pub(super) fn snap(&self, cx: &App) -> Snap<'static> {
        let s = &self.model.read(cx).settings;
        let clock = Clock { utc_offset_ms: &utc_offset_ms };
        Snap::new(s.align_minutes * MINUTE, s.rounding.increment_ms, clock)
    }

    pub(super) fn day_sessions(&self, day: Millis, cx: &App) -> Vec<SessionRecord> {
        self.model.read(cx).store.sessions_on(day, next_day(day)).unwrap_or_default()
    }

    /// The times an entry is shown with: from the editor, changed and not
    /// saved, or its own.
    pub(super) fn shown_span(&self, s: &SessionRecord) -> Span {
        match &self.editing {
            Some(e) if e.target == Target::Entry(s.id) && e.times.changed => e.times.span,
            _ => self.drafts.span(s.id).unwrap_or(s.submitted()),
        }
    }

    pub(super) fn running_span(&self, cx: &App) -> Option<Span> {
        match self.model.read(cx).state() {
            TimerState::Running(a) => {
                Some(Span::new(a.started_at, (now_ms() - a.started_at).max(0)))
            }
            _ => None,
        }
    }

    pub(super) fn timeline_reload(&mut self, cx: &mut Context<Self>) {
        if self.in_timeline() {
            self.timeline.entries = self.day_sessions(self.timeline.day, cx);
        }
    }

    // ---- Views and days ----------------------------------------------------------

    /// Switches between table and timeline, keeping the selection and its day.
    pub(super) fn show_view(&mut self, view: View, window: &mut Window, cx: &mut Context<Self>) {
        // The chat is there in both views: what is being typed in it goes on.
        let typing = self.typing_in_chat(window, cx);
        if !typing {
            self.focus.focus(window, cx);
        }
        if self.previewing() {
            self.diff_view = Some(view);
            cx.notify();
            return;
        }
        if self.view == view {
            return;
        }
        self.timeline.drag = None;
        match view {
            View::Timeline => {
                let selected = self.selected_session(cx);
                // An open chat's day may have no entry left to select.
                let chat = self.chat.as_ref().map(|c| c.scope);
                let week = self.model.read(cx).history_week();
                let day = opening_day(chat, week).unwrap_or_else(|| {
                    selected.map_or_else(
                        || self.current_day(cx),
                        |s| day_start(self.shown_span(&s).start),
                    )
                });
                self.view = view;
                self.show_day(day, cx);
            }
            View::Table => {
                self.view = view;
                if let Some(ix) = self.selected_index(cx) {
                    let item = self.item_index(ix, cx);
                    self.scroll.scroll_to_item(item, gpui::ScrollStrategy::Center);
                }
            }
        }
        self.notice = None;
        self.confirm_delete = None;
        self.keep_typing(typing, window, cx);
        cx.notify();
    }

    /// Shows `day`, which is in the week that is loaded. Keeps the selection
    /// if it is there.
    fn show_day(&mut self, day: Millis, cx: &mut Context<Self>) {
        self.turn_to(day, cx);
        self.sync_chat_day(None, cx);
    }

    /// After an edit, undo or redo, with `before` selected until then: brings
    /// the selection into view, on another day if it went there. An open chat
    /// is settled by its own rule.
    pub(super) fn show_selected(&mut self, before: Option<i64>, cx: &mut Context<Self>) {
        if !self.in_timeline() {
            if self.week_chat()
                && let Some(ix) = self.selected_index(cx)
            {
                let item = self.item_index(ix, cx);
                self.scroll.scroll_to_item(item, gpui::ScrollStrategy::Center);
            }
            return;
        }
        let selected = self.selected.and_then(|id| self.entry(id, cx));
        let starts = selected.map(|s| day_start(self.shown_span(&s).start));
        let (day, week) = (self.timeline.day, self.model.read(cx).history_week());
        if let Some(day) = day_to_follow(before, self.selected, starts, day, week) {
            self.turn_to(day, cx);
        }
    }

    pub(super) fn turn_to(&mut self, day: Millis, cx: &mut Context<Self>) {
        self.timeline.day = day;
        self.timeline.drag = None;
        self.timeline_reload(cx);
        let entries = &self.timeline.entries;
        if !entries.iter().any(|s| Some(s.id) == self.selected) {
            // Rather not one of the day before that ends here.
            let own = |s: &&SessionRecord| self.shown_span(s).start >= day;
            let first = entries
                .iter()
                .filter(own)
                .find(|s| !s.status.gone())
                .or_else(|| entries.iter().find(own))
                .or(entries.first());
            self.selected = first.map(|s| s.id);
        }
        // An hour above what matters: the selection, now, or the morning.
        let now = now_ms();
        let target = match self.selected_session(cx) {
            Some(s) => self.shown_span(&s).start,
            None if day_start(now) == day => now,
            None => self.snap(cx).clock.at(day, 9 * HOUR),
        };
        self.timeline.scroll.set_offset(point(px(0.), px(-height((target - day - HOUR).max(0)))));
        self.confirm_delete = None;
        cx.notify();
    }

    /// Goes to `day`, in another week if need be, but not past the current one.
    pub(super) fn go_to_day(&mut self, day: Millis, cx: &mut Context<Self>) {
        if !self.preview_settled(cx) {
            return;
        }
        let monday = self.model.read(cx).settings.week_starts_monday;
        let (start, end) = self.model.read(cx).history_week();
        if !(start..end).contains(&day) {
            if day >= crate::review_ai::next_week(week_start(now_ms(), monday)) {
                self.notice = Some("Already on the current week".into());
                cx.notify();
                return;
            }
            if !self.all_settled(cx) {
                return;
            }
            self.drafts = Drafts::default(); // and their undo steps
            let week = week_start(day, monday);
            self.model.update(cx, |m, cx| m.set_history_week(Some(week), cx));
        } else if !self.settle_editor(cx) {
            return;
        }
        self.notice = None;
        self.show_day(day, cx);
    }

    pub(super) fn prev_day(&mut self, _: &PrevDay, _: &mut Window, cx: &mut Context<Self>) {
        // In a week's preview these step through its days.
        if !self.step_change(false, cx) {
            self.go_to_day(day_start(self.timeline.day - 12 * HOUR), cx);
        }
    }

    pub(super) fn next_day(&mut self, _: &NextDay, _: &mut Window, cx: &mut Context<Self>) {
        if !self.step_change(true, cx) {
            self.go_to_day(next_day(self.timeline.day), cx);
        }
    }

    /// Selects an entry that was just added, wherever it is.
    pub(super) fn show_entry(&mut self, id: i64, start: Millis, cx: &mut Context<Self>) {
        self.selected = Some(id);
        let day = day_start(start);
        if self.in_timeline() {
            if day == self.timeline.day {
                self.timeline_reload(cx);
                self.reveal(cx);
            } else {
                self.show_day(day, cx);
            }
        } else if let Some(ix) = self.selected_index(cx) {
            let item = self.item_index(ix, cx);
            self.scroll.scroll_to_item(item, gpui::ScrollStrategy::Center);
            // An open chat goes along to the entry's day.
            self.sync_chat_day(None, cx);
        }
    }

    /// Selects the entry before or after by its start.
    pub(super) fn select_in_day(&mut self, later: bool, cx: &mut Context<Self>) {
        let mut order: Vec<(Span, i64)> =
            self.timeline.entries.iter().map(|s| (self.shown_span(s), s.id)).collect();
        order.sort_by_key(|(span, id)| (span.start, *id));
        let Some(last) = order.len().checked_sub(1) else { return };
        let at = order.iter().position(|(_, id)| Some(*id) == self.selected);
        let ix = match (at, later) {
            (None, true) => 0,
            (None, false) => last,
            (Some(ix), true) => (ix + 1).min(last),
            (Some(ix), false) => ix.saturating_sub(1),
        };
        self.selected = Some(order[ix].1);
        self.notice = None;
        self.confirm_delete = None;
        self.reveal(cx);
        // A chat left on another day by undo or a conflict comes along.
        self.sync_chat_day(None, cx);
        cx.notify();
    }

    /// Scrolls the selected entry into view, no further than needed.
    fn reveal(&mut self, cx: &App) {
        if let Some(s) = self.selected_session(cx) {
            self.reveal_span(self.shown_span(&s));
        }
    }

    /// [`Self::reveal`] for what the editor has open.
    pub(super) fn reveal_edited(&mut self, cx: &App) {
        match self.adding {
            _ if self.view != View::Timeline || self.editing.is_none() => {}
            Some(span) => self.reveal_span(span),
            None => self.reveal(cx),
        }
    }

    fn reveal_span(&mut self, span: Span) {
        reveal_in(&self.timeline.scroll, self.timeline.day, span);
    }

    // ---- Changing times ----------------------------------------------------------

    /// The entry, if its times can be changed here now; otherwise says why not.
    fn movable(&mut self, id: i64, cx: &mut Context<Self>) -> Option<SessionRecord> {
        let s = self.entry(id, cx)?;
        let span = self.shown_span(&s);
        let why = if let Some(why) = self.locked_notice(s.status) {
            why.to_string()
        } else if self.editing.as_ref().is_some_and(|e| e.target == Target::Entry(id)) {
            "Save (↵) or cancel (esc) the open entry first".into()
        } else if span.start < self.timeline.day {
            let day = format::local_day_label(span.start, utc_offset_secs(span.start));
            format!("It starts on {day}; change it there")
        } else {
            return Some(s);
        };
        self.notice = Some(why);
        cx.notify();
        None
    }

    /// Keeps new times for an entry until they are saved.
    fn stage(&mut self, s: &SessionRecord, span: Span, cx: &mut Context<Self>) {
        self.drafts.made_from(s.id, Saved::of(s));
        self.drafts.set(s.id, (span != s.submitted()).then_some(span));
        self.notice = None;
        cx.notify();
    }

    /// What has become of the entry.
    pub(super) fn now(&self, id: i64, cx: &App) -> quarter_storage::Result<Now> {
        Ok(Now::of(self.model.read(cx).store.session(id)?.as_ref()))
    }

    /// Lets go of changes to entries that are gone (merged with another when a
    /// timer stopped, replaced by an undone edit, discarded) or changed
    /// meanwhile. Returns what the notice says about it.
    pub(super) fn prune_drafts(&mut self, cx: &mut Context<Self>) -> Option<String> {
        let mut drafts = std::mem::take(&mut self.drafts);
        let lost = drafts.drop_changed(|id| self.now(id, cx));
        self.drafts = drafts;
        let lost = lost?;
        let notice = lost.notice();
        if lost.unsaved {
            self.notice = Some(notice.clone());
        } else {
            // Beside what the action that did it says.
            self.also_notice(&notice);
        }
        Some(notice)
    }

    fn also_notice(&mut self, more: &str) {
        self.notice = Some(match self.notice.take() {
            Some(notice) => format!("{notice} · {more}"),
            None => more.to_string(),
        });
    }

    /// Cancels a drag whose entry changed or went since it was pressed: its
    /// times would be saved over that. A press that hasn't moved is only a
    /// click, and goes without a word.
    pub(super) fn check_drag(&mut self, cx: &mut Context<Self>) {
        let Some(drag) = &self.timeline.drag else { return };
        let Some(why) = self.drag_overtaken(drag, cx) else { return };
        let moved = drag.moved;
        self.timeline.drag = None;
        if moved {
            self.drag_cancelled(why, cx);
        }
    }

    fn drag_overtaken(&self, drag: &Drag, cx: &App) -> Option<Why> {
        let (id, was) = drag.grab.entry().zip(drag.was.as_ref())?;
        was.overtaken(&self.now(id, cx).ok()?)
    }

    fn drag_cancelled(&mut self, why: Why, cx: &mut Context<Self>) {
        self.also_notice(&format!("The entry was {}, so the drag was cancelled", why.words()));
        cx.notify();
    }

    /// After saving: what changes are made from is what is there now.
    pub(super) fn drafts_made_from_saved(&mut self, id: i64, cx: &App) {
        if let Ok(Now::Saved(saved)) = self.now(id, cx) {
            self.drafts.made_from(id, saved);
        }
    }

    fn nudge(&mut self, what: Nudge, later: bool, cx: &mut Context<Self>) {
        let Some(id) = self.selected.filter(|_| self.timeline.drag.is_none()) else { return };
        let Some(s) = self.movable(id, cx) else { return };
        let span = self.shown_span(&s);
        let snap = self.snap(cx);
        let to = match what {
            Nudge::Move => snap.step(span, later),
            Nudge::Start => snap.step_length(span, !later, true),
            Nudge::End => snap.step_length(span, later, false),
        };
        let day = self.timeline.day;
        if !(day..next_day(day)).contains(&to.start) {
            self.notice = Some("An entry stays on its day here".into());
            cx.notify();
            return;
        }
        if to == span {
            return;
        }
        self.stage(&s, to, cx);
        self.reveal(cx);
    }

    pub(super) fn move_earlier(&mut self, _: &MoveEarlier, _: &mut Window, cx: &mut Context<Self>) {
        self.nudge(Nudge::Move, false, cx);
    }

    pub(super) fn move_later(&mut self, _: &MoveLater, _: &mut Window, cx: &mut Context<Self>) {
        self.nudge(Nudge::Move, true, cx);
    }

    pub(super) fn start_earlier(
        &mut self,
        _: &StartEarlier,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.nudge(Nudge::Start, false, cx);
    }

    pub(super) fn start_later(&mut self, _: &StartLater, _: &mut Window, cx: &mut Context<Self>) {
        self.nudge(Nudge::Start, true, cx);
    }

    pub(super) fn end_earlier(&mut self, _: &EndEarlier, _: &mut Window, cx: &mut Context<Self>) {
        self.nudge(Nudge::End, false, cx);
    }

    pub(super) fn end_later(&mut self, _: &EndLater, _: &mut Window, cx: &mut Context<Self>) {
        self.nudge(Nudge::End, true, cx);
    }

    /// ⌘S: saves every changed entry, or none.
    pub(super) fn save_times(&mut self, _: &SaveTimes, _: &mut Window, cx: &mut Context<Self>) {
        if self.drafts.len() == 0 {
            return;
        }
        let mut edits = Vec::new();
        let mut before = BTreeMap::new();
        let dropped = self.prune_drafts(cx);
        for (id, span) in self.drafts.spans.clone() {
            match self.model.read(cx).store.session(id) {
                Ok(Some(s)) => {
                    before.insert(id, s.submitted());
                    edits.push(EntryEdit {
                        id,
                        start: Some(span.start),
                        billable_ms: span.ms,
                        note: s.note,
                        billable: None,
                    });
                }
                Ok(None) => {}
                Err(e) => {
                    self.notice = Some(format!("Could not save: {e}"));
                    cx.notify();
                    return;
                }
            }
        }
        let count = edits.len();
        if count == 0 {
            cx.notify(); // the notice says why
            return;
        }
        let result = self.model.update(cx, |m, cx| m.save_entries(&edits, cx));
        let said = match result {
            Ok(()) => {
                let ids: Vec<i64> = before.keys().copied().collect();
                self.drafts.saved(before);
                for id in ids {
                    self.drafts_made_from_saved(id, cx);
                    // The open entry's own save is no change underneath it.
                    self.editor_made_from_saved(id, cx);
                }
                let entries = if count == 1 { "entry" } else { "entries" };
                format!("Saved {count} {entries}")
            }
            Err(Some(id)) => {
                let name = self.entry(id, cx).map_or("An entry".into(), |s| s.task_name);
                format!("“{name}” can't be changed right now, so nothing was saved. Try again")
            }
            Err(None) => "Could not save the changes. Try again".into(),
        };
        self.notice = Some(match dropped {
            Some(dropped) => format!("{said} · {dropped}"),
            None => said,
        });
        self.timeline_reload(cx);
        cx.notify();
    }

    pub(super) fn discard_times(
        &mut self,
        _: &DiscardTimes,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.drafts.len() == 0 {
            return;
        }
        self.drafts.discard();
        let undo = crate::keymap::token("review.undo", ", ", " brings them back");
        self.notice = Some(format!("Changes discarded{undo}"));
        cx.notify();
    }

    // ---- The mouse ---------------------------------------------------------------

    /// Ends a drag without its result. `false` if there was none.
    pub(super) fn cancel_drag(&mut self, cx: &mut Context<Self>) -> bool {
        let dragging = self.timeline.drag.take().is_some_and(|d| d.moved);
        if dragging {
            cx.notify();
        }
        dragging
    }

    fn select_entry(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
        self.selected = Some(id);
        self.notice = None;
        self.confirm_delete = None;
        self.timeline.drag = None;
        self.sync_chat_day(Some(window), cx);
        cx.notify();
    }

    fn press_entry(
        &mut self,
        id: i64,
        event: &MouseDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        cx.stop_propagation();
        self.select_entry(id, window, cx);
        if event.click_count == 2 {
            self.open_editor(false, window, cx);
            return;
        }
        let Some(s) = self.entry(id, cx) else { return };
        let span = self.shown_span(&s);
        let y = height(self.timeline.time(event.position.y) - self.timeline.day);
        // Where it is drawn: a short one at the end of the day is moved up.
        let day = self.timeline.day;
        let place = Place::new(span, (day, next_day(day)), 0, 1);
        let grab = if y > place.top + place.height - EDGE {
            Grab::End(id)
        } else if y < place.top + EDGE {
            Grab::Start(id)
        } else {
            Grab::Move(id)
        };
        self.press(grab, span, Some(Saved::of(&s)), event);
    }

    fn press_empty(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
        self.timeline.drag = None;
        let at = self.timeline.time(event.position.y);
        let day = self.timeline.day;
        if event.click_count == 2 {
            if (day..next_day(day)).contains(&at) {
                let snap = self.snap(cx);
                let ms = self.free_span(day, None, cx).ms;
                let start =
                    dragged(Grab::Move(0), Span::new(at, ms), at, at, &snap, (day, next_day(day)));
                self.start_adding(start, cx);
            }
            return;
        }
        self.press(Grab::New, Span::new(at, 0), None, event);
    }

    fn press(&mut self, grab: Grab, from: Span, was: Option<Saved>, event: &MouseDownEvent) {
        self.timeline.drag = Some(Drag {
            grab,
            was,
            from,
            pressed: self.timeline.time(event.position.y),
            origin: event.position,
            pointer: event.position,
            moved: false,
            exact: event.modifiers.alt,
            span: from,
            scrolling: false,
        });
    }

    fn drag_to(&mut self, event: &MouseMoveEvent, cx: &mut Context<Self>) {
        let Some(drag) = &mut self.timeline.drag else { return };
        if event.pressed_button != Some(MouseButton::Left) {
            // Let go outside the window.
            self.timeline.drag = None;
            cx.notify();
            return;
        }
        drag.pointer = event.position;
        drag.exact = event.modifiers.alt;
        if !drag.moved {
            if f32::from((event.position.y - drag.origin.y).abs()) < SLOP {
                return;
            }
            let grab = drag.grab;
            let may = match grab.entry() {
                Some(id) => self.movable(id, cx).is_some(),
                None => !self.previewing() && self.settle_editor(cx),
            };
            if !may {
                self.timeline.drag = None;
                return;
            }
            if let Some(drag) = &mut self.timeline.drag {
                drag.moved = true;
            }
        }
        self.follow_pointer(cx);
        self.scroll_at_edge(cx);
    }

    pub(super) fn drag_exact(&mut self, exact: bool, cx: &mut Context<Self>) {
        if let Some(drag) = &mut self.timeline.drag
            && drag.exact != exact
        {
            drag.exact = exact;
            if drag.moved {
                self.follow_pointer(cx);
            }
        }
    }

    fn follow_pointer(&mut self, cx: &mut Context<Self>) {
        let snap = self.snap(cx);
        let day = (self.timeline.day, next_day(self.timeline.day));
        let Some(drag) = &self.timeline.drag else { return };
        let snap = if drag.exact { snap.exact() } else { snap };
        let at = self.timeline.time(drag.pointer.y);
        let span = dragged(drag.grab, drag.from, drag.pressed, at, &snap, day);
        if let Some(drag) = &mut self.timeline.drag {
            drag.span = span;
        }
        cx.notify();
    }

    /// Scrolls while the pointer is held at the top or bottom.
    fn scroll_at_edge(&mut self, cx: &mut Context<Self>) {
        const TICK: Duration = Duration::from_millis(33);
        let Some(drag) = &mut self.timeline.drag else { return };
        if drag.scrolling {
            return;
        }
        drag.scrolling = true;
        cx.spawn(async move |this, cx| {
            while this.update(cx, |this, cx| this.scroll_step(cx)).unwrap_or(false) {
                cx.background_executor().timer(TICK).await;
            }
        })
        .detach();
    }

    fn scroll_step(&mut self, cx: &mut Context<Self>) -> bool {
        let scroll = self.timeline.scroll.clone();
        let Some(drag) = &mut self.timeline.drag else { return false };
        let bounds = scroll.bounds();
        let above = f32::from(bounds.top() - drag.pointer.y) + SCROLL_EDGE;
        let below = f32::from(drag.pointer.y - bounds.bottom()) + SCROLL_EDGE;
        // Faster the further out.
        let by = if above > 0. { above } else { -below.max(0.) } / 3.;
        let offset = scroll.offset();
        let to = (offset.y + px(by.clamp(-16., 16.))).clamp(-scroll.max_offset().y, px(0.));
        if by == 0. || to == offset.y {
            drag.scrolling = false;
            return false;
        }
        scroll.set_offset(point(offset.x, to));
        self.follow_pointer(cx);
        true
    }

    fn release(&mut self, cx: &mut Context<Self>) {
        let Some(drag) = self.timeline.drag.take() else { return };
        if !drag.moved {
            return;
        }
        cx.notify();
        // It may have changed with no word of it yet.
        if let Some(why) = self.drag_overtaken(&drag, cx) {
            self.drag_cancelled(why, cx);
            return;
        }
        match drag.grab.entry() {
            Some(id) => {
                if let Some(s) = self.entry(id, cx)
                    && drag.span != drag.from
                {
                    self.stage(&s, drag.span, cx);
                }
            }
            None => self.start_adding(drag.span, cx),
        }
    }

    // ---- Drawing -----------------------------------------------------------------

    /// What is being dragged, for the footer: its times, and what ⌥ does.
    pub(super) fn drag_message(&self, cx: &App) -> Option<String> {
        let drag = self.timeline.drag.as_ref().filter(|d| d.moved)?;
        let hint = if drag.exact { "" } else { " · ⌥ to the minute" };
        Some(format!("{}{hint}", self.times(drag.span, cx)))
    }

    /// `9:15–10:00 AM · 45m`.
    fn times(&self, span: Span, cx: &App) -> String {
        format!("{} · {}", span_label(span, self.twelve_hour(cx)), format::human(span.ms))
    }

    /// What the footer says about the selected entry: it may be too short, or
    /// beside too many others, to be read in the day.
    pub(super) fn describe_selected(&self, s: &SessionRecord, cx: &App) -> String {
        let span = self.shown_span(s);
        // The keys beside it need room too.
        let name = crate::model::truncate(&s.task_name, 40);
        let mut text = format!("{name} · {}", self.times(span, cx));
        if s.status.gone() {
            return text;
        }
        let others = self.timeline.entries.iter().filter(|o| o.id != s.id && !o.status.gone());
        let mut over: Vec<String> = others
            .filter(|o| self.shown_span(o).overlaps(span))
            .map(|o| format!("“{}”", crate::model::truncate(&o.task_name, 30)))
            .collect();
        if self.running_span(cx).is_some_and(|r| r.overlaps(span)) {
            over.push("the running timer".into());
        }
        match over.as_slice() {
            [] => {}
            [one] => text.push_str(&format!(" · overlaps {one}")),
            [one, rest @ ..] => {
                text.push_str(&format!(" · overlaps {one} and {} more", rest.len()));
            }
        }
        text
    }

    pub(super) fn render_timeline(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let twelve_hour = self.twelve_hour(cx);
        let (day, next) = (self.timeline.day, next_day(self.timeline.day));
        let total = height(next - day);
        let now = now_ms();
        let drag = self.timeline.drag.as_ref().filter(|d| d.moved);
        let running = self.running_span(cx).filter(|r| r.overlaps(Span::new(day, next - day)));

        // Overlapping entries go side by side. One being dragged stays in its
        // place among them until it is dropped.
        let spans: Vec<Span> =
            self.timeline.entries.iter().map(|s| self.shown_span(s)).chain(running).collect();
        let extents: Vec<Span> = spans
            .iter()
            .map(|s| {
                let start = s.start.max(day);
                Span::new(start, (s.end() - start).max(time_at(MIN_HEIGHT)))
            })
            .collect();
        let lanes = lanes(&extents);

        let mut blocks: Vec<AnyElement> = Vec::new();
        for (ix, s) in self.timeline.entries.iter().enumerate() {
            let dragged = drag.filter(|d| d.grab.entry() == Some(s.id));
            let span = dragged.map_or(spans[ix], |d| d.span);
            let place = Place::new(span, (day, next), lanes[ix].column, lanes[ix].columns);
            blocks.push(self.render_entry(s, span, place, dragged.is_some(), window, cx));
        }
        if let Some(span) = running
            && let Some(lane) = lanes.last()
        {
            blocks.push(self.render_running(
                span,
                Place::new(span, (day, next), lane.column, lane.columns),
                cx,
            ));
        }
        // The one being added: drawn out, or waiting for its task or editor.
        let new = drag.filter(|d| d.grab == Grab::New).map(|d| d.span).or(self.adding);
        if let Some(span) = new.filter(|s| s.overlaps(Span::new(day, next - day))) {
            let place = Place::new(span, (day, next), 0, 1);
            blocks.push(
                place
                    .block()
                    .id("new")
                    .says(format!("New entry, {}", self.times(span, cx)))
                    .border_1()
                    .border_dashed()
                    .border_color(theme.accent)
                    .bg(theme.accent.opacity(0.16))
                    .text_color(theme.text)
                    .child(
                        div()
                            .ellipsize()
                            .line_height(px(15.))
                            .child(format!("New entry · {}", self.times(span, cx))),
                    )
                    .into_any_element(),
            );
        }

        let hours = hour_lines((day, next), twelve_hour, &theme);
        let now_line = (day..next).contains(&now).then(|| {
            div()
                .absolute()
                .top(px(height(now - day)))
                .left(px(GUTTER - 4.))
                .right_0()
                .h(px(1.))
                .bg(theme.danger)
                .child(
                    div()
                        .absolute()
                        .top(px(-3.))
                        .left_0()
                        .size(px(7.))
                        .rounded_full()
                        .bg(theme.danger),
                )
        });

        let view = cx.entity();
        // Window-wide, so a drag goes on outside the timeline.
        let track = canvas(
            |_, _, _| (),
            move |_, _, window, _| {
                let moving = view.clone();
                window.on_mouse_event(move |e: &MouseMoveEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble && moving.read(cx).timeline.drag.is_some() {
                        moving.update(cx, |this, cx| this.drag_to(e, cx));
                    }
                });
                window.on_mouse_event(move |e: &MouseUpEvent, phase, _, cx| {
                    if phase == DispatchPhase::Bubble && e.button == MouseButton::Left {
                        view.update(cx, |this, cx| this.release(cx));
                    }
                });
            },
        )
        .absolute()
        .size_0();

        div()
            .id("day")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.timeline.scroll)
            .child(
                div()
                    .id("hours")
                    .relative()
                    .w_full()
                    .h(px(total))
                    .on_mouse_down(MouseButton::Left, cx.listener(Self::press_empty))
                    .children(hours)
                    .child(
                        div()
                            .absolute()
                            .top_0()
                            .bottom_0()
                            .left(px(GUTTER))
                            .right(px(PAD_X))
                            .children(blocks),
                    )
                    .children(now_line)
                    .child(track),
            )
            .into_any_element()
    }

    fn render_entry(
        &self,
        s: &SessionRecord,
        span: Span,
        place: Place,
        dragging: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.theme;
        let id = s.id;
        let selected = self.selected == Some(id);
        let gone = s.status.gone();
        let unsaved = dragging || self.drafts.span(id).is_some();
        let (status, status_color) = self.entry_status(s, &theme);
        let status = if unsaved { "Unsaved" } else { status };
        let status_color = if unsaved { theme.accent } else { status_color };
        let times = self.times(span, cx);
        let name = if s.task_name.is_empty() { "Project time" } else { &s.task_name };
        let (_, tint) = theme.badge(&s.project);
        let spoken = window.is_a11y_active().then(|| {
            spoken_list(&[
                name,
                &s.project,
                &times,
                if s.billable { "" } else { "non-billable" },
                status,
                &s.note,
            ])
        });
        let table_focused = self.focus.is_focused(window);
        let movable = !gone && span.start >= self.timeline.day;
        let resize = |bottom: bool| {
            div()
                .absolute()
                .left_0()
                .right_0()
                .h(px(EDGE))
                .map(|d| if bottom { d.bottom_0() } else { d.top_0() })
                .cursor(CursorStyle::ResizeUpDown)
        };
        let mut detail = times.clone();
        if !s.billable {
            detail.push_str(" · non-billable");
        }
        if !s.project.is_empty() {
            detail.push_str(&format!(" · {}", s.project));
        }
        let tall = place.height >= TWO_LINES;
        // The name of an entry that starts above the visible part stays in view.
        let above = -f32::from(self.timeline.scroll.offset().y) - place.top;
        let above = above.min(place.height - TWO_LINES).max(0.);
        let line = || div().ellipsize().line_height(px(15.));
        // On one line, the times matter most while they change.
        let title = match (tall, dragging) {
            (true, _) => name.to_string(),
            (false, true) => format!("{times} · {name}"),
            (false, false) => format!("{name} · {times}"),
        };
        place
            .block()
            .id(("entry", id as u64))
            .role(Role::ListBoxOption)
            .when_some(spoken, |d, label| d.aria_label(label))
            .aria_selected(selected)
            .when(selected && table_focused, |d| d.aria_active_descendant())
            .border_1()
            .border_color(if selected || unsaved { theme.accent } else { theme.bg })
            .when(unsaved, |d| d.border_dashed())
            .when(gone, |d| d.border_color(theme.border).text_color(theme.faint).line_through())
            .when(gone && selected, |d| d.border_color(theme.accent))
            .bg(if gone { theme.bg } else { tint })
            .when(dragging, |d| d.shadow_md())
            .cursor_pointer()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event, window, cx| {
                    this.press_entry(id, event, window, cx);
                }),
            )
            .on_a11y_action(gpui::accesskit::Action::Click, {
                let view = cx.entity().downgrade();
                move |_, window, cx| {
                    view.update(cx, |this, cx| this.select_entry(id, window, cx)).ok();
                }
            })
            .child(div().absolute().top_0().bottom_0().left_0().w(px(3.)).bg(if gone {
                theme.border
            } else {
                status_color
            }))
            .when(above > 0., |d| d.child(div().flex_none().h(px(above))))
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(
                        line()
                            .flex_1()
                            .min_w_0()
                            .when(tall, |d| d.font_weight(FontWeight::MEDIUM))
                            .child(title),
                    )
                    .when(place.columns <= 2, |d| {
                        d.child(
                            line()
                                .flex_none()
                                .text_size(px(11.))
                                .text_color(status_color)
                                .child(status),
                        )
                    }),
            )
            .when(tall, |d| {
                d.child(
                    line()
                        .text_size(px(11.))
                        .when(!gone, |d| d.text_color(theme.muted))
                        .child(detail),
                )
            })
            .when(place.height - above >= THREE_LINES && !s.note.is_empty(), |d| {
                d.child(
                    line()
                        .text_size(px(11.))
                        .when(!gone, |d| d.text_color(theme.muted))
                        .child(s.note.replace('\n', " ")),
                )
            })
            .when(movable, |d| d.child(resize(false)).child(resize(true)))
            .into_any_element()
    }

    /// The timer: as long as it runs, only it changes its time.
    fn render_running(&self, span: Span, place: Place, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let model = self.model.read(cx);
        let name = match model.state() {
            TimerState::Running(a) => model.task_label(a.task_id).0,
            _ => String::new(),
        };
        let since = format!("since {}", model.settings.time(span.start));
        let text = format!("{name} · {since} · {}", format::human(span.ms));
        place
            .block()
            .id("running")
            .says(format!("Running, {text}"))
            .border_1()
            .border_color(theme.tracking)
            .bg(theme.bg.blend(theme.tracking_bg))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.focus.focus(window, cx);
                    this.notice =
                        Some("The running timer can be changed once it is stopped".into());
                    cx.notify();
                }),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .line_height(px(15.))
                    .child(div().flex_1().min_w_0().ellipsize().child(text))
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(11.))
                            .text_color(theme.tracking)
                            .child("Running"),
                    ),
            )
            .into_any_element()
    }

    /// The bar about changes that aren't saved, in both views.
    pub(super) fn render_unsaved(&self, cx: &App) -> Option<AnyElement> {
        let theme = &self.theme;
        let text = match self.drafts.len() {
            0 => return None,
            1 => "1 unsaved change".to_string(),
            n => format!("{n} unsaved changes"),
        };
        let save = crate::keymap::label("review.save_times", cx);
        Some(
            div()
                .flex_none()
                .px(px(PAD_X))
                .py(px(5.))
                .flex()
                .items_center()
                .gap(px(GAP))
                .border_t_1()
                .border_color(theme.border)
                .bg(theme.surface)
                .text_size(px(12.))
                .child(
                    div()
                        .id("unsaved")
                        .says(text.clone())
                        .flex_1()
                        .text_color(theme.accent)
                        .child(text),
                )
                // An open editor has its own ↵ and esc.
                .when(self.editing.is_none(), |d| {
                    d.child(key_button(
                        &save,
                        "Save changes",
                        Box::new(SaveTimes),
                        &self.focus,
                        theme,
                    ))
                    .child(key_button(
                        "esc",
                        "Discard changes",
                        Box::new(DiscardTimes),
                        &self.focus,
                        theme,
                    ))
                })
                .into_any_element(),
        )
    }

    /// An entry's status as the table names it.
    pub(super) fn entry_status(&self, s: &SessionRecord, theme: &Theme) -> (&'static str, Hsla) {
        if self.armed_delete() == Some(s.id) {
            ("Delete?", theme.danger)
        } else if s.provider == LOCAL_PROVIDER && s.status == SubmitStatus::Draft {
            ("Local", theme.muted)
        } else {
            status_style(s.status, s.error.is_some(), s.held.is_some(), theme)
        }
    }
}

/// Where a block goes, in the day's column.
#[derive(Clone, Copy)]
pub(super) struct Place {
    pub top: f32,
    pub height: f32,
    column: usize,
    pub columns: usize,
}

impl Place {
    pub fn new(span: Span, (day, next): (Millis, Millis), column: usize, columns: usize) -> Self {
        let (start, end) = (span.start.max(day), span.end().min(next));
        let height = height((end - start).max(0)).max(MIN_HEIGHT);
        // A short one at the very end of the day goes up instead of out of it.
        let top = (self::height(start - day)).min(self::height(next - day) - height);
        Self { top, height, column, columns }
    }

    pub fn block(self) -> gpui::Div {
        let share = 1. / self.columns as f32;
        div()
            .absolute()
            .top(px(self.top))
            .h(px(self.height - 1.))
            .left(relative(self.column as f32 * share))
            // Not to touch the next column.
            .w(relative(share))
            .pl(px(9.))
            .pr(px(6.))
            .when(self.height >= TWO_LINES, |d| d.pt(px(2.)))
            .overflow_hidden()
            .rounded(px(4.))
            .text_size(px(12.))
    }
}

/// `9:15–10:00 AM`, `11:30 AM–12:15 PM`, `14:05–15:00`.
pub(super) fn span_label(span: Span, twelve_hour: bool) -> String {
    let clock = |ts| format::local_time(ts, utc_offset_secs(ts), twelve_hour);
    let (start, end) = (clock(span.start), clock(span.end()));
    match (start.rsplit_once(' '), end.rsplit_once(' ')) {
        (Some((time, half)), Some((_, other))) if half == other => format!("{time}–{end}"),
        _ => format!("{start}–{end}"),
    }
}

/// The lines across a day at its hours, with their labels.
pub(super) fn hour_lines(
    (day, next): (Millis, Millis),
    twelve_hour: bool,
    theme: &Theme,
) -> impl Iterator<Item = gpui::Div> + use<> {
    let (muted, border) = (theme.muted, theme.border);
    (0..=(next - day) / HOUR).map(move |h| {
        let ts = day + h * HOUR;
        div()
            .absolute()
            .top(px(height(h * HOUR)))
            .left_0()
            .right_0()
            .h(px(1.))
            .when(h > 0 && ts < next, |d| {
                d.child(
                    div()
                        .absolute()
                        .top(px(-7.))
                        .left(px(PAD_X))
                        .w(px(GUTTER - PAD_X - 8.))
                        .text_right()
                        .text_size(px(10.))
                        .line_height(px(14.))
                        .text_color(muted)
                        .child(hour_label(ts, twelve_hour)),
                )
            })
            .child(div().absolute().left(px(GUTTER)).right_0().h(px(1.)).bg(border))
    })
}

/// `9 AM`, or `9:00`.
fn hour_label(ts: Millis, twelve_hour: bool) -> String {
    format::local_time(ts, utc_offset_secs(ts), twelve_hour).replace(":00 ", " ")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 2025-11-24 00:00 UTC.
    const DAY: Millis = 1_763_942_400_000;
    const RANGE: (Millis, Millis) = (DAY, DAY + 24 * HOUR);
    const UTC: Clock<'static> = Clock { utc_offset_ms: &|_| 0 };

    fn at(h: i64, m: i64) -> Millis {
        DAY + h * HOUR + m * MINUTE
    }

    fn span(from: (i64, i64), to: (i64, i64)) -> Span {
        Span::new(at(from.0, from.1), at(to.0, to.1) - at(from.0, from.1))
    }

    fn drag(grab: Grab, from: Span, by: i64) -> Span {
        let snap = Snap::new(5 * MINUTE, 15 * MINUTE, UTC);
        let pressed = from.start + 10 * MINUTE;
        dragged(grab, from, pressed, pressed + by * MINUTE, &snap, RANGE)
    }

    #[test]
    fn dragging_moves_or_changes_one_end() {
        let s = span((9, 0), (10, 0));
        assert_eq!(drag(Grab::Move(1), s, 33), span((9, 35), (10, 35)));
        assert_eq!(drag(Grab::End(1), s, 33), span((9, 0), (10, 30)));
        assert_eq!(drag(Grab::Start(1), s, 33), span((9, 30), (10, 0)));
    }

    #[test]
    fn an_entry_stays_on_its_day() {
        let s = span((0, 20), (1, 0));
        assert_eq!(drag(Grab::Move(1), s, -60), span((0, 0), (0, 40)));
        // 60 minutes would start at midnight, 75 the day before.
        assert_eq!(drag(Grab::Start(1), s, -60), span((0, 0), (1, 0)));
        let odd = span((0, 20), (0, 55));
        assert_eq!(drag(Grab::Start(1), odd, -60), span((0, 10), (0, 55)));
        let late = span((23, 0), (23, 30));
        assert_eq!(drag(Grab::Move(1), late, 120).start, at(23, 55));
        assert_eq!(drag(Grab::End(1), late, 60), Span::new(at(23, 0), 90 * MINUTE));
    }

    #[test]
    fn a_new_entry_is_drawn_out_in_either_direction() {
        let snap = Snap::new(5 * MINUTE, 15 * MINUTE, UTC);
        let new = |from, to| dragged(Grab::New, Span::new(from, 0), from, to, &snap, RANGE);
        assert_eq!(new(at(9, 2), at(9, 50)), span((9, 0), (9, 45)));
        assert_eq!(new(at(9, 2), at(8, 10)), span((8, 15), (9, 0)));
        assert_eq!(new(at(9, 2), at(9, 4)), span((9, 0), (9, 15)), "at least one interval");
        // ⌥
        let new = |from, to| dragged(Grab::New, Span::new(from, 0), from, to, &snap.exact(), RANGE);
        assert_eq!(new(at(9, 2), at(9, 50)), span((9, 2), (9, 50)));
    }

    fn session(id: i64) -> SessionRecord {
        SessionRecord {
            id,
            task_id: quarter_core::TaskId(1),
            provider: LOCAL_PROVIDER.into(),
            task_name: "Audit".into(),
            project: "Ops".into(),
            client: String::new(),
            started_at: at(9, 0),
            ended_at: at(10, 0),
            submit_start: at(9, 0),
            actual_ms: HOUR,
            rounded_ms: HOUR,
            billable_ms: HOUR,
            edited: false,
            billable: true,
            note: String::new(),
            status: SubmitStatus::Draft,
            error: None,
            remote_id: None,
            end_reason: None,
            placed: false,
            from_edit: false,
            remote_values: None,
            held: None,
        }
    }

    fn found(s: &SessionRecord) -> Result<Now, ()> {
        Ok(Now::of(Some(s)))
    }

    #[test]
    fn only_task_and_times_overtake_a_move() {
        let was = Saved::of(&session(1));
        let overtaken = |s: SessionRecord| was.overtaken(&Now::of(Some(&s)));
        let s = session(1);
        for same in [
            SessionRecord { status: SubmitStatus::Sent, ..s.clone() },
            SessionRecord { billable: false, ..s.clone() },
            SessionRecord { note: "new".into(), ..s.clone() },
            SessionRecord { task_name: "Renamed".into(), ..s.clone() },
        ] {
            assert_eq!(overtaken(same), None);
        }
        for changed in [
            SessionRecord { task_id: quarter_core::TaskId(2), ..s.clone() },
            SessionRecord { submit_start: at(9, 1), ..s.clone() },
            SessionRecord { billable_ms: MINUTE, ..s.clone() },
        ] {
            assert_eq!(overtaken(changed), Some(Why::Changed));
        }
        for status in [SubmitStatus::Discarded, SubmitStatus::MarkedDelete, SubmitStatus::Delete] {
            let gone = SessionRecord { status, ..s.clone() };
            assert_eq!(overtaken(gone), Some(Why::Discarded));
        }
        assert_eq!(was.overtaken(&Now::of(None)), Some(Why::Replaced));
    }

    #[test]
    fn a_draft_of_an_entry_changed_meanwhile_is_dropped() {
        let was = session(1);
        for (now, why) in [
            (SessionRecord { submit_start: at(9, 1), ..was.clone() }, Why::Changed),
            (SessionRecord { status: SubmitStatus::Discarded, ..was.clone() }, Why::Discarded),
        ] {
            let mut d = Drafts::default();
            d.made_from(1, Saved::of(&was));
            d.made_from(2, Saved::of(&session(2)));
            d.set(1, Some(span((9, 5), (10, 5))));
            d.set(2, Some(span((11, 0), (12, 0))));
            let find = |id| found(if id == 1 { &now } else { &was });
            assert_eq!(d.drop_changed(find), Some(Lost { why, unsaved: true }));
            assert_eq!((d.span(1), d.len()), (None, 1), "the other stays");
            while d.undo() {}
            while d.redo() {}
            assert_eq!(d.span(1), None, "no step brings it back");
        }
        let mut d = Drafts::default();
        d.made_from(1, Saved::of(&was));
        d.set(1, Some(span((9, 5), (10, 5))));
        assert_eq!(d.drop_changed(|_| Err(())), None, "can't tell");
        assert_eq!(d.len(), 1);
    }

    #[test]
    fn saving_is_not_a_change_underneath() {
        let was = session(1);
        let moved = span((9, 5), (10, 5));
        let after = SessionRecord { submit_start: moved.start, ..was.clone() };
        let mut d = Drafts::default();
        d.made_from(1, Saved::of(&was));
        d.set(1, Some(moved));
        d.saved(BTreeMap::from([(1, was.submitted())]));
        d.made_from(1, Saved::of(&after));
        assert_eq!(d.drop_changed(|_| found(&after)), None);
        assert!(d.undo(), "the move can still be undone");
        assert_eq!(d.drop_changed(|_| found(&after)), None);
        assert_eq!(d.span(1), Some(was.submitted()));
        // Changed after the save: undoing must not bring old times back.
        d.redo();
        let other = SessionRecord { billable_ms: MINUTE, ..after };
        let lost = Lost { why: Why::Changed, unsaved: false };
        assert_eq!(d.drop_changed(|_| found(&other)), Some(lost), "said, as ⌘Z does less");
        assert!(!d.undo());
    }

    #[test]
    fn ending_the_steps_keeps_what_is_not_saved() {
        let mut d = Drafts::default();
        let (a, b) = (span((9, 0), (10, 0)), span((11, 0), (12, 0)));
        d.set(1, Some(a));
        d.set(2, Some(b));
        d.end_steps();
        assert!(!d.undo() && !d.redo());
        assert_eq!((d.span(1), d.span(2)), (Some(a), Some(b)));
    }

    #[test]
    fn changes_are_undone_step_by_step() {
        let (a, b) = (span((9, 0), (10, 0)), span((9, 5), (10, 5)));
        let mut d = Drafts::default();
        assert!(!d.undo());
        d.set(1, Some(a));
        d.set(1, Some(a)); // no step
        d.set(1, Some(b));
        d.set(2, Some(a));
        assert!(d.undo());
        assert_eq!((d.span(1), d.span(2)), (Some(b), None));
        assert!(d.redo());
        assert_eq!(d.span(2), Some(a));
        d.discard();
        assert_eq!(d.len(), 0);
        assert!(d.undo());
        assert_eq!(d.len(), 2, "a discard is a step too");
        // Saved on its own: gone from every step.
        d.forget(1);
        while d.undo() {}
        assert_eq!(d.len(), 0);
        d.redo();
        assert_eq!(d.span(1), None);
    }

    #[test]
    fn saved_times_can_be_taken_back() {
        let (old, new) = (span((9, 0), (10, 0)), span((9, 5), (10, 5)));
        let mut d = Drafts::default();
        d.set(1, Some(new));
        d.saved(BTreeMap::from([(1, old)]));
        assert_eq!(d.len(), 0);
        assert!(d.undo());
        assert_eq!(d.span(1), Some(old));
        assert!(!d.undo(), "the steps before the save are gone");
        assert!(d.redo());
        assert_eq!(d.len(), 0);
        // One saved in the editor; the other still waits.
        d.set(2, Some(new));
        d.set(1, Some(new));
        d.saved_one(1, old);
        assert_eq!((d.span(1), d.span(2)), (None, Some(new)));
        assert!(d.undo());
        assert_eq!((d.span(1), d.span(2)), (Some(old), Some(new)));
    }

    #[test]
    fn a_new_entry_starts_before_midnight() {
        let snap = Snap::new(5 * MINUTE, 15 * MINUTE, UTC);
        let new = |from, to| dragged(Grab::New, Span::new(from, 0), from, to, &snap, RANGE);
        assert_eq!(new(at(23, 59), at(24, 0)).start, at(23, 55));
    }

    #[test]
    fn short_entries_stay_in_the_day() {
        let p = Place::new(span((23, 58), (24, 0)), RANGE, 0, 1);
        assert_eq!(p.height, MIN_HEIGHT);
        assert!(p.top + p.height <= height(24 * HOUR));
        // From the day before, and on into the next.
        let p = Place::new(Span::new(at(-1, 0), 2 * HOUR), RANGE, 0, 1);
        assert_eq!((p.top, p.height), (0., HOUR_HEIGHT));
        let p = Place::new(Span::new(at(23, 0), 3 * HOUR), RANGE, 0, 1);
        assert_eq!(p.height, HOUR_HEIGHT);
    }

    #[test]
    fn a_week_chat_never_takes_the_timeline_to_a_day_of_its_own() {
        let week = (10, 17);
        assert_eq!(opening_day(Some(Scope::Week(10)), week), None);
        assert_eq!(opening_day(Some(Scope::Day(12)), week), Some(12));
        assert_eq!(opening_day(Some(Scope::Day(3)), week), None);
        assert_eq!(opening_day(None, week), None);
    }

    #[test]
    fn the_timeline_follows_a_selection_that_changed_to_another_day() {
        let to = |before, after, starts| day_to_follow(before, after, starts, 11, (10, 17));
        // Moved to the evening before, though it still reaches into the day.
        assert_eq!(to(Some(1), Some(2), Some(10)), Some(10));
        assert_eq!(to(Some(1), Some(2), Some(11)), None);
        // The same selection: no jump, wherever it started.
        assert_eq!(to(Some(1), Some(1), Some(10)), None);
        assert_eq!(to(Some(1), Some(2), None), None);
        // Nor to a day of a week that isn't loaded.
        assert_eq!(to(Some(1), Some(2), Some(9)), None);
        assert_eq!(to(Some(1), Some(2), Some(17)), None);
    }
}
