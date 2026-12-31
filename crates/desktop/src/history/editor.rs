//! The edit bar: start, end, duration, billable and description of an entry,
//! or of a new one added by hand.
//!
//! Start, end and duration always agree. A changed start keeps the end, a
//! changed end or duration keeps the start, and the others follow once the
//! field is left (⇥, ↵ or a click elsewhere), never while typing. What is typed
//! is taken as it is: nothing is rounded or aligned, and a field nobody
//! touched keeps its value to the second.

use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, Focusable, Role, Subscription, Toggled,
    WeakEntity, Window, accesskit, div, prelude::*, px,
};
use gpui_kit::component::Sizable as _;
use gpui_kit::component::checkbox::Checkbox;
use quarter_core::span::SpanError;
use quarter_core::{Clock, MINUTE, Millis, Span, TaskId, format, now_ms};
use quarter_storage::{EntryEdit, LOCAL_PROVIDER, ManualEntry, SessionRecord, SubmitStatus};

use super::timeline::{Now, Saved, Why};
use super::{
    AddEntry, CHECK_CONTEXT, CancelEdit, ChangeTask, Describe, EDIT_CONTEXT, Edit, HINT_GAP,
    HistoryView, NextField, PAD_X, PrevField, SaveEdit, TASK_BUTTON_CONTEXT, ToggleField,
    billable_notice, input_colors, key_button, key_text, undoable, utc_offset_ms,
};
use crate::a11y::Spoken as _;
use crate::review_ai::day_start;
use crate::text_input::TextInput;
use crate::theme::Ellipsize as _;

/// The fields and the checkbox beside them.
const FIELD_HEIGHT: f32 = 28.;

/// Shortest entry at a provider; shorter ones are removed instead.
const MIN_REMOTE: Millis = 30_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Field {
    Start,
    End,
    Duration,
}

const FIELDS: [Field; 3] = [Field::Start, Field::End, Field::Duration];

/// The three times of the editor, as last committed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Times {
    pub span: Span,
    /// Any of them was changed.
    pub changed: bool,
    /// A start typed that is not before the end yet: whoever moves an entry
    /// later types its new end next.
    late_start: Option<Millis>,
}

impl Times {
    fn new(span: Span) -> Self {
        Self { span, changed: false, late_start: None }
    }

    /// Takes what was typed in a field, and works out the others.
    fn enter(
        &mut self,
        field: Field,
        text: &str,
        clock: &Clock<'_>,
        twelve_hour: bool,
    ) -> Result<(), String> {
        let not_a_time = || {
            let example = if twelve_hour { "9:30 AM" } else { "9:30" };
            format!("“{}” is not a time. Try {example}", text.trim())
        };
        let start = self.late_start.unwrap_or(self.span.start);
        let span = match field {
            Field::Start => {
                let typed =
                    clock.typed_start(text, twelve_hour, self.span).ok_or_else(not_a_time)?;
                self.span.with_start(typed).inspect_err(|e| {
                    self.late_start = (*e == SpanError::EndNotAfterStart).then_some(typed);
                })
            }
            Field::End => clock
                .typed_end(text, twelve_hour, start)
                .ok_or_else(not_a_time)?
                .and_then(|end| Span::new(start, 0).with_end(end)),
            Field::Duration => {
                let ms = format::parse_duration(text).ok_or_else(|| {
                    format!("“{}” is not a duration. Try 1:15, 75m or 1.25", text.trim())
                })?;
                Span::new(start, 0).with_length(ms)
            }
        }
        .map_err(|e| e.message().to_string())?;
        self.changed |= span != self.span;
        self.span = span;
        self.late_start = None;
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Target {
    Entry(i64),
    New(TaskId),
}

pub(super) struct EditState {
    pub target: Target,
    /// Another task chosen for an entry that has one; saved with the rest.
    task: Option<TaskId>,
    task_focus: FocusHandle,
    pub times: Times,
    /// Start, end and duration, in the order of [`FIELDS`].
    inputs: [Entity<TextInput>; 3],
    /// What the times' fields were last given; other text is not committed.
    shown: [String; 3],
    note: Entity<TextInput>,
    old_note: String,
    /// The entry's saved values when it was opened (`None` for a new one).
    pub saved: Option<Saved>,
    /// The choice made in the Billable checkbox; `None` = not touched.
    billable: Option<bool>,
    billable_focus: FocusHandle,
    /// What is wrong, and in which time's field if it is about one.
    error: Option<(Option<Field>, String)>,
    _subscriptions: Vec<Subscription>,
}

impl EditState {
    /// The fields in ⇥ order.
    /// Change task, drawn above the others, is before the first and so last.
    pub fn handles(&self, cx: &App) -> [FocusHandle; 6] {
        let [start, end, duration] = self.inputs.each_ref().map(|i| i.focus_handle(cx));
        let note = self.note.focus_handle(cx);
        [start, end, duration, self.billable_focus.clone(), note, self.task_focus.clone()]
    }

    pub fn inputs(&self) -> impl Iterator<Item = &Entity<TextInput>> {
        self.inputs.iter().chain([&self.note])
    }

    fn typed(&self, field: Field, cx: &App) -> Option<String> {
        let text = self.inputs[field as usize].read(cx).text();
        (text != self.shown[field as usize]).then(|| text.to_string())
    }

    /// Whether closing it would lose something.
    pub fn dirty(&self, cx: &App) -> bool {
        matches!(self.target, Target::New(_))
            || self.task.is_some()
            || self.times.changed
            || self.billable.is_some()
            || FIELDS.iter().any(|f| self.typed(*f, cx).is_some())
            || self.note.read(cx).text().trim() != self.old_note.trim()
    }

    /// All that is filled in, to tell whether it changed.
    pub fn contents(&self, cx: &App) -> String {
        let texts: Vec<&str> = self.inputs().map(|i| i.read(cx).text()).collect();
        format!("{:?} {:?} {texts:?} {:?}", self.target, self.task, self.billable)
    }

    /// Takes over what was typed in `field`, and shows what follows for the
    /// others. Another field that was refused before is tried again with it.
    fn commit(
        &mut self,
        field: Field,
        text: &str,
        clock: &Clock<'_>,
        twelve_hour: bool,
        cx: &mut App,
    ) -> Result<(), String> {
        let waited = self.times.late_start.is_some();
        self.times.enter(field, text, clock, twelve_hour).inspect_err(|e| {
            self.error = Some((Some(field), e.clone()));
        })?;
        self.error = None;
        let refused = match field {
            Field::Start if self.typed(Field::End, cx).is_some() => Some(Field::End),
            Field::Start => Some(Field::Duration),
            // The end and the duration say the same; the last one counts.
            _ => (!waited).then_some(Field::Start),
        };
        let refused = refused.and_then(|f| Some((f, self.typed(f, cx)?)));
        let mut keep = None;
        if let Some((other, text)) = refused
            && let Err(e) = self.times.enter(other, &text, clock, twelve_hour)
        {
            self.error = Some((Some(other), e));
            keep = Some(other);
        }
        self.show_times(keep, twelve_hour, cx);
        Ok(())
    }

    /// Shows the committed times, except in a field with text to correct.
    /// Fields that hold them already keep their text and undo history.
    fn show_times(&mut self, keep: Option<Field>, twelve_hour: bool, cx: &mut App) {
        let texts = time_texts(self.times.span, twelve_hour);
        for (ix, text) in texts.into_iter().enumerate() {
            if keep.is_none_or(|f| f as usize != ix) {
                self.inputs[ix].update(cx, |i, cx| i.set_text(&text, cx));
            }
            self.shown[ix] = text;
        }
    }
}

fn time_texts(span: Span, twelve_hour: bool) -> [String; 3] {
    let clock = |ts| format::local_time(ts, quarter_platform::utc_offset_secs(ts), twelve_hour);
    [clock(span.start), clock(span.end()), format::hm(span.ms)]
}

/// Whether an entry can be made `ms` long, or what to do instead.
fn long_enough(entry: Option<&SessionRecord>, ms: Millis) -> Result<(), String> {
    if entry.is_some_and(|s| s.status.remote()) && ms < MIN_REMOTE {
        return Err("Already submitted. To remove it, discard it (⌫) instead".into());
    }
    if entry.is_some_and(|s| s.manual()) && ms < MINUTE {
        return Err("An entry needs at least a minute. To remove it, discard it (⌫)".into());
    }
    Ok(())
}

impl HistoryView {
    pub(super) fn edit(&mut self, _: &Edit, window: &mut Window, cx: &mut Context<Self>) {
        // A preview hides the selected entry.
        if !self.preview_settled(cx) {
            return;
        }
        // ↵ on a conflict shows it instead.
        match self.selected_session(cx) {
            Some(s) if s.status == SubmitStatus::Conflict => self.open_conflict(s.id, window, cx),
            _ => self.open_editor(false, window, cx),
        }
    }

    pub(super) fn describe(&mut self, _: &Describe, window: &mut Window, cx: &mut Context<Self>) {
        if !self.preview_settled(cx) {
            return;
        }
        self.open_editor(true, window, cx);
    }

    pub(super) fn open_editor(
        &mut self,
        focus_note: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(s) = self.selected_session(cx) else {
            return;
        };
        if let Some(edit) = &self.editing
            && edit.target == Target::Entry(s.id)
        {
            let [_, _, duration, _, note, _] = edit.handles(cx);
            if focus_note { note } else { duration }.focus(window, cx);
            return;
        }
        if let Some(why) = self.locked_notice(s.status) {
            self.notice = Some(why.into());
            cx.notify();
            return;
        }
        if !self.settle_editor(cx) {
            return;
        }
        let moved = self.drafts.span(s.id);
        self.edit_state(Target::Entry(s.id), moved.unwrap_or(s.submitted()), &s.note, window, cx);
        if let Some(edit) = &mut self.editing {
            edit.saved = Some(Saved::of(&s));
            let [_, _, duration, _, note, _] = edit.handles(cx);
            if focus_note { note } else { duration }.focus(window, cx);
            if !focus_note {
                edit.inputs[Field::Duration as usize].update(cx, |i, cx| i.select_text(cx));
            }
        }
        self.notice = None;
        cx.notify();
    }

    fn edit_state(
        &mut self,
        target: Target,
        span: Span,
        note: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let colors = input_colors(&self.theme);
        let twelve_hour = self.twelve_hour(cx);
        let mut input = |hint: &str, name: &str, text: &str| {
            cx.new(|cx| {
                let mut input =
                    TextInput::new(hint.to_string(), colors, cx).labelled(name.to_string());
                input.set_text(text, cx);
                input
            })
        };
        let shown = time_texts(span, twelve_hour);
        let hint = if twelve_hour { "9:30 AM" } else { "9:30" };
        let inputs = [
            input(hint, "Start", &shown[0]),
            input(hint, "End", &shown[1]),
            input("1:15, 75m, 1.25", "Duration", &shown[2]),
        ];
        let note_input = input("What did you work on?", "Description", note);
        let subscriptions = FIELDS
            .iter()
            .map(|&field| {
                let handle = inputs[field as usize].focus_handle(cx);
                // However it is left: ⇥, a click elsewhere, or VoiceOver.
                // Not by going to another app, though: it may be half typed.
                cx.on_focus_out(&handle, window, move |this, _, window, cx| {
                    if window.is_window_active() {
                        this.commit_field(field, cx);
                    }
                })
            })
            .collect();
        self.editing = Some(EditState {
            target,
            task: None,
            task_focus: cx.focus_handle(),
            times: Times::new(span),
            inputs,
            shown,
            note: note_input,
            old_note: note.to_string(),
            saved: None,
            billable: None,
            billable_focus: cx.focus_handle(),
            error: None,
            _subscriptions: subscriptions,
        });
        // The bar takes room from the timeline: once it is laid out, what is
        // being edited must still show.
        let view = cx.entity().downgrade();
        window.on_next_frame(move |window, _| {
            window.on_next_frame(move |_, cx| {
                let _ = view.update(cx, |this, cx| {
                    this.reveal_edited(cx);
                    cx.notify();
                });
            });
        });
    }

    /// Closes the editor for something else to start. If it holds changes it
    /// stays, says so, and this is `false`.
    pub(super) fn settle_editor(&mut self, cx: &mut Context<Self>) -> bool {
        let dirty = self.editing.as_ref().is_some_and(|e| e.dirty(cx));
        if dirty {
            self.notice = Some("Save (↵) or cancel (esc) the open entry first".into());
            cx.notify();
        } else {
            self.editing = None;
        }
        !dirty
    }

    /// Why the open entry is no longer what the editor was opened with.
    fn changed_underneath(&self, cx: &App) -> Option<Why> {
        let Some(EditState { target: Target::Entry(id), saved, .. }) = &self.editing else {
            return None;
        };
        match self.now(*id, cx).ok()? {
            Now::Saved(now) => (Some(&now) != saved.as_ref()).then_some(Why::Changed),
            Now::Discarded => Some(Why::Discarded),
            Now::Replaced => Some(Why::Replaced),
        }
    }

    /// A clean editor whose entry changed shows the new values, and closes if
    /// it is gone. One with changes keeps them; saving it is refused.
    pub(super) fn refresh_editor(&mut self, cx: &mut Context<Self>) {
        let Some(why) = self.changed_underneath(cx) else { return };
        if self.editing.as_ref().is_some_and(|e| e.dirty(cx)) {
            return;
        }
        if why != Why::Changed {
            self.editing = None;
            return;
        }
        let Some(&Target::Entry(id)) = self.editing.as_ref().map(|e| &e.target) else { return };
        let Ok(Some(s)) = self.model.read(cx).store.session(id) else { return };
        let span = self.drafts.span(id).unwrap_or(s.submitted());
        let twelve_hour = self.twelve_hour(cx);
        let Some(edit) = &mut self.editing else { return };
        edit.saved = Some(Saved::of(&s));
        edit.times = Times::new(span);
        edit.error = None;
        edit.show_times(None, twelve_hour, cx);
        edit.note.update(cx, |i, cx| i.set_text(&s.note, cx));
        edit.old_note = s.note;
    }

    /// After Quarter itself saved the open entry's times.
    pub(super) fn editor_made_from_saved(&mut self, id: i64, cx: &App) {
        let Ok(Now::Saved(now)) = self.now(id, cx) else { return };
        if let Some(edit) = &mut self.editing
            && edit.target == Target::Entry(id)
        {
            edit.saved = Some(now);
        }
    }

    // ---- Adding ------------------------------------------------------------------

    /// `C`: adds an entry by hand on the day shown. The task is picked first,
    /// in the same picker that starts timers.
    pub(super) fn add_entry(&mut self, _: &AddEntry, _: &mut Window, cx: &mut Context<Self>) {
        let near = self.selected_session(cx).map(|s| self.shown_span(&s).end());
        let span = self.free_span(self.current_day(cx), near, cx);
        self.start_adding(span, cx);
    }

    pub(super) fn start_adding(&mut self, span: Span, cx: &mut Context<Self>) {
        if !self.preview_settled(cx) || !self.settle_editor(cx) {
            return;
        }
        self.adding = Some(span);
        self.notice = None;
        self.model.update(cx, |m, cx| m.pick_entry_task(false, cx));
        cx.notify();
    }

    /// The picker was answered: on to the entry's times and description.
    pub(super) fn entry_task_chosen(
        &mut self,
        task: TaskId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(id) = self.changing_task.take() {
            self.other_task_chosen(id, task, window, cx);
            return;
        }
        if let Some(edit) = &mut self.editing
            && let Target::New(old) = &mut edit.target
        {
            *old = task;
            edit.note.focus_handle(cx).focus(window, cx);
            cx.notify();
            return;
        }
        if self.previewing() || !self.settle_editor(cx) {
            self.adding = None;
            return;
        }
        // From the picker's own command there is no time yet.
        let day = self.current_day(cx);
        let span = self.adding.unwrap_or_else(|| {
            let near = self.selected_session(cx).map(|s| self.shown_span(&s).end());
            self.free_span(day, near, cx)
        });
        self.adding = Some(span);
        self.edit_state(Target::New(task), span, "", window, cx);
        if let Some(edit) = &self.editing {
            let input = edit.inputs[Field::Start as usize].clone();
            input.focus_handle(cx).focus(window, cx);
            input.update(cx, |i, cx| i.select_text(cx));
        }
        self.notice = None;
        cx.notify();
    }

    /// Asks for another task for the entry; what is filled in stays.
    pub(super) fn change_task(&mut self, _: &ChangeTask, _: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = &self.editing else { return };
        self.changing_task = match edit.target {
            Target::Entry(id) => Some(id),
            Target::New(_) => None,
        };
        self.model.update(cx, |m, cx| m.pick_entry_task(true, cx));
    }

    /// The picker was answered for entry `id`, which may be gone by now.
    fn other_task_chosen(
        &mut self,
        id: i64,
        task: TaskId,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let now = self.entry(id, cx).map(|s| s.task_id);
        match &mut self.editing {
            Some(edit) if edit.target == Target::Entry(id) => {
                edit.task = Some(task).filter(|t| now != Some(*t));
                edit.error = None;
                edit.note.focus_handle(cx).focus(window, cx);
            }
            _ => self.notice = Some("The entry is no longer open. Its task was not changed".into()),
        }
        cx.notify();
    }

    // ---- Fields ------------------------------------------------------------------

    pub(super) fn next_field(
        &mut self,
        _: &NextField,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.move_field(1, window, cx);
    }

    pub(super) fn prev_field(
        &mut self,
        _: &PrevField,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.move_field(-1, window, cx);
    }

    fn move_field(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = &self.editing else { return };
        let fields = edit.handles(cx);
        let at = fields.iter().position(|f| f.is_focused(window));
        if let Some(field) = at.and_then(|ix| FIELDS.get(ix)).copied()
            && !self.commit_field(field, cx)
        {
            // The text stays to be corrected, except a start that is only
            // waiting for its end.
            let waiting = self.editing.as_ref().is_some_and(|e| e.times.late_start.is_some());
            if !waiting {
                return;
            }
        }
        let ix =
            at.map_or(0, |ix| (ix as isize + delta).rem_euclid(fields.len() as isize) as usize);
        fields[ix].focus(window, cx);
        if let Some(edit) = &self.editing
            && let Some(input) = edit.inputs.get(ix)
        {
            input.update(cx, |i, cx| i.select_text(cx));
        }
        cx.notify();
    }

    /// Takes over what was typed in a time's field. `false` if it can't be
    /// used; the message says why.
    fn commit_field(&mut self, field: Field, cx: &mut Context<Self>) -> bool {
        let twelve_hour = self.twelve_hour(cx);
        let Some(edit) = &mut self.editing else { return true };
        let Some(text) = edit.typed(field, cx) else {
            // It may have been corrected back to what it was.
            if field == Field::Start {
                edit.times.late_start = None;
            }
            edit.error.take_if(|(at, _)| *at == Some(field));
            cx.notify();
            return true;
        };
        let clock = Clock { utc_offset_ms: &utc_offset_ms };
        let ok = edit.commit(field, &text, &clock, twelve_hour, cx).is_ok();
        if ok && let Target::New(_) = edit.target {
            self.adding = Some(edit.times.span);
        }
        cx.notify();
        ok
    }

    /// Whether the edit bar's Billable checkbox is on.
    fn edit_billable(&self, edit: &EditState, cx: &App) -> bool {
        edit.billable.unwrap_or_else(|| match edit.target {
            Target::Entry(id) => match edit.task {
                Some(task) => self.task_billable(task, cx),
                None => self.entry(id, cx).is_none_or(|s| s.billable),
            },
            Target::New(task) => self.task_billable(task, cx),
        })
    }

    fn task_billable(&self, task: TaskId, cx: &App) -> bool {
        self.model.read(cx).store.task_billable(task).unwrap_or(true)
    }

    /// Switches the edit bar's Billable checkbox. Saved with the other fields.
    pub(super) fn toggle_field(
        &mut self,
        _: &ToggleField,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(on) = self.editing.as_ref().map(|e| self.edit_billable(e, cx)) else { return };
        if let Some(edit) = &mut self.editing {
            edit.billable = Some(!on);
            edit.billable_focus.focus(window, cx);
        }
        cx.notify();
    }

    pub(super) fn cancel_edit(
        &mut self,
        _: &CancelEdit,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // esc: out of a drag first, as without an open entry.
        if self.cancel_drag(cx) {
            return;
        }
        self.editing = None;
        self.adding = None;
        self.focus.focus(window, cx);
        cx.notify();
    }

    pub(super) fn save_edit(&mut self, _: &SaveEdit, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = &self.editing else {
            return;
        };
        // The field being typed in decides over what the others still show.
        let handles = edit.handles(cx);
        let mut fields = FIELDS;
        fields.sort_by_key(|f| !handles[*f as usize].is_focused(window));
        for field in fields {
            if !self.commit_field(field, cx) {
                handles[field as usize].focus(window, cx);
                return;
            }
        }
        if let Some(why) = self.changed_underneath(cx) {
            let then = if why == Why::Changed { "and open it again" } else { "to close it" };
            self.notice = Some(format!("This entry was {}. Press esc {then}", why.words()));
            cx.notify();
            return;
        }
        let Some(edit) = &self.editing else { return };
        let span = edit.times.span;
        let note = edit.note.read(cx).text().trim().to_string();
        let result = match edit.target {
            Target::New(task_id) => {
                let entry = ManualEntry { task_id, span, note, billable: edit.billable };
                self.save_new(&entry, cx)
            }
            Target::Entry(id) => {
                let timed = edit.times.changed || self.drafts.span(id).is_some();
                let start = timed.then_some(span.start);
                let (billable_ms, billable) = (span.ms, edit.billable);
                let values = EntryEdit { id, start, billable_ms, note, billable };
                match edit.task {
                    Some(task) => self.save_moved(task, &values, cx),
                    None => self.save_entry(values, cx),
                }
            }
        };
        match result {
            Ok(notice) => {
                self.editing = None;
                self.adding = None;
                self.notice = notice;
                self.focus.focus(window, cx);
            }
            Err(error) => {
                if let Some(edit) = &mut self.editing {
                    edit.error = Some((None, error));
                }
            }
        }
        cx.notify();
    }

    fn save_new(
        &mut self,
        entry: &ManualEntry,
        cx: &mut Context<Self>,
    ) -> Result<Option<String>, String> {
        if entry.span.ms < MINUTE {
            return Err("An entry needs at least a minute".into());
        }
        let id = self.model.update(cx, |m, cx| m.add_entry(entry, cx))?;
        self.show_entry(id, entry.span.start, cx);
        Ok(None)
    }

    /// Saves the open entry on another task, as one edit to undo.
    fn save_moved(
        &mut self,
        task: TaskId,
        values: &EntryEdit,
        cx: &mut Context<Self>,
    ) -> Result<Option<String>, String> {
        let session = self.entry(values.id, cx);
        long_enough(session.as_ref(), values.billable_ms)?;
        let summary = format!("Moved to {}", self.model.read(cx).task_label(task).0);
        let id = self.model.update(cx, |m, cx| m.move_entry(task, values, &summary, cx))?;
        self.drafts.forget(values.id);
        self.drafts.end_steps(); // ⌘Z is for this edit now
        self.timeline_reload(cx);
        let start = self.entry(id, cx).map(|s| s.submitted().start).or(values.start);
        match start {
            Some(start) => self.show_entry(id, start, cx),
            None => self.selected = Some(id),
        }
        Ok(Some(undoable(&summary)))
    }

    fn save_entry(
        &mut self,
        mut edit: EntryEdit,
        cx: &mut Context<Self>,
    ) -> Result<Option<String>, String> {
        let (id, ms) = (edit.id, edit.billable_ms);
        let moved = edit.start.map(|start| Span::new(start, ms));
        let session = self.entry(id, cx);
        long_enough(session.as_ref(), ms)?;
        // Only a change: otherwise the entry keeps following its task's default.
        edit.billable.take_if(|on| session.as_ref().is_some_and(|s| s.billable == *on));
        let billable = edit.billable;
        self.model
            .update(cx, |m, cx| m.save_entries(&[edit], cx))
            .map_err(|_| "This entry can't be edited right now".to_string())?;
        match (moved, session.as_ref().map(|s| s.submitted())) {
            (Some(to), Some(from)) if to != from => self.drafts.saved_one(id, from),
            _ => self.drafts.forget(id),
        }
        self.drafts_made_from_saved(id, cx);
        self.timeline_reload(cx);
        let local = session.is_some_and(|s| s.provider == LOCAL_PROVIDER);
        Ok(billable.map(|on| billable_notice(on, local).into()))
    }

    // ---- Where a new entry goes --------------------------------------------------

    /// A free place for a new entry on `day`: as long as the rounding interval
    /// (15 minutes without one), nearest to `near`, or to now or 9 o'clock.
    /// On the current day not in the future.
    pub(super) fn free_span(&self, day: Millis, near: Option<Millis>, cx: &App) -> Span {
        const FALLBACK: Millis = 15 * MINUTE;
        let snap = self.snap(cx);
        let settings = &self.model.read(cx).settings;
        let ms = Some(settings.rounding.increment_ms).filter(|ms| *ms > 0).unwrap_or(FALLBACK);
        let now = now_ms();
        let next = super::next_day(day);
        let to = if (day..next).contains(&now) { now } else { next };
        let near = near.filter(|t| (day..next).contains(t)).unwrap_or(if to == now {
            now - ms
        } else {
            snap.clock.at(day, 9 * quarter_core::HOUR)
        });
        let mut busy: Vec<Span> = self
            .day_sessions(day, cx)
            .iter()
            .filter(|s| !s.status.gone())
            .map(|s| self.shown_span(s))
            .collect();
        busy.extend(self.running_span(cx));
        quarter_core::span::free_span(&busy, (day, to), ms, near, &snap)
    }

    // ---- Drawing -----------------------------------------------------------------

    /// Labels sit above their fields: beside them there is no room to breathe.
    pub(super) fn render_edit_bar(
        &self,
        edit: &EditState,
        view: &WeakEntity<Self>,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = &self.theme;
        let on = edit.inputs[Field::Duration as usize].focus_handle(cx);
        let field = |label: &'static str, input: &Entity<TextInput>, width: Option<f32>| {
            let focused = input.focus_handle(cx).is_focused(window);
            div()
                .flex()
                .flex_col()
                .gap(px(5.))
                .map(|d| match width {
                    Some(w) => d.w(px(w)).flex_none(),
                    None => d.flex_1().min_w(px(240.)),
                })
                .child(div().flex_none().text_size(px(11.)).text_color(theme.muted).child(label))
                .child(
                    div()
                        .w_full()
                        .h(px(FIELD_HEIGHT))
                        .px_2()
                        .flex()
                        .items_center()
                        .rounded(px(5.))
                        .border_1()
                        .border_color(if focused { theme.accent } else { theme.border })
                        .bg(theme.bg)
                        .child(input.clone()),
                )
        };
        let billable = self.edit_billable(edit, cx);
        let focused = edit.billable_focus.is_focused(window);
        // This has the keyboard focus, so it is the checkbox VoiceOver reads.
        // Pressing it clicks the one drawn inside.
        let check = div()
            .id("edit-billable")
            .role(Role::CheckBox)
            .aria_label("Billable")
            .aria_toggled(if billable { Toggled::True } else { Toggled::False })
            .on_a11y_action(accesskit::Action::Click, {
                let view = view.clone();
                move |_, window, cx| {
                    view.update(cx, |this, cx| this.toggle_field(&ToggleField, window, cx)).ok();
                }
            })
            .key_context(CHECK_CONTEXT)
            .track_focus(&edit.billable_focus)
            .flex_none()
            .h(px(FIELD_HEIGHT))
            .px(px(6.))
            .flex()
            .items_center()
            .rounded(px(5.))
            .border_1()
            .border_color(if focused { theme.accent } else { gpui::transparent_black() })
            .child(
                div().id("drawn").unspoken().child(
                    Checkbox::new("billable")
                        .small()
                        .tab_stop(false)
                        .checked(billable)
                        .label("Billable")
                        .on_change({
                            let view = view.clone();
                            move |_: &bool, window, cx| {
                                view.update(cx, |this, cx| {
                                    this.toggle_field(&ToggleField, window, cx);
                                })
                                .ok();
                            }
                        }),
                ),
            );
        // Whose fields these are: another entry can be selected meanwhile.
        let task_label = |task| Some(self.model.read(cx).task_label(task));
        let (kind, label) = match edit.target {
            Target::New(task) => ("New entry", task_label(task)),
            Target::Entry(id) => {
                let named = |s: SessionRecord| match s.task_name.is_empty() {
                    true => ("Project time".to_string(), s.project),
                    false => (s.task_name, s.project),
                };
                let label = edit.task.map_or_else(|| self.entry(id, cx).map(named), task_label);
                ("Editing", label)
            }
        };
        let heading = label.map(|(name, project)| {
            let title = if project.is_empty() { name } else { format!("{name}  ·  {project}") };
            div()
                .flex()
                .items_center()
                .gap_2()
                .child(
                    div()
                        .id("edited-entry")
                        .announces(format!("{kind}, {title}"))
                        .min_w_0()
                        .flex()
                        .gap_2()
                        .child(div().flex_none().text_color(theme.muted).child(kind))
                        .child(div().min_w_0().ellipsize().child(title)),
                )
                .child(
                    key_text("Change task…".into(), theme)
                        .id("change-task")
                        .button("Change task", "")
                        .key_context(TASK_BUTTON_CONTEXT)
                        .track_focus(&edit.task_focus)
                        .rounded(px(4.))
                        .border_1()
                        .border_color(if edit.task_focus.is_focused(window) {
                            theme.accent
                        } else {
                            gpui::transparent_black()
                        })
                        .bg(theme.kbd_bg)
                        .cursor_pointer()
                        .hover(|s| s.bg(theme.text.opacity(0.1)).text_color(theme.text))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.change_task(&ChangeTask, window, cx);
                        })),
                )
        });
        let clock_width = if self.twelve_hour(cx) { 84. } else { 64. };
        let [start, end, duration] = &edit.inputs;
        let span = edit.times.span;
        let overnight = span.ms > 0 && day_start(span.end() - 1) > day_start(span.start);
        let message = match &edit.error {
            Some((_, error)) => div()
                .id("edit-error")
                .announces(error.clone())
                .min_w_0()
                .text_size(px(11.))
                .text_color(theme.danger)
                .child(error.clone())
                .into_any_element(),
            None if overnight => div()
                .id("overnight")
                .announces("Ends the next day")
                .child(key_text("Ends the next day".into(), theme))
                .into_any_element(),
            None => key_text("⇥ Next field".into(), theme).into_any_element(),
        };
        div()
            .key_context(EDIT_CONTEXT)
            .flex_none()
            .px(px(PAD_X))
            .py(px(14.))
            .flex()
            .flex_col()
            .gap(px(14.))
            .border_t_1()
            .border_color(theme.border)
            .bg(theme.surface)
            .text_size(px(13.))
            .children(heading)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    // In line with the fields, not their labels.
                    .items_end()
                    .gap_3()
                    .child(field("Start", start, Some(clock_width)))
                    .child(field("End", end, Some(clock_width)))
                    .child(field("Duration", duration, Some(64.)))
                    .child(check)
                    .child(field("Description", &edit.note, None)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(HINT_GAP))
                    .child(key_button("↵", "Save", Box::new(SaveEdit), &on, theme))
                    .child(key_button("esc", "Cancel", Box::new(CancelEdit), &on, theme))
                    .child(message),
            )
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quarter_core::HOUR;

    /// 2025-11-24 16:00 UTC.
    const T: Millis = 1_764_000_000_000;
    const UTC: Clock<'static> = Clock { utc_offset_ms: &|_| 0 };

    fn enter(times: &mut Times, field: Field, text: &str) -> Result<(), String> {
        times.enter(field, text, &UTC, false)
    }

    fn span(from: i64, to: i64) -> Span {
        Span::new(T + from * MINUTE, (to - from) * MINUTE)
    }

    #[test]
    fn a_changed_field_works_out_the_others() {
        let mut t = Times::new(span(0, 60));
        enter(&mut t, Field::Start, "16:10").unwrap();
        assert_eq!(t.span, span(10, 60), "the end stays");
        enter(&mut t, Field::End, "17:30").unwrap();
        assert_eq!(t.span, span(10, 90), "the start stays");
        enter(&mut t, Field::Duration, "7m").unwrap();
        assert_eq!(t.span, span(10, 17), "the start stays, and nothing is rounded");
        assert!(t.changed);
    }

    #[test]
    fn the_same_times_are_no_change() {
        let mut t = Times::new(span(0, 60));
        enter(&mut t, Field::Start, "4 pm").unwrap();
        enter(&mut t, Field::Duration, "60").unwrap();
        assert!(!t.changed);
    }

    #[test]
    fn times_that_cannot_be_used_change_nothing() {
        let mut t = Times::new(span(0, 60));
        for (field, text) in [
            (Field::Start, "soon"),
            (Field::Start, ""),
            (Field::End, "26:00"),
            (Field::End, "15:59"),
            (Field::End, "16:00"),
            (Field::Duration, "a while"),
            (Field::Duration, "25h"),
        ] {
            assert!(enter(&mut t, field, text).is_err(), "{text}");
            assert_eq!(t, Times::new(span(0, 60)), "{text}");
        }
    }

    #[test]
    fn a_later_start_waits_for_its_end() {
        // 16:00–17:00 to 19:00–20:30, start first.
        let mut t = Times::new(span(0, 60));
        assert!(enter(&mut t, Field::Start, "19:00").is_err());
        assert_eq!(t.span, span(0, 60));
        enter(&mut t, Field::End, "20:30").unwrap();
        assert_eq!(t.span, Span::new(T + 3 * HOUR, 90 * MINUTE));
        // Or its duration.
        let mut t = Times::new(span(0, 60));
        assert!(enter(&mut t, Field::Start, "19:00").is_err());
        enter(&mut t, Field::Duration, "0:20").unwrap();
        assert_eq!(t.span, Span::new(T + 3 * HOUR, 20 * MINUTE));
    }

    #[test]
    fn an_end_after_midnight_is_the_next_day() {
        let mut t = Times::new(Span::new(T + 6 * HOUR, HOUR));
        enter(&mut t, Field::End, "0:30").unwrap();
        assert_eq!(t.span.ms, 2 * HOUR + 30 * MINUTE);
    }
}
