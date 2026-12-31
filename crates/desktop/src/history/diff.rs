//! Two versions of a day side by side, read-only: an AI edit or a merge before
//! it is applied (how it is, how it will be), and a conflict (what Quarter and
//! the provider have).

use gpui::{
    Action, AnyElement, App, Focusable as _, FontWeight, Hsla, ScrollHandle, SharedString, Window,
    div, prelude::*, px,
};
use quarter_core::span::lanes;
use quarter_core::timeedit::{NewEntry, Plan, PreviewRow, RowChange};
use quarter_core::{HOUR, MINUTE, Millis, Span, TaskId, TimerState, format};
use quarter_platform::utc_offset_secs;

use super::timeline::{
    GUTTER, MIN_HEIGHT, Place, THREE_LINES, TWO_LINES, height, hour_lines, span_label, time_at,
};
use super::{GAP, HistoryView, NextChange, PAD_X, PrevChange, key_button, next_day, spoken_list};
use crate::a11y::Spoken as _;
use crate::review_ai::day_start;
use crate::theme::Ellipsize as _;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Side {
    Before,
    After,
}

impl Side {
    fn name(self) -> &'static str {
        match self {
            Side::Before => "Before",
            Side::After => "After",
        }
    }

    fn rows(self, plan: &Plan) -> Vec<&PreviewRow> {
        let other = match self {
            Side::Before => RowChange::New,
            Side::After => RowChange::Removed,
        };
        plan.preview.iter().filter(|r| r.change != other).collect()
    }
}

/// One side: its heading and the blocks of its day.
pub(super) struct Column {
    pub name: SharedString,
    /// Midnight and the next one.
    pub day: (Millis, Millis),
    pub blocks: Vec<Block>,
}

/// An entry as a column shows it.
pub(super) struct Block {
    pub span: Span,
    /// The task's.
    pub name: String,
    pub project: String,
    pub billable_ms: Millis,
    pub billable: bool,
    pub note: String,
    /// What happens to it, or what differs.
    pub label: String,
    /// How it stands out; an unchanged one is dimmed.
    pub change: RowChange,
}

/// Where to open `day`: an hour above its first change, or its first entry if
/// nothing changes there.
pub(super) fn first_change(plan: &Plan, day: Millis) -> f32 {
    let next = next_day(day);
    let rows = || plan.preview.iter().filter(move |r| (day..next).contains(&r.started_at));
    let changed = rows().filter(|r| r.change != RowChange::Unchanged);
    let first = changed.map(|r| r.started_at).min();
    let first = first.or_else(|| rows().map(|r| r.started_at).min()).unwrap_or(day);
    height((first - day - HOUR).max(0))
}

/// The days a week's preview shows, oldest first: those that change, or while
/// nothing does yet, all with entries.
pub(super) fn days_of(plan: &Plan) -> Vec<Millis> {
    let days = |all: bool| {
        let rows = plan.preview.iter().filter(move |r| all || r.change != RowChange::Unchanged);
        let mut days: Vec<Millis> = rows.map(|r| day_start(r.started_at)).collect();
        days.sort_unstable();
        days.dedup();
        days
    };
    let changed = days(false);
    if changed.is_empty() { days(true) } else { changed }
}

/// What a week's preview says of a day.
pub(super) fn changes_on(plan: &Plan, day: Millis) -> String {
    let (mut changed, mut replaced, mut removed, mut new) = (0, 0, 0, 0);
    // Something of it stays on the day; else it is gone from there.
    let stays = |r: &PreviewRow| pieces(plan, r).any(|e| day_start(e.started_at) == day);
    for line in changes(plan) {
        let row = match line {
            Line::Row(ix) | Line::Changed { new: ix, .. } => &plan.preview[ix],
            Line::Day(_) | Line::Unchanged(_) => continue,
        };
        if day_start(row.started_at) != day {
            continue;
        }
        match row.change {
            _ if matches!(line, Line::Changed { .. }) => changed += 1,
            RowChange::Removed if stays(row) => replaced += 1,
            RowChange::Removed => removed += 1,
            _ => new += 1,
        }
    }
    let counts = [(changed, "changed"), (replaced, "replaced"), (removed, "removed"), (new, "new")];
    let said: Vec<String> =
        counts.iter().filter(|(n, _)| *n > 0).map(|(n, what)| format!("{n} {what}")).collect();
    if said.is_empty() { "No changes".into() } else { said.join(", ") }
}

/// The new entries that have something of the one in `row`.
fn pieces<'a>(plan: &'a Plan, row: &PreviewRow) -> impl Iterator<Item = &'a NewEntry> {
    let id = row.id;
    plan.created.iter().filter(move |e| id.is_some_and(|id| e.sources.contains(&id)))
}

/// Whether `row` is the new entry `e`.
fn shows(row: &PreviewRow, e: &NewEntry) -> bool {
    row.change == RowChange::New
        && e.task_id == row.task_id
        && (e.started_at, e.ended_at) == (row.started_at, row.ended_at)
        && e.note == row.note
        && e.billable_ms == row.billable_ms
}

/// A line of a preview's list.
#[derive(Debug, PartialEq)]
pub(super) enum Line {
    /// The header of a week's day.
    Day(Millis),
    /// Index into the plan's preview.
    Row(usize),
    /// An entry changed in place: indexes of its old and new rows.
    Changed { old: usize, new: usize },
    /// How many entries of the day stay as they are.
    Unchanged(usize),
}

/// What a plan changes, by start time: [`Line::Row`]s and [`Line::Changed`].
/// Changed in place is what becomes one entry, of nothing else, on the same
/// day.
pub(super) fn changes(plan: &Plan) -> Vec<Line> {
    let becomes = |old: &PreviewRow| {
        let mut pieces = pieces(plan, old);
        let (piece, None) = (pieces.next()?, pieces.next()) else { return None };
        let same_day = day_start(piece.started_at) == day_start(old.started_at);
        if piece.sources.len() != 1 || !same_day {
            return None;
        }
        plan.preview.iter().position(|r| shows(r, piece))
    };
    let removed = plan.preview.iter().enumerate().filter(|(_, r)| r.change == RowChange::Removed);
    let pairs: Vec<(usize, usize)> =
        removed.filter_map(|(old, r)| Some((old, becomes(r)?))).collect();
    let rows = plan.preview.iter().enumerate();
    rows.filter(|(_, r)| r.change != RowChange::Unchanged)
        .filter(|(ix, _)| pairs.iter().all(|(old, _)| old != ix))
        .map(|(ix, _)| match pairs.iter().find(|(_, new)| *new == ix) {
            Some(&(old, new)) => Line::Changed { old, new },
            None => Line::Row(ix),
        })
        .collect()
}

/// How [`differences`] says things.
pub(super) struct Words<'a> {
    pub task: &'a dyn Fn(TaskId) -> String,
    pub times: &'a dyn Fn(Millis, Millis) -> String,
    pub billable: &'a dyn Fn(&PreviewRow) -> String,
}

/// What differs between an entry's old and new row, as (what, old, new), such
/// as ("Task", "Website updates", "Support").
pub(super) fn differences(
    old: &PreviewRow,
    new: &PreviewRow,
    words: &Words,
) -> Vec<(&'static str, String, String)> {
    let times = |r: &PreviewRow| (words.times)(r.started_at, r.ended_at);
    let note = |r: &PreviewRow| match r.note.split_whitespace().collect::<Vec<_>>().join(" ") {
        none if none.is_empty() => "none".to_string(),
        note => note,
    };
    let mut found = Vec::new();
    // Recordings end on a second, which is not shown.
    if times(old) != times(new) {
        found.push(("Time", times(old), times(new)));
    }
    if old.task_id != new.task_id {
        found.push(("Task", (words.task)(old.task_id), (words.task)(new.task_id)));
    }
    if note(old) != note(new) {
        found.push(("Description", note(old), note(new)));
    }
    // Another length has another billable time anyway.
    let length = |r: &PreviewRow| r.ended_at - r.started_at;
    let billable = |r: &PreviewRow| (words.billable)(r);
    if (length(new) - length(old)).abs() < MINUTE && billable(old) != billable(new) {
        found.push(("Billable", billable(old), billable(new)));
    }
    found
}

/// What `with` changes on top of `without`, if that is one entry: its time and
/// name, and old → new, or that it goes.
pub(super) fn one_change(without: &Plan, with: &Plan, words: &Words) -> Option<String> {
    fn rows(plan: &Plan) -> impl Iterator<Item = &PreviewRow> {
        plan.preview.iter().filter(|r| r.change != RowChange::Removed)
    }
    let same = |a: &PreviewRow, b: &PreviewRow| {
        (a.started_at, a.ended_at) == (b.started_at, b.ended_at)
            && differences(a, b, words).is_empty()
    };
    let only = |of, not| -> Vec<&PreviewRow> {
        rows(of).filter(|r| !rows(not).any(|o| same(r, o))).collect()
    };
    let (went, came) = (only(without, with), only(with, without));
    let entry = |r: &PreviewRow| {
        let (times, task) = ((words.times)(r.started_at, r.ended_at), (words.task)(r.task_id));
        format!("{times} {task}")
    };
    match (&went[..], &came[..]) {
        ([old], []) => Some(format!(
            "{}: remove, {}",
            entry(old),
            format::human(old.ended_at - old.started_at)
        )),
        ([old], [new])
            if sources(old, without).iter().any(|id| sources(new, with).contains(id)) =>
        {
            let found = differences(old, new, words);
            // What differs is said once.
            let differs = |what| found.iter().any(|(w, ..)| *w == what);
            let times = (words.times)(old.started_at, old.ended_at);
            let name = match (differs("Time"), differs("Task")) {
                (true, true) => "Entry".to_string(),
                (true, false) => (words.task)(old.task_id),
                (false, true) => times,
                (false, false) => entry(old),
            };
            let said = found.iter().map(|(what, a, b)| match *what {
                "Billable" => format!("billable {a} → {b}"),
                _ => format!("{a} → {b}"),
            });
            let said = said.collect::<Vec<_>>().join("; ");
            (!said.is_empty()).then(|| format!("{name}: {said}"))
        }
        _ => None,
    }
}

/// The entries that what `row` shows comes from.
fn sources(row: &PreviewRow, plan: &Plan) -> Vec<i64> {
    match row.id {
        Some(id) => vec![id],
        None => plan.created.iter().find(|e| shows(row, e)).map_or(vec![], |e| e.sources.clone()),
    }
}

/// The rows of a preview's list. A week's: only what changes, under the days it
/// is on, oldest first, and how much stays.
pub(super) fn lines(plan: &Plan, week: bool) -> Vec<Line> {
    if !week {
        return (0..plan.preview.len()).map(Line::Row).collect();
    }
    let on = |ix: usize| day_start(plan.preview[ix].started_at);
    let mut lines = Vec::new();
    for day in days_of(plan) {
        lines.push(Line::Day(day));
        lines.extend(changes(plan).into_iter().filter(|line| match line {
            Line::Row(ix) | Line::Changed { new: ix, .. } => on(*ix) == day,
            Line::Day(_) | Line::Unchanged(_) => false,
        }));
        let same = plan.preview.iter().enumerate();
        let same = same.filter(|(ix, r)| r.change == RowChange::Unchanged && on(*ix) == day);
        match same.count() {
            0 => {}
            n => lines.push(Line::Unchanged(n)),
        }
    }
    lines
}

/// The line of a ticked `row` (else of the first row starting when it does or
/// later, else of the last one), and of the struck-out row it replaces if that
/// is near enough to be seen with it, else that line again.
pub(super) fn ticked_lines(
    lines: &[Line],
    plan: &Plan,
    row: &PreviewRow,
) -> Option<(usize, usize)> {
    // How it will be first: a changed entry's line stands where that starts.
    let at = |line: &Line| match *line {
        Line::Row(ix) => vec![&plan.preview[ix]],
        Line::Changed { old, new } => vec![&plan.preview[new], &plan.preview[old]],
        Line::Day(_) | Line::Unchanged(_) => vec![],
    };
    let line = lines
        .iter()
        .position(|l| at(l).contains(&row))
        .or_else(|| {
            let later = |r: &&PreviewRow| r.started_at >= row.started_at;
            lines.iter().position(|l| at(l).first().is_some_and(later))
        })
        .or_else(|| lines.iter().rposition(|l| !at(l).is_empty()))?;
    let replaces = |old: &PreviewRow| {
        let mut pieces = plan.created.iter().filter(|e| e.started_at == row.started_at);
        old.change == RowChange::Removed
            && row.change == RowChange::New
            && pieces.any(|e| old.id.is_some_and(|id| e.sources.contains(&id)))
    };
    let near = line.saturating_sub(2)..(line + 3).min(lines.len());
    let with = near.into_iter().find(|&l| at(&lines[l]).into_iter().any(replaces));
    Some((line, with.unwrap_or(line)))
}

/// The day of `days` before or after `shown`, which need not be one of them.
pub(super) fn next_of(days: &[Millis], shown: Millis, later: bool) -> Option<Millis> {
    let mut days = days.iter().copied();
    if later { days.find(|&d| d > shown) } else { days.rfind(|&d| d < shown) }
}

/// The change a tick made, or took back, between `before` and `after`: one on
/// the day `shown` if there is one, and how things will be before how they
/// were.
pub(super) fn ticked_row<'a>(
    before: &'a Plan,
    after: &'a Plan,
    shown: Millis,
) -> Option<&'a PreviewRow> {
    let only = |of: &'a Plan, not: &'a Plan| {
        let rows = of.preview.iter().filter(|r| r.change != RowChange::Unchanged);
        rows.filter(|r| !not.preview.contains(r))
    };
    let came = only(after, before).map(|r| (false, r));
    let went = only(before, after).map(|r| (true, r));
    came.chain(went)
        .min_by_key(|(gone, r)| {
            (day_start(r.started_at) != shown, *gone, r.change != RowChange::New, r.started_at)
        })
        .map(|(_, r)| r)
}

/// What happens to an entry, in a word or two; nothing for an unchanged one.
fn label(row: &PreviewRow, plan: &Plan) -> String {
    match row.change {
        RowChange::Unchanged => String::new(),
        RowChange::Removed => {
            let pieces = || pieces(plan, row);
            let was = day_start(row.started_at);
            let Some(first) = pieces().next() else { return "Removed".into() };
            // A move to another day is on screen only as the two halves of it.
            if pieces().all(|e| day_start(e.started_at) != was) {
                let noon = day_start(first.started_at) + 12 * HOUR;
                let day = format::local_day_label(noon, utc_offset_secs(noon));
                let weekday = day.split(' ').next().unwrap_or_default();
                return format!("Moved to {weekday}");
            }
            "Replaced".into()
        }
        RowChange::New => plan
            .created
            .iter()
            .find(|e| shows(row, e))
            .map_or_else(|| "New".into(), |e| origin(e, plan)),
    }
}

/// How a new entry differs from what it comes from.
fn origin(new: &NewEntry, plan: &Plan) -> String {
    let source = match new.sources[..] {
        [] => return "Added".into(),
        [id] => id,
        _ => return "Merged".into(),
    };
    if plan.created.iter().filter(|e| e.sources.contains(&source)).count() > 1 {
        return "Split".into();
    }
    let old = plan.preview.iter().find(|r| r.change == RowChange::Removed && r.id == Some(source));
    let Some(old) = old else { return "New".into() };
    let (was, is) = (old.ended_at - old.started_at, new.ended_at - new.started_at);
    let mut changed = Vec::new();
    // Recordings end on a second, which is not shown.
    let resized = (is - was).abs() >= MINUTE;
    if resized && is < was {
        changed.push("shorter");
    } else if resized {
        changed.push("longer");
    } else if new.started_at != old.started_at {
        changed.push("moved");
    }
    if new.task_id != old.task_id {
        changed.push("task");
    }
    if new.note != old.note {
        changed.push("description");
    }
    // Another length has another billable time anyway.
    if !resized && new.billable_ms != old.billable_ms {
        changed.push("billable time");
    }
    let text = changed.join(", ");
    let mut chars = text.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => "Replaced".into(),
    }
}

impl HistoryView {
    pub(super) fn render_diff(
        &self,
        plan: &Plan,
        day: Millis,
        only_that_day: bool,
        scroll: &ScrollHandle,
        window: &Window,
        cx: &App,
    ) -> AnyElement {
        let model = self.model.read(cx);
        // With what runs on past midnight into it, as the timeline shows it.
        let next = next_day(day);
        let on = |r: &&PreviewRow| !only_that_day || (r.started_at < next && r.ended_at > day);
        let columns = [Side::Before, Side::After].map(|side| Column {
            name: side.name().into(),
            day: (day, next_day(day)),
            blocks: side
                .rows(plan)
                .into_iter()
                .filter(on)
                .map(|r| {
                    let span = Span::new(r.started_at, r.ended_at - r.started_at);
                    let (name, project) = model.task_label(r.task_id);
                    Block {
                        span,
                        name,
                        project,
                        billable_ms: r
                            .billable_ms
                            .unwrap_or_else(|| model.settings.rounding.apply(span.ms)),
                        billable: true,
                        note: r.note.clone(),
                        label: label(r, plan),
                        change: r.change,
                    }
                })
                .collect(),
        });
        self.render_columns(columns, scroll, window, cx)
    }

    /// Which day of a week's preview is on screen, and the way to the others.
    pub(super) fn render_steps(&self, plan: &Plan, day: Millis, cx: &App) -> AnyElement {
        let theme = &self.theme;
        let Some(input) = self.chat.as_ref().map(|c| c.input.focus_handle(cx)) else {
            return div().into_any_element();
        };
        let days = days_of(plan);
        let changes = plan.preview.iter().any(|r| r.change != RowChange::Unchanged);
        let of = match (days.len(), changes) {
            (1, true) => "1 day changes".to_string(),
            (n, true) => format!("{n} days change"),
            (_, false) => "No changes yet".to_string(),
        };
        let of = match days.iter().position(|&d| d == day) {
            Some(ix) if changes && days.len() > 1 => format!("{} of {of}", ix + 1),
            _ => of,
        };
        let noon = day + 12 * HOUR;
        let label = format::local_day_label(noon, utc_offset_secs(noon));
        let text = format!("{label} · {of}");
        let button = |id: &str, name, later, action: Box<dyn Action>| {
            let key = crate::keymap::label(id, cx);
            key_button(&key, name, action, &input, theme)
                .when(next_of(&days, day, later).is_none(), |d| d.opacity(0.4))
        };
        div()
            .flex_none()
            .px(px(PAD_X))
            .py_1()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(GAP))
            .text_size(px(12.))
            .border_b_1()
            .border_color(theme.border)
            .child(div().id("changed-day").announces(text.clone()).min_w_0().child(text))
            .child(
                div()
                    .flex_none()
                    .flex()
                    .gap_2()
                    .child(button("review.prev_change", "Earlier", false, Box::new(PrevChange)))
                    .child(button("review.next_change", "Later", true, Box::new(NextChange))),
            )
            .into_any_element()
    }

    /// Two columns on one axis of hours, each of its own day.
    pub(super) fn render_columns(
        &self,
        sides: [Column; 2],
        scroll: &ScrollHandle,
        window: &Window,
        cx: &App,
    ) -> AnyElement {
        let theme = &self.theme;
        let columns = || {
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .left(px(GUTTER))
                .right(px(PAD_X))
                .flex()
                .gap(px(GAP))
        };
        let headings = div()
            .flex_none()
            .relative()
            .h(px(28.))
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.surface)
            .child(columns().children(sides.iter().map(|side| {
                div()
                    .id(side.name.clone())
                    .says(side.name.to_string())
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .text_size(px(11.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(theme.muted)
                    .child(side.name.clone())
            })));
        // The hours are those of the first side's day.
        let (day, next) = sides[0].day;
        let days =
            div().id("diff").flex_1().min_h_0().overflow_y_scroll().track_scroll(scroll).child(
                div()
                    .relative()
                    .w_full()
                    .h(px(height(next - day)))
                    .children(hour_lines((day, next), self.twelve_hour(cx), theme))
                    .child(columns().children(sides.iter().map(|side| {
                        div()
                            .relative()
                            .flex_1()
                            .min_w_0()
                            .h_full()
                            .children(self.diff_blocks(side, scroll, cx))
                    }))),
            );
        div()
            .flex_1()
            .min_h_0()
            .flex()
            .flex_col()
            .child(headings)
            .child(crate::scroll::with_bar(days, scroll, window, cx))
            .into_any_element()
    }

    fn diff_blocks(&self, side: &Column, scroll: &ScrollHandle, cx: &App) -> Vec<AnyElement> {
        let theme = &self.theme;
        let (day, next) = side.day;
        let running = self.running_span(cx).filter(|r| r.overlaps(Span::new(day, next - day)));
        let spans: Vec<Span> = side.blocks.iter().map(|b| b.span).chain(running).collect();
        let drawn: Vec<Span> = spans
            .iter()
            .map(|s| {
                let start = s.start.max(day);
                Span::new(start, (s.end() - start).max(time_at(MIN_HEIGHT)))
            })
            .collect();
        let lanes = lanes(&drawn);
        let place =
            |ix: usize| Place::new(spans[ix], (day, next), lanes[ix].column, lanes[ix].columns);
        let mut blocks: Vec<AnyElement> = side
            .blocks
            .iter()
            .enumerate()
            .map(|(ix, block)| self.diff_block(&side.name, ix, block, place(ix), scroll, cx))
            .collect();
        if running.is_some() {
            let model = self.model.read(cx);
            let name = match model.state() {
                TimerState::Running(a) => model.task_label(a.task_id).0,
                _ => String::new(),
            };
            let text = format!("{name} · running");
            blocks.push(
                place(side.blocks.len())
                    .block()
                    .id(SharedString::from(format!("{}-running", side.name)))
                    .says(format!("{}: {text}", side.name))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.bg.blend(theme.tracking_bg))
                    .text_color(theme.muted)
                    .child(div().ellipsize().line_height(px(15.)).child(text))
                    .into_any_element(),
            );
        }
        blocks
    }

    fn diff_block(
        &self,
        side: &str,
        ix: usize,
        block: &Block,
        place: Place,
        scroll: &ScrollHandle,
        cx: &App,
    ) -> AnyElement {
        let theme = &self.theme;
        let model = self.model.read(cx);
        let name = if block.name.is_empty() { "Project time" } else { &block.name };
        let name = name.to_string();
        let project = &block.project;
        let times = span_label(block.span, model.settings.twelve_hour);
        let mut billable = format::human(block.billable_ms);
        if !block.billable {
            billable.push_str(" · non-billable");
        }
        let label = block.label.clone();
        let changed = block.change != RowChange::Unchanged;
        let color: Hsla = match block.change {
            RowChange::New => theme.accent,
            RowChange::Removed => theme.danger,
            RowChange::Unchanged => theme.border,
        };
        let spoken = spoken_list(&[side, &label, &name, project, &times, &billable, &block.note]);
        let tall = place.height >= TWO_LINES;
        // The name of an entry that starts above the visible part stays in view.
        let above = -f32::from(scroll.offset().y) - place.top;
        let above = above.min(place.height - TWO_LINES).max(0.);
        let line = || div().ellipsize().line_height(px(15.));
        // On one line, the times matter most: they are what may be compared.
        let title = if tall { name } else { format!("{times} · {name}") };
        let detail = format!("{times} · {billable}");
        place
            .block()
            .id(SharedString::from(format!("{side}-{ix}")))
            .says(spoken)
            .border_1()
            .border_color(if changed { color } else { theme.bg })
            .bg(theme.bg.blend(color.opacity(if changed { 0.1 } else { 0.3 })))
            .text_color(if changed { theme.text } else { theme.muted })
            .child(div().absolute().top_0().bottom_0().left_0().w(px(3.)).bg(color))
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
                            .when(block.change == RowChange::Removed, |d| d.line_through())
                            .child(title),
                    )
                    .when(place.columns == 1 && changed, |d| {
                        // Never shortened: a clamped text here would be.
                        d.child(
                            div()
                                .flex_none()
                                .whitespace_nowrap()
                                .line_height(px(15.))
                                .text_size(px(11.))
                                .text_color(color)
                                .child(label),
                        )
                    }),
            )
            .when(tall, |d| {
                d.child(line().text_size(px(11.)).text_color(theme.muted).child(detail))
            })
            .when(place.height - above >= THREE_LINES && !block.note.is_empty(), |d| {
                d.child(
                    line()
                        .text_size(px(11.))
                        .text_color(theme.muted)
                        .child(block.note.replace('\n', " ")),
                )
            })
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quarter_core::timeedit::{self, Entry, Op, TaskRef};
    use quarter_core::{MergeRule, RoundingMode, RoundingPolicy};

    /// 2025-11-24 00:00 UTC.
    const DAY: Millis = 1_763_942_400_000;

    fn at(h: i64, m: i64) -> Millis {
        DAY + h * HOUR + m * MINUTE
    }

    fn entry(id: i64, task: u32, from: Millis, to: Millis) -> Entry {
        Entry {
            id,
            task_id: TaskId(task),
            started_at: from,
            ended_at: to,
            billable_ms: to - from,
            edited: false,
            placed: false,
            note: String::new(),
            billable: true,
            locked: false,
            remote: false,
        }
    }

    /// 9–12 on task 1, 13–14 on task 2.
    fn plan(ops: &[Op]) -> Plan {
        let entries = [entry(1, 1, at(9, 0), at(12, 0)), entry(2, 2, at(13, 0), at(14, 0))];
        timeedit::plan(
            &timeedit::Context {
                entries: &entries,
                day_start: DAY,
                days: 1,
                neighbours: &[],
                running: None,
                twelve_hour: false,
                merge: MergeRule {
                    rounding: RoundingPolicy { increment_ms: 15 * MINUTE, mode: RoundingMode::Up },
                    align_ms: 0,
                    utc_offset_ms: &|_| 0,
                },
                resolve: &|r| match r {
                    TaskRef::Id(id) => Some(*id),
                    TaskRef::Query(_) => None,
                },
            },
            ops,
        )
        .unwrap()
    }

    fn labels(side: Side, plan: &Plan) -> Vec<String> {
        side.rows(plan).into_iter().map(|r| label(r, plan)).collect()
    }

    #[test]
    fn a_break_splits_an_entry_and_leaves_the_rest() {
        let p = plan(&[Op::RemoveRange { start: at(10, 0), end: at(10, 30), entries: vec![] }]);
        assert_eq!(labels(Side::Before, &p), ["Replaced", ""]);
        assert_eq!(labels(Side::After, &p), ["Split", "Split", ""]);
        assert_eq!(first_change(&p, DAY), height(8 * HOUR));
    }

    #[test]
    fn a_preview_that_changes_nothing_opens_at_the_first_entry() {
        let p = plan(&[]);
        assert_eq!(first_change(&p, DAY), height(8 * HOUR));
    }

    #[test]
    fn labels_say_what_changed() {
        let p = plan(&[Op::RemoveRange { start: at(11, 0), end: at(12, 0), entries: vec![] }]);
        assert_eq!(labels(Side::After, &p), ["Shorter", ""]);
        let p = plan(&[Op::RemoveRange { start: at(13, 0), end: at(14, 0), entries: vec![] }]);
        assert_eq!(labels(Side::Before, &p), ["", "Removed"]);
        assert_eq!(labels(Side::After, &p), [""]);
        let p = plan(&[Op::SetTimes { entry: 2, start: at(15, 0), end: at(16, 0) }]);
        assert_eq!(labels(Side::After, &p), ["", "Moved"]);
        // Shown with the same length: 1h, and 1h less some seconds.
        let to = at(16, 0) - 20_000;
        let p = plan(&[Op::SetTimes { entry: 2, start: at(15, 0), end: to }]);
        assert_eq!(labels(Side::After, &p), ["", "Moved"]);
        let p = plan(&[Op::SetNote { entry: 1, note: "Review".into() }]);
        assert_eq!(labels(Side::After, &p), ["Description", ""]);
        let p = plan(&[Op::SetBillable { entry: 1, minutes: 60 }]);
        assert_eq!(labels(Side::After, &p), ["Billable time", ""]);
        let p = plan(&[Op::SetTask { entry: 1, task: TaskRef::Id(TaskId(3)) }]);
        assert_eq!(labels(Side::After, &p), ["Task", ""]);
        let add = Op::Add {
            start: at(15, 0),
            end: at(16, 0),
            task: TaskRef::Id(TaskId(3)),
            note: String::new(),
        };
        assert_eq!(labels(Side::After, &plan(&[add])), ["", "", "Added"]);
    }

    fn days_later(n: i64, h: i64) -> Millis {
        crate::review_ai::midnight(20_450 + n) + h * HOUR
    }

    /// A plan over a week: an entry a day, on Monday to Wednesday.
    fn week_plan(ops: &[Op]) -> Plan {
        let entries: Vec<Entry> =
            (0..3).map(|n| entry(n + 1, 1, days_later(n, 9), days_later(n, 10))).collect();
        plan_week(&entries, ops)
    }

    fn plan_week(entries: &[Entry], ops: &[Op]) -> Plan {
        timeedit::plan(
            &timeedit::Context {
                entries,
                day_start: days_later(0, 0),
                days: 7,
                neighbours: &[],
                running: None,
                twelve_hour: false,
                merge: MergeRule {
                    rounding: Default::default(),
                    align_ms: 0,
                    utc_offset_ms: &|_| 0,
                },
                resolve: &|_| None,
            },
            ops,
        )
        .unwrap()
    }

    fn note(entry: i64) -> Op {
        Op::SetNote { entry, note: "x".into() }
    }

    #[test]
    fn a_week_shows_the_days_that_change_or_all_until_one_does() {
        let day = |n| days_later(n, 0);
        assert_eq!(days_of(&week_plan(&[])), [day(0), day(1), day(2)]);
        assert_eq!(days_of(&week_plan(&[note(2)])), [day(1)]);
        // A move is on both.
        let moved = Op::SetTimes { entry: 1, start: days_later(3, 9), end: days_later(3, 10) };
        assert_eq!(days_of(&week_plan(&[moved, note(3)])), [day(0), day(2), day(3)]);
        assert!(days_of(&Plan::default()).is_empty());
    }

    #[test]
    fn a_move_to_another_day_says_where_to() {
        let moved = Op::SetTimes { entry: 1, start: days_later(3, 9), end: days_later(3, 10) };
        let p = week_plan(&[moved]);
        let noon = days_later(3, 12);
        let to = format::local_day_label(noon, utc_offset_secs(noon));
        let to = to.split(' ').next().unwrap();
        assert_eq!(labels(Side::Before, &p)[0], format!("Moved to {to}"));
        assert_eq!(labels(Side::After, &p), ["", "", "Moved"]);
    }

    #[test]
    fn a_day_says_what_was_removed_and_what_replaced() {
        let day = |n| days_later(n, 0);
        let gone = week_plan(&[Op::Remove { entry: 1 }, note(2)]);
        assert_eq!(changes_on(&gone, day(0)), "1 removed");
        assert_eq!(changes_on(&gone, day(1)), "1 changed");
        assert_eq!(changes_on(&gone, day(2)), "No changes");
        let moved = Op::SetTimes { entry: 1, start: days_later(1, 14), end: days_later(1, 15) };
        let moved = week_plan(&[moved, note(2)]);
        assert_eq!(changes_on(&moved, day(0)), "1 removed");
        assert_eq!(changes_on(&moved, day(1)), "1 changed, 1 new");
        let half = Op::Split { entry: 1, at: days_later(0, 9) + 30 * MINUTE };
        assert_eq!(changes_on(&week_plan(&[half]), day(0)), "1 replaced, 2 new");
    }

    #[test]
    fn a_tick_in_the_list_is_found_by_its_line() {
        let p = week_plan(&[note(1), note(3)]);
        let l = lines(&p, true);
        assert_eq!(l.len(), 2 + 2, "two days, a change on each");
        assert_eq!(l[2], Line::Day(days_later(2, 0)));
        let row = |plan: &Plan, change, day| {
            let on = |r: &&PreviewRow| r.change == change && day_start(r.started_at) == day;
            plan.preview.iter().find(on).cloned().unwrap()
        };
        let at = |change, day| ticked_lines(&l, &p, &row(&p, change, days_later(day, 0)));
        // How it was and how it will be are one line.
        assert_eq!(at(RowChange::New, 2), Some((3, 3)));
        assert_eq!(at(RowChange::Removed, 2), Some((3, 3)));
        // On its own day the two are apart.
        let all = lines(&p, false);
        let found = |change| ticked_lines(&all, &p, &row(&p, change, days_later(2, 0)));
        assert_eq!(found(RowChange::New), Some((4, 3)));
        assert_eq!(found(RowChange::Removed), Some((3, 3)));
        // Not listed: what comes after it, else the last row.
        let gone = |day| row(&week_plan(&[]), RowChange::Unchanged, days_later(day, 0));
        assert_eq!(ticked_lines(&l, &p, &gone(1)), Some((3, 3)));
        // Moved far from where it was: the two can't both be shown.
        let moved = Op::SetTimes { entry: 1, start: days_later(3, 9), end: days_later(3, 10) };
        let p = week_plan(&[moved, note(2), note(3)]);
        let new = row(&p, RowChange::New, days_later(3, 0));
        let (line, with) = ticked_lines(&lines(&p, true), &p, &new).unwrap();
        assert_eq!(line, with);
        assert_eq!(lines(&p, false).len(), p.preview.len());
    }

    /// The words the tests use.
    fn said(old: &PreviewRow, new: &PreviewRow) -> Vec<(&'static str, String, String)> {
        let time = |t: Millis| format::local_time(t, 0, false);
        let words = Words {
            task: &|id| ["", "Website updates", "Support", "Design"][id.0 as usize].to_string(),
            times: &|from, to| format!("{}–{}", time(from), time(to)),
            billable: &|r| format::human(r.billable_ms.unwrap_or(r.ended_at - r.started_at)),
        };
        differences(old, new, &words)
    }

    /// Of a plan that changes one entry in place, what differs.
    fn changed(ops: &[Op]) -> Vec<(&'static str, String, String)> {
        let p = plan(ops);
        match changes(&p)[..] {
            [Line::Changed { old, new }] => said(&p.preview[old], &p.preview[new]),
            ref other => panic!("{other:?}"),
        }
    }

    fn difference(what: &'static str, old: &str, new: &str) -> (&'static str, String, String) {
        (what, old.into(), new.into())
    }

    #[test]
    fn an_entry_changed_in_place_is_one_line() {
        let task = Op::SetTask { entry: 1, task: TaskRef::Id(TaskId(2)) };
        assert_eq!(
            changed(std::slice::from_ref(&task)),
            [difference("Task", "Website updates", "Support")]
        );
        // In a fixed order; another length has another billable time anyway.
        let note = Op::SetNote { entry: 1, note: "Two\nlines".into() };
        let times = Op::SetTimes { entry: 1, start: at(9, 0), end: at(10, 0) };
        assert_eq!(
            changed(&[note, task, times]),
            [
                difference("Time", "09:00–12:00", "09:00–10:00"),
                difference("Task", "Website updates", "Support"),
                difference("Description", "none", "Two lines"),
            ]
        );
        assert_eq!(
            changed(&[Op::SetBillable { entry: 1, minutes: 60 }]),
            [difference("Billable", "3h 00m", "1h 00m")]
        );
    }

    #[test]
    fn splits_merges_and_moves_to_another_day_stay_separate() {
        let rows = |p: &Plan| {
            let rows: Vec<RowChange> = changes(p)
                .iter()
                .map(|l| match l {
                    Line::Row(ix) => p.preview[*ix].change,
                    other => panic!("{other:?}"),
                })
                .collect();
            rows
        };
        use RowChange::{New, Removed};
        let split = plan(&[Op::Split { entry: 1, at: at(10, 0) }]);
        assert_eq!(rows(&split), [Removed, New, New]);
        let moved = Op::SetTimes { entry: 1, start: days_later(3, 9), end: days_later(3, 10) };
        assert_eq!(rows(&week_plan(&[moved])), [Removed, New]);
        // Merged: one new entry of two.
        let task = Op::SetTask { entry: 2, task: TaskRef::Id(TaskId(1)) };
        let close = Op::SetTimes { entry: 2, start: at(12, 0), end: at(13, 0) };
        let merged = plan(&[task, close, Op::Merge { entries: vec![1, 2], note: None }]);
        assert_eq!(rows(&merged), [Removed, New, Removed]);
    }

    #[test]
    fn a_week_folds_what_stays() {
        // A busy Monday, and a Tuesday nobody asked about.
        let on = |day, n: i64| days_later(day, 8) + n * 30 * MINUTE;
        let mut entries: Vec<Entry> =
            (0..13).map(|n| entry(n + 1, 1, on(0, n), on(0, n + 1))).collect();
        entries.push(entry(20, 1, on(1, 0), on(1, 1)));
        let p = plan_week(&entries, &[note(3)]);
        let l = lines(&p, true);
        assert_eq!(l.len(), 3, "{l:?}");
        assert_eq!(l[0], Line::Day(days_later(0, 0)));
        assert!(matches!(l[1], Line::Changed { .. }));
        assert_eq!(l[2], Line::Unchanged(12));
    }

    #[test]
    fn stepping_stops_at_the_ends_and_works_from_a_day_between() {
        let days = [10, 20, 30];
        assert_eq!(next_of(&days, 10, true), Some(20));
        assert_eq!(next_of(&days, 30, true), None);
        assert_eq!(next_of(&days, 10, false), None);
        assert_eq!(next_of(&days, 25, true), Some(30));
        assert_eq!(next_of(&days, 25, false), Some(20));
    }

    #[test]
    fn a_tick_shows_what_it_changed() {
        let day = |n| days_later(n, 0);
        let moved = Op::SetTimes { entry: 1, start: days_later(3, 14), end: days_later(3, 15) };
        let before = week_plan(&[note(2)]);
        let after = week_plan(&[note(2), moved.clone()]);
        // Where it goes to, unless a change is on the day shown.
        let row = |a, b, shown| ticked_row(a, b, shown).map(|r| r.started_at);
        assert_eq!(row(&before, &after, day(1)), Some(days_later(3, 14)));
        assert_eq!(row(&before, &after, day(0)), Some(days_later(0, 9)));
        // Unticked: what is taken back.
        assert_eq!(row(&after, &before, day(3)), Some(days_later(3, 14)));
        assert_eq!(row(&before, &before, day(0)), None);
    }
}
