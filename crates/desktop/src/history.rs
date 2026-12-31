//! "Review Time" window: one week of entries under a header per day, their
//! billable time and their submission state, or one day of them as a timeline
//! (`timeline.rs`). Keyboard-first:
//!
//! * `[` / `]` page to the previous / next week (the week start is a setting).
//!   Clicking the week, or the timeline's day, opens a calendar to pick another.
//! * ↑/↓ select · ↵ edit times and description · D edit the
//!   description · B billable / non-billable (local entries too) · S submit · ⇧S submit
//!   everything waiting · U unqueue / revert · ⌫ discard / restore · T the
//!   task's comments / complete it · ⇧⌘E export CSV · esc close.
//! * Whether an entry is billable starts as its task's default from the
//!   provider (Teamwork: the task list's, else the project's); a local task's
//!   is the last choice made for one of its entries. Non-billable
//!   time shows struck through and is left out of the billable totals.
//! * Changes to submitted entries are staged like drafts: an edit shows
//!   "Edited" and ⌫ shows "Will delete" until S submits it (with auto-submit
//!   on they go out at once, and deleting takes ⌫ twice). U takes back a
//!   submitted change that hasn't gone out, then reverts it to what the
//!   provider has. Closing with changes not submitted asks once.
//! * Each row shows its description under the task name. START is the start
//!   time that is submitted (aligned to the grid when that setting is on).
//! * In the edit bar (`editor.rs`): start, end and duration follow each other;
//!   ⇥ switches field, Space ticks Billable, ↵ saves all of it at once, esc
//!   cancels. Durations accept `1:15`, `75`, `1h 15m`, `1.25h`, `1.25`.
//! * `C` adds an entry by hand: pick its task, then fill in the edit bar.
//! * `V` switches between the table and the day's timeline. There ← / → go to
//!   the previous / next day, ⌥↑ / ⌥↓ move the entry, ⇧⌥ moves its end and ⌥⌘
//!   its start; the mouse drags it. ⌘S saves what was moved, esc discards it.
//! * `M` merges the selected draft with the drafts directly before and after
//!   it for the same task (same day): preview, then ↵ applies and esc cancels.
//! * With AI on, `/` opens the chat bar for the selected entry's day: describe
//!   a change ("I took lunch from 12 to 12:45"), check the preview, refine it
//!   in follow-ups, then ⌘↵ (or ↵ on an empty line) applies it and esc
//!   discards it. ⌘Z undoes the last applied edit, ⇧⌘Z applies it again.
//!   ⌘D has it look for likely mistakes, and ⌘1–⌘9 tick the optional fixes it
//!   offers. ⇧⌘D (or Day / Week in the bar) switches it to the week on screen,
//!   all of whose entries are then sent: the preview groups them by day, and in
//!   the timeline shows one changed day at a time (⌘[ / ⌘], ← / →).
//!
//! * With Context Awareness and its activity timeline on, a strip above the
//!   table points out time that looks worked but untracked ("You appear to
//!   have worked on WSP between 14:15 and 15:00 without a timer") or tracked
//!   on another project. `A` applies it (adds a draft, or moves that time),
//!   `N` hides it for good, `⇧N` also stops Quarter from making that match
//!   again. ⌘Z undoes each. Nothing changes without one of these.
//!
//! Recorded time is never changed: the edit bar and the timeline set the
//! submitted time next to it, and chat edits supersede entries (kept and
//! restorable) with new ones.
//!
//! Every action also has a pointer path: the footer's keys are buttons, and
//! its "More" menu lists the actions that have none or don't fit. They run the
//! same action on the table as their key does.

mod chat;
mod conflict;
mod diff;
mod editor;
mod selection;
mod timeline;

use std::collections::HashMap;
use std::ops::Range;
use std::rc::Rc;

use gpui::{
    Action, Anchor, AnyElement, App, ClickEvent, Context, Div, Entity, FocusHandle, Focusable,
    FontWeight, Hsla, ModifiersChangedEvent, Pixels, Point, Role, ScrollHandle, ScrollStrategy,
    SharedString, Stateful, Subscription, TextRun, Toggled, UniformListDecoration,
    UniformListScrollHandle, Window, actions, div, point, prelude::*, px, uniform_list,
};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Disableable as _, Icon, IconName, Sizable as _};
use quarter_core::context::{ReviewSuggestion, SuggestionKind};
use quarter_core::timeedit::{self, NewEntry, Plan, RemoteEffect, RowChange};
use quarter_core::{HOUR, Millis, SECOND, Span, TaskId, TimerState, format, now_ms};
use quarter_platform::utc_offset_secs;
use quarter_storage::{Held, LOCAL_PROVIDER, SessionRecord, Store, SubmitStatus};

use crate::a11y::Spoken as _;
use crate::date_popup::{DatePopup, Dismissed, Picked, TITLE_PAD};
use crate::kit::Tip;
use crate::model::AppModel;
use crate::review_ai::{day_start, midnight, next_week, prev_week, week_start};
use crate::review_list::{DayHeader, Item, group_by_day, merge_run, pinned_day};
use crate::review_suggestions::ReviewItem;
use crate::text_input::InputColors;
use crate::theme::{Ellipsize, Theme};
pub(crate) use chat::CHECK_NAME;
use chat::Chat;
use editor::EditState;
use timeline::{Drafts, Timeline};

actions!(
    review,
    [
        CloseHistory,
        SelectNext,
        SelectPrev,
        Edit,
        Describe,
        ToggleBillable,
        Submit,
        SubmitAll,
        Unqueue,
        DiscardOrRestore,
        SaveEdit,
        CancelEdit,
        NextField,
        PrevField,
        ToggleField,
        ChangeTask,
        OpenChat,
        ChatSend,
        ChatApply,
        ChatEscape,
        CheckDay,
        ToggleReply,
        PrevChange,
        NextChange,
        UndoEdit,
        RedoEdit,
        ManageUsage,
        OpenTask,
        Merge,
        MergeApply,
        MergeCancel,
        KeepQuarter,
        UseProvider,
        ConflictCancel,
        PrevWeek,
        NextWeek,
        Export,
        EscapeTable,
        AddEntry,
        SwitchView,
        PrevDay,
        NextDay,
        MoveEarlier,
        MoveLater,
        StartEarlier,
        StartLater,
        EndEarlier,
        EndLater,
        SaveTimes,
        DiscardTimes,
        AcceptSuggestion,
        DismissSuggestion,
        RejectSuggestion
    ]
);

/// ⌘1–⌘3 in the chat: ticks or unticks that extra, counted from 0.
#[derive(Clone, PartialEq, gpui::Action)]
#[action(namespace = history, no_json)]
pub struct ToggleExtra(pub usize);

pub(crate) const CONTEXT: &str = "Review";
pub(crate) const TABLE_CONTEXT: &str = "ReviewTable";
/// The table's context and this one, while the timeline is shown.
pub(crate) const TIMELINE_CONTEXT: &str = "ReviewTimeline";
const TABLE_AND_TIMELINE: &str = "ReviewTable ReviewTimeline";
pub(crate) const EDIT_CONTEXT: &str = "ReviewEdit";
/// The edit bar's Billable checkbox.
pub(crate) const CHECK_CONTEXT: &str = "ReviewEditCheck";
/// Its Change task button.
pub(crate) const TASK_BUTTON_CONTEXT: &str = "ReviewEditTask";
pub(crate) const CHAT_CONTEXT: &str = "ReviewChat";
/// Also on the entries while the chat is open, where the keys its bar shows
/// work too.
pub(crate) const CHAT_OPEN_CONTEXT: &str = "ReviewChatOpen";
/// The table while a merge preview is shown.
pub(crate) const MERGE_CONTEXT: &str = "ReviewMerge";
/// The table while a conflict is shown.
pub(crate) const CONFLICT_CONTEXT: &str = "ReviewConflict";
/// Where the view can be switched.
pub(crate) const VIEWS_CONTEXT: &str = "ReviewTable || ReviewMerge || ReviewConflict";
/// What anything but looking at a conflicting entry answers.
const PREVIEW_FIRST: &str = "Apply or discard the preview first";
const RESOLVE_FIRST: &str = "Resolve the conflict first (↵)";
const GAP: f32 = 12.;
const PAD_X: f32 = 16.;
/// Room for the traffic lights in the title bar.
const TITLE_LEFT: f32 = 84.;
const TITLE_GAP: f32 = 16.;
/// An extra-small icon button.
const WEEK_BUTTON: f32 = 20.;
/// Add and Export.
const TITLE_BUTTON: f32 = 26.;
/// Narrowest the task column may get before lower-priority columns are hidden.
const MIN_TASK: f32 = 160.;
/// Two lines: task name and description.
const ROW_HEIGHT: f32 = 44.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum View {
    Table,
    Timeline,
}

#[derive(Clone, Copy, PartialEq)]
enum Col {
    Task,
    Project,
    Start,
    Actual,
    Billable,
    Status,
}

impl Col {
    fn label(self) -> &'static str {
        match self {
            Col::Task => "TASK",
            Col::Project => "PROJECT",
            Col::Start => "START",
            Col::Actual => "ACTUAL",
            Col::Billable => "BILLABLE",
            Col::Status => "STATUS",
        }
    }

    /// Fixed width, or `None` for the column that takes the remaining space.
    fn width(self) -> Option<f32> {
        match self {
            Col::Task => None,
            Col::Project => Some(150.),
            Col::Start => Some(92.),
            Col::Actual => Some(64.),
            Col::Billable => Some(72.),
            Col::Status => Some(76.),
        }
    }

    fn numeric(self) -> bool {
        matches!(self, Col::Actual | Col::Billable)
    }
}

/// What was done, and how to undo it.
fn undoable(summary: &str) -> String {
    // A reply ends in a full stop, which the hint's comma can't follow.
    format!("{}{}", summary.trim_end_matches('.'), undo_suffix())
}

/// " — ⌘Z to undo", or nothing when undo is unbound.
fn undo_suffix() -> String {
    crate::keymap::token("review.undo", ", ", " to undo")
}

/// Columns that fit `width`, dropping the least important first so the task
/// name always keeps `MIN_TASK`.
fn visible_columns(width: f32) -> Vec<Col> {
    let mut cols =
        vec![Col::Task, Col::Project, Col::Start, Col::Actual, Col::Billable, Col::Status];
    for drop in [Col::Project, Col::Actual, Col::Start] {
        let fixed: f32 = cols.iter().filter_map(|c| c.width()).sum();
        let needed = 2. * PAD_X + MIN_TASK + fixed + GAP * (cols.len() - 1) as f32;
        if needed <= width {
            break;
        }
        cols.retain(|c| *c != drop);
    }
    cols
}

/// One table cell. Header and body rows both go through this, so their
/// columns share exactly the same sizing and alignment.
fn cell(col: Col) -> gpui::Div {
    let d = div().ellipsize();
    let d = match col.width() {
        Some(w) => d.w(px(w)).flex_none(),
        None => d.flex_1().min_w_0(),
    };
    if col.numeric() { d.text_right() } else { d }
}

/// Full-width row container. `w_full` matters: `uniform_list` items are
/// otherwise sized to their content, which misaligns every column.
fn table_row() -> gpui::Div {
    div().w_full().px(px(PAD_X)).flex().items_center().gap(px(GAP))
}

/// Text size of the title bar's summary and the footer's message.
const BAR_TEXT: f32 = 12.;
const HINT_TEXT: f32 = 11.;
const HINT_PAD_X: f32 = 6.;
const HINT_GAP: f32 = 8.;
/// The button after the hints, with the actions that aren't shown.
const MORE: &str = "More";
/// Tallest the footer's message gets before it scrolls, so a provider's error
/// page can't push out the table. Five and a half lines: the cut one shows
/// that there is more.
const MAX_MESSAGE: f32 = 107.;
/// Most characters of a submitted description the footer quotes, so the keys
/// after it stay in view.
const MAX_QUOTE: usize = 80;

/// Width of `text` on one line in the UI font.
fn text_width(text: &str, text_size: f32, window: &Window) -> f32 {
    // `shape_line` takes a single line.
    let text = text.replace(['\n', '\r'], " ");
    let run = TextRun {
        len: text.len(),
        font: crate::theme::ui_font(),
        color: gpui::black(),
        background_color: None,
        underline: None,
        strikethrough: None,
    };
    f32::from(window.text_system().shape_line(text.into(), px(text_size), &[run], None).width)
        .ceil()
}

/// Something the table can do now: a button in the footer or, when there is no
/// room for it, a line in the "More" menu.
struct Hint {
    /// Glyphs; empty when the action is unbound.
    key: String,
    name: SharedString,
    /// `None` for a hint that is only text.
    action: Option<Box<dyn Action>>,
    /// The highest rank goes first when the hints don't all fit. `None` is
    /// never in the footer.
    rank: Option<u8>,
}

impl Hint {
    fn named(self, name: String) -> Self {
        Self { name: name.into(), ..self }
    }

    fn text(&self) -> String {
        keyed(&self.key, &self.name)
    }
}

/// What a row of a preview's list shows.
struct PreviewLine {
    change: RowChange,
    mark: &'static str,
    mark_color: Hsla,
    /// Shown over the times, where the rows aren't all of one day.
    date: Option<String>,
    times: String,
    name: String,
    project: String,
    note: String,
    /// What differs from how it was, each on a line of its own beneath.
    differences: Vec<String>,
    /// The column saying what happens to it, or which side it is.
    label: Div,
    spoken: String,
    /// The time it takes, where that is not just the billable time.
    ms: Option<Millis>,
    billable_ms: Millis,
    /// The billable time was set, not rounded.
    by_hand: bool,
    billable: bool,
}

/// A preview row's times as the clock shows them. After a clock change that is
/// not the time passed since midnight.
fn clock_range(
    (start, end): (Millis, Millis),
    offset_secs: impl Fn(Millis) -> i32,
    twelve_hour: bool,
) -> String {
    let clock = |ts| format::local_time(ts, offset_secs(ts), twelve_hour);
    format!("{}–{}", clock(start), clock(end))
}

/// Runs `f` with this window's words for what differs between entries. Of
/// `tasks`, those named alike are told apart by their projects.
fn with_words<R>(model: &AppModel, tasks: &[TaskId], f: impl FnOnce(&diff::Words) -> R) -> R {
    let (rounding, twelve_hour) = (model.settings.rounding, model.settings.twelve_hour);
    let task = |id| {
        let (name, project) = model.task_label(id);
        match tasks.iter().any(|&other| other != id && model.task_label(other).0 == name) {
            true => format!("{name} ({project})"),
            false => name,
        }
    };
    f(&diff::Words {
        task: &task,
        times: &|from, to| clock_range((from, to), utc_offset_secs, twelve_hour),
        billable: &|r| {
            let rounded = || rounding.apply(r.ended_at - r.started_at);
            format::human(r.billable_ms.unwrap_or_else(rounded))
        },
    })
}

/// A line of text above a preview.
fn preview_header(text: String, color: Hsla, theme: &Theme) -> Stateful<Div> {
    div()
        .id(SharedString::from(text.clone()))
        .says(text.clone())
        .px(px(PAD_X))
        .py_2()
        .text_size(px(12.))
        .text_color(color)
        .border_b_1()
        .border_color(theme.border)
        .child(text)
}

/// `S Submit`, or `Submit` when the action is unbound.
fn keyed(key: &str, name: &str) -> String {
    if key.is_empty() { name.to_string() } else { format!("{key} {name}") }
}

/// An action shown in the footer when there is room.
fn hint(rank: u8, key: String, name: &'static str, action: impl Action) -> Hint {
    Hint { key, name: name.into(), action: Some(Box::new(action)), rank: Some(rank) }
}

/// An action that is only in the "More" menu, which finds its key itself.
fn in_menu(name: &'static str, action: impl Action) -> Hint {
    Hint { key: String::new(), name: name.into(), action: Some(Box::new(action)), rank: None }
}

/// What submitting all of the week or day says, given how many go out and how
/// many are left in conflict.
fn submit_all_notice(n: usize, conflicts: usize, day: bool) -> String {
    let when = if day { "this day" } else { "this week" };
    let mut notice = match n {
        0 => format!("Nothing to submit {when}"),
        1 => "Submitting 1 entry".into(),
        n => format!("Submitting {n} entries"),
    };
    if conflicts > 0 {
        let what = if conflicts == 1 { "conflict" } else { "conflicts" };
        notice.push_str(&format!(" · skipped {conflicts} {what}"));
    }
    notice
}

/// What ↵ does to an entry.
fn enter_name(status: SubmitStatus) -> &'static str {
    if status == SubmitStatus::Conflict { "Resolve" } else { "Edit" }
}

/// What ⌫ does to an entry (see `discard_or_restore`).
fn discard_name(status: SubmitStatus, armed: bool) -> &'static str {
    match status {
        SubmitStatus::Discarded => "Restore",
        SubmitStatus::MarkedDelete | SubmitStatus::Delete | SubmitStatus::DeleteFailed => "Keep",
        _ if armed => "Delete",
        _ => "Discard",
    }
}

/// What changing whether an entry is billable did. A local task remembers it
/// (see `Store::set_billable`).
fn billable_notice(billable: bool, local: bool) -> &'static str {
    match (billable, local) {
        (true, true) => "Billable, like new entries on this task from now on",
        (false, true) => "Non-billable, like new entries on this task from now on",
        (true, false) => "Billable",
        (false, false) => "Non-billable",
    }
}

/// What U does to an entry (see `unqueue`), if anything.
fn unqueue_name(status: SubmitStatus) -> Option<&'static str> {
    match status {
        SubmitStatus::Queued | SubmitStatus::Resync | SubmitStatus::Delete => Some("Unqueue"),
        SubmitStatus::Edited
        | SubmitStatus::UpdateFailed
        | SubmitStatus::MarkedDelete
        | SubmitStatus::DeleteFailed => Some("Revert"),
        _ => None,
    }
}

/// A hint that is only text, sized like the buttons it sits between.
fn key_text(text: String, theme: &Theme) -> Div {
    div()
        .flex_none()
        .px(px(HINT_PAD_X))
        .py(px(2.))
        .text_size(px(HINT_TEXT))
        .text_color(theme.muted)
        .child(text)
}

/// Why a proposal, or part of it, couldn't be used, under `title`.
fn problem_lines(title: &str, problems: &[String], theme: &Theme) -> Vec<AnyElement> {
    if problems.is_empty() {
        return Vec::new();
    }
    let mut lines = vec![preview_header(title.into(), theme.danger, theme).into_any_element()];
    lines.extend(problems.iter().enumerate().map(|(ix, p)| {
        div()
            .id(("problem", ix))
            .says(p.clone())
            .flex_none()
            .px(px(PAD_X))
            .py_1()
            .text_size(px(12.))
            .text_color(theme.danger)
            .child(p.clone())
            .into_any_element()
    }));
    lines
}

/// A choice of one of a few, as segments side by side; `label` names it for
/// VoiceOver.
fn segmented(id: &'static str, label: &'static str, theme: &Theme) -> Stateful<Div> {
    div()
        .id(id)
        .role(Role::RadioGroup)
        .aria_label(label)
        .flex_none()
        .flex()
        .p(px(1.))
        .rounded(px(6.))
        .bg(theme.kbd_bg)
}

/// One choice of [`segmented`]; a disabled one looks it, unless it is chosen.
fn segment(name: &'static str, on: bool, enabled: bool, theme: &Theme) -> Stateful<Div> {
    let theme = *theme;
    div()
        .id(name)
        .role(Role::RadioButton)
        .aria_label(name)
        .aria_toggled(if on { Toggled::True } else { Toggled::False })
        .px_2()
        .py(px(2.))
        .rounded(px(5.))
        .when(enabled, |d| d.cursor_pointer())
        .map(|d| {
            // Not bolder: that would move the others.
            if on {
                d.bg(theme.bg)
            } else if enabled {
                d.text_color(theme.muted).hover(|s| s.text_color(theme.text))
            } else {
                d.text_color(theme.faint)
            }
        })
        .child(name)
}

/// A key hint that also does what the key does: it runs `action` where `on` is
/// and leaves the focus there, as if the key had been pressed.
fn key_button(
    key: &str,
    name: impl Into<SharedString>,
    action: Box<dyn Action>,
    on: &FocusHandle,
    theme: &Theme,
) -> Stateful<Div> {
    let theme = *theme;
    let on = on.clone();
    let name = name.into();
    key_text(keyed(key, &name), &theme)
        .id(name.clone())
        .button(&name, key)
        .rounded(px(4.))
        .bg(theme.kbd_bg)
        .cursor_pointer()
        .hover(|s| s.bg(theme.text.opacity(0.1)).text_color(theme.text))
        .active(|s| s.bg(theme.text.opacity(0.16)).text_color(theme.text))
        .on_click(move |event: &ClickEvent, window, cx| {
            // The second click of a double-click would confirm the first.
            if event.click_count() > 1 {
                return;
            }
            on.focus(window, cx);
            on.dispatch_action(action.as_ref(), window, cx);
        })
}

/// Which hints, given as `(rank, width)`, fit in `room` with gaps between them.
fn fit_hints(hints: &[(u8, f32)], room: f32) -> Vec<bool> {
    let mut keep = vec![true; hints.len()];
    loop {
        let shown = || hints.iter().zip(&keep).enumerate().filter(|(_, (_, k))| **k);
        let count = shown().count();
        let needed: f32 = shown().map(|(_, ((_, w), _))| w).sum::<f32>()
            + HINT_GAP * count.saturating_sub(1) as f32;
        if needed <= room {
            return keep;
        }
        let Some(drop) = shown().max_by_key(|(_, ((rank, _), _))| *rank).map(|(ix, _)| ix) else {
            return keep;
        };
        keep[drop] = false;
    }
}

/// The week and the summary in the title bar, from fullest to shortest. What
/// needs submitting is in every one; the day headers repeat the rest.
fn title_texts(
    week: &str,
    count: usize,
    actual: &str,
    billable: &str,
    drafts: usize,
    outbox: i64,
    conflicts: usize,
) -> Vec<(String, String)> {
    // "This week · Mon 30 Nov – Sun 6 Dec" is "This week" when short.
    let short_week = week.split(" · ").next().unwrap_or(week);
    let sessions = format!("{count} sessions");
    let actual = format!("actual {actual}");
    let billable = format!("billable {billable}");
    let submit = (drafts > 0).then(|| format!("{drafts} to submit"));
    let queued = (outbox > 0).then(|| format!("{outbox} queued"));
    let conflicts = (conflicts > 0)
        .then(|| format!("{conflicts} conflict{}", if conflicts == 1 { "" } else { "s" }));
    // Like what there is to submit, never left out for room.
    let line = |week: &str, parts: &[Option<&String>]| {
        let parts = [conflicts.as_ref()].into_iter().chain(parts.iter().copied());
        let parts: Vec<&str> = parts.flatten().map(|s| s.as_str()).collect();
        (week.to_string(), parts.join(" · "))
    };
    let (submit, queued) = (submit.as_ref(), queued.as_ref());
    vec![
        line(week, &[Some(&sessions), Some(&actual), Some(&billable), submit, queued]),
        line(week, &[Some(&actual), Some(&billable), submit, queued]),
        line(week, &[Some(&billable), submit, queued]),
        line(short_week, &[Some(&billable), submit, queued]),
        line(short_week, &[submit, queued]),
        line(short_week, &[submit]),
    ]
}

/// A merge waiting for ↵.
struct PendingMerge {
    plan: Plan,
    count: usize,
    /// The entry `M` was pressed on.
    selected: i64,
    /// Start of the merged entry, for its day.
    start: Millis,
}

pub struct HistoryView {
    model: Entity<AppModel>,
    focus: FocusHandle,
    theme: Theme,
    /// Selected session id; survives reloads and reordering.
    selected: Option<i64>,
    scroll: UniformListScrollHandle,
    view: View,
    diff_view: Option<View>,
    timeline: Timeline,
    /// Times changed in the timeline, not saved yet.
    drafts: Drafts,
    editing: Option<EditState>,
    /// Where an entry is being added, from asking for its task until it is
    /// saved.
    adding: Option<Span>,
    /// The open entry the picker chooses another task for.
    changing_task: Option<i64>,
    /// The week or day in the title bar, which opens a calendar.
    period: Entity<DatePopup>,
    /// The chat input had the keyboard when the calendar was clicked open.
    calendar_over_chat: bool,
    /// The export bar's date range, while it is open.
    export_dates: Option<Entity<DatePopup>>,
    chat: Option<Chat>,
    /// AI requests made by all chats of this window.
    chat_requests: u64,
    /// What was typed in a chat that was closed, and not sent: the next one
    /// gets it back.
    unsent: String,
    /// By edit: what the selection was before and after it.
    moved: HashMap<i64, selection::Moved>,
    merge: Option<PendingMerge>,
    /// The conflict being looked at.
    conflict: Option<conflict::Open>,
    /// The entry whose conflict was last resolved (see [`selected_row`]).
    resolved: Option<i64>,
    /// Feedback for the last action (e.g. "nothing to submit").
    notice: Option<String>,
    /// A sent entry whose ⌫ was pressed once, and when: a second ⌫ on it
    /// within [`CONFIRM_DELETE_MS`] deletes it from the provider.
    confirm_delete: Option<(i64, Millis)>,
    /// Close was pressed once with changes to sent entries not submitted.
    close_warned: bool,
    /// When leaving was held back, and for which changes: leaving again soon
    /// after discards those, but not any made since.
    leave_warned: Option<(Millis, String)>,
    _subscriptions: Vec<Subscription>,
}

/// How long leaving with changes not saved waits for the second time.
const LEAVE_AGAIN_MS: Millis = crate::model::QUIT_AGAIN_MS;

const CAN_EXPORT: bool = !cfg!(target_family = "wasm");

/// How long the first ⌫ on a sent entry stays armed.
const CONFIRM_DELETE_MS: Millis = 4_000;

impl HistoryView {
    /// The sent entry armed for deletion by a first ⌫, if still armed.
    fn armed_delete(&self) -> Option<i64> {
        self.confirm_delete.filter(|(_, at)| now_ms() - at < CONFIRM_DELETE_MS).map(|(id, _)| id)
    }

    pub fn new(model: Entity<AppModel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        crate::kit::ensure_init(cx);
        crate::kit::sync_theme(window.appearance(), cx);
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let release_model = model.clone();
        let period = cx.new(|cx| DatePopup::period(model.clone(), window, cx));
        let subscriptions = vec![
            // Closed without a pick: a later one must not go by this click.
            cx.subscribe(&period, |this, _, _: &Dismissed, _| this.calendar_over_chat = false),
            cx.subscribe_in(&period, window, |this, _, &Picked(day), window, cx| {
                let typing = std::mem::take(&mut this.calendar_over_chat);
                // The entries' keys go on working.
                this.focus.focus(window, cx);
                if this.in_timeline() {
                    this.go_to_day(midnight(day), cx);
                } else {
                    this.go_to_week(midnight(day), cx);
                }
                this.keep_typing(typing, window, cx);
            }),
            cx.observe_in(&model, window, |this, _, window, cx| this.model_changed(window, cx)),
            cx.observe_window_appearance(window, |this, window, cx| {
                this.theme = Theme::for_appearance(window.appearance());
                crate::kit::sync_theme(window.appearance(), cx);
                let colors = input_colors(&this.theme);
                if let Some(chat) = &this.chat {
                    chat.input.update(cx, |i, cx| {
                        i.colors = colors;
                        cx.notify();
                    });
                }
                if let Some(edit) = &this.editing {
                    for input in edit.inputs() {
                        input.update(cx, |i, cx| {
                            i.colors = colors;
                            cx.notify();
                        });
                    }
                }
                cx.notify();
            }),
            // What had the keyboard was closed, say an editor by the title
            // bar's buttons: the entries' keys work again.
            cx.on_focus_lost(window, |this, window, cx| this.focus.focus(window, cx)),
            cx.on_release(move |_, cx| {
                release_model.update(cx, |model, cx| model.history_closed(cx));
            }),
        ];
        let this = cx.weak_entity();
        window.on_window_should_close(cx, move |_, cx| {
            this.update(cx, |this, cx| !this.warn_unsaved("Close", cx)).unwrap_or(true)
        });
        let selected = model.read(cx).sessions.first().map(|s| s.id);
        let mut this = Self {
            model,
            focus,
            theme: Theme::for_appearance(window.appearance()),
            selected,
            scroll: UniformListScrollHandle::new(),
            view: View::Table,
            diff_view: None,
            timeline: Timeline::new(),
            drafts: Drafts::default(),
            editing: None,
            adding: None,
            changing_task: None,
            period,
            calendar_over_chat: false,
            export_dates: None,
            chat: None,
            chat_requests: 0,
            unsent: String::new(),
            moved: HashMap::new(),
            merge: None,
            conflict: None,
            resolved: None,
            notice: None,
            confirm_delete: None,
            close_warned: false,
            leave_warned: None,
            _subscriptions: subscriptions,
        };
        if this.model.read(cx).settings.review_timeline {
            this.show_view(View::Timeline, window, cx);
        }
        // Opened by the picker's Add Time Entry.
        this.model_changed(window, cx);
        this
    }

    fn model_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.timeline_reload(cx);
        self.prune_drafts(cx);
        self.check_drag(cx);
        self.refresh_editor(cx);
        self.follow_conflict(cx);
        let (task, picking) =
            self.model.update(cx, |m, _| (m.entry_task.take(), m.picking_entry_task));
        if let Some(task) = task {
            self.entry_task_chosen(task, window, cx);
        } else if !picking && self.editing.is_none() {
            // The picker was closed without an answer.
            self.adding = None;
        }
        if !picking {
            self.changing_task = None;
        }
        cx.notify();
    }

    fn twelve_hour(&self, cx: &App) -> bool {
        self.model.read(cx).settings.twelve_hour
    }

    /// An entry of the week, or one that reaches into the timeline's day.
    fn entry(&self, id: i64, cx: &App) -> Option<SessionRecord> {
        self.sessions(cx).iter().chain(&self.timeline.entries).find(|s| s.id == id).cloned()
    }

    /// The day new entries go to: the timeline's, or the selected entry's.
    /// Without either today, or the first day of an earlier week.
    fn current_day(&self, cx: &App) -> Millis {
        if self.in_timeline() {
            return self.timeline.day;
        }
        if let Some(s) = self.selected_session(cx) {
            return day_start(s.span().start);
        }
        let (start, end) = self.model.read(cx).history_week();
        let today = day_start(now_ms());
        if (start..end).contains(&today) { today } else { start }
    }

    /// Why the times of an entry with this status can't be changed, if so.
    fn locked_notice(&self, status: SubmitStatus) -> Option<&'static str> {
        (!status.editable()).then_some(match status {
            SubmitStatus::Sending => "Being submitted right now",
            SubmitStatus::Updating => "Being updated right now",
            SubmitStatus::Deleting => "Being deleted right now",
            SubmitStatus::Conflict => RESOLVE_FIRST,
            _ => "Restore it first (⌫)",
        })
    }

    /// Whether there are changes that leaving would lose, saying so. Leaving
    /// again soon after goes on. The model may be locked here.
    pub(crate) fn warn_unsaved(&mut self, leave: &str, cx: &mut Context<Self>) -> bool {
        let n = self.drafts.len();
        let open = self.editing.as_ref().filter(|e| e.dirty(cx)).map(|e| e.contents(cx));
        if n == 0 && open.is_none() {
            return false;
        }
        let what = format!("{leave} {} {open:?}", self.drafts.contents());
        if self
            .leave_warned
            .as_ref()
            .is_some_and(|(at, warned)| now_ms() - at < LEAVE_AGAIN_MS && *warned == what)
        {
            return false;
        }
        self.leave_warned = Some((now_ms(), what));
        let what = match n {
            0 => "The open entry isn't saved".to_string(),
            1 => "1 change isn't saved".to_string(),
            n => format!("{n} changes aren't saved"),
        };
        self.notice = Some(format!("{what}. {leave} again to discard"));
        cx.notify();
        true
    }

    /// For what works on saved entries: whether there are none changed in the
    /// timeline and not saved, or a notice.
    fn times_saved(&mut self, cx: &mut Context<Self>) -> bool {
        if self.drafts.len() == 0 {
            return true;
        }
        let save = crate::keymap::token("review.save_times", " (", ")");
        self.notice = Some(format!("Save{save} or discard (esc) the changed times first"));
        cx.notify();
        false
    }

    /// Whether nothing about this entry waits to be saved, or a notice.
    fn entry_saved(&mut self, id: i64, cx: &mut Context<Self>) -> bool {
        let open = self.editing.as_ref().is_some_and(|e| e.target == editor::Target::Entry(id));
        (self.drafts.span(id).is_none() || self.times_saved(cx))
            && (!open || self.settle_editor(cx))
    }

    /// Whether nothing is unfinished: no preview waits and everything is saved.
    /// Asked before another week is shown, or saved entries are worked on.
    fn all_settled(&mut self, cx: &mut Context<Self>) -> bool {
        self.preview_settled(cx) && self.times_saved(cx) && self.settle_editor(cx)
    }

    /// Whether no preview waits for an answer, or a notice.
    fn preview_settled(&mut self, cx: &mut Context<Self>) -> bool {
        if self.previewing() {
            self.notice = Some(if self.conflict.is_some() {
                "Choose a version or close the conflict (esc) first".into()
            } else {
                PREVIEW_FIRST.into()
            });
            cx.notify();
            return false;
        }
        true
    }

    /// The edit being previewed, unless there are only problems to show.
    fn preview_plan(&self) -> Option<&Plan> {
        match &self.merge {
            Some(m) => Some(&m.plan),
            None => self.chat.as_ref()?.proposed(),
        }
    }

    /// Whether a merge, a conflict or an AI proposal is shown in place of the
    /// entries.
    fn previewing(&self) -> bool {
        self.merge.is_some()
            || self.conflict.is_some()
            || self.chat.as_ref().is_some_and(Chat::previews)
    }

    fn displayed_view(&self, cx: &App) -> View {
        let preference = self.model.read(cx).settings.diff_timeline;
        view_on_screen(self.view, self.previewing(), self.diff_view, preference)
    }

    /// Whether the title bar is about one day rather than a week.
    fn title_in_timeline(&self, cx: &App) -> bool {
        let week = self.week_preview_day().is_some();
        title_view(self.view, self.displayed_view(cx), week) == View::Timeline
    }

    fn switch_view(&mut self, _: &SwitchView, window: &mut Window, cx: &mut Context<Self>) {
        let to =
            if self.displayed_view(cx) == View::Timeline { View::Table } else { View::Timeline };
        self.show_view(to, window, cx);
    }

    /// esc: out of a drag, then of what isn't saved, then of the chat, then of
    /// the window.
    fn escape(&mut self, _: &EscapeTable, window: &mut Window, cx: &mut Context<Self>) {
        if self.cancel_drag(cx) {
            return;
        }
        if self.drafts.len() > 0 {
            self.discard_times(&DiscardTimes, window, cx);
        } else if self.chat.is_some() && self.export_dates.is_none() {
            self.chat_escape(&ChatEscape, window, cx);
        } else {
            self.close(&CloseHistory, window, cx);
        }
    }

    fn sessions<'a>(&self, cx: &'a App) -> &'a [SessionRecord] {
        &self.model.read(cx).sessions
    }

    fn selected_index(&self, cx: &App) -> Option<usize> {
        selected_row(self.sessions(cx), self.selected, self.resolved)
    }

    fn selected_session(&self, cx: &App) -> Option<SessionRecord> {
        if self.in_timeline() {
            // Only what is on screen, never the week's first.
            return self.timeline.entries.iter().find(|s| Some(s.id) == self.selected).cloned();
        }
        self.selected_index(cx).map(|ix| self.sessions(cx)[ix].clone())
    }

    fn move_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        let len = self.sessions(cx).len();
        if len == 0 {
            return;
        }
        // With nothing selected, to the first.
        let ix = self.selected_index(cx).map_or(0, |ix| ix as isize + delta);
        let ix = ix.clamp(0, len as isize - 1) as usize;
        self.selected = Some(self.sessions(cx)[ix].id);
        let item_ix = self.item_index(ix, cx);
        // One row less at the top, where the day's header stays.
        self.scroll.scroll_to_item_with_offset(item_ix, ScrollStrategy::Center, 1);
        self.notice = None;
        self.confirm_delete = None;
        self.sync_chat_day(None, cx);
        cx.notify();
    }

    /// Position of session `session_ix` in the day-grouped list.
    fn item_index(&self, session_ix: usize, cx: &App) -> usize {
        group_by_day(self.sessions(cx), day_start, &self.model.read(cx).settings.merge_rule())
            .iter()
            .position(|i| *i == Item::Session(session_ix))
            .unwrap_or(session_ix)
    }

    fn prev_week(&mut self, _: &PrevWeek, _: &mut Window, cx: &mut Context<Self>) {
        self.page_week(false, cx);
    }

    /// The title bar's ‹ and ›: weeks in the table, days in the timeline.
    fn page(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        let typing = self.typing_in_chat(window, cx);
        match (self.title_in_timeline(cx), forward) {
            (true, true) => self.next_day(&NextDay, window, cx),
            (true, false) => self.prev_day(&PrevDay, window, cx),
            (false, _) => self.page_week(forward, cx),
        }
        self.keep_typing(typing, window, cx);
    }

    fn next_week(&mut self, _: &NextWeek, _: &mut Window, cx: &mut Context<Self>) {
        self.page_week(true, cx);
    }

    /// Shows the previous or next week, selecting its newest entry. Stops at
    /// the current week.
    fn page_week(&mut self, forward: bool, cx: &mut Context<Self>) {
        if self.in_timeline() {
            let mut day = self.timeline.day;
            for _ in 0..7 {
                day = if forward { next_day(day) } else { day_start(day - 12 * HOUR) };
            }
            self.go_to_day(day, cx);
            return;
        }
        let model = self.model.read(cx);
        let monday = model.settings.week_starts_monday;
        let (start, end) = model.history_week();
        let target = if forward {
            if start >= week_start(now_ms(), monday) {
                self.notice = Some("Already on the current week".into());
                cx.notify();
                return;
            }
            end
        } else {
            prev_week(start, monday)
        };
        self.go_to_week(target, cx);
    }

    /// Shows the week starting at `start` in the table, unless something on
    /// this one is unfinished.
    fn go_to_week(&mut self, start: Millis, cx: &mut Context<Self>) {
        if start == self.model.read(cx).history_week().0 || !self.all_settled(cx) {
            return;
        }
        self.drafts = Drafts::default(); // and their undo steps
        self.model.update(cx, |m, cx| m.set_history_week(Some(start), cx));
        self.selected = self.sessions(cx).first().map(|s| s.id);
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        self.notice = None;
        self.confirm_delete = None;
        self.sync_chat_day(None, cx);
        cx.notify();
    }

    fn close(&mut self, _: &CloseHistory, window: &mut Window, cx: &mut Context<Self>) {
        if self.export_dates.is_some() {
            self.close_export(window, cx);
            return;
        }
        if self.warn_unsaved("Close", cx) {
            return;
        }
        let n = self.model.read(cx).unsubmitted;
        if n > 0 && !self.close_warned {
            self.close_warned = true;
            let what = if n == 1 { "change isn't" } else { "changes aren't" };
            let keys = crate::keymap::token("review.submit+review.submit_all", " (", " submits)");
            self.notice = Some(format!(
                "{n} {what} submitted yet{keys}. Close again to leave them for later"
            ));
            cx.notify();
            return;
        }
        window.remove_window();
    }

    fn select_next(&mut self, _: &SelectNext, _: &mut Window, cx: &mut Context<Self>) {
        if self.in_timeline() {
            self.select_in_day(true, cx);
        } else {
            self.move_selection(1, cx);
        }
    }

    fn select_prev(&mut self, _: &SelectPrev, _: &mut Window, cx: &mut Context<Self>) {
        if self.in_timeline() {
            self.select_in_day(false, cx);
        } else {
            self.move_selection(-1, cx);
        }
    }

    fn toggle_billable(&mut self, _: &ToggleBillable, _: &mut Window, cx: &mut Context<Self>) {
        if !self.preview_settled(cx) {
            return;
        }
        let Some(s) = self.selected_session(cx) else {
            return;
        };
        if let Some(why) = self.locked_notice(s.status) {
            self.notice = Some(why.into());
        } else if self.model.update(cx, |m, cx| m.set_billable(s.id, !s.billable, cx)) {
            self.notice = Some(billable_notice(!s.billable, s.provider == LOCAL_PROVIDER).into());
            // Quarter's own change is no change underneath the open entry.
            if let Some(edit) = &mut self.editing
                && edit.target == editor::Target::Entry(s.id)
                && let Some(saved) = &mut edit.saved
            {
                saved.billable = !s.billable;
            }
        } else {
            self.notice = Some("This entry can't be changed right now".into());
        }
        cx.notify();
    }

    /// Opens the export bar, or goes back to it. Browsers can't save the file.
    fn open_export(&mut self, _: &Export, window: &mut Window, cx: &mut Context<Self>) {
        if !CAN_EXPORT {
            return;
        }
        if let Some(dates) = &self.export_dates {
            dates.focus_handle(cx).focus(window, cx);
            return;
        }
        if !self.settle_editor(cx) {
            return;
        }
        let (start, end) = self.model.read(cx).history_week();
        let [first, last] =
            [start, end - 1].map(|time| format::local_days(time, utc_offset_secs(time)));
        let model = self.model.clone();
        let dates = cx.new(|cx| DatePopup::range(model, first, last, window, cx));
        dates.focus_handle(cx).focus(window, cx);
        self.export_dates = Some(dates);
        self.notice = None;
        cx.notify();
    }

    fn close_export(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.export_dates = None;
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn export_csv(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((start, end)) = self.export_dates.as_ref().and_then(|d| d.read(cx).value()) else {
            return;
        };
        let sessions =
            self.model.read(cx).store.sessions_between(midnight(start), midnight(end + 1));
        let sessions = match sessions {
            Ok(sessions) => sessions,
            Err(error) => {
                self.notice = Some(format!("Could not read time logs: {error}"));
                cx.notify();
                return;
            }
        };
        let directory = std::env::var_os("HOME")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let filename =
            format!("quarter-{}-to-{}.csv", format::iso_date(start), format::iso_date(end));
        let dialog = cx.prompt_for_new_path(&directory, Some(&filename));
        self.close_export(window, cx);
        self.notice = None;
        cx.spawn(async move |this, cx| {
            let result = match dialog.await {
                Ok(Ok(Some(path))) => {
                    let (csv, count) = time_logs_csv(&sessions);
                    cx.background_spawn(async move {
                        std::fs::write(path, csv).map(|()| count).map_err(|e| e.to_string())
                    })
                    .await
                }
                Ok(Ok(None)) => return,
                Ok(Err(error)) => Err(error.to_string()),
                Err(error) => Err(error.to_string()),
            };
            let _ = this.update(cx, |this, cx| {
                this.notice = Some(match result {
                    Ok(1) => "Exported 1 time log.".into(),
                    Ok(count) => format!("Exported {count} time logs."),
                    Err(error) => format!("CSV export failed: {error}"),
                });
                cx.notify();
            });
        })
        .detach();
    }

    fn render_export(&self, dates: &Entity<DatePopup>, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        div()
            .key_context(EDIT_CONTEXT)
            .on_action(cx.listener(|this, _: &CancelEdit, window, cx| {
                cx.stop_propagation();
                this.close_export(window, cx);
            }))
            .on_action(cx.listener(|this, _: &SaveEdit, window, cx| {
                cx.stop_propagation();
                this.export_csv(window, cx);
            }))
            // The dates are the only field.
            .on_action(|_: &NextField, _, cx| cx.stop_propagation())
            .on_action(|_: &PrevField, _, cx| cx.stop_propagation())
            .flex()
            .flex_wrap()
            .items_center()
            .gap_3()
            .px_4()
            .py_2()
            .bg(theme.surface)
            .border_t_1()
            .border_color(theme.border)
            .text_size(px(13.))
            .child("Export")
            .child(dates.clone())
            .child(
                Button::new("cancel-export")
                    .small()
                    .ghost()
                    .label("Cancel")
                    .on_click(cx.listener(|this, _, window, cx| this.close_export(window, cx))),
            )
            .child(
                Button::new("save-export")
                    .small()
                    .primary()
                    .label("Save CSV…  ↵")
                    .on_click(cx.listener(|this, _, window, cx| this.export_csv(window, cx))),
            )
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(theme.muted)
                    .child("Space Change dates · esc Cancel"),
            )
    }

    fn submit(&mut self, _: &Submit, _: &mut Window, cx: &mut Context<Self>) {
        if !self.all_settled(cx) {
            return;
        }
        let Some(s) = self.selected_session(cx) else {
            return;
        };
        if s.provider == LOCAL_PROVIDER {
            self.notice = Some("This entry is saved locally.".into());
            cx.notify();
            return;
        }
        self.notice = match s.status {
            st if st.to_submit() && s.billable_ms > 0 => {
                self.model.update(cx, |m, cx| m.submit(&[s.id], cx));
                None
            }
            SubmitStatus::Draft | SubmitStatus::Failed => {
                Some("Nothing to submit: billable time is 0".into())
            }
            SubmitStatus::Queued | SubmitStatus::Sending => Some("Already queued".into()),
            SubmitStatus::Resync | SubmitStatus::Updating => Some("Already updating".into()),
            // Billable 0: can't happen once sent.
            SubmitStatus::Edited
            | SubmitStatus::UpdateFailed
            | SubmitStatus::MarkedDelete
            | SubmitStatus::DeleteFailed => None,
            SubmitStatus::Delete | SubmitStatus::Deleting => {
                Some(being_deleted(s.status, held_reason(&self.model.read(cx).store, &s)))
            }
            SubmitStatus::Sent => Some("Already submitted".into()),
            SubmitStatus::Discarded => Some("Discarded. Restore it first (⌫)".into()),
            SubmitStatus::Superseded => None,
            SubmitStatus::Conflict => Some(RESOLVE_FIRST.into()),
        };
        cx.notify();
    }

    /// An entry that only reaches into the timeline's day counts where it
    /// starts: those from here on are the ones of the day or week shown.
    fn shown_from(&self) -> Millis {
        if self.in_timeline() { self.timeline.day } else { Millis::MIN }
    }

    fn submit_all(&mut self, _: &SubmitAll, _: &mut Window, cx: &mut Context<Self>) {
        if !self.all_settled(cx) {
            return;
        }
        // What is on screen: the week, or the day.
        let shown = if self.in_timeline() { &self.timeline.entries } else { self.sessions(cx) };
        let from = self.shown_from();
        let shown: Vec<&SessionRecord> =
            shown.iter().filter(|s| self.shown_span(s).start >= from).collect();
        let conflicts = shown.iter().filter(|s| s.status == SubmitStatus::Conflict).count();
        let ids: Vec<i64> = shown
            .iter()
            .filter(|s| s.provider != LOCAL_PROVIDER && s.status.to_submit() && s.billable_ms > 0)
            .map(|s| s.id)
            .collect();
        let notice = submit_all_notice(ids.len(), conflicts, self.in_timeline());
        if !ids.is_empty() {
            self.model.update(cx, |m, cx| m.submit(&ids, cx));
        }
        self.notice = Some(notice);
        cx.notify();
    }

    fn unqueue(&mut self, _: &Unqueue, _: &mut Window, cx: &mut Context<Self>) {
        if !self.preview_settled(cx) {
            return;
        }
        let Some(s) = self.selected_session(cx) else {
            return;
        };
        if !self.entry_saved(s.id, cx) {
            return;
        }
        let web = self.model.read(cx).provider.as_ref().map_or("the provider", |p| p.web_name());
        self.notice = match s.status {
            SubmitStatus::Queued => {
                self.model.update(cx, |m, cx| m.unqueue(&[s.id], cx));
                None
            }
            // Submitted but not gone out: stage it again (U again reverts).
            SubmitStatus::Resync | SubmitStatus::Delete => {
                self.model.update(cx, |m, cx| m.unqueue(&[s.id], cx));
                Some(format!(
                    "Not submitted{}",
                    crate::keymap::token("review.unqueue", ", ", " again reverts it")
                ))
            }
            SubmitStatus::Edited
            | SubmitStatus::UpdateFailed
            | SubmitStatus::MarkedDelete
            | SubmitStatus::DeleteFailed => {
                if self.model.update(cx, |m, cx| m.revert(s.id, cx)) {
                    let sent = self.entry(s.id, cx).is_none_or(|s| s.status == SubmitStatus::Sent);
                    let less =
                        s.remote_values.as_ref().map_or(0, |v| s.billable_ms - v.billable_ms);
                    let notice = if sent {
                        format!("Reverted to what {web} has")
                    } else {
                        format!("Reverted. Making sure {web} has it")
                    };
                    Some(if less > 0 {
                        format!("{notice}, {} less", format::hm(less))
                    } else {
                        notice
                    })
                } else {
                    let moved = s
                        .remote_values
                        .as_ref()
                        .is_some_and(|v| v.started_at.is_some_and(|t| t != s.submit_start));
                    let merged = self.model.read(cx).store.revert_would_drop_time(s.id);
                    Some(if moved || merged.unwrap_or(false) {
                        format!(
                            "A time edit {}{}",
                            if moved { "moved this entry" } else { "needs this time" },
                            ". Review the time edit; undo or redo it if available"
                        )
                    } else {
                        format!("Can't revert: what {web} has wasn't recorded")
                    })
                }
            }
            SubmitStatus::Sending if s.error.is_some() => s.error.clone(),
            SubmitStatus::Sending | SubmitStatus::Updating | SubmitStatus::Deleting => {
                Some("Being sent right now".into())
            }
            SubmitStatus::Conflict => Some(RESOLVE_FIRST.into()),
            _ => None,
        };
        cx.notify();
    }

    fn discard_or_restore(&mut self, _: &DiscardOrRestore, _: &mut Window, cx: &mut Context<Self>) {
        if !self.preview_settled(cx) {
            return;
        }
        let Some(s) = self.selected_session(cx) else {
            return;
        };
        if !self.entry_saved(s.id, cx) {
            return;
        }
        self.notice = match s.status {
            SubmitStatus::Discarded => {
                self.model.update(cx, |m, cx| m.restore(&[s.id], cx));
                None
            }
            SubmitStatus::MarkedDelete | SubmitStatus::Delete | SubmitStatus::DeleteFailed => {
                self.model.update(cx, |m, cx| m.restore(&[s.id], cx));
                let web = self.model.read(cx).web_name();
                Some(kept_notice(s.error.is_some(), web))
            }
            st if st.local() => {
                self.model.update(cx, |m, cx| m.discard(&[s.id], cx));
                None
            }
            // Staged: ⌫ marks it, S deletes it.
            SubmitStatus::Sent
            | SubmitStatus::Edited
            | SubmitStatus::Resync
            | SubmitStatus::UpdateFailed
                if !self.model.read(cx).settings.auto_submit =>
            {
                let web =
                    self.model.read(cx).provider.as_ref().map_or("the provider", |p| p.web_name());
                self.model.update(cx, |m, cx| m.discard(&[s.id], cx));
                let submit =
                    crate::keymap::token("review.submit", "", &format!(" deletes it from {web}, "));
                Some(format!("Marked for deletion. {submit}⌫ keeps it"))
            }
            // Auto-submit: deleting remote time takes a second ⌫, the first
            // only arms it.
            SubmitStatus::Sent
            | SubmitStatus::Edited
            | SubmitStatus::Resync
            | SubmitStatus::UpdateFailed => {
                let web =
                    self.model.read(cx).provider.as_ref().map_or("the provider", |p| p.web_name());
                if self.armed_delete() == Some(s.id) {
                    self.confirm_delete = None;
                    self.model.update(cx, |m, cx| m.discard(&[s.id], cx));
                    Some(format!("Deleting it from {web}…"))
                } else {
                    self.confirm_delete = Some((s.id, now_ms()));
                    let id = s.id;
                    cx.spawn(async move |this, cx| {
                        cx.background_executor()
                            .timer(std::time::Duration::from_millis(CONFIRM_DELETE_MS as u64))
                            .await;
                        let _ = this.update(cx, |this, cx| {
                            if this.confirm_delete.is_some_and(|(armed, _)| armed == id) {
                                this.confirm_delete = None;
                                if this.notice.as_deref().is_some_and(|n| n.contains("⌫ again")) {
                                    this.notice = None;
                                }
                                cx.notify();
                            }
                        });
                    })
                    .detach();
                    Some(format!("Already submitted. Press ⌫ again to delete it from {web}"))
                }
            }
            SubmitStatus::Deleting => Some("Being deleted right now".into()),
            // Waiting to be tried again: why.
            SubmitStatus::Sending if s.error.is_some() => {
                let web = self.model.read(cx).web_name();
                self.model.update(cx, |m, cx| m.discard(&[s.id], cx));
                Some(format!("Discarded here. It may still be in {web} in its original account"))
            }
            SubmitStatus::Conflict => Some(RESOLVE_FIRST.into()),
            _ => Some("Being submitted right now. Try again in a moment".into()),
        };
        cx.notify();
    }

    /// `M`: previews merging the selected draft with the consecutive
    /// same-task drafts close to it.
    fn merge(&mut self, _: &Merge, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(why) = self.chat.as_ref().and_then(Chat::merge_waits) {
            self.notice = Some(why.into());
            cx.notify();
            return;
        }
        if !self.times_saved(cx) || !self.settle_editor(cx) {
            return;
        }
        let Some(sel) = self.selected_session(cx) else { return };
        if sel.status == SubmitStatus::Conflict {
            self.notice = Some(RESOLVE_FIRST.into());
            cx.notify();
            return;
        }
        let rule = self.model.read(cx).settings.merge_rule();
        let ids = merge_run(self.sessions(cx), sel.id, day_start, &rule);
        if ids.len() < 2 {
            self.notice = Some("Nothing close enough to merge with".into());
            cx.notify();
            return;
        }
        let model = self.model.read(cx);
        let first = ids[0];
        let start =
            model.sessions.iter().find(|s| s.id == first).map_or(sel.span(), |s| s.span()).start;
        let count = ids.len();
        let day = model.review_day(day_start(sel.span().start));
        let merge: timeedit::Op = timeedit::Op::Merge { entries: ids, note: None };
        match model.plan_edit(&day, &[merge]) {
            Ok(plan) => {
                self.notice = None;
                self.diff_view = None;
                self.merge = Some(PendingMerge { plan, count, selected: sel.id, start });
            }
            Err(problems) => self.notice = Some(problems.join("; ")),
        }
        cx.notify();
    }

    /// ↵ in the merge preview.
    fn merge_apply(&mut self, _: &MergeApply, _: &mut Window, cx: &mut Context<Self>) {
        let Some(m) = self.merge.take() else { return };
        let summary = format!("Merged {} entries", m.count);
        let result = self
            .model
            .update(cx, |model, cx| model.apply_time_edit("merge", &summary, &m.plan, cx));
        self.notice = Some(match result {
            Ok(()) => {
                self.drafts = Drafts::default(); // ⌘Z is for this edit now
                let before = self.selected;
                self.select_after_edit(Some(m.selected), &m.plan, day_start(m.start), cx);
                self.show_selected(before, cx);
                self.settle_chat_day(cx);
                undoable(&summary)
            }
            Err(e) => e,
        });
        cx.notify();
    }

    /// esc in the merge preview.
    fn merge_cancel(&mut self, _: &MergeCancel, _: &mut Window, cx: &mut Context<Self>) {
        self.merge = None;
        self.notice = None;
        cx.notify();
    }

    /// Gives `answer` to the suggestion shown in the strip.
    fn answer_suggestion(
        &mut self,
        answer: impl FnOnce(
            &mut AppModel,
            &ReviewSuggestion,
            &mut Context<AppModel>,
        ) -> Result<String, String>,
        cx: &mut Context<Self>,
    ) {
        if !self.all_settled(cx) {
            return;
        }
        let Some(item) = self.model.read(cx).review_items().into_iter().next() else { return };
        let result = self.model.update(cx, |m, cx| answer(m, &item.suggestion, cx));
        self.notice = Some(match result {
            Ok(summary) => {
                self.drafts = Drafts::default(); // ⌘Z is for this edit now
                undoable(&summary)
            }
            Err(e) => e,
        });
        cx.notify();
    }

    /// `A`: move the suggested time, or add it as a draft.
    fn accept_suggestion(&mut self, _: &AcceptSuggestion, _: &mut Window, cx: &mut Context<Self>) {
        self.answer_suggestion(AppModel::apply_suggestion, cx);
    }

    /// `N`: hide the suggestion for good.
    fn dismiss_suggestion(
        &mut self,
        _: &DismissSuggestion,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.answer_suggestion(AppModel::dismiss_suggestion, cx);
    }

    /// `⇧N`: hide the suggestion and stop making that match.
    fn reject_suggestion(&mut self, _: &RejectSuggestion, _: &mut Window, cx: &mut Context<Self>) {
        self.answer_suggestion(AppModel::reject_suggestion, cx);
    }

    fn render_suggestion(
        &self,
        item: &ReviewItem,
        more: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.theme;
        let model = self.model.read(cx);
        let s = &item.suggestion;
        let when = |ts| model.settings.time(ts);
        let day = format::local_day_label(s.start, utc_offset_secs(s.start));
        let project = model
            .catalog
            .project(s.project)
            .map_or_else(|| "a project".to_string(), |p| p.name.clone());
        let span = format!("{day} {}–{}", when(s.start), when(s.end));
        let (mut text, verb) = match s.kind {
            SuggestionKind::Untracked => (
                format!(
                    "You appear to have worked on {project} ({}) {span} without a timer",
                    s.label
                ),
                "add",
            ),
            SuggestionKind::Misclassified { tracked, .. } => {
                let other = model.catalog.project(tracked).map_or("another project", |p| &p.name);
                (
                    format!("{span} was tracked on {other}, but {} points to {project}", s.label),
                    "move",
                )
            }
        };
        if let Some(task) = item.apply_to {
            text.push_str(&format!(" · {verb} to “{}”?", model.task_label(task).0));
        }
        let can_apply = item.apply_to.is_some();
        let apply = crate::keymap::label("review.accept_suggestion", cx);
        let dismiss = crate::keymap::label("review.dismiss_suggestion", cx);
        let reject = crate::keymap::label("review.reject_suggestion", cx);
        let button = |id: &'static str, name: &str, key: &str| {
            let label = if key.is_empty() { name.to_string() } else { format!("{name}  {key}") };
            div()
                .id(id)
                .button(&format!("{name} suggestion"), key)
                .flex_none()
                .h(px(22.))
                .px_2()
                .flex()
                .items_center()
                .rounded(px(6.))
                .border_1()
                .border_color(theme.border)
                .bg(theme.bg)
                .text_size(px(12.))
                .cursor_pointer()
                .child(label)
        };
        div()
            .flex_none()
            .px(px(PAD_X))
            .py_2()
            .flex()
            .items_center()
            .gap_3()
            .border_b_1()
            .border_color(theme.border)
            .bg(theme.surface)
            .text_size(px(12.))
            .child(div().flex_none().text_color(theme.accent).child("◆"))
            .child(div().id("suggestion").says(text.clone()).flex_1().min_w_0().child(text))
            .when(more > 0, |d| {
                d.child(div().flex_none().text_color(theme.faint).child(format!("+{more} more")))
            })
            .when(can_apply, |d| {
                d.child(button("accept-suggestion", "Apply", &apply).on_click(cx.listener(
                    |this, _, window, cx| this.accept_suggestion(&AcceptSuggestion, window, cx),
                )))
            })
            .child(button("dismiss-suggestion", "Dismiss", &dismiss).on_click(cx.listener(
                |this, _, window, cx| this.dismiss_suggestion(&DismissSuggestion, window, cx),
            )))
            .child(button("reject-suggestion", "Reject", &reject).on_click(cx.listener(
                |this, _, window, cx| this.reject_suggestion(&RejectSuggestion, window, cx),
            )))
            .into_any_element()
    }

    /// `T`: comments and completion for the selected entry's task.
    fn open_task(&mut self, _: &OpenTask, _: &mut Window, cx: &mut Context<Self>) {
        if !self.preview_settled(cx) {
            return;
        }
        if let Some(s) = self.selected_session(cx).filter(|s| s.provider != LOCAL_PROVIDER) {
            self.model.update(cx, |m, cx| m.open_task(s.task_id, cx));
        }
    }

    fn undo_edit(&mut self, _: &UndoEdit, _: &mut Window, cx: &mut Context<Self>) {
        if self.drafts.undo() {
            self.notice = None;
            self.prune_drafts(cx);
            cx.notify();
            return;
        }
        let held = self.selected.and_then(|id| self.entry(id, cx));
        let edit = self.latest_edit(cx);
        let (outcome, msg) = self.model.update(cx, |m, cx| m.undo_review(cx));
        self.follow_undo(outcome, edit, held, cx);
        self.notice = Some(msg);
        cx.notify();
    }

    fn redo_edit(&mut self, _: &RedoEdit, _: &mut Window, cx: &mut Context<Self>) {
        if self.drafts.redo() {
            self.notice = None;
            self.prune_drafts(cx);
            cx.notify();
            return;
        }
        let held = self.selected.and_then(|id| self.entry(id, cx));
        let (outcome, msg) = self.model.update(cx, |m, cx| m.redo_review(cx));
        let edit = self.latest_edit(cx);
        self.follow_undo(outcome, edit, held, cx);
        self.notice = Some(msg);
        cx.notify();
    }

    /// The proposal in place of the table: removed rows struck through, new
    /// rows highlighted. In place of the timeline: the day before and after.
    fn render_preview(
        &self,
        plan: Option<&Plan>,
        problems: &[String],
        hint: String,
        day: Millis,
        scroll: &ScrollHandle,
        window: &Window,
        cx: &App,
    ) -> AnyElement {
        let theme = &self.theme;
        let model = self.model.read(cx);
        let rounding = model.settings.rounding;
        let twelve_hour = model.settings.twelve_hour;
        // Fits "12:10 PM–12:55 PM" / "12:10–12:55".
        let range_width = if twelve_hour { 136. } else { 96. };
        let mut list = div()
            .id("preview")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(scroll)
            .flex()
            .flex_col();
        let header = |text: String, color: Hsla| preview_header(text, color, theme);
        let week = self.week_preview_day().is_some();
        if let Some(plan) = plan {
            let mut headers = vec![header(hint, theme.accent)];
            // What submitting does to entries already in the provider.
            let web = model.provider.as_ref().map_or("the provider", |p| p.web_name());
            let count =
                |e: RemoteEffect| plan.preview.iter().filter(|r| r.remote == Some(e)).count();
            let (updates, logs, deletes) = (
                count(RemoteEffect::Update),
                count(RemoteEffect::Log),
                count(RemoteEffect::Delete),
            );
            if says_remote(plan) {
                let mut parts = Vec::new();
                if updates > 0 {
                    parts.push(format!("{updates} updated"));
                }
                if logs > 0 {
                    parts.push(format!("{logs} added"));
                }
                if deletes > 0 {
                    parts.push(format!("{deletes} deleted"));
                }
                let when = if model.settings.auto_submit { "Applying" } else { "Once submitted" };
                let text = format!("{when}, in {web}: {}", parts.join(" · "));
                headers.push(header(text, theme.muted));
            }
            let problems = problem_lines("Some of it couldn't be used:", problems, theme);
            if self.displayed_view(cx) == View::Timeline {
                return div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    .children(headers.into_iter().map(|h| h.flex_none()))
                    .children(problems)
                    .children(week.then(|| self.render_steps(plan, day, cx)))
                    .child(self.render_diff(plan, day, week, scroll, window, cx))
                    .into_any_element();
            }
            list = list.children(headers).children(problems);
            let today = day_start(now_ms());
            let tasks: Vec<TaskId> = plan.preview.iter().map(|r| r.task_id).collect();
            for (row, line) in diff::lines(plan, week).into_iter().enumerate() {
                let (ix, old) = match line {
                    diff::Line::Day(on) => {
                        let (label, summary) = (day_label(on, today), diff::changes_on(plan, on));
                        let row = header_row(on, label, summary, true, theme).flex_none();
                        list = list.child(row);
                        continue;
                    }
                    diff::Line::Unchanged(n) => {
                        let text = format!("{n} unchanged");
                        let line = div()
                            .id(("unchanged", row))
                            .says(text.clone())
                            .flex_none()
                            .px(px(PAD_X))
                            .py_1p5()
                            .text_size(px(12.))
                            .text_color(theme.muted)
                            .child(text);
                        list = list.child(line);
                        continue;
                    }
                    diff::Line::Row(ix) => (ix, None),
                    diff::Line::Changed { old, new } => (new, Some(&plan.preview[old])),
                };
                let r = &plan.preview[ix];
                let (name, project) = model.task_label(r.task_id);
                let dur = r.ended_at - r.started_at;
                let billable = r.billable_ms.unwrap_or_else(|| rounding.apply(dur));
                let differences = old.map_or_else(Vec::new, |old| {
                    with_words(model, &tasks, |words| diff::differences(old, r, words))
                });
                // Its line beneath has both descriptions.
                let described = differences.iter().any(|(what, ..)| *what == "Description");
                let note = if described { String::new() } else { r.note.clone() };
                let differences: Vec<String> =
                    differences.iter().map(|(what, a, b)| format!("{what}: {a} → {b}")).collect();
                let (mark, color) = match r.change {
                    _ if old.is_some() => ("~", theme.accent),
                    RowChange::New => ("+", theme.accent),
                    RowChange::Removed => ("−", theme.faint),
                    RowChange::Unchanged => (" ", theme.muted),
                };
                let deleted = old.is_some_and(|old| old.remote == Some(RemoteEffect::Delete));
                let (effect, effect_color) = match r.remote {
                    Some(RemoteEffect::Log) if deleted => ("logs again", theme.danger),
                    Some(RemoteEffect::Update) => ("updates", theme.accent),
                    Some(RemoteEffect::Log) => ("new entry", theme.muted),
                    Some(RemoteEffect::Delete) => ("deletes", theme.danger),
                    None => ("", theme.muted),
                };
                let times = clock_range((r.started_at, r.ended_at), utc_offset_secs, twelve_hour);
                let spoken = spoken_list(&[
                    match r.change {
                        _ if old.is_some() => "Changed",
                        RowChange::New => "New",
                        RowChange::Removed => "Removed",
                        RowChange::Unchanged => "Unchanged",
                    },
                    &times,
                    &name,
                    &project,
                    &note,
                    &format!("billable {}", format::human(billable)),
                    effect,
                    &differences
                        .iter()
                        .map(|d| d.replace('→', "to"))
                        .collect::<Vec<_>>()
                        .join(", "),
                ]);
                let label = div()
                    .w(px(72.))
                    .flex_none()
                    .text_size(px(11.))
                    .text_color(effect_color)
                    .text_decoration_none()
                    .child(effect);
                list = list.child(self.preview_row(
                    ix,
                    PreviewLine {
                        change: r.change,
                        mark,
                        mark_color: color,
                        date: None,
                        times,
                        name,
                        project,
                        note,
                        differences,
                        label,
                        spoken,
                        ms: Some(dur),
                        billable_ms: billable,
                        by_hand: r.billable_ms.is_some(),
                        billable: true,
                    },
                    range_width,
                ));
            }
        }
        // Alone; beside a plan they are at its top.
        if plan.is_none() {
            let title = "The proposal couldn't be used. Rephrase or add detail:";
            list = list.children(problem_lines(title, problems, theme));
        }
        crate::scroll::with_bar(list, scroll, window, cx).into_any_element()
    }

    /// One entry in a preview's list.
    fn preview_row(&self, ix: usize, line: PreviewLine, range_width: f32) -> AnyElement {
        let theme = &self.theme;
        let removed = line.change == RowChange::Removed;
        let row = table_row()
            // With the border beneath it.
            .h(px(ROW_HEIGHT - 1.))
            // Struck through part by part, to leave `line.label` to its caller.
            .when(removed, |d| d.text_color(theme.faint))
            .child(
                div()
                    .w(px(12.))
                    .flex_none()
                    .when(removed, |d| d.line_through())
                    .text_color(line.mark_color)
                    .child(line.mark),
            )
            .child(
                div()
                    .w(px(range_width))
                    .flex_none()
                    .when(removed, |d| d.line_through())
                    .when_some(line.date, |d, date| d.child(div().text_size(px(11.)).child(date)))
                    .child(line.times),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .when(removed, |d| d.line_through())
                    .child(div().ellipsize().child(format!("{}  ·  {}", line.name, line.project)))
                    .when(!line.note.is_empty(), |d| {
                        d.child(
                            div()
                                .ellipsize()
                                .text_size(px(12.))
                                .when(!removed, |d| d.text_color(theme.muted))
                                .child(line.note.replace('\n', " ")),
                        )
                    }),
            )
            .child(line.label)
            .when_some(line.ms, |d, ms| {
                let cell = div().w(px(64.)).flex_none().text_right();
                d.child(cell.when(removed, |d| d.line_through()).child(format::human(ms)))
            })
            .child(
                div()
                    .w(px(72.))
                    .flex_none()
                    .text_right()
                    .font_weight(FontWeight::MEDIUM)
                    .when(removed, |d| d.line_through())
                    .when(line.by_hand && !removed, |d| d.text_color(theme.accent))
                    // Logged, but not billed.
                    .when(!line.billable, |d| d.text_color(theme.faint).line_through())
                    .child(format::human(line.billable_ms)),
            );
        let differences = line.differences.into_iter().map(|difference| {
            // Under the times. Wraps: what changes is never cut.
            div().pl(px(PAD_X + 12. + GAP)).pr(px(PAD_X)).child(difference)
        });
        let many = differences.len() > 0;
        div()
            .id(("change", ix))
            .says(line.spoken)
            .w_full()
            .flex_none()
            .border_b_1()
            .border_color(theme.border)
            .text_size(px(13.))
            .when(line.change == RowChange::New, |d| d.bg(theme.row_selected))
            .child(row)
            .when(many, |d| {
                d.child(
                    div().pb_2().flex().flex_col().gap_1().text_size(px(12.)).children(differences),
                )
            })
            .into_any_element()
    }

    /// The bottom line: the message, whole at any width, as many of the actions
    /// as fit beside it, and "More" with the others. A message that needs the
    /// line replaces them, and only one longer than that makes the footer
    /// taller, so the table keeps its height while the selection moves.
    fn render_footer(
        &self,
        message: String,
        color: Hsla,
        hints: Vec<Hint>,
        width: f32,
        window: &Window,
    ) -> AnyElement {
        let theme = &self.theme;
        let hint_width = |text: &str| text_width(text, HINT_TEXT, window) + 2. * HINT_PAD_X;
        let more = hints.iter().any(|h| h.rank.is_none());
        let mut room = width - 2. * PAD_X - GAP - text_width(&message, BAR_TEXT, window);
        if more {
            room -= hint_width(MORE) + HINT_GAP;
        }
        let sizes: Vec<(u8, f32)> =
            hints.iter().filter_map(|h| Some((h.rank?, hint_width(&h.text())))).collect();
        let mut fits = fit_hints(&sizes, room).into_iter();
        let (shown, hidden): (Vec<Hint>, Vec<Hint>) =
            hints.into_iter().partition(|h| h.rank.is_some() && fits.next().unwrap_or(false));
        let hidden: Vec<(SharedString, Box<dyn Action>)> =
            hidden.into_iter().filter_map(|h| Some((h.name, h.action?))).collect();
        let table = self.focus.clone();
        div()
            .min_h(px(32.))
            .flex_none()
            .px(px(PAD_X))
            .py(px(5.))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(GAP))
            .border_t_1()
            .border_color(theme.border)
            .bg(theme.surface)
            .text_size(px(BAR_TEXT))
            .child(
                div()
                    // Its own id per message, so each starts scrolled to the top.
                    .id(SharedString::from(message.clone()))
                    .announces(message.clone())
                    .min_w_0()
                    .max_h(px(MAX_MESSAGE))
                    .overflow_y_scroll()
                    .text_color(color)
                    .child(message),
            )
            .child(
                div()
                    .flex_none()
                    .flex()
                    .items_center()
                    .gap(px(HINT_GAP))
                    .children(shown.into_iter().map(|hint| {
                        match hint.action {
                            Some(action) => {
                                key_button(&hint.key, hint.name.clone(), action, &self.focus, theme)
                                    .into_any_element()
                            }
                            None => key_text(hint.text(), theme).into_any_element(),
                        }
                    }))
                    .when(more, |d| {
                        d.child(
                            Button::new("more")
                                .ghost()
                                .h(px(22.))
                                .px(px(HINT_PAD_X))
                                .rounded(px(4.))
                                .bg(theme.kbd_bg)
                                // A label would be in the button's own size.
                                .child(
                                    div()
                                        .text_size(px(HINT_TEXT))
                                        .text_color(theme.muted)
                                        .child(MORE),
                                )
                                .accessibility_label("More actions")
                                .on_click(crate::a11y::press)
                                .dropdown_menu_with_anchor(
                                    Anchor::BottomRight,
                                    move |menu, _, _| {
                                        // The menu shows their keys, and gives
                                        // the table the focus to run them.
                                        let menu = menu.action_context(table.clone());
                                        hidden.iter().fold(menu, |menu, (name, action)| {
                                            menu.item(
                                                PopupMenuItem::new(name.clone())
                                                    .action(action.boxed_clone()),
                                            )
                                        })
                                    },
                                ),
                        )
                    }),
            )
            .into_any_element()
    }
}

impl Focusable for HistoryView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

fn input_colors(theme: &Theme) -> InputColors {
    InputColors {
        text: theme.text,
        placeholder: theme.faint,
        cursor: theme.accent,
        selection: theme.selection,
    }
}

fn utc_offset_ms(ts: Millis) -> Millis {
    Millis::from(utc_offset_secs(ts)) * SECOND
}

/// Local midnight after the one `day` is.
fn next_day(day: Millis) -> Millis {
    // Past the end of a 25-hour day, and within the day after a 23-hour one.
    day_start(day + 30 * HOUR)
}

/// The footer under a held deletion; `unqueue`: the key that takes it back.
fn held_footer(reason: String, unqueue: &str) -> String {
    if unqueue.is_empty() { reason } else { format!("{reason}, {unqueue} takes it back") }
}

/// What ⌫ says on taking a deletion back. `failed`: a request for it got no
/// answer or was refused, so it isn't certain the entry is still there.
fn kept_notice(failed: bool, web: &str) -> String {
    if failed {
        format!("Kept. If {web} already deleted it, it shows as discarded once that is read")
    } else {
        format!("Kept. It stays in {web}")
    }
}

/// What S says of a deletion that is on its way.
fn being_deleted(status: SubmitStatus, held: Option<String>) -> String {
    match status {
        // ⌫ is refused while the request is out.
        SubmitStatus::Deleting => "Being deleted".into(),
        _ => format!("{}. ⌫ keeps it", held.as_deref().unwrap_or("Being deleted")),
    }
}

/// `other`: the task and start of an entry the deletion waits for, which may
/// be on another day.
fn held_notice(held: Held, other: Option<(&str, Millis)>) -> String {
    let other = other.map(|(task, start)| {
        let task = if task.is_empty() { "Project time" } else { task };
        let day = format::local_day_label(start, utc_offset_secs(start));
        format!("“{}” on {day}", crate::model::truncate(task, MAX_QUOTE))
    });
    match (held, other) {
        (Held::Conflict, Some(other)) => {
            format!("Deleted once the conflict in {other} is resolved")
        }
        (Held::Conflict, None) => "Deleted once the conflict in the same edit is resolved".into(),
        (Held::Stuck, other) => {
            let other = other.as_deref().unwrap_or("the other entry from the same edit");
            format!("Deleted once {other} is submitted or fixed")
        }
        (Held::Unsent, other) => {
            let other = other.as_deref().unwrap_or("the rest of the same edit");
            format!("Deleted once {other} is sent")
        }
    }
}

/// Why the deletion of `s` is held, if it is.
fn held_reason(store: &Store, s: &SessionRecord) -> Option<String> {
    let held = s.held?;
    // Unread, it is still said what kind of thing is waited for.
    let other = store.held_by(s.id).ok().flatten();
    Some(held_notice(held, other.as_ref().map(|(task, start)| (task.as_str(), *start))))
}

/// `waiting`: the last attempt failed and a retry is scheduled.
/// `held`: a deletion that waits for the rest of its edit.
fn status_style(
    status: SubmitStatus,
    waiting: bool,
    held: bool,
    theme: &Theme,
) -> (&'static str, Hsla) {
    if held && status == SubmitStatus::Delete {
        return ("Waiting", theme.muted);
    }
    match status {
        SubmitStatus::Queued
        | SubmitStatus::Sending
        | SubmitStatus::Resync
        | SubmitStatus::Delete
            if waiting =>
        {
            ("Retrying", theme.muted)
        }
        SubmitStatus::Draft => ("Draft", theme.muted),
        SubmitStatus::Queued => ("Queued", theme.accent),
        SubmitStatus::Sending => ("Sending…", theme.accent),
        SubmitStatus::Sent => ("Sent", theme.tracking),
        SubmitStatus::Failed => ("Failed", theme.danger),
        SubmitStatus::Edited => ("Edited", theme.accent),
        SubmitStatus::Resync => ("Queued", theme.accent),
        SubmitStatus::Updating => ("Updating…", theme.accent),
        SubmitStatus::UpdateFailed => ("Not updated", theme.danger),
        SubmitStatus::MarkedDelete => ("Will delete", theme.danger),
        SubmitStatus::Delete => ("Deleting", theme.faint),
        SubmitStatus::Deleting => ("Deleting…", theme.faint),
        SubmitStatus::DeleteFailed => ("Not deleted", theme.danger),
        SubmitStatus::Discarded | SubmitStatus::Superseded => ("Discarded", theme.faint),
        SubmitStatus::Conflict => ("Conflict", theme.danger),
    }
}

/// A day's header row: its date on the left, its totals on the right.
/// `This week · Mon 30 Nov – Sun 6 Dec` for the week `[start, end)`, given
/// the start of the current week.
fn week_label(start: Millis, end: Millis, current: Millis) -> String {
    let day = |d: Millis| format::local_day_label(d + 12 * HOUR, utc_offset_secs(d + 12 * HOUR));
    let range = format!("{} – {}", day(start), day(day_start(end - 12 * HOUR)));
    if start >= current {
        format!("This week · {range}")
    } else if end >= current {
        format!("Last week · {range}")
    } else {
        range
    }
}

/// A clickable ‹ / › in the title bar; dimmed when there is nowhere to go.
fn week_button(id: &'static str, name: &str, icon: IconName, enabled: bool) -> Button {
    Button::new(id)
        .ghost()
        .xsmall()
        .icon(icon)
        .accessibility_label(name.to_string())
        .disabled(!enabled)
}

/// An icon at the right of the title bar that does what `key` does; hovering
/// it says what.
fn title_button(
    id: &'static str,
    icon: &'static str,
    name: &str,
    key: &str,
    theme: Theme,
    cx: &App,
) -> Stateful<Div> {
    let key = crate::keymap::label(key, cx);
    let tip = SharedString::from(format!("{name}  {key}").trim_end().to_string());
    div()
        .id(id)
        .button(name, &key)
        .size(px(TITLE_BUTTON))
        .flex_none()
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(5.))
        .text_color(theme.muted)
        .cursor_pointer()
        .hover(|s| s.bg(theme.text.opacity(0.1)).text_color(theme.text))
        .active(|s| s.bg(theme.text.opacity(0.16)).text_color(theme.text))
        .tooltip(move |_, cx| cx.new(|_| Tip { text: tip.clone(), theme }).into())
        .child(Icon::default().path(icon).size(px(16.)))
}

/// `Tue 29 Dec · Today`.
fn day_label(day: Millis, today: Millis) -> String {
    let noon = day + 12 * HOUR;
    let mut label = format::local_day_label(noon, utc_offset_secs(noon));
    if day == today {
        label.push_str(" · Today");
    } else if day == day_start(today - 12 * HOUR) {
        label.push_str(" · Yesterday");
    }
    label
}

/// The header of the day at the top of the table, which stays there while the
/// day's entries scroll under it.
struct PinnedDay {
    items: Rc<[Item]>,
    today: Millis,
    merge_key: String,
    theme: Theme,
}

impl UniformListDecoration for PinnedDay {
    fn compute(
        &self,
        visible: Range<usize>,
        _: gpui::Bounds<Pixels>,
        scroll_offset: Point<Pixels>,
        row_height: Pixels,
        _: usize,
        _: &mut Window,
        _: &mut App,
    ) -> AnyElement {
        let area = div().size_full();
        let scrolled = -scroll_offset.y;
        let hidden = scrolled - row_height * visible.start;
        let Some((ix, h)) = pinned_day(&self.items, visible.start) else {
            return area.into_any_element();
        };
        // The next day's header pushes this one out.
        let next = matches!(self.items.get(visible.start + 1), Some(Item::Header(_)));
        let top = if next { scrolled - hidden } else { scrolled };
        // VoiceOver still has the row itself while any of it is in view.
        let spoken = ix < visible.start;
        area.child(
            // The area scrolls with the rows, so this goes down by as much.
            div()
                .id("pinned-day")
                .debug_selector(|| "pinned-day".into())
                .absolute()
                .top(top)
                .left_0()
                .w_full()
                // The rows under it can't be clicked, but still scroll.
                .block_mouse_except_scroll()
                .child(day_header(h, self.today, &self.merge_key, spoken, &self.theme)),
        )
        .into_any_element()
    }
}

fn day_header(
    h: &DayHeader,
    today: Millis,
    merge_key: &str,
    spoken: bool,
    theme: &Theme,
) -> Stateful<Div> {
    let label = day_label(h.day, today);
    let mut summary = format!(
        "actual {} · billable {}",
        format::human(h.actual_ms),
        format::human(h.billable_ms)
    );
    if h.drafts > 0 {
        summary.push_str(&format!(" · {} to submit", h.drafts));
    }
    if h.mergeable > 0 {
        if merge_key.is_empty() {
            summary.push_str(&format!(" · {} mergeable", h.mergeable));
        } else {
            summary.push_str(&format!(" · {merge_key} merges {}", h.mergeable));
        }
    }
    header_row(h.day, label, summary, spoken, theme)
}

/// Whether a preview says what submitting does to entries already sent.
fn says_remote(plan: &Plan) -> bool {
    let is_sent = |e| matches!(e, Some(RemoteEffect::Update | RemoteEffect::Delete));
    plan.preview.iter().any(|r| is_sent(r.remote))
}

/// The lines [`HistoryView::render_preview`] puts above a plan's rows.
fn lines_above(plan: &Plan, problems: &[String]) -> usize {
    let problems = if problems.is_empty() { 0 } else { 1 + problems.len() };
    1 + usize::from(says_remote(plan)) + problems
}

/// A day's header in the table, or in a preview.
fn header_row(
    day: Millis,
    label: String,
    summary: String,
    spoken: bool,
    theme: &Theme,
) -> Stateful<Div> {
    table_row()
        .id(("day", day as u64))
        .when(spoken, |d| d.says(format!("{label}, {summary}")))
        .h(px(ROW_HEIGHT))
        .items_end()
        .justify_between()
        .pb(px(6.))
        .bg(theme.surface)
        .border_b_1()
        .border_color(theme.border)
        .child(div().flex_none().text_size(px(12.)).font_weight(FontWeight::SEMIBOLD).child(label))
        .child(
            div().min_w_0().ellipsize().text_size(px(11.)).text_color(theme.muted).child(summary),
        )
}

struct Row {
    id: i64,
    task: String,
    note: String,
    editable: bool,
    project: String,
    start: String,
    actual: String,
    billable: String,
    /// Its times were changed in the timeline and not saved.
    unsaved: bool,
    non_billable: bool,
    edited: bool,
    status: SubmitStatus,
    waiting: bool,
    held: bool,
    local: bool,
}

impl Row {
    /// The whole row for VoiceOver, including what only its colours say.
    fn spoken(&self, status: &str) -> String {
        let billable = match (self.non_billable, self.edited) {
            (true, _) => format!("non-billable {}", self.billable),
            (false, true) => format!("billable {}, set by hand", self.billable),
            (false, false) => format!("billable {}", self.billable),
        };
        spoken_list(&[
            &self.task,
            &self.project,
            &format!("start {}", self.start),
            &format!("actual {}", self.actual),
            &billable,
            status,
            &self.note,
        ])
    }
}

/// The parts that aren't empty, with a pause between them.
fn spoken_list(parts: &[&str]) -> String {
    let parts: Vec<&str> = parts.iter().copied().filter(|p| !p.is_empty()).collect();
    parts.join(", ")
}

impl Render for HistoryView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        // A merge or a proposal is shown in place of the table or the timeline.
        let previewing = self.previewing();
        // A merge's is dropped with the preview, so the next one starts at the
        // top; the chat places its own.
        let diff_top = self
            .merge
            .as_ref()
            .filter(|_| self.displayed_view(cx) == View::Timeline)
            .map(|m| diff::first_change(&m.plan, day_start(m.start)));
        let chat_scroll =
            self.chat.as_ref().filter(|_| self.merge.is_none() && self.conflict.is_none()).map(
                |chat| {
                    if self.displayed_view(cx) == View::Timeline { &chat.diff } else { &chat.list }
                        .clone()
                },
            );
        let preview_scroll = if let Some(top) = diff_top {
            let state = window.use_keyed_state("diff-scroll", cx, |_, _| {
                let scroll = ScrollHandle::new();
                scroll.set_offset(point(px(0.), px(-top)));
                scroll
            });
            state.read(cx).clone()
        } else if let Some(scroll) = chat_scroll.filter(|_| previewing) {
            scroll
        } else if previewing {
            let state = window.use_keyed_state("preview-scroll", cx, |_, _| ScrollHandle::new());
            state.read(cx).clone()
        } else {
            ScrollHandle::new()
        };
        let cols = visible_columns(f32::from(window.viewport_size().width));
        let weak = cx.weak_entity();
        let selected_ix = self.selected_index(cx);
        let selected = self.selected_session(cx);
        let selected = selected.as_ref();
        // `in_timeline` is the view of the entries, `on_timeline` what is on
        // screen: a preview may be in the other one.
        let in_timeline = self.in_timeline();
        let on_timeline = self.displayed_view(cx) == View::Timeline;
        let title_day = self.title_in_timeline(cx);
        let timeline = (in_timeline && !previewing).then(|| self.render_timeline(window, cx));
        let unsaved_bar = self.render_unsaved(cx);
        let drag_message = self.drag_message(cx);
        let suggestions = self.model.read(cx).review_items();
        let suggestion_strip =
            suggestions.first().map(|s| self.render_suggestion(s, suggestions.len() - 1, cx));
        let model = self.model.read(cx);
        let now = now_ms();
        let when = |ts| model.settings.time(ts);
        let items = group_by_day(&model.sessions, day_start, &model.settings.merge_rule());
        let today = day_start(now);
        let (week, week_end) = model.history_week();
        let current_week = week_start(now, model.settings.week_starts_monday);
        let this_week = week >= current_week;
        // A week's preview has a day on screen of its own.
        let previewed = self.week_preview_day().filter(|_| on_timeline);
        let view_day = previewed.unwrap_or(self.timeline.day);
        let previewed_entries = previewed.map(|day| self.day_sessions(day, cx));
        let period = if title_day {
            day_label(view_day, today)
        } else {
            week_label(week, week_end, current_week)
        };

        let live: Option<AnyElement> = match model.state() {
            TimerState::Running(active) if this_week && !on_timeline => {
                let task = model.task(active.task_id);
                let name = task.map_or("Unknown task".to_string(), |t| t.name.clone());
                let project = task.map_or(String::new(), |t| t.project.clone());
                let started = when(active.started_at);
                let elapsed = format::human(now - active.started_at);
                Some(
                    table_row()
                        .id("running")
                        .says(spoken_list(&[
                            "Running",
                            &name,
                            &project,
                            &format!("start {started}"),
                            &format!("actual {elapsed}"),
                        ]))
                        .h(px(34.))
                        .flex_none()
                        .border_b_1()
                        .border_color(theme.border)
                        .bg(theme.tracking_bg)
                        .text_size(px(13.))
                        .children(cols.iter().map(|&c| match c {
                            Col::Task => cell(c).child(name.clone()),
                            Col::Project => cell(c).text_color(theme.muted).child(project.clone()),
                            Col::Start => cell(c).child(started.clone()),
                            Col::Actual => cell(c).child(elapsed.clone()),
                            Col::Billable => cell(c).text_color(theme.faint).child("–"),
                            Col::Status => cell(c).text_color(theme.tracking).child("Running"),
                        }))
                        .into_any_element(),
                )
            }
            _ => None,
        };

        let (mut total_actual, mut total_billable, mut drafts) = (0, 0, 0);
        // The totals are the week's, or those of the entries of the day shown.
        let shown = match &previewed_entries {
            Some(entries) => entries,
            None if title_day => &self.timeline.entries,
            None => &model.sessions,
        };
        let from = if title_day { view_day } else { Millis::MIN };
        let shown: Vec<&SessionRecord> =
            shown.iter().filter(|s| self.shown_span(s).start >= from).collect();
        let rows: Vec<Row> = shown
            .into_iter()
            .map(|s| {
                let moved = self.drafts.span(s.id);
                let billable_ms = moved.map_or(s.billable_ms, |m| m.ms);
                if !s.status.gone() {
                    if !s.manual() {
                        total_actual += s.actual_ms;
                    }
                    if s.billable {
                        total_billable += billable_ms;
                    }
                }
                if s.provider != LOCAL_PROVIDER && s.status.to_submit() && s.billable_ms > 0 {
                    drafts += 1;
                }
                Row {
                    id: s.id,
                    task: if s.task_name.is_empty() && s.provider == LOCAL_PROVIDER {
                        "Project time".into()
                    } else {
                        s.task_name.clone()
                    },
                    note: s.note.clone(),
                    editable: s.status.editable(),
                    project: s.project.clone(),
                    start: when(moved.map_or(s.submit_start, |m| m.start)),
                    actual: if s.manual() {
                        // Nothing was recorded.
                        "–".into()
                    } else {
                        format::human(s.actual_ms)
                    },
                    billable: format::human(billable_ms),
                    unsaved: moved.is_some(),
                    non_billable: !s.billable,
                    edited: s.edited,
                    status: s.status,
                    waiting: s.error.is_some(),
                    held: s.held.is_some(),
                    local: s.provider == LOCAL_PROVIDER,
                }
            })
            .collect();
        let count = rows.len();
        // Nothing to go on to: the current week, or its last day.
        let last_period = if let Some(day) = previewed {
            let plan = self.preview_plan();
            plan.is_none_or(|p| diff::next_of(&diff::days_of(p), day, true).is_none())
        } else if title_day {
            next_day(self.timeline.day) >= next_week(current_week)
        } else {
            this_week
        };
        let outbox = model.outbox;
        let conflicts =
            model.sessions.iter().filter(|s| s.status == SubmitStatus::Conflict).count();
        let ai_on = model.ai().is_some();
        let armed = self.armed_delete();
        let quit_held =
            model.quit_warned_at.is_some_and(|t| now_ms() - t < crate::model::QUIT_AGAIN_MS)
                && model.unsubmitted > 0;
        let (footer_text, footer_color): (String, Hsla) = if self.merge.is_some() {
            // The line is for Apply and Cancel; only why something else has to
            // wait for them is said.
            (self.notice.clone().unwrap_or_default(), theme.muted)
        } else if self.conflict.is_some() {
            // What has to be said is above the two sides: here it would push
            // the choices out of a narrow window.
            (String::new(), theme.muted)
        } else if let Some(message) = drag_message {
            (message, theme.text)
        } else if quit_held && self.notice.is_none() {
            let n = model.unsubmitted;
            let what = if n == 1 { "change isn't" } else { "changes aren't" };
            let keys = crate::keymap::labels(&["review.submit", "review.submit_all"], cx);
            let how = if keys.is_empty() {
                "Quit again to leave them for later".to_string()
            } else {
                format!("{keys} submits, or Quit again to leave them for later")
            };
            (format!("{n} {what} submitted yet, {how}"), theme.danger)
        } else if let Some(n) = &self.notice {
            let warn = armed.is_some() && armed == selected.map(|s| s.id);
            (crate::keymap::resolve(n, cx), if warn { theme.danger } else { theme.muted })
        } else if let Some((s, reason)) =
            selected.and_then(|s| Some((s, held_reason(&model.store, s)?)))
        {
            // As under any deletion: it can be taken back if what was sent is
            // known.
            let unqueue = match s.remote_values {
                Some(_) => crate::keymap::label("review.unqueue", cx),
                None => String::new(),
            };
            (held_footer(reason, &unqueue), theme.muted)
        } else if let Some(err) = selected.and_then(|s| s.error.clone()) {
            let revertable = selected.is_some_and(|s| {
                s.remote_values.is_some()
                    && matches!(s.status, SubmitStatus::UpdateFailed | SubmitStatus::DeleteFailed)
            });
            let revert = crate::keymap::hint("review.unqueue", "to revert", cx);
            (
                match revert {
                    Some(r) if revertable => format!("{err}, {r}"),
                    _ => err,
                },
                theme.danger,
            )
        } else if let Some((s, was)) = selected
            .filter(|s| {
                matches!(
                    s.status,
                    SubmitStatus::Edited
                        | SubmitStatus::Resync
                        | SubmitStatus::Updating
                        | SubmitStatus::MarkedDelete
                        | SubmitStatus::Delete
                )
            })
            .and_then(|s| Some((s, s.remote_values.as_ref()?)))
        {
            let web = model.provider.as_ref().map_or("The provider", |p| p.web_name());
            let note = if was.note.is_empty() {
                "no description".to_string()
            } else {
                format!("“{}”", crate::model::truncate(&was.note, MAX_QUOTE))
            };
            let submit = crate::keymap::label("review.submit", cx);
            let unqueue = crate::keymap::label("review.unqueue", cx);
            let hint = match (s.status, submit.as_str(), unqueue.as_str()) {
                (SubmitStatus::Updating, ..) => String::new(),
                (SubmitStatus::Edited | SubmitStatus::MarkedDelete, "", "") => String::new(),
                (SubmitStatus::Edited | SubmitStatus::MarkedDelete, "", u) => {
                    format!(", {u} reverts")
                }
                (SubmitStatus::Edited | SubmitStatus::MarkedDelete, k, "") => {
                    format!(", {k} submits")
                }
                (SubmitStatus::Edited | SubmitStatus::MarkedDelete, k, u) => {
                    format!(", {k} submits, {u} reverts")
                }
                (_, _, "") => String::new(),
                (_, _, u) => format!(", {u} takes it back"),
            };
            let start = match was.started_at {
                Some(t) if t != s.submit_start => {
                    format!("{} · ", when(t))
                }
                _ => String::new(),
            };
            (
                format!("{web} has {start}{} · {note}{hint}", format::human(was.billable_ms)),
                theme.muted,
            )
        } else if let Some(s) = selected.filter(|_| in_timeline && !previewing) {
            (self.describe_selected(s, cx), theme.muted)
        } else if in_timeline && !previewing {
            ("Double-click or drag to add an entry".into(), theme.faint)
        } else if selected.is_some_and(|s| s.manual()) {
            ("Added by hand".into(), theme.muted)
        } else if let Some(s) = selected.filter(|s| s.placed) {
            (format!("Recorded {}–{}", when(s.started_at), when(s.ended_at)), theme.muted)
        } else if let Some(s) = selected.filter(|s| s.submit_start != s.started_at) {
            (
                format!("Started {} · submitted as {}", when(s.started_at), when(s.submit_start)),
                theme.muted,
            )
        } else if selected.is_some_and(|s| s.provider == LOCAL_PROVIDER) || model.provider.is_none()
        {
            (String::new(), theme.faint)
        } else {
            (format!("Submitting to {}", model.provider_label()), theme.faint)
        };

        let header = table_row()
            .h(px(30.))
            .flex_none()
            .bg(theme.surface)
            .border_b_1()
            .border_color(theme.border)
            .text_size(px(11.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(theme.muted)
            .children(cols.iter().map(|&c| cell(c).child(c.label())));

        let view = cx.entity().downgrade();
        let merge_key = crate::keymap::label("review.merge", cx);
        let describe_hint = crate::keymap::hint("review.describe", "to add a description", cx);
        let table_focused = self.focus.is_focused(window);
        let body: AnyElement = if let Some(timeline) = timeline {
            timeline
        } else if rows.is_empty() && live.is_none() {
            let text = if this_week {
                let tips: Vec<String> = [
                    crate::keymap::hint("review.prev_week", "for earlier weeks", cx),
                    crate::keymap::hint(crate::keymap::GLOBAL_PALETTE, "starts a timer", cx),
                    crate::keymap::hint("review.add", "adds an entry", cx),
                ]
                .into_iter()
                .flatten()
                .collect();
                if tips.is_empty() {
                    "Nothing recorded this week.".to_string()
                } else {
                    format!("Nothing recorded this week: {}.", tips.join(", "))
                }
            } else {
                "Nothing recorded this week.".to_string()
            };
            div()
                .id("empty")
                .announces(text.clone())
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_color(theme.muted)
                .child(text)
                .into_any_element()
        } else {
            let cols = cols.clone();
            let items: Rc<[Item]> = items.into();
            let pinned =
                PinnedDay { items: items.clone(), today, merge_key: merge_key.clone(), theme };
            let list = uniform_list("sessions", items.len(), move |range, window, _| {
                let spoken = window.is_a11y_active();
                range
                    .map(|item_ix| {
                        let ix = match &items[item_ix] {
                            Item::Header(h) => {
                                return day_header(h, today, &merge_key, true, &theme)
                                    .into_any_element();
                            }
                            Item::Session(ix) => *ix,
                        };
                        let r = &rows[ix];
                        let is_selected = Some(ix) == selected_ix;
                        let discarded = r.status.gone();
                        let (status_label, status_color) = if r.unsaved {
                            ("Unsaved", theme.accent)
                        } else if armed == Some(r.id) {
                            ("Delete?", theme.danger)
                        } else if r.local && r.status == SubmitStatus::Draft {
                            ("Local", theme.muted)
                        } else {
                            status_style(r.status, r.waiting, r.held, &theme)
                        };
                        let id = r.id;
                        let view = view.clone();
                        table_row()
                            .id(ix)
                            .role(Role::ListBoxOption)
                            .when(spoken, |d| d.aria_label(r.spoken(status_label)))
                            .aria_selected(is_selected)
                            // The table has the keyboard; VoiceOver follows the
                            // selection in it.
                            .when(is_selected && table_focused, |d| d.aria_active_descendant())
                            .h(px(ROW_HEIGHT))
                            .border_b_1()
                            .border_color(theme.border)
                            .text_size(px(13.))
                            .when(is_selected, |d| d.bg(theme.row_selected))
                            .when(!is_selected, |d| d.hover(|s| s.bg(theme.row_hover)))
                            .when(discarded, |d| d.text_color(theme.faint))
                            .children(cols.iter().map(|&c| {
                                match c {
                                    Col::Task => {
                                        let (note, color) = if !r.note.is_empty() {
                                            (r.note.clone(), theme.muted)
                                        } else if is_selected && r.editable {
                                            (describe_hint.clone().unwrap_or_default(), theme.faint)
                                        } else {
                                            (String::new(), theme.faint)
                                        };
                                        cell(c)
                                            .flex()
                                            .flex_col()
                                            .child(div().ellipsize().child(r.task.clone()))
                                            .when(!note.is_empty(), |d| {
                                                d.child(
                                                    div()
                                                        .ellipsize()
                                                        .text_size(px(12.))
                                                        .when(!discarded, |d| d.text_color(color))
                                                        .child(note),
                                                )
                                            })
                                    }
                                    Col::Project => cell(c)
                                        .when(!discarded, |d| d.text_color(theme.muted))
                                        .child(r.project.clone()),
                                    Col::Start => cell(c).child(r.start.clone()),
                                    Col::Actual => cell(c).child(r.actual.clone()),
                                    Col::Billable => cell(c)
                                        .font_weight(FontWeight::MEDIUM)
                                        .when(r.edited && !discarded, |d| {
                                            d.text_color(theme.accent)
                                        })
                                        // Logged, but not billed.
                                        .when(r.non_billable, |d| {
                                            d.text_color(theme.faint).line_through()
                                        })
                                        .child(r.billable.clone()),
                                    Col::Status => cell(c)
                                        .text_size(px(12.))
                                        .text_color(status_color)
                                        .child(status_label),
                                }
                            }))
                            .on_click(move |_, window, cx| {
                                let _ = view.update(cx, |this, cx| {
                                    this.selected = Some(id);
                                    this.notice = None;
                                    this.confirm_delete = None;
                                    this.sync_chat_day(Some(window), cx);
                                    cx.notify();
                                });
                            })
                            .into_any_element()
                    })
                    .collect::<Vec<_>>()
            })
            .with_decoration(pinned)
            .track_scroll(&self.scroll)
            .flex_1();
            crate::scroll::with_bar(list, &self.scroll, window, cx).into_any_element()
        };

        let body = match (&self.merge, &self.chat) {
            _ if self.conflict.is_some() => self.render_conflict(window, cx).unwrap_or(body),
            (Some(m), _) => self.render_preview(
                Some(&m.plan),
                &[],
                format!("Merge {} entries", m.count),
                day_start(m.start),
                &preview_scroll,
                window,
                cx,
            ),
            (None, Some(chat)) if previewing => {
                let plan = chat.proposed();
                let hint = plan.map_or_else(String::new, |plan| {
                    format!(
                        "Preview: {} replaced, {} new · apply it, or type a change",
                        plan.superseded.len(),
                        plan.created.len()
                    )
                });
                self.render_preview(
                    plan,
                    &chat.problems,
                    hint,
                    chat.shown,
                    &preview_scroll,
                    window,
                    cx,
                )
            }
            _ => body,
        };
        let edit_bar = self.editing.as_ref().map(|e| self.render_edit_bar(e, &weak, window, cx));
        let chat_bar = self.chat.as_ref().map(|c| self.render_chat_bar(c, &weak, window, cx));
        // While an entry is open, a field has the keyboard, or a preview hides
        // the table, its keys do nothing, so neither may their buttons. Those
        // bars have their own.
        let typing = self.export_dates.is_some()
            || self.editing.is_some()
            || self.chat.as_ref().is_some_and(|c| c.input.focus_handle(cx).is_focused(window));
        let key = |id: &str| crate::keymap::label(id, cx);
        let hints: Vec<Hint> = if self.merge.is_some() {
            vec![
                hint(0, "↵".into(), "Apply", MergeApply),
                hint(1, "esc".into(), "Cancel", MergeCancel),
            ]
        } else if let Some(open) = &self.conflict {
            let [ours, theirs] = open.action_names(self.model.read(cx).web_name());
            vec![
                hint(0, key("review.keep_quarter"), "", KeepQuarter).named(ours),
                hint(1, key("review.use_provider"), "", UseProvider).named(theirs),
                hint(2, "esc".into(), "Close", ConflictCancel),
            ]
        } else if typing || previewing {
            Vec::new()
        } else {
            let any = selected.is_some();
            let submits = selected.filter(|s| s.provider != LOCAL_PROVIDER);
            // A pair of keys, as text: the title bar has buttons for the week or
            // day, and "More" has the other pairs.
            let pair = |rank: u8, name: &'static str, ids: [&str; 2]| {
                let keys = ids.map(key);
                (!keys.concat().is_empty()).then(|| Hint {
                    key: keys.join(" ").trim().to_string(),
                    name: name.into(),
                    action: None,
                    rank: Some(rank),
                })
            };
            let pages = if in_timeline {
                pair(8, "Day", ["review.prev_day", "review.next_day"])
            } else {
                pair(8, "Week", ["review.prev_week", "review.next_week"])
            };
            let moves = in_timeline && any;
            let moved = moves
                .then(|| pair(4, "Move", ["review.move_earlier", "review.move_later"]))
                .flatten();
            let times: Vec<Hint> = if moves {
                vec![
                    in_menu("Move earlier", MoveEarlier),
                    in_menu("Move later", MoveLater),
                    in_menu("Start earlier", StartEarlier),
                    in_menu("Start later", StartLater),
                    in_menu("End earlier", EndEarlier),
                    in_menu("End later", EndLater),
                ]
            } else {
                Vec::new()
            };
            let delete =
                selected.map(|s| discard_name(s.status, armed == Some(s.id))).unwrap_or_default();
            let billable = if selected.is_some_and(|s| s.billable) {
                "Make non-billable"
            } else {
                "Make billable"
            };
            let unqueue = selected.and_then(|s| unqueue_name(s.status));
            // Submitting now deletes the entry: that button must not take the
            // place of the ⌫ just clicked, so Keep stays instead.
            let deletes = selected.is_some_and(|s| s.status == SubmitStatus::MarkedDelete);
            let (submit_rank, delete_rank) = if deletes { (3, 1) } else { (1, 3) };
            [
                pages,
                moved,
                selected.map(|s| hint(0, "↵".into(), enter_name(s.status), Edit)),
                any.then(|| hint(5, key("review.describe"), "Describe", Describe)),
                any.then(|| hint(6, key("review.merge"), "Merge", Merge)),
                submits.map(|_| hint(submit_rank, key("review.submit"), "Submit", Submit)),
                (drafts > 0).then(|| Hint {
                    rank: (!ai_on).then_some(2),
                    ..hint(2, key("review.submit_all"), "Submit all", SubmitAll)
                }),
                any.then(|| hint(delete_rank, "⌫".into(), delete, DiscardOrRestore)),
                ai_on.then(|| hint(4, key("review.chat"), "Ask AI", OpenChat)),
                Some(hint(7, key("review.undo"), "Undo", UndoEdit)),
                Some(in_menu("Redo", RedoEdit)),
                any.then(|| in_menu(billable, ToggleBillable)),
                unqueue.map(|name| in_menu(name, Unqueue)),
                submits.map(|_| in_menu("Open task", OpenTask)),
                CAN_EXPORT.then(|| in_menu("Export CSV", Export)),
                Some(in_menu("Add time entry", AddEntry)),
                Some(in_menu(if in_timeline { "Show table" } else { "Show timeline" }, SwitchView)),
            ]
            .into_iter()
            .flatten()
            .chain(times)
            .collect()
        };

        let width = f32::from(window.viewport_size().width);
        let footer = self.render_footer(footer_text, footer_color, hints, width, window);

        // What the title bar's fixed parts take: the traffic lights, "Review
        // Time", the week buttons, the views, Add, Export and the gaps between
        // them. The buttons on the right always stay, so that nothing moves
        // under the pointer when the view changes.
        let button = |label: &str| text_width(label, 12., window) + 16.;
        let heading = text_width("Review Time", 13., window) * 1.05 + 8.; // semibold
        let taken = TITLE_LEFT
            + PAD_X
            + heading
            + 2. * WEEK_BUTTON
            + 2. * TITLE_PAD
            + 2. * 8.
            + 2. * TITLE_GAP
            + button("Table")
            + button("Timeline")
            + 4.
            + TITLE_GAP
            + if CAN_EXPORT { 2. * TITLE_BUTTON + 4. } else { TITLE_BUTTON };
        let mut titles = title_texts(
            &period,
            count,
            &format::human(total_actual),
            &format::human(total_billable),
            drafts,
            outbox,
            conflicts,
        );
        let fit = |room: f32| {
            titles.iter().position(|(week, summary)| {
                let texts = text_width(week, 13., window) + text_width(summary, BAR_TEXT, window);
                texts <= room
            })
        };
        // The heading goes when there is no room: the window's title says it
        // too, and which day or week is shown matters more.
        let with_heading = fit(width - taken);
        let headed = with_heading.is_some();
        let fits = with_heading.or_else(|| fit(width - taken + heading));
        let whole_period = fits.is_some();
        let fits = fits.unwrap_or(titles.len() - 1);
        let whole_summary = titles[0].1.clone();
        let (period, summary) = titles.swap_remove(fits);
        let first = if title_day { view_day } else { week };
        let first = format::local_days(first, utc_offset_secs(first));
        self.period.update(cx, |p, _| p.set_period(period, first, !title_day));
        let (earlier, later) =
            if title_day { ("Previous day", "Next day") } else { ("Previous week", "Next week") };
        let views = segmented("views", "View", &theme).text_size(px(12.)).children(
            [(View::Table, "Table"), (View::Timeline, "Timeline")].map(|(view, name)| {
                segment(name, self.displayed_view(cx) == view, true, &theme).on_click(
                    cx.listener(move |this, _, window, cx| this.show_view(view, window, cx)),
                )
            }),
        );
        let add = title_button("add", "icons/plus.svg", "Add time entry", "review.add", theme, cx)
            .on_click(cx.listener(|this, _, window, cx| this.add_entry(&AddEntry, window, cx)));
        let export = CAN_EXPORT.then(|| {
            title_button("export", "icons/download.svg", "Export CSV", "review.export", theme, cx)
                .on_click(cx.listener(|this, _, window, cx| this.open_export(&Export, window, cx)))
        });

        div()
            .key_context(CONTEXT)
            .on_action(cx.listener(Self::close))
            .on_action(cx.listener(Self::save_edit))
            .on_action(cx.listener(Self::cancel_edit))
            .on_action(cx.listener(Self::next_field))
            .on_action(cx.listener(Self::prev_field))
            .on_action(cx.listener(Self::toggle_field))
            .on_action(cx.listener(Self::change_task))
            .on_action(cx.listener(Self::chat_send))
            .on_action(cx.listener(Self::chat_apply))
            .on_action(cx.listener(Self::check_day))
            .on_action(cx.listener(Self::toggle_reply))
            .on_action(cx.listener(Self::prev_change))
            .on_action(cx.listener(Self::next_change))
            .on_action(cx.listener(Self::toggle_extra))
            .on_action(cx.listener(Self::chat_escape))
            .on_action(cx.listener(Self::manage_usage))
            .on_modifiers_changed(cx.listener(|this, e: &ModifiersChangedEvent, _, cx| {
                this.drag_exact(e.modifiers.alt, cx);
            }))
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.bg)
            .text_color(theme.text)
            .font(crate::theme::ui_font())
            .child(
                // Title-bar area (transparent titlebar; traffic lights sit on the left).
                div()
                    .h(px(40.))
                    .flex_none()
                    .pl(px(TITLE_LEFT))
                    .pr(px(PAD_X))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(TITLE_GAP))
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_size(px(13.))
                            .when(headed, |d| {
                                d.child(
                                    div()
                                        .flex_none()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .child("Review Time"),
                                )
                            })
                            .child(
                                week_button("prev-week", earlier, IconName::ChevronLeft, true)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.page(false, window, cx)
                                    })),
                            )
                            .child(
                                div()
                                    .map(|d| match whole_period {
                                        true => d.flex_none(),
                                        false => d.min_w_0(),
                                    })
                                    // Before the click moves the keyboard to
                                    // the calendar.
                                    .capture_any_mouse_down(cx.listener(|this, _, window, cx| {
                                        this.calendar_over_chat = this.typing_in_chat(window, cx);
                                    }))
                                    .child(self.period.clone()),
                            )
                            .child(
                                week_button(
                                    "next-week",
                                    later,
                                    IconName::ChevronRight,
                                    !last_period,
                                )
                                .on_click(
                                    cx.listener(|this, _, window, cx| this.page(true, window, cx)),
                                ),
                            ),
                    )
                    .child(
                        // Never shrinks: it holds what is left to submit.
                        div()
                            .id("summary")
                            .says(whole_summary)
                            .flex_none()
                            .text_size(px(BAR_TEXT))
                            .text_color(theme.muted)
                            .child(summary),
                    )
                    .child(
                        // One group, so that the views stay at a fixed distance
                        // from the edge however long the texts are.
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap(px(TITLE_GAP))
                            .child(views)
                            .child(div().flex().gap_1().child(add).children(export)),
                    ),
            )
            .children(suggestion_strip)
            .child(
                // The table owns keyboard focus; the edit bar sits outside it
                // so letter shortcuts never fire while typing.
                div()
                    .id("table")
                    // On macOS only a list box tells VoiceOver its rows and which
                    // is selected; AccessKit's tables don't.
                    .map(|d| match (&self.merge, previewing) {
                        _ if self.conflict.is_some() => d.role(Role::Group).aria_label("Conflict"),
                        (Some(_), _) => d.role(Role::Group).aria_label("Merge preview"),
                        (_, true) => d.role(Role::Group).aria_label("Preview of AI changes"),
                        _ => d.role(Role::ListBox).aria_label("Time entries"),
                    })
                    .key_context(
                        table_context(
                            self.merge.is_some(),
                            self.conflict.is_some(),
                            self.editing.is_some() && !previewing,
                            on_timeline,
                            self.chat.is_some(),
                        )
                        .as_str(),
                    )
                    .track_focus(&self.focus)
                    .on_action(cx.listener(Self::escape))
                    .on_action(cx.listener(Self::add_entry))
                    .on_action(cx.listener(Self::switch_view))
                    .on_action(cx.listener(Self::save_times))
                    .on_action(cx.listener(Self::discard_times))
                    .when(in_timeline && !previewing, |d| {
                        d.on_action(cx.listener(Self::prev_day))
                            .on_action(cx.listener(Self::next_day))
                            .on_action(cx.listener(Self::move_earlier))
                            .on_action(cx.listener(Self::move_later))
                            .on_action(cx.listener(Self::start_earlier))
                            .on_action(cx.listener(Self::start_later))
                            .on_action(cx.listener(Self::end_earlier))
                            .on_action(cx.listener(Self::end_later))
                    })
                    // The arrows step through a week's preview.
                    .when(previewed.is_some(), |d| {
                        d.on_action(cx.listener(Self::prev_day))
                            .on_action(cx.listener(Self::next_day))
                    })
                    .on_action(cx.listener(Self::select_next))
                    .on_action(cx.listener(Self::select_prev))
                    .on_action(cx.listener(Self::edit))
                    .on_action(cx.listener(Self::describe))
                    .on_action(cx.listener(Self::toggle_billable))
                    .on_action(cx.listener(Self::submit))
                    .on_action(cx.listener(Self::submit_all))
                    .on_action(cx.listener(Self::unqueue))
                    .on_action(cx.listener(Self::discard_or_restore))
                    .on_action(cx.listener(Self::open_chat))
                    .on_action(cx.listener(Self::undo_edit))
                    .on_action(cx.listener(Self::redo_edit))
                    .on_action(cx.listener(Self::open_task))
                    .on_action(cx.listener(Self::merge))
                    .on_action(cx.listener(Self::merge_apply))
                    .on_action(cx.listener(Self::merge_cancel))
                    .on_action(cx.listener(Self::keep_quarter))
                    .on_action(cx.listener(Self::use_provider))
                    .on_action(cx.listener(Self::conflict_cancel))
                    .on_action(cx.listener(Self::prev_week))
                    .on_action(cx.listener(Self::next_week))
                    .on_action(cx.listener(Self::open_export))
                    .on_action(cx.listener(Self::accept_suggestion))
                    .on_action(cx.listener(Self::dismiss_suggestion))
                    .on_action(cx.listener(Self::reject_suggestion))
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .flex_col()
                    // The sides of a conflict say what they are, not in these columns.
                    .when(!on_timeline && self.conflict.is_none(), |d| d.child(header))
                    .children(live)
                    .child(body),
            )
            .children(unsaved_bar)
            .children(edit_bar)
            .children(chat_bar)
            .children(self.export_dates.as_ref().map(|dates| self.render_export(dates, cx)))
            .child(footer)
    }
}

/// The view on screen: that of the entries, or during a preview the one picked
/// for it, else the preferred one.
fn view_on_screen(
    entries: View,
    previewing: bool,
    picked: Option<View>,
    prefer_timeline: bool,
) -> View {
    let preferred = if prefer_timeline { View::Timeline } else { View::Table };
    if previewing { picked.unwrap_or(preferred) } else { entries }
}

/// The view the title bar is about. A week's preview has its own: the day on
/// screen in the timeline, the week in the table. Under any other preview it
/// stays with the entries.
fn title_view(entries: View, on_screen: View, week_preview: bool) -> View {
    if week_preview { on_screen } else { entries }
}

/// Whose keys work while the entries have the keyboard. With an entry open they
/// are the editor's, so that a click on another one doesn't turn ↵ from saving
/// it into editing the other, or esc into closing the window.
fn table_context(
    merging: bool,
    conflict: bool,
    editing: bool,
    in_timeline: bool,
    chat: bool,
) -> String {
    let context = match (merging, editing, in_timeline) {
        _ if conflict => CONFLICT_CONTEXT,
        (true, _, _) => MERGE_CONTEXT,
        (_, true, _) => EDIT_CONTEXT,
        (_, _, true) => TABLE_AND_TIMELINE,
        _ => TABLE_CONTEXT,
    };
    match chat && !(conflict || merging || editing) {
        true => format!("{context} {CHAT_OPEN_CONTEXT}"),
        false => context.to_string(),
    }
}

fn time_logs_csv(sessions: &[SessionRecord]) -> (String, usize) {
    use std::fmt::Write;

    fn field(out: &mut String, value: &str) {
        out.push('"');
        // A quoted CSV cell can still be interpreted as a spreadsheet formula.
        if value.trim_start().starts_with(['=', '+', '-', '@']) {
            out.push(char::from(39));
        }
        for ch in value.chars() {
            if ch == '"' {
                out.push('"');
            }
            out.push(ch);
        }
        out.push('"');
        out.push(',');
    }

    let mut csv = String::from(
        "date,start_local,source,project,task,notes,actual_minutes,billable_minutes,billable\r\n",
    );
    let mut count = 0;
    for session in sessions.iter().rev().filter(|s| !s.status.gone()) {
        let start = session.span().start;
        let offset = utc_offset_secs(start);
        field(&mut csv, &format::local_date(start, offset));
        field(&mut csv, &format::local_hm(start, offset));
        field(&mut csv, &session.provider);
        field(&mut csv, &session.project);
        field(&mut csv, &session.task_name);
        field(&mut csv, &session.note);
        // Empty when nothing was recorded.
        if !session.manual() {
            let _ = write!(csv, "{:.6}", session.actual_ms as f64 / 60_000.0);
        }
        let _ = write!(
            csv,
            ",{:.6},{}\r\n",
            session.billable_ms as f64 / 60_000.0,
            if session.billable { "yes" } else { "no" }
        );
        count += 1;
    }
    (csv, count)
}

#[cfg(test)]
mod layout_tests {
    use super::*;

    #[test]
    fn a_preview_on_a_clock_change_day_shows_the_clock() {
        // UTC-5 until 2 AM, UTC-4 from then on.
        let midnight = 20_000 * 24 * HOUR + 5 * HOUR;
        let offset = |t: Millis| if t < midnight + 2 * HOUR { -5 * 60 * 60 } else { -4 * 60 * 60 };
        let range = |from, to| clock_range((from, to), offset, false);
        assert_eq!(range(midnight + HOUR, midnight + 3 * HOUR), "01:00–04:00");
        // Past midnight, the next day's time.
        assert_eq!(range(midnight + 22 * HOUR, midnight + 24 * HOUR), "23:00–01:00");
    }

    #[test]
    fn hints_yield_by_rank_and_keep_their_order() {
        let hints = [(8, 50.), (0, 40.), (5, 60.), (1, 45.)];
        assert_eq!(fit_hints(&hints, 219.), [true; 4]);
        assert_eq!(fit_hints(&hints, 218.), [false, true, true, true]);
        assert_eq!(fit_hints(&hints, 100.), [false, true, false, true]);
        assert_eq!(fit_hints(&hints, 40.), [false, true, false, false]);
        assert_eq!(fit_hints(&hints, -10.), [false; 4]);
        assert!(fit_hints(&[], -10.).is_empty());
    }

    #[test]
    fn hints_name_what_the_key_does_now() {
        use SubmitStatus::*;
        assert_eq!(keyed("S", "Submit"), "S Submit");
        assert_eq!(keyed("", "Submit"), "Submit");
        assert_eq!(discard_name(Draft, false), "Discard");
        assert_eq!(discard_name(Sent, true), "Delete");
        assert_eq!(discard_name(Discarded, false), "Restore");
        assert_eq!(discard_name(MarkedDelete, false), "Keep");
        assert_eq!(unqueue_name(Queued), Some("Unqueue"));
        assert_eq!(unqueue_name(Edited), Some("Revert"));
        assert_eq!(unqueue_name(Draft), None);
    }

    #[test]
    fn rows_say_what_their_colours_do() {
        let mut row = Row {
            id: 1,
            task: "Audit".into(),
            note: "Kickoff".into(),
            editable: true,
            project: "Ops".into(),
            start: "3:00 PM".into(),
            actual: "40m".into(),
            billable: "45m".into(),
            unsaved: false,
            non_billable: true,
            edited: false,
            status: SubmitStatus::Draft,
            waiting: false,
            held: false,
            local: false,
        };
        assert_eq!(
            row.spoken("Draft"),
            "Audit, Ops, start 3:00 PM, actual 40m, non-billable 45m, Draft, Kickoff"
        );
        (row.non_billable, row.edited) = (false, true);
        row.note.clear();
        row.project.clear();
        assert_eq!(
            row.spoken("Sent"),
            "Audit, start 3:00 PM, actual 40m, billable 45m, set by hand, Sent"
        );
    }

    #[test]
    fn a_preview_has_its_own_view_and_the_entries_keep_theirs() {
        let views = [View::Table, View::Timeline];
        for (entries, other) in [(views[0], views[1]), (views[1], views[0])] {
            let prefer = other == View::Timeline;
            // Preferred or picked, and gone with the preview.
            assert!(view_on_screen(entries, true, None, prefer) == other);
            assert!(view_on_screen(entries, true, Some(entries), prefer) == entries);
            assert!(view_on_screen(entries, true, Some(other), !prefer) == other);
            assert!(view_on_screen(entries, false, Some(other), prefer) == entries);
            // A week's preview says its own day or week; a day's, a merge or a
            // conflict leaves the title with the entries.
            assert!(title_view(entries, other, true) == other);
            assert!(title_view(entries, other, false) == entries);
        }
    }

    #[test]
    fn unticked_suggestions_leave_the_normal_view() {
        let nothing = Plan::default();
        let ticked = Plan { superseded: vec![1], ..Plan::default() };
        assert!(!chat::chat_previews(None, &[]));
        // Offered, ticked, and unticked again.
        for (plan, previews) in [(&nothing, false), (&ticked, true), (&nothing, false)] {
            assert!(chat::chat_previews(Some(plan), &[]) == previews);
        }
        assert!(chat::chat_previews(None, &["overlap".to_string()]));
    }

    #[test]
    fn an_open_entry_keeps_its_keys_wherever_the_focus_is() {
        for in_timeline in [false, true] {
            assert_eq!(table_context(false, false, true, in_timeline, false), EDIT_CONTEXT);
            assert_eq!(table_context(true, false, true, in_timeline, false), MERGE_CONTEXT);
        }
        assert_eq!(table_context(false, false, false, false, false), TABLE_CONTEXT);
        assert_eq!(table_context(false, false, false, true, false), TABLE_AND_TIMELINE);
        assert_eq!(table_context(false, true, false, true, false), CONFLICT_CONTEXT);
        // The chat's keys are added where the entries are its own.
        assert_eq!(table_context(false, false, false, false, true), "ReviewTable ReviewChatOpen");
        assert_eq!(table_context(false, false, true, false, true), EDIT_CONTEXT);
    }

    #[test]
    fn title_always_says_what_to_submit() {
        let week = "This week · Mon 30 Nov – Sun 6 Dec";
        let titles = title_texts(week, 20, "9h", "8h", 14, 2, 0);
        assert_eq!(titles[0].0, week);
        assert_eq!(titles[0].1, "20 sessions · actual 9h · billable 8h · 14 to submit · 2 queued");
        assert!(titles.iter().all(|(_, summary)| summary.contains("14 to submit")));
        assert_eq!(titles.last().unwrap(), &("This week".into(), "14 to submit".into()));
        // An older week has only its dates, and there may be nothing to submit.
        let titles = title_texts("Mon 2 Nov – Sun 8 Nov", 20, "9h", "8h", 0, 0, 0);
        assert_eq!(titles.last().unwrap(), &("Mon 2 Nov – Sun 8 Nov".into(), String::new()));
        // Conflicts are never left out for room.
        let titles = title_texts("This week", 20, "9h", "8h", 14, 2, 1);
        assert!(titles.iter().all(|(_, summary)| summary.contains("1 conflict")));
        let titles = title_texts("This week", 20, "9h", "8h", 0, 0, 2);
        assert_eq!(titles.last().unwrap().1, "2 conflicts");
    }
}

/// The row the table's selection is on.
/// `resolved` is an entry whose conflict was just resolved: should it not be
/// listed, nothing is selected, or the next key would act on another one.
fn selected_row(
    sessions: &[SessionRecord],
    selected: Option<i64>,
    resolved: Option<i64>,
) -> Option<usize> {
    let found = sessions.iter().position(|s| Some(s.id) == selected);
    let none = selected.is_some() && selected == resolved;
    found.or((!none && !sessions.is_empty()).then_some(0))
}

/// The week to show for an entry that starts at `start`, if it isn't in the
/// one shown.
fn other_week(start: Millis, (from, to): (Millis, Millis), monday: bool) -> Option<Millis> {
    (!(from..to).contains(&start)).then(|| week_start(start, monday))
}

#[cfg(test)]
mod conflict_notice_tests {
    use super::*;

    fn entries() -> Vec<SessionRecord> {
        let mut store = quarter_storage::Store::open_in_memory().unwrap();
        crate::demo::seed(&mut store);
        store.recent_sessions(3).unwrap()
    }

    #[test]
    fn an_entry_that_was_resolved_and_is_gone_leaves_nothing_selected() {
        let entries = entries();
        let [a, b] = [entries[0].id, entries[1].id];
        assert_eq!(selected_row(&entries, Some(b), Some(b)), Some(1));
        // Hidden, or in another week: not the first row instead.
        assert_eq!(selected_row(&entries[..1], Some(b), Some(b)), None);
        assert_eq!(selected_row(&[], Some(b), Some(b)), None);
        // Any other selection falls back as before.
        assert_eq!(selected_row(&entries[..1], Some(b), None), Some(0));
        assert_eq!(selected_row(&entries[..1], Some(b), Some(a)), Some(0));
        assert_eq!(selected_row(&entries, None, None), Some(0));
    }

    #[test]
    fn the_week_of_an_entry_that_moved_out_is_shown() {
        let start = week_start(1_796_040_000_000, true);
        let week = (start, next_week(start));
        assert_eq!(other_week(start + HOUR, week, true), None);
        assert_eq!(other_week(start - HOUR, week, true), Some(prev_week(start, true)));
        assert_eq!(other_week(week.1 + HOUR, week, true), Some(week.1));
    }

    #[test]
    fn no_full_stop_comes_before_the_undo_hint() {
        assert_eq!(undoable("Removed the call."), undoable("Removed the call"));
    }

    #[test]
    fn enter_resolves_a_conflict() {
        assert_eq!(enter_name(SubmitStatus::Conflict), "Resolve");
        assert_eq!(enter_name(SubmitStatus::Draft), "Edit");
        assert_eq!(
            status_style(
                SubmitStatus::Conflict,
                true,
                false,
                &Theme::for_appearance(gpui::WindowAppearance::Light)
            )
            .0,
            "Conflict"
        );
    }

    #[test]
    fn a_held_deletion_waits_and_says_why() {
        let theme = Theme::for_appearance(gpui::WindowAppearance::Light);
        let label = |status, held| status_style(status, true, held, &theme);
        assert_eq!(label(SubmitStatus::Delete, true), ("Waiting", theme.muted));
        // Claimed: it is going out, whatever the store says.
        assert_eq!(status_style(SubmitStatus::Deleting, false, true, &theme).0, "Deleting…");

        let start = day_start(1_796_040_000_000) + 12 * HOUR;
        let other = Some(("Audit", start));
        let day = format::local_day_label(start, utc_offset_secs(start));
        assert_eq!(
            held_notice(Held::Conflict, other),
            format!("Deleted once the conflict in “Audit” on {day} is resolved")
        );
        assert_eq!(
            held_notice(Held::Stuck, other),
            format!("Deleted once “Audit” on {day} is submitted or fixed")
        );
        assert_eq!(
            held_notice(Held::Unsent, other),
            format!("Deleted once “Audit” on {day} is sent")
        );
        assert_eq!(
            held_notice(Held::Stuck, None),
            "Deleted once the other entry from the same edit is submitted or fixed"
        );
    }

    #[test]
    fn keeping_promises_no_more_than_is_known() {
        assert_eq!(kept_notice(false, "Acme"), "Kept. It stays in Acme");
        // Also a refused one: an attempt before the refusal may have landed.
        assert_eq!(
            kept_notice(true, "Acme"),
            "Kept. If Acme already deleted it, it shows as discarded once that is read"
        );
    }

    #[test]
    fn a_deletion_offers_only_what_the_keys_do() {
        let held = Some("Deleted later".to_string());
        assert_eq!(being_deleted(SubmitStatus::Delete, None), "Being deleted. ⌫ keeps it");
        assert_eq!(being_deleted(SubmitStatus::Delete, held.clone()), "Deleted later. ⌫ keeps it");
        // ⌫ is refused while the request is out.
        assert_eq!(being_deleted(SubmitStatus::Deleting, None), "Being deleted");
        assert_eq!(held_footer("Deleted later".into(), "U"), "Deleted later, U takes it back");
        assert_eq!(held_footer("Deleted later".into(), ""), "Deleted later");
    }

    #[test]
    fn submitting_all_says_how_many_conflicts_it_skipped() {
        assert_eq!(submit_all_notice(2, 0, false), "Submitting 2 entries");
        assert_eq!(submit_all_notice(1, 1, false), "Submitting 1 entry · skipped 1 conflict");
        assert_eq!(
            submit_all_notice(0, 2, true),
            "Nothing to submit this day · skipped 2 conflicts"
        );
    }
}

#[cfg(test)]
mod export_tests {
    use super::*;
    use quarter_core::{MINUTE, Tracker, TrackerConfig};
    use quarter_storage::{NewSessions, Store};

    #[test]
    fn exports_project_time_and_escapes_notes() {
        let mut store = Store::open_in_memory().unwrap();
        let project = store.create_local_project("Ops, Inc.").unwrap();
        let catalog = store.load_catalog(LOCAL_PROVIDER).unwrap();
        let task = catalog.tasks[catalog.task_indices_in(project)[0] as usize].id;
        let mut tracker = Tracker::new(TrackerConfig::default(), TimerState::Idle);
        let now = now_ms();
        let start = tracker.start(task, now).unwrap();
        let config = NewSessions::drafts(LOCAL_PROVIDER);
        store.apply(&start, |_| None, config).unwrap();
        let stop = tracker.stop(now + 15 * MINUTE).unwrap();
        let id = store.apply(&stop, |_| None, config).unwrap().unwrap();
        store.set_note(id, "=test, \"quoted\"\nnext").unwrap();
        let sessions = store.sessions_between(now, now + 1).unwrap();
        let (csv, count) = time_logs_csv(&sessions);
        assert_eq!(count, 1);
        assert!(
            csv.contains(
                "\"local\",\"Ops, Inc.\",\"\",\"'=test, \"\"quoted\"\"\nnext\",15.000000,"
            )
        );
        store.discard(&[id], false).unwrap();
        assert_eq!(time_logs_csv(&store.sessions_between(now, now + 1).unwrap()).1, 0);
    }
}

#[cfg(test)]
mod pinned_day_tests {
    use super::*;
    use gpui::{TestAppContext, point, size};

    /// Three days of four entries, in a window five rows high.
    struct Host {
        scroll: UniformListScrollHandle,
        items: Rc<[Item]>,
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let theme = Theme::for_appearance(gpui::WindowAppearance::Dark);
            let items = self.items.clone();
            let pinned = PinnedDay { items, today: 0, merge_key: String::new(), theme };
            let rows = uniform_list("rows", self.items.len(), |range, _, _| {
                range.map(|_| table_row().h(px(ROW_HEIGHT))).collect::<Vec<_>>()
            });
            let rows = rows.with_decoration(pinned).track_scroll(&self.scroll).flex_1();
            div().size_full().flex().flex_col().child(rows)
        }
    }

    #[gpui::test]
    fn the_day_stays_at_the_top_until_the_next_one_pushes_it_out(cx: &mut TestAppContext) {
        let day = |n: Millis| {
            let h = DayHeader {
                day: n * 24 * HOUR,
                actual_ms: 0,
                billable_ms: 0,
                drafts: 0,
                mergeable: 0,
            };
            std::iter::once(Item::Header(h)).chain((0..4).map(Item::Session))
        };
        let items: Rc<[Item]> = (0..3).flat_map(day).collect();
        let scroll = UniformListScrollHandle::new();
        let handle = scroll.clone();
        let (view, cx) = cx.add_window_view(|_, _| Host { scroll, items });
        cx.simulate_resize(size(px(600.), px(5. * ROW_HEIGHT)));
        // Rows scrolled, and where the pinned header is then.
        for (rows, top) in [(0., 0.), (0.5, 0.), (3., 0.), (4.25, -0.25), (4.75, -0.75), (5., 0.)] {
            handle.0.borrow().base_handle.set_offset(point(px(0.), px(-rows * ROW_HEIGHT)));
            view.update(cx, |_, cx| cx.notify());
            cx.run_until_parked();
            let bounds = cx.debug_bounds("pinned-day").expect("a day is pinned");
            assert_eq!(bounds.top(), px(top * ROW_HEIGHT), "{rows} rows down");
            assert_eq!(bounds.size, size(px(600.), px(ROW_HEIGHT)));
        }
    }
}
