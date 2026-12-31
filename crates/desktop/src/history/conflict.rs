//! A conflict before it is resolved: what Quarter has and what the provider
//! has, each side showing what choosing it gives. In the timeline as two days
//! side by side, in the table as two rows among the day's other entries.

use gpui::{
    AnyElement, App, Context, Focusable as _, FontWeight, ScrollHandle, Window, div, point,
    prelude::*, px,
};
use gpui_kit::base::ScrollbarMode;
use quarter_core::timeedit::RowChange;
use quarter_core::timesync::Field;
use quarter_core::{HOUR, MINUTE, Millis, Span, format};
use quarter_platform::utc_offset_secs;
use quarter_storage::{Conflict, ConflictKind, Keep, SessionRecord, Store, SubmitStatus, Version};

use super::diff::{Block, Column};
use super::timeline::{height, span_label};
use super::{
    ConflictCancel, GAP, HistoryView, KeepQuarter, PAD_X, PreviewLine, UseProvider, held_reason,
    next_day, other_week, spoken_list, text_width,
};
use crate::a11y::Spoken as _;
use crate::review_ai::day_start;

/// The conflict being looked at.
pub(super) struct Open {
    /// As it is shown: what is chosen from.
    shown: Conflict,
    /// The session as it is in Quarter.
    record: SessionRecord,
    /// The other entries of each side's day.
    others: [Vec<SessionRecord>; 2],
    /// Each side's task and project.
    names: [(String, String); 2],
    /// It changed under the open view: the next choice only says so.
    unseen: bool,
    table: ScrollHandle,
    timeline: ScrollHandle,
    summary: ScrollHandle,
}

/// One side of a conflict as it is shown.
#[derive(Debug, PartialEq, Eq)]
struct Side {
    /// What choosing it gives; if deleted, what is deleted.
    version: Version,
    deleted: bool,
    /// The fields that differ, or "Deleted".
    label: String,
}

const EVERY_FIELD: [Field; 4] = [Field::Task, Field::Time, Field::Note, Field::Billable];
/// The summary's column naming the field.
const FIELD_WIDTH: f32 = 80.;
const CHANGED: &str = "It changed meanwhile, check it and choose again";
const GONE: &str = "Nothing left to choose: the entry has been brought up to date";

impl Open {
    /// `None`: the session isn't in conflict.
    pub fn load(store: &Store, id: i64) -> quarter_storage::Result<Option<Self>> {
        let Some(shown) = store.conflict(id)? else { return Ok(None) };
        let Some(record) = store.session(id)? else { return Ok(None) };
        let mut open = Self {
            shown,
            record,
            others: Default::default(),
            names: Default::default(),
            unseen: false,
            table: Default::default(),
            timeline: Default::default(),
            summary: Default::default(),
        };
        for (i, side) in open.sides().into_iter().enumerate() {
            let day = day_start(side.version.start);
            open.others[i] = store.sessions_on(day, next_day(day))?;
            open.others[i].retain(|s| s.id != id && !s.status.gone());
            let task = side.version.task_id;
            open.names[i] = if task == open.record.task_id {
                (open.record.task_name.clone(), open.record.project.clone())
            } else {
                let unknown = || ("Unknown task".into(), String::new());
                store.task_label(task)?.unwrap_or_else(unknown)
            };
        }
        // Both views start at the conflict.
        open.timeline.set_offset(point(px(0.), px(-open.first_change())));
        open.table.scroll_to_top_of_item(open.table_rows().1);
        Ok(Some(open))
    }

    /// Takes what was read again, and says whether what is chosen from
    /// changed.
    pub fn update(&mut self, new: Self) -> bool {
        let changed = new.shown != self.shown || new.sides() != self.sides();
        if changed {
            *self = new;
            self.unseen = true;
        } else {
            self.record = new.record;
            self.others = new.others;
            self.names = new.names;
        }
        changed
    }

    /// What a choice is made from; `None`: it changed since it was last
    /// chosen from, so this time it is only pointed out.
    pub fn choose(&mut self) -> Option<Conflict> {
        (!std::mem::take(&mut self.unseen)).then(|| self.shown.clone())
    }

    /// Both values of each field that differs; for a deleted side everything
    /// there was, against "Deleted".
    fn summary(&self, twelve_hour: bool) -> Vec<(&'static str, [String; 2])> {
        let sides = self.sides();
        let fields = match &self.shown.kind {
            ConflictKind::Fields(fields) => &fields[..],
            _ => &EVERY_FIELD,
        };
        let value = |i: usize, field: Field| {
            let v = &sides[i].version;
            let (task, project) = &self.names[i];
            match field {
                _ if sides[i].deleted => "Deleted".to_string(),
                Field::Task => {
                    let task = if task.is_empty() { "Project time" } else { task };
                    if project.is_empty() { task.into() } else { format!("{task} · {project}") }
                }
                Field::Time => format!(
                    "{} · {} · {}",
                    day_label(day_start(v.start)),
                    span_label(Span::new(v.start, v.ms), twelve_hour),
                    format::human(v.ms)
                ),
                Field::Note if v.note.is_empty() => "No description".into(),
                Field::Note => v.note.clone(),
                Field::Billable if v.billable => "Billable".into(),
                Field::Billable => "Non-billable".into(),
            }
        };
        fields
            .iter()
            .map(|&field| {
                let name = match field {
                    Field::Task => "Task",
                    Field::Time => "Time",
                    Field::Note => "Description",
                    Field::Billable => "Billable",
                };
                (name, [value(0, field), value(1, field)])
            })
            .collect()
    }

    /// The table's other entries, oldest first, and how many of them come
    /// before the two sides.
    fn table_rows(&self) -> (Vec<&SessionRecord>, usize) {
        let mut others: Vec<&SessionRecord> = self.others.iter().flatten().collect();
        others.sort_by_key(|s| (s.submit_start, s.id));
        // One day twice, or an entry reaching into both.
        others.dedup_by_key(|s| s.id);
        let start = self.sides()[0].version.start;
        let before = others.iter().filter(|s| s.submit_start < start).count();
        (others, before)
    }

    /// Where the timeline opens: an hour above the earlier side.
    pub fn first_change(&self) -> f32 {
        let since = self.sides().map(|s| s.version.start - day_start(s.version.start));
        height((since[0].min(since[1]) - HOUR).max(0))
    }

    /// What choosing Quarter's side and the provider's does.
    pub fn action_names(&self, web: &str) -> [String; 2] {
        action_names(&self.shown.kind, web)
    }

    /// Quarter's side and the provider's.
    fn sides(&self) -> [Side; 2] {
        let record = Version {
            task_id: self.record.task_id,
            start: self.record.submit_start,
            ms: self.record.billable_ms,
            note: self.record.note.clone(),
            billable: self.record.billable,
        };
        let quarter = self.shown.quarter.clone();
        let provider = self.shown.provider.clone();
        let side = |version, deleted, label: String| Side { version, deleted, label };
        match &self.shown.kind {
            ConflictKind::Fields(fields) => {
                [quarter, provider].map(|v| side(v.unwrap_or(record.clone()), false, names(fields)))
            }
            ConflictKind::GoneThere => {
                let ours = quarter.unwrap_or(record);
                [side(ours.clone(), false, "Changed".into()), side(ours, true, "Deleted".into())]
            }
            ConflictKind::GoneHere => {
                let theirs = provider.unwrap_or(record.clone());
                let changed = match differing(&record, &theirs) {
                    fields if fields.is_empty() => "Changed".into(),
                    fields => names(&fields),
                };
                [side(record, true, "Deleted".into()), side(theirs, false, changed)]
            }
        }
    }
}

fn differing(ours: &Version, theirs: &Version) -> Vec<Field> {
    let minute = |ms: Millis| ms.div_euclid(MINUTE);
    let time = minute(ours.start) != minute(theirs.start)
        || minute(ours.ms + MINUTE / 2) != minute(theirs.ms + MINUTE / 2);
    [
        (Field::Task, ours.task_id != theirs.task_id),
        (Field::Time, time),
        (Field::Note, ours.note.trim() != theirs.note.trim()),
        (Field::Billable, ours.billable != theirs.billable),
    ]
    .into_iter()
    .filter_map(|(field, differs)| differs.then_some(field))
    .collect()
}

/// `Time, description`.
fn names(fields: &[Field]) -> String {
    let names: Vec<&str> = fields
        .iter()
        .map(|f| match f {
            Field::Task => "task",
            Field::Time => "time",
            Field::Note => "description",
            Field::Billable => "billable",
        })
        .collect();
    let mut text = names.join(", ");
    if let Some(first) = text.get_mut(..1) {
        first.make_ascii_uppercase();
    }
    text
}

fn action_names(kind: &ConflictKind, web: &str) -> [String; 2] {
    let theirs = format!("Use {web}'s");
    match kind {
        ConflictKind::Fields(_) => ["Keep Quarter's".into(), theirs],
        ConflictKind::GoneThere => ["Log it again".into(), "Delete it".into()],
        ConflictKind::GoneHere => ["Delete it".into(), theirs],
    }
}

/// Closes the open conflict. Its entry may not be listed any more (see
/// [`selected_row`](super::selected_row)).
fn end(conflict: &mut Option<Open>, resolved: &mut Option<i64>) {
    if let Some(open) = conflict.take() {
        *resolved = Some(open.shown.session_id);
    }
}

/// What to say once resolved, from how the entry reads now.
fn after_resolving(
    kind: &ConflictKind,
    keep: Keep,
    read: quarter_storage::Result<Option<(SubmitStatus, Option<String>)>>,
    web: &str,
    to_check: i64,
) -> String {
    match read {
        Ok(entry) => {
            let (status, held) = entry.unzip();
            resolved_notice(kind, keep, status, held.flatten().as_deref(), web, to_check)
        }
        Err(e) => format!("Resolved, but the entry could not be read: {e}"),
    }
}

/// `Mon 28 Dec`.
fn day_label(day: Millis) -> String {
    let noon = day + 12 * HOUR;
    format::local_day_label(noon, utc_offset_secs(noon))
}

/// The day, or both of them, in order.
fn days_label(mut days: [Millis; 2]) -> String {
    days.sort();
    let [first, last] = days.map(day_label);
    if days[0] == days[1] { first } else { format!("{first} and {last}") }
}

/// The line above the two sides.
fn heading(kind: &ConflictKind, web: &str) -> String {
    match kind {
        ConflictKind::Fields(_) => format!("Different in Quarter and in {web}"),
        ConflictKind::GoneThere => format!("Deleted in {web}, changed in Quarter"),
        ConflictKind::GoneHere => format!("Deleted in Quarter, changed in {web}"),
    }
}

/// What choosing did. `status` and `held`: the entry's afterwards. `to_check`: deletions
/// of the same edit that now wait to be submitted again.
fn resolved_notice(
    kind: &ConflictKind,
    keep: Keep,
    status: Option<SubmitStatus>,
    held: Option<&str>,
    web: &str,
    to_check: i64,
) -> String {
    use SubmitStatus::*;
    let token = |rest: &str| crate::keymap::token("review.submit", ". ", rest);
    let lead = match (kind, keep) {
        (ConflictKind::Fields(_), Keep::Quarter) => "Kept Quarter's".into(),
        (ConflictKind::Fields(_), Keep::Provider) => format!("Using {web}'s"),
        (ConflictKind::GoneThere, Keep::Quarter) => match status {
            Some(Draft) => "Kept as a draft".into(),
            _ => format!("Logging it again in {web}"),
        },
        (ConflictKind::GoneThere, Keep::Provider) => "Deleted. ⌫ restores it".into(),
        (ConflictKind::GoneHere, Keep::Quarter) => match status {
            Some(Delete | Deleting) => match held {
                Some(reason) => format!("Marked to delete from {web}. {reason}"),
                None => format!("Deleting it from {web}"),
            },
            Some(DeleteFailed) => format!("Not deleted from {web}"),
            _ => "Marked for deletion".into(),
        },
        (ConflictKind::GoneHere, Keep::Provider) => format!("Kept {web}'s"),
    };
    // Not listed any more: there is nothing left to do with it.
    let lead = if status.is_none() { "Deleted".into() } else { lead };
    let next = match status {
        Some(Resync | Updating) => format!(". Sending it to {web}"),
        Some(Edited) => token(&format!(" submits it to {web}")),
        Some(Draft) => token(" logs it again"),
        Some(MarkedDelete) => token(&format!(" deletes it from {web}, ⌫ keeps it")),
        Some(DeleteFailed) => token(" tries again, ⌫ keeps it"),
        _ => String::new(),
    };
    let check = match to_check {
        ..=0 => String::new(),
        1 => " · 1 entry of the same edit to check: marked Will delete".into(),
        n => format!(" · {n} entries of the same edit to check: marked Will delete"),
    };
    format!("{lead}{next}{check}")
}

impl HistoryView {
    /// ↵ on a conflict.
    pub(super) fn open_conflict(&mut self, id: i64, window: &mut Window, cx: &mut Context<Self>) {
        // An idle chat stays, with what is typed in it; it can't send or apply
        // until the conflict is closed.
        if let Some(chat) = self.chat.as_ref().filter(|c| c.holds_the_day()) {
            // Where esc closes it.
            chat.input.focus_handle(cx).focus(window, cx);
            self.notice = Some("Close the AI chat first (esc)".into());
            cx.notify();
            return;
        }
        if !self.times_saved(cx) || !self.settle_editor(cx) {
            return;
        }
        match Open::load(&self.model.read(cx).store, id) {
            Ok(Some(open)) => {
                self.diff_view = None;
                self.conflict = Some(open);
                self.selected = Some(id);
                self.export_dates = None;
                self.confirm_delete = None;
                self.notice = None;
                self.focus.focus(window, cx);
            }
            Ok(None) => {
                self.resolved = Some(id);
                self.notice = Some(GONE.into());
            }
            Err(e) => self.notice = Some(read_error(e)),
        }
        cx.notify();
    }

    /// A sync may change or end the conflict that is open, and the day's other
    /// entries.
    pub(super) fn follow_conflict(&mut self, cx: &mut Context<Self>) {
        let Some(id) = self.conflict.as_ref().map(|c| c.shown.session_id) else { return };
        match Open::load(&self.model.read(cx).store, id) {
            Ok(Some(now)) => {
                if self.conflict.as_mut().is_some_and(|open| open.update(now)) {
                    self.notice = Some(CHANGED.into());
                }
            }
            Ok(None) => {
                end(&mut self.conflict, &mut self.resolved);
                self.notice = Some(GONE.into());
            }
            Err(e) => self.notice = Some(read_error(e)),
        }
        cx.notify();
    }

    pub(super) fn keep_quarter(&mut self, _: &KeepQuarter, _: &mut Window, cx: &mut Context<Self>) {
        self.resolve(Keep::Quarter, cx);
    }

    pub(super) fn use_provider(&mut self, _: &UseProvider, _: &mut Window, cx: &mut Context<Self>) {
        self.resolve(Keep::Provider, cx);
    }

    /// esc: nothing is decided.
    pub(super) fn conflict_cancel(
        &mut self,
        _: &ConflictCancel,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        end(&mut self.conflict, &mut self.resolved);
        self.notice = None;
        cx.notify();
    }

    fn resolve(&mut self, keep: Keep, cx: &mut Context<Self>) {
        let Some(open) = &mut self.conflict else { return };
        let Some(shown) = open.choose() else {
            self.notice = Some(CHANGED.into());
            cx.notify();
            return;
        };
        let before = self.model.read(cx).unsubmitted;
        self.notice = None;
        match self.model.update(cx, |m, cx| m.resolve_conflict(&shown, keep, cx)) {
            Err(e) => self.notice = Some(format!("Could not resolve it: {e}")),
            // Never decided on the user's behalf: show what is there now.
            Ok(false) => {
                self.follow_conflict(cx);
                self.notice.get_or_insert_with(|| "Could not resolve it. Try again".into());
            }
            Ok(true) => {
                end(&mut self.conflict, &mut self.resolved);
                let id = shown.session_id;
                let model = self.model.read(cx);
                let read = model
                    .store
                    .session(id)
                    .map(|s| s.map(|s| (s.status, held_reason(&model.store, &s))));
                let status = read.as_ref().ok().and_then(Option::as_ref).map(|(status, _)| *status);
                use SubmitStatus::{DeleteFailed, Edited, MarkedDelete, UpdateFailed};
                let own =
                    matches!(status, Some(Edited | MarkedDelete | UpdateFailed | DeleteFailed));
                let to_check = model.unsubmitted - before - i64::from(own);
                let web = model.web_name();
                self.show_resolved(id, cx);
                self.notice = Some(after_resolving(&shown.kind, keep, read, web, to_check));
            }
        }
        cx.notify();
    }

    /// Selects the entry just resolved, on whichever day or week it is now. If
    /// it is no longer listed, nothing is selected.
    fn show_resolved(&mut self, id: i64, cx: &mut Context<Self>) {
        self.resolved = Some(id);
        self.selected = Some(id);
        // Set aside so that going to the entry's day or week keeps what is in it.
        let chat = self.chat.take();
        self.go_to_resolved(id, cx);
        self.chat = chat;
        self.settle_chat_day(cx);
    }

    fn go_to_resolved(&mut self, id: i64, cx: &mut Context<Self>) {
        let model = self.model.read(cx);
        let Ok(Some(s)) = model.store.session(id) else { return };
        if self.in_timeline() {
            let day = day_start(s.submit_start);
            if day != self.timeline.day {
                self.go_to_day(day, cx);
            }
        } else {
            let monday = model.settings.week_starts_monday;
            if let Some(week) = other_week(s.span().start, model.history_week(), monday) {
                self.go_to_week(week, cx);
            }
        }
        self.selected = Some(id);
        if let Some(ix) = self.sessions(cx).iter().position(|s| s.id == id) {
            let item = self.item_index(ix, cx);
            self.scroll.scroll_to_item(item, gpui::ScrollStrategy::Center);
        }
    }

    /// The summary of what differs, pinned, over the two sides in place of the
    /// table or the timeline.
    pub(super) fn render_conflict(&self, window: &Window, cx: &App) -> Option<AnyElement> {
        let open = self.conflict.as_ref()?;
        let web = self.model.read(cx).web_name();
        let sides = open.sides();
        let days = [0, 1].map(|i| day_start(sides[i].version.start));
        // The day is said only where the two sides are on different ones.
        let name = |i: usize| {
            let side = if i == 0 { "Quarter" } else { web };
            if days[0] == days[1] {
                side.to_string()
            } else {
                format!("{side} · {}", day_label(days[i]))
            }
        };
        let content = if self.displayed_view(cx) == super::View::Timeline {
            // A block that shares its width has no room for what differs.
            let columns = [0, 1].map(|i| {
                let heading = format!("{} · {}", name(i), sides[i].label);
                self.conflict_column(open, i, heading, &sides[i])
            });
            self.render_columns(columns, &open.timeline, window, cx)
        } else {
            self.conflict_list(open, &sides, [name(0), name(1)], window, cx)
        };
        let mut title = heading(&open.shown.kind, web);
        if self.displayed_view(cx) == super::View::Table {
            title = format!("{title} · {}", days_label(days));
        }
        Some(
            div()
                .flex_1()
                .min_h_0()
                .overflow_hidden()
                .flex()
                .flex_col()
                .child(self.conflict_summary(open, title, web, window, cx))
                .child(content)
                .into_any_element(),
        )
    }

    /// Outside what scrolls, so that what is chosen is never off screen.
    fn conflict_summary(
        &self,
        open: &Open,
        title: String,
        web: &str,
        window: &Window,
        cx: &App,
    ) -> AnyElement {
        let theme = &self.theme;
        // Leaves some of the day in view in the smallest window.
        let height = (f32::from(window.viewport_size().height) * 0.3).clamp(56., 220.);
        // Room for the bar beside the values.
        let row = || div().flex().gap(px(GAP)).pr(px(12.));
        let field = || div().w(px(FIELD_WIDTH)).flex_none().text_color(theme.muted);
        let cell = || div().flex_1().min_w_0();
        let values = div()
            .id("conflict-values")
            .max_h(px(height))
            .overflow_y_scroll()
            .track_scroll(&open.summary)
            .flex()
            .flex_col()
            .gap_1()
            .children(open.summary(self.twelve_hour(cx)).into_iter().map(|(name, values)| {
                let spoken = format!("{name}: Quarter {}, {web} {}", values[0], values[1]);
                row()
                    .id(name)
                    .says(spoken)
                    .flex_none()
                    .child(field().child(name))
                    .children(values.map(|v| cell().child(v)))
            }));
        div()
            .flex_none()
            .px(px(PAD_X))
            .py(px(6.))
            .flex()
            .flex_col()
            .gap_1()
            .border_b_1()
            .border_color(theme.border)
            .text_size(px(12.))
            .child(div().id("conflict").says(title.clone()).text_color(theme.accent).child(title))
            .when_some(self.notice.as_ref(), |d, notice| {
                let notice = crate::keymap::resolve(notice, cx);
                d.child(
                    div()
                        .id("conflict-notice")
                        .announces(notice.clone())
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(notice),
                )
            })
            .child(
                row()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(field())
                    .child(cell().child("Quarter"))
                    .child(cell().child(web.to_string())),
            )
            // The bar shows whenever there is more, also where bars hide.
            .child(
                div().relative().child(values).child(
                    crate::scroll::bar(&open.summary, window, cx).mode(ScrollbarMode::Always),
                ),
            )
            .into_any_element()
    }

    fn conflict_column(&self, open: &Open, i: usize, name: String, side: &Side) -> Column {
        let day = day_start(side.version.start);
        let v = &side.version;
        let (task, project) = open.names[i].clone();
        let version = Block {
            span: Span::new(v.start, v.ms),
            name: task,
            project,
            billable_ms: v.ms,
            billable: v.billable,
            note: v.note.clone(),
            label: side.label.clone(),
            change: if side.deleted { RowChange::Removed } else { RowChange::New },
        };
        let others = open.others[i].iter().map(|s| Block {
            span: s.submitted(),
            name: s.task_name.clone(),
            project: s.project.clone(),
            billable_ms: s.billable_ms,
            billable: s.billable,
            note: s.note.clone(),
            label: String::new(),
            change: RowChange::Unchanged,
        });
        let blocks = others.chain([version]).collect();
        Column { name: name.into(), day: (day, next_day(day)), blocks }
    }

    fn conflict_list(
        &self,
        open: &Open,
        sides: &[Side; 2],
        names: [String; 2],
        window: &Window,
        cx: &App,
    ) -> AnyElement {
        let theme = &self.theme;
        let twelve_hour = self.twelve_hour(cx);
        let range_width = if twelve_hour { 136. } else { 96. };
        // As wide as the longest of the sides' names and what differs.
        let texts = names.iter().chain(sides.iter().map(|s| &s.label));
        let width = texts.map(|t| text_width(t, 11., window)).fold(0., f32::max) * 1.08 + 4.;
        let label = || div().w(px(width)).flex_none().text_size(px(11.));
        let two_days = day_start(sides[0].version.start) != day_start(sides[1].version.start);
        let date = |start: Millis| two_days.then(|| day_label(day_start(start)));

        let mut list = div()
            .id("preview")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&open.table)
            .flex()
            .flex_col()
            // Fades what isn't being chosen.
            .text_color(theme.muted);
        let (others, before) = open.table_rows();
        let other = |ix: usize, s: &SessionRecord| {
            let times = span_label(s.submitted(), twelve_hour);
            let date = date(s.submit_start);
            let spoken = spoken_list(&[
                "Unchanged",
                date.as_deref().unwrap_or(""),
                &times,
                &s.task_name,
                &s.project,
                &s.note,
            ]);
            let line = PreviewLine {
                change: RowChange::Unchanged,
                mark: "",
                mark_color: theme.muted,
                date,
                times,
                name: s.task_name.clone(),
                project: s.project.clone(),
                note: s.note.clone(),
                differences: Vec::new(),
                label: label(),
                spoken,
                ms: None,
                billable_ms: s.billable_ms,
                by_hand: false,
                billable: s.billable,
            };
            self.preview_row(ix, line, range_width)
        };
        for (ix, s) in others[..before].iter().enumerate() {
            list = list.child(other(ix, s));
        }
        for (i, (side, name)) in sides.iter().zip(&names).enumerate() {
            let v = &side.version;
            let (task, project) = open.names[i].clone();
            let date = date(v.start);
            let times = span_label(Span::new(v.start, v.ms), twelve_hour);
            let billable = if v.billable { "" } else { "non-billable" };
            let spoken = spoken_list(&[
                name,
                &side.label,
                &times,
                &task,
                &project,
                &v.note,
                &format::human(v.ms),
                billable,
            ]);
            let color = if side.deleted { theme.danger } else { theme.accent };
            let which = label()
                .flex()
                .flex_col()
                .child(div().font_weight(FontWeight::SEMIBOLD).child(name.clone()))
                .child(div().text_color(color).child(side.label.clone()));
            let change = if side.deleted { RowChange::Removed } else { RowChange::New };
            let line = PreviewLine {
                change,
                mark: "",
                mark_color: color,
                date,
                times,
                name: task,
                project,
                note: v.note.clone(),
                differences: Vec::new(),
                label: which,
                spoken,
                ms: None,
                billable_ms: v.ms,
                by_hand: false,
                billable: v.billable,
            };
            let row = self.preview_row(before + i, line, range_width);
            list = list.child(div().flex_none().text_color(theme.text).child(row));
        }
        for (ix, s) in others[before..].iter().enumerate() {
            list = list.child(other(before + 2 + ix, s));
        }
        crate::scroll::with_bar(list, &open.table, window, cx).into_any_element()
    }
}

fn read_error(e: quarter_storage::Error) -> String {
    format!("Could not read the conflict: {e}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use quarter_core::RemoteTime;
    use quarter_storage::RemoteRead;

    /// A Monday evening: the demo's day stops at the current time, so which
    /// entries are in conflict would depend on when the tests run.
    fn now() -> Millis {
        day_start(1_796_040_000_000) + 20 * HOUR
    }

    fn open() -> (Store, [i64; 3]) {
        let mut store = Store::open_in_memory().unwrap();
        crate::demo::try_seed(&mut store, now()).unwrap();
        let ids = crate::demo::seed_conflicts(&mut store, now()).unwrap();
        (store, ids)
    }

    fn shown(store: &Store, id: i64) -> [Side; 2] {
        load(store, id).sides()
    }

    /// Reads the fields conflict's entry again: `None`, deleted there.
    fn read_again(store: &mut Store, id: i64, note: Option<&str>) {
        let record = store.session(id).unwrap().unwrap();
        let entry = note.map(|note| RemoteTime {
            id: format!("demo-{id}"),
            task_id: store.task_remote_id(record.task_id).unwrap().unwrap(),
            task_name: record.task_name.clone(),
            project_id: String::new(),
            project_name: record.project.clone(),
            client: record.client.clone(),
            started_at: Some(record.submit_start + HOUR),
            minutes: record.billable_ms / MINUTE,
            description: note.into(),
            billable: record.billable,
        });
        store
            .apply_remote_times(&RemoteRead {
                provider: "mock",
                account: "demo",
                entries: entry.as_slice(),
                gone: &if note.is_none() { vec![format!("demo-{id}")] } else { Vec::new() },
                import: false,
                now: now(),
            })
            .unwrap();
    }

    fn load(store: &Store, id: i64) -> Open {
        Open::load(store, id).unwrap().unwrap()
    }

    #[test]
    fn a_change_is_acknowledged_before_the_next_choice() {
        let (mut store, [fields, ..]) = open();
        let mut view = load(&store, fields);
        assert!(view.choose().is_some());
        // Read again as it was.
        assert!(!view.update(load(&store, fields)));
        assert!(view.choose().is_some());

        read_again(&mut store, fields, Some("Another description"));
        assert!(view.update(load(&store, fields)));
        assert!(view.choose().is_none());
        let chosen = view.choose().unwrap();
        assert_eq!(chosen, store.conflict(fields).unwrap().unwrap());

        // Another change before that, or after it, asks again.
        read_again(&mut store, fields, Some("A third"));
        assert!(view.update(load(&store, fields)));
        read_again(&mut store, fields, Some("A fourth"));
        assert!(view.update(load(&store, fields)));
        assert!(view.choose().is_none());
        assert!(view.choose().is_some());
    }

    #[test]
    fn a_change_of_kind_is_acknowledged_too() {
        let (mut store, [fields, ..]) = open();
        let mut view = load(&store, fields);
        // "Use the provider's" now deletes.
        read_again(&mut store, fields, None);
        assert!(view.update(load(&store, fields)));
        assert_eq!(view.action_names("Acme"), ["Log it again", "Delete it"]);
        assert!(view.choose().is_none());
        assert_eq!(view.choose().unwrap().kind, ConflictKind::GoneThere);
    }

    #[test]
    fn the_summary_has_both_values_of_what_differs() {
        let (store, [fields, gone_there, gone_here]) = open();
        let rows = |id| load(&store, id).summary(false);
        let names = |id| rows(id).into_iter().map(|r| r.0).collect::<Vec<_>>();
        assert_eq!(names(fields), ["Time", "Description"]);
        let [time, note] = &rows(fields)[..] else { panic!() };
        assert_eq!(note.1, ["Header rework", "Header and footer, as agreed"]);
        assert_ne!(time.1[0], time.1[1]);
        assert!(time.1.iter().all(|t| t.ends_with("1h 15m")), "{time:?}");

        // Deleted: everything there was, against "Deleted".
        assert_eq!(names(gone_there), ["Task", "Time", "Description", "Billable"]);
        assert!(rows(gone_there).iter().all(|r| r.1[1] == "Deleted" && r.1[0] != "Deleted"));
        assert!(rows(gone_here).iter().all(|r| r.1[0] == "Deleted" && r.1[1] != "Deleted"));
        let record = store.session(gone_there).unwrap().unwrap();
        let task = format!("{} · {}", record.task_name, record.project);
        assert_eq!(rows(gone_there)[0].1[0], task);
        let billable = if record.billable { "Billable" } else { "Non-billable" };
        assert_eq!(rows(gone_there)[3].1[0], billable);
    }

    #[test]
    fn a_task_the_catalog_does_not_have_is_still_named() {
        // Deleted here, so there the task can differ from the entry's.
        let (mut store, [_, _, gone_here]) = open();
        let record = store.session(gone_here).unwrap().unwrap();
        let catalog = store.load_catalog("mock").unwrap();
        let other = catalog.tasks.iter().find(|t| t.id != record.task_id).unwrap();
        let (other_id, name) = (other.id, other.name.clone());
        let remote = store.task_remote_id(other_id).unwrap().unwrap();
        let entry = RemoteTime {
            id: format!("demo-{gone_here}"),
            task_id: remote,
            task_name: name.clone(),
            project_id: String::new(),
            project_name: other.project.clone(),
            client: other.client.clone(),
            started_at: Some(record.submit_start + HOUR),
            minutes: record.billable_ms / MINUTE,
            description: record.note.clone(),
            billable: record.billable,
        };
        store.deactivate_task(other_id).unwrap();
        store
            .apply_remote_times(&RemoteRead {
                provider: "mock",
                account: "demo",
                entries: &[entry],
                gone: &[],
                import: false,
                now: now(),
            })
            .unwrap();
        let record = store.session(gone_here).unwrap().unwrap();
        assert_ne!(record.task_id, other_id);
        let view = load(&store, gone_here);
        assert_eq!(view.names[1].0, name);
    }

    #[test]
    fn a_conflict_that_ends_by_itself_leaves_nothing_else_selected() {
        let (store, [fields, gone_there, _]) = open();
        let mut view = Some(load(&store, fields));
        let mut resolved = None;
        end(&mut view, &mut resolved);
        assert!(view.is_none());
        // Its entry is superseded, or in another week now: not the first row.
        let others = [store.session(gone_there).unwrap().unwrap()];
        assert_eq!(super::super::selected_row(&others, Some(fields), resolved), None);
        // With none open, what was resolved before stands.
        end(&mut view, &mut resolved);
        assert_eq!(resolved, Some(fields));
    }

    #[test]
    fn a_read_that_fails_after_resolving_is_not_told_as_deleted() {
        let (store, [fields, ..]) = open();
        let kind = store.conflict(fields).unwrap().unwrap().kind;
        let failed = Err(quarter_storage::Error::InvalidQuery);
        let say = after_resolving(&kind, Keep::Quarter, failed, "Acme", 0);
        assert!(say.starts_with("Resolved, but the entry could not be read: "), "{say}");
        let gone = after_resolving(&kind, Keep::Quarter, Ok(None), "Acme", 0);
        assert_eq!(gone, "Deleted");
    }

    #[test]
    fn a_deletion_that_is_held_is_not_told_as_going() {
        let kind = ConflictKind::GoneHere;
        let say = |status, held| resolved_notice(&kind, Keep::Quarter, status, held, "Acme", 0);
        let status = Some(SubmitStatus::Delete);
        assert_eq!(say(status, None), "Deleting it from Acme");
        assert_eq!(
            say(status, Some("Deleted once X is sent")),
            "Marked to delete from Acme. Deleted once X is sent"
        );
    }

    #[test]
    fn the_days_shown_are_named() {
        let monday = day_start(1_796_040_000_000);
        let tuesday = next_day(monday);
        assert!(!days_label([monday, monday]).contains(" and "));
        assert_eq!(
            days_label([tuesday, monday]),
            format!("{} and {}", day_label(monday), day_label(tuesday))
        );
    }

    #[test]
    fn each_side_says_what_differs() {
        let (store, [fields, gone_there, gone_here]) = open();
        let labels = |id| shown(&store, id).map(|s| s.label);
        assert_eq!(labels(fields), ["Time, description", "Time, description"]);
        assert_eq!(labels(gone_there), ["Changed", "Deleted"]);
        assert_eq!(labels(gone_here), ["Deleted", "Time, description"]);
    }

    #[test]
    fn a_deleted_side_shows_what_is_deleted() {
        let (store, [_, gone_there, gone_here]) = open();
        let [quarter, provider] = shown(&store, gone_there);
        assert_eq!((quarter.deleted, provider.deleted), (false, true));
        assert_eq!(provider.version, quarter.version);
        let [quarter, provider] = shown(&store, gone_here);
        assert_eq!((quarter.deleted, provider.deleted), (true, false));
        let record = store.session(gone_here).unwrap().unwrap();
        assert_eq!(quarter.version.start, record.submit_start);
        assert_eq!(quarter.version.note, record.note);
        assert_eq!(provider.version.ms, record.billable_ms + 15 * MINUTE);
    }

    #[test]
    fn beside_the_two_sides_are_the_other_live_entries() {
        let (store, [fields, ..]) = open();
        let open = load(&store, fields);
        assert!(open.others.iter().all(|day| day.iter().all(|s| s.id != fields)));
        assert!(open.others.iter().all(|day| day.iter().all(|s| !s.status.gone())));
    }

    #[test]
    fn what_is_not_in_conflict_is_not_previewed() {
        let (store, _) = open();
        let other = store.recent_sessions(1000).unwrap();
        let other = other.iter().find(|s| s.status != SubmitStatus::Conflict).unwrap();
        assert!(Open::load(&store, other.id).unwrap().is_none());
    }

    #[test]
    fn actions_are_named_by_what_they_do() {
        let fields = ConflictKind::Fields(vec![Field::Note]);
        assert_eq!(action_names(&fields, "Acme"), ["Keep Quarter's", "Use Acme's"]);
        assert_eq!(action_names(&ConflictKind::GoneThere, "Acme"), ["Log it again", "Delete it"]);
        assert_eq!(action_names(&ConflictKind::GoneHere, "Acme"), ["Delete it", "Use Acme's"]);
    }

    #[test]
    fn the_heading_says_what_happened() {
        let fields = ConflictKind::Fields(vec![Field::Task, Field::Billable]);
        assert_eq!(heading(&fields, "Acme"), "Different in Quarter and in Acme");
        assert_eq!(
            heading(&ConflictKind::GoneThere, "Acme"),
            "Deleted in Acme, changed in Quarter"
        );
        assert_eq!(heading(&ConflictKind::GoneHere, "Acme"), "Deleted in Quarter, changed in Acme");
    }

    #[test]
    fn a_choice_is_told_with_what_happens_next() {
        use SubmitStatus::*;
        let fields = ConflictKind::Fields(vec![Field::Note]);
        let say = |kind: &ConflictKind, keep, status| {
            // Without the keys, which are filled in when shown.
            crate::keymap::resolve_with(
                &resolved_notice(kind, keep, status, None, "Acme", 0),
                |_| "S".into(),
            )
        };
        assert_eq!(say(&fields, Keep::Quarter, Some(Resync)), "Kept Quarter's. Sending it to Acme");
        assert_eq!(
            say(&fields, Keep::Quarter, Some(Edited)),
            "Kept Quarter's. S submits it to Acme"
        );
        assert_eq!(say(&fields, Keep::Provider, Some(Sent)), "Using Acme's");
        let gone = ConflictKind::GoneThere;
        assert_eq!(say(&gone, Keep::Quarter, Some(Queued)), "Logging it again in Acme");
        assert_eq!(say(&gone, Keep::Quarter, Some(Draft)), "Kept as a draft. S logs it again");
        assert_eq!(say(&gone, Keep::Provider, Some(Discarded)), "Deleted. ⌫ restores it");
        let here = ConflictKind::GoneHere;
        assert_eq!(say(&here, Keep::Quarter, Some(Delete)), "Deleting it from Acme");
        assert_eq!(
            say(&here, Keep::Quarter, Some(MarkedDelete)),
            "Marked for deletion. S deletes it from Acme, ⌫ keeps it"
        );
        assert_eq!(say(&here, Keep::Provider, Some(Sent)), "Kept Acme's");
    }

    #[test]
    fn a_notice_says_only_what_can_still_be_done() {
        let say = |kind: &ConflictKind, keep, status| {
            crate::keymap::resolve_with(
                &resolved_notice(kind, keep, status, None, "Acme", 0),
                |_| "S".into(),
            )
        };
        // An entry that is no longer listed has nothing to restore it from.
        for kind in [ConflictKind::GoneThere, ConflictKind::GoneHere] {
            assert_eq!(say(&kind, Keep::Provider, None), "Deleted");
            assert_eq!(say(&kind, Keep::Quarter, None), "Deleted");
        }
        assert_eq!(
            say(&ConflictKind::GoneHere, Keep::Quarter, Some(SubmitStatus::DeleteFailed)),
            "Not deleted from Acme. S tries again, ⌫ keeps it"
        );
    }

    #[test]
    fn deletions_turned_back_are_pointed_out() {
        let kind = ConflictKind::GoneThere;
        let notice =
            resolved_notice(&kind, Keep::Provider, Some(SubmitStatus::Discarded), None, "Acme", 1);
        assert!(notice.ends_with(" · 1 entry of the same edit to check: marked Will delete"));
        let notice = resolved_notice(&kind, Keep::Provider, None, None, "Acme", 2);
        assert!(notice.ends_with(" · 2 entries of the same edit to check: marked Will delete"));
    }
}
