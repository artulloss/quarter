//! "Review Time" window: one week of recorded sessions under a header per
//! day, their billable time and their submission state. Keyboard-first:
//!
//! * `[` / `]` page to the previous / next week (the week start is a setting).
//! * ↑/↓ select · ↵ edit billable time and description · D edit the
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
//! * In the edit bar: ⇥ switches field, Space ticks Billable, ↵ saves all of
//!   it at once, esc cancels. Durations accept
//!   `1:15`, `75`, `1h 15m`, `1.25h`, `1.25`.
//! * `M` merges the selected draft with the drafts directly before and after
//!   it for the same task (same day): preview, then ↵ applies and esc cancels.
//! * With AI on, `/` opens the chat bar for the selected entry's day: describe
//!   a change ("I took lunch from 12 to 12:45"), check the preview, refine it
//!   in follow-ups, then ⌘↵ (or ↵ on an empty line) applies it and esc
//!   discards it. ⌘Z undoes the last applied edit, ⇧⌘Z applies it again.
//!
//! * With Context Awareness and its activity timeline on, a strip above the
//!   table points out time that looks worked but untracked ("You appear to
//!   have worked on WSP between 14:15 and 15:00 without a timer") or tracked
//!   on another project. `A` applies it (adds a draft, or moves that time),
//!   `N` hides it for good, `⇧N` also stops Quarter from making that match
//!   again. ⌘Z undoes each. Nothing changes without one of these.
//!
//! Actual time is never changed: the edit bar sets the billable override, and
//! chat edits supersede entries (kept and restorable) with new ones.
//!
//! Every action also has a pointer path: the footer's keys are buttons, and
//! its "More" menu lists the actions that have none or don't fit. They run the
//! same action on the table as their key does.

use std::time::Duration;

use gpui::{
    Action, Anchor, Animation, AnimationExt as _, AnyElement, App, ClickEvent, Context, Div,
    Entity, FocusHandle, Focusable, FontWeight, Hsla, Role, ScrollStrategy, SharedString, Stateful,
    Subscription, TextRun, Toggled, UniformListScrollHandle, WeakEntity, Window, accesskit,
    actions, div, prelude::*, px, uniform_list,
};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::checkbox::Checkbox;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Disableable as _, IconName, Sizable as _};
use quarter_ai::{AiError, Message, Request, Schema};
use quarter_core::context::{ReviewSuggestion, SuggestionKind};
use quarter_core::timeedit::{self, Plan, RemoteEffect, RowChange};
use quarter_core::{HOUR, Millis, TaskId, TimerState, format, now_ms};
use quarter_platform::utc_offset_secs;
use quarter_storage::{LOCAL_PROVIDER, SessionRecord, SubmitStatus};

use crate::a11y::Spoken as _;
use crate::date_popup::DatePopup;
use crate::model::AppModel;
use crate::review_ai::{day_start, next_week, prev_week, week_start};
use crate::review_list::{DayHeader, Item, group_by_day, merge_run};
use crate::review_suggestions::ReviewItem;
use crate::text_input::{InputColors, TextInput};
use crate::theme::{Ellipsize, Theme};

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
        OpenChat,
        ChatSend,
        ChatApply,
        ChatEscape,
        UndoEdit,
        RedoEdit,
        ManageUsage,
        OpenTask,
        Merge,
        MergeApply,
        MergeCancel,
        PrevWeek,
        NextWeek,
        Export,
        AcceptSuggestion,
        DismissSuggestion,
        RejectSuggestion
    ]
);

pub(crate) const CONTEXT: &str = "Review";
pub(crate) const TABLE_CONTEXT: &str = "ReviewTable";
pub(crate) const EDIT_CONTEXT: &str = "ReviewEdit";
/// The edit bar's Billable checkbox.
pub(crate) const CHECK_CONTEXT: &str = "ReviewEditCheck";
pub(crate) const CHAT_CONTEXT: &str = "ReviewChat";
/// The table while a merge preview is shown.
pub(crate) const MERGE_CONTEXT: &str = "ReviewMerge";
const GAP: f32 = 12.;
const PAD_X: f32 = 16.;
/// Room for the traffic lights in the title bar.
const TITLE_LEFT: f32 = 84.;
const TITLE_GAP: f32 = 16.;
/// An extra-small icon button.
const WEEK_BUTTON: f32 = 20.;
/// Narrowest the task column may get before lower-priority columns are hidden.
const MIN_TASK: f32 = 160.;
/// Two lines: task name and description.
const ROW_HEIGHT: f32 = 44.;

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

/// Columns that fit `width`, dropping the least important first so the task
/// name always keeps `MIN_TASK`.
/// " — ⌘Z to undo", or nothing when undo is unbound.
fn undo_suffix() -> String {
    crate::keymap::token("review.undo", ", ", " to undo")
}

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
    name: &'static str,
    /// `None` for a hint that is only text.
    action: Option<Box<dyn Action>>,
    /// The highest rank goes first when the hints don't all fit. `None` is
    /// never in the footer.
    rank: Option<u8>,
}

impl Hint {
    fn text(&self) -> String {
        keyed(&self.key, self.name)
    }
}

/// `S Submit`, or `Submit` when the action is unbound.
fn keyed(key: &str, name: &str) -> String {
    if key.is_empty() { name.to_string() } else { format!("{key} {name}") }
}

/// An action shown in the footer when there is room.
fn hint(rank: u8, key: String, name: &'static str, action: impl Action) -> Hint {
    Hint { key, name, action: Some(Box::new(action)), rank: Some(rank) }
}

/// An action that is only in the "More" menu, which finds its key itself.
fn in_menu(name: &'static str, action: impl Action) -> Hint {
    Hint { key: String::new(), name, action: Some(Box::new(action)), rank: None }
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

/// A key hint that also does what the key does: it runs `action` where `on` is
/// and leaves the focus there, as if the key had been pressed.
fn key_button(
    key: &str,
    name: &'static str,
    action: Box<dyn Action>,
    on: &FocusHandle,
    theme: &Theme,
) -> Stateful<Div> {
    let theme = *theme;
    let on = on.clone();
    key_text(keyed(key, name), &theme)
        .id(name)
        .button(name, key)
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
) -> Vec<(String, String)> {
    // "This week · Mon 30 Nov – Sun 6 Dec" is "This week" when short.
    let short_week = week.split(" · ").next().unwrap_or(week);
    let sessions = format!("{count} sessions");
    let actual = format!("actual {actual}");
    let billable = format!("billable {billable}");
    let submit = (drafts > 0).then(|| format!("{drafts} to submit"));
    let queued = (outbox > 0).then(|| format!("{outbox} queued"));
    let line = |week: &str, parts: &[Option<&String>]| {
        let parts: Vec<&str> = parts.iter().flatten().map(|s| s.as_str()).collect();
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

struct EditState {
    session: i64,
    duration: Entity<TextInput>,
    note: Entity<TextInput>,
    /// The choice made in the Billable checkbox; `None` = not touched.
    billable: Option<bool>,
    billable_focus: FocusHandle,
    error: Option<String>,
}

impl EditState {
    /// The fields in ⇥ order.
    fn handles(&self, cx: &App) -> [FocusHandle; 3] {
        [self.duration.focus_handle(cx), self.billable_focus.clone(), self.note.focus_handle(cx)]
    }
}

/// The AI chat bar and its current proposal.
struct Chat {
    input: Entity<TextInput>,
    /// Local midnight of the day being edited.
    day: Millis,
    /// Conversation as sent to the AI (user text, assistant JSON).
    messages: Vec<Message>,
    /// What the person asked, for the edit log.
    requests: Vec<String>,
    reply: Option<String>,
    plan: Option<Plan>,
    /// Validation problems with the latest proposal.
    problems: Vec<String>,
    busy: bool,
    error: Option<String>,
    usage_limit: bool,
    /// Bumped per request; stale answers are dropped.
    epoch: u64,
}

/// A merge waiting for ↵.
struct PendingMerge {
    plan: Plan,
    count: usize,
    /// Task and start of the merged entry, to select it once applied.
    task: TaskId,
    start: Millis,
}

pub struct HistoryView {
    model: Entity<AppModel>,
    focus: FocusHandle,
    theme: Theme,
    /// Selected session id; survives reloads and reordering.
    selected: Option<i64>,
    scroll: UniformListScrollHandle,
    editing: Option<EditState>,
    /// The export bar's date range, while it is open.
    export_dates: Option<Entity<DatePopup>>,
    chat: Option<Chat>,
    merge: Option<PendingMerge>,
    /// Feedback for the last action (e.g. "nothing to submit").
    notice: Option<String>,
    /// A sent entry whose ⌫ was pressed once, and when: a second ⌫ on it
    /// within [`CONFIRM_DELETE_MS`] deletes it from the provider.
    confirm_delete: Option<(i64, Millis)>,
    /// Close was pressed once with changes to sent entries not submitted.
    close_warned: bool,
    _subscriptions: Vec<Subscription>,
}

/// One pulse of "Thinking…", there and back.
const PULSE: Duration = Duration::from_millis(1400);
/// Enough for a slow fade.
const PULSE_FPS: f32 = 20.;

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
        let subscriptions = vec![
            cx.observe(&model, |_, _, cx| cx.notify()),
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
                    for input in [&edit.duration, &edit.note] {
                        input.update(cx, |i, cx| {
                            i.colors = colors;
                            cx.notify();
                        });
                    }
                }
                cx.notify();
            }),
            cx.on_release(move |_, cx| {
                release_model.update(cx, |model, cx| model.history_closed(cx));
            }),
        ];
        let selected = model.read(cx).sessions.first().map(|s| s.id);
        Self {
            model,
            focus,
            theme: Theme::for_appearance(window.appearance()),
            selected,
            scroll: UniformListScrollHandle::new(),
            editing: None,
            export_dates: None,
            chat: None,
            merge: None,
            notice: None,
            confirm_delete: None,
            close_warned: false,
            _subscriptions: subscriptions,
        }
    }

    fn sessions<'a>(&self, cx: &'a App) -> &'a [SessionRecord] {
        &self.model.read(cx).sessions
    }

    fn selected_index(&self, cx: &App) -> Option<usize> {
        let sessions = self.sessions(cx);
        let found = self.selected.and_then(|id| sessions.iter().position(|s| s.id == id));
        found.or(if sessions.is_empty() { None } else { Some(0) })
    }

    fn selected_session(&self, cx: &App) -> Option<SessionRecord> {
        self.selected_index(cx).map(|ix| self.sessions(cx)[ix].clone())
    }

    fn move_selection(&mut self, delta: isize, cx: &mut Context<Self>) {
        let len = self.sessions(cx).len();
        if len == 0 {
            return;
        }
        let ix = self.selected_index(cx).unwrap_or(0) as isize + delta;
        let ix = ix.clamp(0, len as isize - 1) as usize;
        self.selected = Some(self.sessions(cx)[ix].id);
        let item_ix = self.item_index(ix, cx);
        self.scroll.scroll_to_item(item_ix, ScrollStrategy::Center);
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

    fn next_week(&mut self, _: &NextWeek, _: &mut Window, cx: &mut Context<Self>) {
        self.page_week(true, cx);
    }

    /// Shows the previous or next week, selecting its newest entry. Stops at
    /// the current week.
    fn page_week(&mut self, forward: bool, cx: &mut Context<Self>) {
        if self.merge.is_some()
            || self.chat.as_ref().is_some_and(|c| c.plan.is_some() || !c.problems.is_empty())
        {
            self.notice = Some("Apply or discard the preview first".into());
            cx.notify();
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
        self.editing = None;
        self.model.update(cx, |m, cx| m.set_history_week(Some(target), cx));
        self.selected = self.sessions(cx).first().map(|s| s.id);
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        self.notice = None;
        self.sync_chat_day(None, cx);
        // An empty week leaves nothing selected; don't keep chatting about a
        // day that is no longer on screen.
        if self.chat.as_ref().is_some_and(|c| c.day < target || c.day >= next_week(target)) {
            self.chat = None;
        }
        cx.notify();
    }

    fn close(&mut self, _: &CloseHistory, window: &mut Window, cx: &mut Context<Self>) {
        if self.export_dates.is_some() {
            self.close_export(window, cx);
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
        self.move_selection(1, cx);
    }

    fn select_prev(&mut self, _: &SelectPrev, _: &mut Window, cx: &mut Context<Self>) {
        self.move_selection(-1, cx);
    }

    fn edit(&mut self, _: &Edit, window: &mut Window, cx: &mut Context<Self>) {
        self.open_editor(false, window, cx);
    }

    fn describe(&mut self, _: &Describe, window: &mut Window, cx: &mut Context<Self>) {
        self.open_editor(true, window, cx);
    }

    fn toggle_billable(&mut self, _: &ToggleBillable, _: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = self.selected_session(cx) else {
            return;
        };
        if !s.status.editable() {
            self.notice = Some(match s.status {
                SubmitStatus::Sending => "Being submitted right now".into(),
                SubmitStatus::Updating => "Being updated right now".into(),
                SubmitStatus::Deleting => "Being deleted right now".into(),
                _ => "Restore it first (⌫)".into(),
            });
        } else if self.model.update(cx, |m, cx| m.set_billable(s.id, !s.billable, cx)) {
            self.notice = Some(billable_notice(!s.billable, s.provider == LOCAL_PROVIDER).into());
        } else {
            self.notice = Some("This entry can't be changed right now".into());
        }
        cx.notify();
    }

    fn open_editor(&mut self, focus_note: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = self.selected_session(cx) else {
            return;
        };
        if !s.status.editable() {
            self.notice = Some(match s.status {
                SubmitStatus::Sending => "Being submitted right now".into(),
                SubmitStatus::Updating => "Being updated right now".into(),
                SubmitStatus::Deleting => "Being deleted right now".into(),
                _ => "Restore it first (⌫)".into(),
            });
            cx.notify();
            return;
        }
        let colors = input_colors(&self.theme);
        let duration = cx.new(|cx| {
            let mut input = TextInput::new("1:15, 75m, 1.25", colors, cx).labelled("Time");
            input.set_text(&format::hm(s.billable_ms), cx);
            input
        });
        let note = cx.new(|cx| {
            let mut input =
                TextInput::new("What did you work on?", colors, cx).labelled("Description");
            input.set_text(&s.note, cx);
            input
        });
        if focus_note { note.focus_handle(cx) } else { duration.focus_handle(cx) }
            .focus(window, cx);
        self.editing = Some(EditState {
            session: s.id,
            duration,
            note,
            billable: None,
            billable_focus: cx.focus_handle(),
            error: None,
        });
        self.notice = None;
        cx.notify();
    }

    fn next_field(&mut self, _: &NextField, window: &mut Window, cx: &mut Context<Self>) {
        self.move_field(1, window, cx);
    }

    fn prev_field(&mut self, _: &PrevField, window: &mut Window, cx: &mut Context<Self>) {
        self.move_field(-1, window, cx);
    }

    fn move_field(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = &self.editing else { return };
        let fields = edit.handles(cx);
        let ix = fields
            .iter()
            .position(|f| f.is_focused(window))
            .map_or(0, |ix| (ix as isize + delta).rem_euclid(fields.len() as isize) as usize);
        fields[ix].focus(window, cx);
        cx.notify();
    }

    /// Whether the edit bar's Billable checkbox is on.
    fn edit_billable(&self, edit: &EditState, cx: &App) -> bool {
        edit.billable.unwrap_or_else(|| {
            self.sessions(cx).iter().find(|s| s.id == edit.session).is_none_or(|s| s.billable)
        })
    }

    /// Switches the edit bar's Billable checkbox. Saved with the other fields.
    fn toggle_field(&mut self, _: &ToggleField, window: &mut Window, cx: &mut Context<Self>) {
        let Some(on) = self.editing.as_ref().map(|e| self.edit_billable(e, cx)) else { return };
        if let Some(edit) = &mut self.editing {
            edit.billable = Some(!on);
            edit.billable_focus.focus(window, cx);
        }
        cx.notify();
    }

    fn cancel_edit(&mut self, _: &CancelEdit, window: &mut Window, cx: &mut Context<Self>) {
        self.editing = None;
        self.focus.focus(window, cx);
        cx.notify();
    }

    fn save_edit(&mut self, _: &SaveEdit, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = &mut self.editing else {
            return;
        };
        let raw = edit.duration.read(cx).text().to_string();
        let Some(ms) = format::parse_duration(&raw) else {
            edit.error = Some(format!("“{}” is not a duration. Try 1:15, 75m or 1.25", raw.trim()));
            cx.notify();
            return;
        };
        let note = edit.note.read(cx).text().trim().to_string();
        let (id, billable) = (edit.session, edit.billable);
        let session = self.sessions(cx).iter().find(|s| s.id == id);
        let local = session.is_some_and(|s| s.provider == LOCAL_PROVIDER);
        let remote = session.is_some_and(|s| s.status.remote());
        // Only a change: otherwise the entry keeps following its task's default.
        let billable = billable.filter(|on| session.is_none_or(|s| s.billable != *on));
        if remote && ms < 30_000 {
            if let Some(edit) = &mut self.editing {
                edit.error = Some("Already submitted. To remove it, discard it (⌫) instead".into());
            }
            cx.notify();
            return;
        }
        let ok = self.model.update(cx, |m, cx| m.edit_session(id, ms, &note, billable, cx));
        if ok {
            self.editing = None;
            if let Some(on) = billable {
                self.notice = Some(billable_notice(on, local).into());
            }
            self.focus.focus(window, cx);
        } else if let Some(edit) = &mut self.editing {
            edit.error = Some("This entry can't be edited right now".into());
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
        self.editing = None;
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
        // Noon UTC can fall on the next day in far-eastern time zones.
        // Convert calendar midnight directly with the local offset.
        let midnight = |day: i64| {
            let wall = day * 24 * HOUR;
            let guess = wall - i64::from(utc_offset_secs(wall)) * 1000;
            wall - i64::from(utc_offset_secs(guess)) * 1000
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
                Some("Being deleted. ⌫ keeps it".into())
            }
            SubmitStatus::Sent => Some("Already submitted".into()),
            SubmitStatus::Discarded => Some("Discarded. Restore it first (⌫)".into()),
            SubmitStatus::Superseded => None,
        };
        cx.notify();
    }

    fn submit_all(&mut self, _: &SubmitAll, _: &mut Window, cx: &mut Context<Self>) {
        let ids: Vec<i64> = self
            .sessions(cx)
            .iter()
            .filter(|s| s.provider != LOCAL_PROVIDER && s.status.to_submit() && s.billable_ms > 0)
            .map(|s| s.id)
            .collect();
        self.notice = if ids.is_empty() {
            Some("Nothing to submit this week".into())
        } else {
            self.model.update(cx, |m, cx| m.submit(&ids, cx));
            Some(format!(
                "Submitting {} {}",
                ids.len(),
                if ids.len() == 1 { "entry" } else { "entries" }
            ))
        };
        cx.notify();
    }

    fn unqueue(&mut self, _: &Unqueue, _: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = self.selected_session(cx) else {
            return;
        };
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
                    Some(format!("Reverted to what {web} has"))
                } else {
                    let moved = s
                        .remote_values
                        .as_ref()
                        .is_some_and(|v| v.started_at.is_some_and(|t| t != s.submit_start));
                    Some(if moved {
                        format!(
                            "A time edit moved it{}",
                            crate::keymap::token("review.undo", ", ", " undoes the edit")
                        )
                    } else {
                        format!("Can't revert: what {web} has wasn't recorded")
                    })
                }
            }
            SubmitStatus::Sending | SubmitStatus::Updating | SubmitStatus::Deleting => {
                Some("Being sent right now".into())
            }
            _ => None,
        };
        cx.notify();
    }

    fn discard_or_restore(&mut self, _: &DiscardOrRestore, _: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = self.selected_session(cx) else {
            return;
        };
        self.notice = match s.status {
            SubmitStatus::Discarded => {
                self.model.update(cx, |m, cx| m.restore(&[s.id], cx));
                None
            }
            SubmitStatus::MarkedDelete | SubmitStatus::Delete | SubmitStatus::DeleteFailed => {
                self.model.update(cx, |m, cx| m.restore(&[s.id], cx));
                Some("Kept. It stays in the provider".into())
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
            _ => Some("Being submitted right now. Try again in a moment".into()),
        };
        cx.notify();
    }

    // ---- AI chat -----------------------------------------------------------------

    /// A fresh chat bar for the day starting at `day`.
    fn new_chat(&self, day: Millis, cx: &mut Context<Self>) -> Chat {
        let colors = input_colors(&self.theme);
        let input = cx.new(|cx| {
            TextInput::new("Describe a change, e.g. “I took lunch from 12 to 12:45”", colors, cx)
                .labelled("Ask AI to change this day")
        });
        Chat {
            input,
            day,
            messages: Vec::new(),
            requests: Vec::new(),
            reply: None,
            plan: None,
            problems: Vec::new(),
            busy: false,
            error: None,
            usage_limit: false,
            epoch: 0,
        }
    }

    /// Keeps an open chat on the selected entry's day; moving to another day
    /// starts a fresh conversation there (any unapplied proposal is dropped).
    /// With a window, focus moves to the new input if the old one had it.
    fn sync_chat_day(&mut self, window: Option<&mut Window>, cx: &mut Context<Self>) {
        let Some(chat) = &self.chat else { return };
        // A proposal hides the table; never drop it for a selection the
        // person can't see.
        if chat.plan.is_some() || !chat.problems.is_empty() {
            return;
        }
        let Some(sel) = self.selected_session(cx) else { return };
        let day = day_start(sel.started_at);
        if chat.day == day {
            return;
        }
        // Keep epochs increasing so a late answer for the old day is dropped.
        let epoch = chat.epoch + 1;
        let had_focus = window.as_ref().is_some_and(|w| chat.input.focus_handle(cx).is_focused(w));
        let mut chat = self.new_chat(day, cx);
        chat.epoch = epoch;
        if let (true, Some(window)) = (had_focus, window) {
            chat.input.focus_handle(cx).focus(window, cx);
        }
        self.chat = Some(chat);
    }

    /// `/`: opens the chat bar for the selected entry's day.
    fn open_chat(&mut self, _: &OpenChat, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.read(cx).ai().is_none() {
            let problem = self.model.read(cx).ai_state.problem.as_deref().map(String::from);
            self.notice =
                Some(problem.unwrap_or_else(|| {
                    format!("Turn on AI in {}", crate::keymap::settings_token())
                }));
            cx.notify();
            return;
        }
        self.editing = None;
        let ts = self.selected_session(cx).map_or_else(now_ms, |s| s.started_at);
        let day = day_start(ts);
        match &mut self.chat {
            Some(chat) if chat.day == day => {}
            _ => self.chat = Some(self.new_chat(day, cx)),
        }
        if let Some(chat) = &self.chat {
            chat.input.focus_handle(cx).focus(window, cx);
        }
        self.notice = None;
        cx.notify();
    }

    /// ↵: sends the request (or applies the proposal when the line is empty).
    fn chat_send(&mut self, _: &ChatSend, window: &mut Window, cx: &mut Context<Self>) {
        let Some(chat) = &mut self.chat else { return };
        let text = chat.input.read(cx).text().trim().to_string();
        if text.is_empty() {
            if chat.plan.is_some() {
                self.chat_apply(&ChatApply, window, cx);
            }
            return;
        }
        if chat.busy {
            return;
        }
        chat.input.update(cx, |i, cx| i.set_text("", cx));
        chat.messages.push(Message::user(text.clone()));
        chat.requests.push(text);
        self.ask_ai(true, cx);
    }

    /// Sends the conversation. `may_retry`: on an invalid proposal, tell the
    /// AI what was wrong and ask once more before showing the problems.
    fn ask_ai(&mut self, may_retry: bool, cx: &mut Context<Self>) {
        let Some(chat) = &mut self.chat else { return };
        let model = self.model.read(cx);
        let Some(ai) = model.ai() else {
            chat.error =
                Some(format!("AI is off. Turn it on in {}", crate::keymap::settings_token()));
            cx.notify();
            return;
        };
        let day = model.review_day(chat.day);
        let request = Request {
            instructions: model.review_instructions(&day),
            messages: chat.messages.clone(),
            schema: Some(Schema { name: "time_edit", schema: timeedit::proposal_schema() }),
        };
        chat.busy = true;
        chat.error = None;
        chat.usage_limit = false;
        chat.epoch += 1;
        let epoch = chat.epoch;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = crate::ai::run_json(ai, request).await;
            let _ = this.update(cx, |this, cx| this.on_answer(epoch, may_retry, result, cx));
        })
        .detach();
    }

    fn on_answer(
        &mut self,
        epoch: u64,
        may_retry: bool,
        result: quarter_ai::AiResult<(serde_json::Value, String)>,
        cx: &mut Context<Self>,
    ) {
        let Some(chat) = &mut self.chat else { return };
        if chat.epoch != epoch {
            return;
        }
        chat.busy = false;
        let value = match result {
            Ok((v, _via)) => v,
            Err(e) => {
                chat.usage_limit = e == AiError::UsageLimit;
                chat.error = Some(match e {
                    AiError::UsageLimit => "Usage limit reached. Review your plan or this \
                                           app's limit in ChatGPT settings"
                        .into(),
                    other => other.to_string(),
                });
                // Give the request back so it can be resent.
                if let Some(m) = chat.messages.pop_if(|m| m.role == quarter_ai::Role::User) {
                    chat.requests.pop();
                    chat.input.update(cx, |i, cx| i.set_text(&m.text, cx));
                }
                cx.notify();
                return;
            }
        };
        chat.messages.push(Message::assistant(value.to_string()));
        let model = self.model.read(cx);
        let day = model.review_day(chat.day);
        let outcome =
            timeedit::parse_proposal(&value, chat.day).map_err(|e| vec![e]).and_then(|p| {
                chat.reply = Some(p.reply).filter(|r| !r.is_empty());
                model.plan_edit(&day, &p.ops)
            });
        match outcome {
            Ok(plan) => {
                chat.problems.clear();
                chat.plan = (!plan.is_empty()).then_some(plan);
            }
            Err(problems) if may_retry => {
                chat.messages.push(Message::user(format!(
                    "The app rejected that proposal:\n- {}\nFix these problems and send the \
                     complete operations list again.",
                    problems.join("\n- ")
                )));
                self.ask_ai(false, cx);
                return;
            }
            Err(problems) => {
                chat.plan = None;
                chat.problems = problems;
            }
        }
        cx.notify();
    }

    /// ⌘↵: applies the previewed edit.
    fn chat_apply(&mut self, _: &ChatApply, window: &mut Window, cx: &mut Context<Self>) {
        let Some(chat) = &mut self.chat else { return };
        let Some(plan) = chat.plan.clone() else { return };
        if chat.busy {
            return;
        }
        let request = chat.requests.join(" / ");
        let summary = chat.reply.clone().unwrap_or_else(|| request.clone());
        let result =
            self.model.update(cx, |m, cx| m.apply_time_edit(&request, &summary, &plan, cx));
        match result {
            Ok(()) => {
                self.chat = None;
                self.notice = Some(format!("{summary}{}", undo_suffix()));
                self.focus.focus(window, cx);
            }
            Err(e) => {
                if let Some(chat) = &mut self.chat {
                    chat.error = Some(e);
                }
            }
        }
        cx.notify();
    }

    /// esc: cancels a pending request, else discards the proposal, else
    /// closes the chat bar.
    fn chat_escape(&mut self, _: &ChatEscape, window: &mut Window, cx: &mut Context<Self>) {
        let Some(chat) = &mut self.chat else { return };
        if chat.busy {
            chat.busy = false;
            chat.epoch += 1;
            if chat.messages.last().is_some_and(|m| m.role == quarter_ai::Role::User) {
                chat.messages.pop();
                chat.requests.pop();
            }
        } else if !chat.messages.is_empty() || chat.error.is_some() {
            chat.messages.clear();
            chat.requests.clear();
            chat.reply = None;
            chat.plan = None;
            chat.problems.clear();
            chat.error = None;
        } else {
            self.chat = None;
            self.focus.focus(window, cx);
        }
        cx.notify();
    }

    /// `M`: previews merging the selected draft with the consecutive
    /// same-task drafts close to it.
    fn merge(&mut self, _: &Merge, _: &mut Window, cx: &mut Context<Self>) {
        if self.chat.is_some() {
            return;
        }
        let Some(sel) = self.selected_session(cx) else { return };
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
            model.sessions.iter().find(|s| s.id == first).map_or(sel.started_at, |s| s.started_at);
        let count = ids.len();
        let day = model.review_day(day_start(sel.started_at));
        match model.plan_edit(&day, &[timeedit::Op::Merge { entries: ids, note: None }]) {
            Ok(plan) => {
                self.editing = None;
                self.notice = None;
                self.merge = Some(PendingMerge { plan, count, task: sel.task_id, start });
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
                let merged = self.sessions(cx).iter().find(|s| {
                    s.task_id == m.task
                        && s.started_at == m.start
                        && s.from_edit
                        && !s.status.gone()
                });
                if let Some(s) = merged {
                    self.selected = Some(s.id);
                }
                format!("{summary}{}", undo_suffix())
            }
            Err(e) => e,
        });
        cx.notify();
    }

    /// esc in the merge preview.
    fn merge_cancel(&mut self, _: &MergeCancel, _: &mut Window, cx: &mut Context<Self>) {
        self.merge = None;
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
        let Some(item) = self.model.read(cx).review_items().into_iter().next() else { return };
        let result = self.model.update(cx, |m, cx| answer(m, &item.suggestion, cx));
        self.notice = Some(match result {
            Ok(summary) => format!("{summary}{}", undo_suffix()),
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
        if let Some(s) = self.selected_session(cx).filter(|s| s.provider != LOCAL_PROVIDER) {
            self.model.update(cx, |m, cx| m.open_task(s.task_id, cx));
        }
    }

    fn undo_edit(&mut self, _: &UndoEdit, _: &mut Window, cx: &mut Context<Self>) {
        let msg = self.model.update(cx, |m, cx| m.undo_review(cx));
        self.notice = Some(msg);
        cx.notify();
    }

    fn redo_edit(&mut self, _: &RedoEdit, _: &mut Window, cx: &mut Context<Self>) {
        let msg = self.model.update(cx, |m, cx| m.redo_review(cx));
        self.notice = Some(msg);
        cx.notify();
    }

    fn manage_usage(&mut self, _: &ManageUsage, _: &mut Window, _: &mut Context<Self>) {
        let _ = crate::ai::open_url(quarter_ai::MANAGE_USAGE_URL);
    }

    /// The proposal in place of the table: removed rows struck through, new
    /// rows highlighted.
    fn render_preview(
        &self,
        plan: Option<&Plan>,
        problems: &[String],
        hint: String,
        day: Millis,
        cx: &App,
    ) -> AnyElement {
        let theme = &self.theme;
        let model = self.model.read(cx);
        let rounding = model.settings.rounding;
        let twelve_hour = model.settings.twelve_hour;
        // Fits "12:10 PM–12:55 PM" / "12:10–12:55".
        let range_width = if twelve_hour { 136. } else { 96. };
        let mut list = div().id("preview").flex_1().min_h_0().overflow_y_scroll().flex().flex_col();
        let header = |text: String, color: Hsla| {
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
        };
        if let Some(plan) = plan {
            list = list.child(header(hint, theme.accent));
            // What submitting does to entries already in the provider.
            let web = model.provider.as_ref().map_or("the provider", |p| p.web_name());
            let count =
                |e: RemoteEffect| plan.preview.iter().filter(|r| r.remote == Some(e)).count();
            let (updates, logs, deletes) = (
                count(RemoteEffect::Update),
                count(RemoteEffect::Log),
                count(RemoteEffect::Delete),
            );
            if updates + deletes > 0 {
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
                list = list
                    .child(header(format!("{when}, in {web}: {}", parts.join(" · ")), theme.muted));
            }
            for (ix, r) in plan.preview.iter().enumerate() {
                let (name, project) = model.task_label(r.task_id);
                let dur = r.ended_at - r.started_at;
                let billable = r.billable_ms.unwrap_or_else(|| rounding.apply(dur));
                let (mark, color) = match r.change {
                    RowChange::New => ("+", theme.accent),
                    RowChange::Removed => ("−", theme.faint),
                    RowChange::Unchanged => (" ", theme.muted),
                };
                let removed = r.change == RowChange::Removed;
                let (effect, effect_color) = match r.remote {
                    Some(RemoteEffect::Update) => ("updates", theme.accent),
                    Some(RemoteEffect::Log) => ("new entry", theme.muted),
                    Some(RemoteEffect::Delete) => ("deletes", theme.danger),
                    None => ("", theme.muted),
                };
                let times = format!(
                    "{}–{}",
                    format::time_of_day(r.started_at - day, twelve_hour),
                    format::time_of_day(r.ended_at - day, twelve_hour)
                );
                let spoken = spoken_list(&[
                    match r.change {
                        RowChange::New => "New",
                        RowChange::Removed => "Removed",
                        RowChange::Unchanged => "Unchanged",
                    },
                    &times,
                    &name,
                    &project,
                    &r.note,
                    &format!("billable {}", format::human(billable)),
                    effect,
                ]);
                list = list.child(
                    table_row()
                        .id(("change", ix))
                        .says(spoken)
                        .h(px(ROW_HEIGHT))
                        .flex_none()
                        .border_b_1()
                        .border_color(theme.border)
                        .text_size(px(13.))
                        .when(r.change == RowChange::New, |d| d.bg(theme.row_selected))
                        .when(removed, |d| d.text_color(theme.faint).line_through())
                        .child(div().w(px(12.)).flex_none().text_color(color).child(mark))
                        .child(div().w(px(range_width)).flex_none().child(times))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .child(div().ellipsize().child(format!("{name}  ·  {project}")))
                                .when(!r.note.is_empty(), |d| {
                                    d.child(
                                        div()
                                            .ellipsize()
                                            .text_size(px(12.))
                                            .when(!removed, |d| d.text_color(theme.muted))
                                            .child(r.note.clone()),
                                    )
                                }),
                        )
                        .child(
                            div()
                                .w(px(72.))
                                .flex_none()
                                .text_size(px(11.))
                                .text_color(effect_color)
                                .text_decoration_none()
                                .child(effect),
                        )
                        .child(div().w(px(64.)).flex_none().text_right().child(format::human(dur)))
                        .child(
                            div()
                                .w(px(72.))
                                .flex_none()
                                .text_right()
                                .font_weight(FontWeight::MEDIUM)
                                .when(r.billable_ms.is_some() && !removed, |d| {
                                    d.text_color(theme.accent)
                                })
                                .child(format::human(billable)),
                        ),
                );
            }
        }
        if !problems.is_empty() {
            list = list.child(header(
                "The proposal couldn't be used. Rephrase or add detail:".into(),
                theme.danger,
            ));
            for (ix, p) in problems.iter().enumerate() {
                list = list.child(
                    div()
                        .id(("problem", ix))
                        .says(p.clone())
                        .px(px(PAD_X))
                        .py_1()
                        .text_size(px(12.))
                        .text_color(theme.danger)
                        .child(p.clone()),
                );
            }
        }
        list.into_any_element()
    }

    fn render_chat_bar(&self, chat: &Chat, window: &Window, cx: &App) -> AnyElement {
        let theme = &self.theme;
        let model = self.model.read(cx);
        let plan_usage = model.ai().is_some_and(|ai| ai.uses_chatgpt_plan());
        let noon = chat.day + 12 * quarter_core::HOUR;
        let day_label = format::local_date(noon, utc_offset_secs(noon));
        let (status, color): (String, Hsla) = if chat.busy {
            ("Thinking…".into(), theme.muted)
        } else if let Some(e) = &chat.error {
            (crate::keymap::resolve(e, cx), theme.danger)
        } else if let Some(r) = &chat.reply {
            (r.clone(), theme.text)
        } else {
            (
                "Breaks, moves, splits, merges, descriptions: changes to this day's entries".into(),
                theme.faint,
            )
        };
        let focused = chat.input.focus_handle(cx).is_focused(window);
        let input = chat.input.focus_handle(cx);
        let button = |key: &str, name, action| key_button(key, name, action, &input, theme);
        let hints = if chat.plan.is_some() && !chat.busy {
            let apply = crate::keymap::label("review.chat_apply", cx);
            vec![
                button(&apply, "Apply", Box::new(ChatApply) as Box<dyn Action>),
                button("esc", "Discard", Box::new(ChatEscape)),
            ]
        } else if chat.busy {
            vec![button("esc", "Cancel", Box::new(ChatEscape))]
        } else {
            vec![
                button("↵", "Send", Box::new(ChatSend)),
                button("esc", "Close", Box::new(ChatEscape)),
            ]
        };
        let manage = (chat.usage_limit || plan_usage).then(|| {
            let key = crate::keymap::label("review.manage_usage", cx);
            button(&key, "Manage usage", Box::new(ManageUsage))
        });
        let using = if chat.usage_limit {
            String::new()
        } else if plan_usage {
            "Using ChatGPT plan".to_string()
        } else {
            model.ai().map(|a| a.label()).unwrap_or_default().to_string()
        };
        let editing = format!("AI · editing {day_label}");
        div()
            .key_context(CHAT_CONTEXT)
            .flex_none()
            .px(px(PAD_X))
            .py_2()
            .flex()
            .flex_col()
            .gap_1()
            .border_t_1()
            .border_color(theme.border)
            .bg(theme.surface)
            .text_size(px(13.))
            .child(
                div()
                    .flex()
                    .justify_between()
                    .gap_3()
                    .text_size(px(11.))
                    .text_color(theme.muted)
                    .items_center()
                    .child(div().id("editing").says(editing.clone()).child(editing))
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(using)
                            .children(manage),
                    ),
            )
            .child(chat_status(status, chat.busy).text_color(color))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .h(px(28.))
                            .px_2()
                            .flex()
                            .items_center()
                            .rounded(px(6.))
                            .border_1()
                            .border_color(if focused { theme.accent } else { theme.border })
                            .bg(theme.bg)
                            .child(chat.input.clone()),
                    )
                    .child(div().flex_none().flex().gap(px(HINT_GAP)).children(hints)),
            )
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
        let hidden: Vec<(&'static str, Box<dyn Action>)> =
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
                                key_button(&hint.key, hint.name, action, &self.focus, theme)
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
                                                PopupMenuItem::new(*name)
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

    fn render_edit_bar(
        &self,
        edit: &EditState,
        view: &WeakEntity<Self>,
        window: &Window,
        cx: &App,
    ) -> AnyElement {
        let theme = &self.theme;
        let on = edit.duration.focus_handle(cx);
        let field = |label: &'static str, input: &Entity<TextInput>, width: Option<f32>| {
            div()
                .flex()
                .items_center()
                .gap_2()
                .when_some(width, |d, w| d.w(px(w)).flex_none())
                .when(width.is_none(), |d| d.flex_1().min_w_0())
                .child(div().flex_none().text_size(px(11.)).text_color(theme.muted).child(label))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .h(px(26.))
                        .px_2()
                        .flex()
                        .items_center()
                        .rounded(px(5.))
                        .border_1()
                        .border_color(theme.border)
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
            .px(px(5.))
            .py(px(3.))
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
        div()
            .key_context(EDIT_CONTEXT)
            .flex_none()
            .px(px(PAD_X))
            .py_2()
            .flex()
            .flex_col()
            .gap_1()
            .border_t_1()
            .border_color(theme.border)
            .bg(theme.surface)
            .text_size(px(13.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(field("TIME", &edit.duration, Some(120.)))
                    .child(check)
                    .child(field("DESCRIPTION", &edit.note, None)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(HINT_GAP))
                    .child(key_button("↵", "Save", Box::new(SaveEdit), &on, theme))
                    .child(key_button("esc", "Cancel", Box::new(CancelEdit), &on, theme))
                    .child(match &edit.error {
                        Some(error) => div()
                            .id("edit-error")
                            .announces(error.clone())
                            .min_w_0()
                            .text_size(px(11.))
                            .text_color(theme.danger)
                            .child(error.clone())
                            .into_any_element(),
                        None => key_text("⇥ Next field".into(), theme).into_any_element(),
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

/// `waiting`: the last attempt failed and a retry is scheduled.
fn status_style(status: SubmitStatus, waiting: bool, theme: &Theme) -> (&'static str, Hsla) {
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

fn day_header(h: &DayHeader, today: Millis, merge_key: &str, theme: &Theme) -> Stateful<Div> {
    let mut label = format::local_day_label(h.day + 12 * HOUR, utc_offset_secs(h.day + 12 * HOUR));
    if h.day == today {
        label.push_str(" · Today");
    } else if h.day == day_start(today - 12 * HOUR) {
        label.push_str(" · Yesterday");
    }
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
    table_row()
        .id(("day", h.day as u64))
        .says(format!("{label}, {summary}"))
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
    non_billable: bool,
    edited: bool,
    status: SubmitStatus,
    waiting: bool,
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

/// The chat bar's status line, whose text pulses while a request runs.
///
/// A frame of the pulse draws the whole window: it can't be had for less, as
/// GPUI renders every view around the one that changed. Hence the frame cap.
fn chat_status(status: String, busy: bool) -> Stateful<Div> {
    // The pulse is inside what is announced, so that stays the same element
    // and is read out once.
    let line = div().id("reply").announces(status.clone());
    if !busy {
        return line.child(status);
    }
    let pulse = Animation::new(PULSE).repeat().with_max_fps(PULSE_FPS).with_easing(pulse_opacity);
    line.child(
        div().child(status).with_animation("pulse", pulse, |text, opacity| text.opacity(opacity)),
    )
}

/// 1 to 0.5 and back, easing in and out of each half.
fn pulse_opacity(progress: f32) -> f32 {
    1. - 0.5 * gpui::ease_in_out(1. - (2. * progress - 1.).abs())
}

/// The parts that aren't empty, with a pause between them.
fn spoken_list(parts: &[&str]) -> String {
    let parts: Vec<&str> = parts.iter().copied().filter(|p| !p.is_empty()).collect();
    parts.join(", ")
}

impl Render for HistoryView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let cols = visible_columns(f32::from(window.viewport_size().width));
        let weak = cx.weak_entity();
        let selected_ix = self.selected_index(cx);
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
        let week_label = week_label(week, week_end, current_week);

        let live: Option<AnyElement> = match model.state() {
            TimerState::Running(active) if this_week => {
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
        let rows: Vec<Row> = model
            .sessions
            .iter()
            .map(|s| {
                if !s.status.gone() {
                    total_actual += s.actual_ms;
                    if s.billable {
                        total_billable += s.billable_ms;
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
                    start: when(s.submit_start),
                    actual: format::human(s.actual_ms),
                    billable: format::human(s.billable_ms),
                    non_billable: !s.billable,
                    edited: s.edited,
                    status: s.status,
                    waiting: s.error.is_some(),
                    local: s.provider == LOCAL_PROVIDER,
                }
            })
            .collect();
        let count = rows.len();
        let outbox = model.outbox;
        let ai_on = model.ai().is_some();
        let selected = selected_ix.and_then(|ix| model.sessions.get(ix));
        let armed = self.armed_delete();
        let quit_held =
            model.quit_warned_at.is_some_and(|t| now_ms() - t < crate::model::QUIT_AGAIN_MS)
                && model.unsubmitted > 0;
        let (footer_text, footer_color): (String, Hsla) = if self.merge.is_some() {
            // The line is for Apply and Cancel; a message could push them out.
            (String::new(), theme.muted)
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
        let body: AnyElement = if rows.is_empty() && live.is_none() {
            let text = if this_week {
                let tips: Vec<String> = [
                    crate::keymap::hint("review.prev_week", "for earlier weeks", cx),
                    crate::keymap::hint(crate::keymap::GLOBAL_PALETTE, "starts a timer", cx),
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
            uniform_list("sessions", items.len(), move |range, window, _| {
                let spoken = window.is_a11y_active();
                range
                    .map(|item_ix| {
                        let ix = match &items[item_ix] {
                            Item::Header(h) => {
                                return day_header(h, today, &merge_key, &theme).into_any_element();
                            }
                            Item::Session(ix) => *ix,
                        };
                        let r = &rows[ix];
                        let is_selected = Some(ix) == selected_ix;
                        let discarded = r.status.gone();
                        let (status_label, status_color) = if armed == Some(r.id) {
                            ("Delete?", theme.danger)
                        } else if r.local && r.status == SubmitStatus::Draft {
                            ("Local", theme.muted)
                        } else {
                            status_style(r.status, r.waiting, &theme)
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
            .track_scroll(&self.scroll)
            .flex_1()
            .into_any_element()
        };

        // A proposal is shown in place of the table.
        let previewing =
            self.chat.as_ref().is_some_and(|c| c.plan.is_some() || !c.problems.is_empty());
        let body = match (&self.merge, &self.chat) {
            (Some(m), _) => self.render_preview(
                Some(&m.plan),
                &[],
                format!("Merge {} entries", m.count),
                day_start(m.start),
                cx,
            ),
            (None, Some(chat)) if previewing => {
                let hint = chat.plan.as_ref().map_or_else(String::new, |plan| {
                    format!(
                        "Preview: {} replaced, {} new · apply it, or type a change",
                        plan.superseded.len(),
                        plan.created.len()
                    )
                });
                self.render_preview(chat.plan.as_ref(), &chat.problems, hint, chat.day, cx)
            }
            _ => body,
        };
        let edit_bar = self.editing.as_ref().map(|e| self.render_edit_bar(e, &weak, window, cx));
        let chat_bar = self.chat.as_ref().map(|c| self.render_chat_bar(c, window, cx));
        // While a field has the keyboard, or a preview hides the table, its keys
        // do nothing, so neither may their buttons. Those bars have their own.
        let typing = self.export_dates.is_some()
            || self
                .editing
                .as_ref()
                .is_some_and(|e| e.handles(cx).iter().any(|f| f.is_focused(window)))
            || self.chat.as_ref().is_some_and(|c| c.input.focus_handle(cx).is_focused(window));
        let key = |id: &str| crate::keymap::label(id, cx);
        let hints: Vec<Hint> = if self.merge.is_some() {
            vec![
                hint(0, "↵".into(), "Apply", MergeApply),
                hint(1, "esc".into(), "Cancel", MergeCancel),
            ]
        } else if typing || previewing {
            Vec::new()
        } else {
            let any = selected.is_some();
            let submits = selected.filter(|s| s.provider != LOCAL_PROVIDER);
            // The title bar has buttons for the week.
            let weeks = [key("review.prev_week"), key("review.next_week")];
            let weeks = (!weeks.concat().is_empty()).then(|| Hint {
                key: weeks.join(" ").trim().to_string(),
                name: "Week",
                action: None,
                rank: Some(8),
            });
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
                weeks,
                any.then(|| hint(0, "↵".into(), "Edit", Edit)),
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
            ]
            .into_iter()
            .flatten()
            .collect()
        };

        let width = f32::from(window.viewport_size().width);
        let footer = self.render_footer(footer_text, footer_color, hints, width, window);

        // What the title bar's fixed parts take: the traffic lights, "Review
        // Time", the week buttons, Export and the gaps between them.
        let taken = TITLE_LEFT
            + PAD_X
            + text_width("Review Time", 13., window) * 1.05 // semibold
            + 2. * WEEK_BUTTON
            + 3. * 8.
            + TITLE_GAP
            + if CAN_EXPORT { TITLE_GAP + text_width("Export", 12., window) + 16. } else { 0. };
        let mut titles = title_texts(
            &week_label,
            count,
            &format::human(total_actual),
            &format::human(total_billable),
            drafts,
            outbox,
        );
        let fits = titles
            .iter()
            .position(|(week, summary)| {
                let texts = text_width(week, 13., window) + text_width(summary, BAR_TEXT, window);
                taken + texts <= width
            })
            .unwrap_or(titles.len() - 1);
        let whole_summary = titles[0].1.clone();
        let (week_label, summary) = titles.swap_remove(fits);

        div()
            .key_context(CONTEXT)
            .on_action(cx.listener(Self::close))
            .on_action(cx.listener(Self::save_edit))
            .on_action(cx.listener(Self::cancel_edit))
            .on_action(cx.listener(Self::next_field))
            .on_action(cx.listener(Self::prev_field))
            .on_action(cx.listener(Self::toggle_field))
            .on_action(cx.listener(Self::chat_send))
            .on_action(cx.listener(Self::chat_apply))
            .on_action(cx.listener(Self::chat_escape))
            .on_action(cx.listener(Self::manage_usage))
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
                            .child(
                                div()
                                    .flex_none()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .child("Review Time"),
                            )
                            .child(
                                week_button(
                                    "prev-week",
                                    "Previous week",
                                    IconName::ChevronLeft,
                                    true,
                                )
                                .on_click(cx.listener(|this, _, _, cx| this.page_week(false, cx))),
                            )
                            .child(
                                div()
                                    .id("week")
                                    .says(week_label.clone())
                                    .min_w_0()
                                    .ellipsize()
                                    .text_color(theme.muted)
                                    .child(week_label),
                            )
                            .child(
                                week_button(
                                    "next-week",
                                    "Next week",
                                    IconName::ChevronRight,
                                    !this_week,
                                )
                                .on_click(cx.listener(|this, _, _, cx| this.page_week(true, cx))),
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
                    .when(CAN_EXPORT, |d| {
                        d.child(
                            Button::new("export")
                                .ghost()
                                .small()
                                // A label would be in the button's own size.
                                .child(div().text_size(px(12.)).child("Export"))
                                .accessibility_label(
                                    match crate::keymap::label("review.export", cx) {
                                        key if key.is_empty() => "Export".to_string(),
                                        key => format!("Export, {key}"),
                                    },
                                )
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_export(&Export, window, cx)
                                })),
                        )
                    }),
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
                        (Some(_), _) => d.role(Role::Group).aria_label("Merge preview"),
                        (_, true) => d.role(Role::Group).aria_label("Preview of AI changes"),
                        _ => d.role(Role::ListBox).aria_label("Time entries"),
                    })
                    .key_context(if self.merge.is_some() { MERGE_CONTEXT } else { TABLE_CONTEXT })
                    .track_focus(&self.focus)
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
                    .child(header)
                    .children(live)
                    .child(body),
            )
            .children(edit_bar)
            .children(chat_bar)
            .children(self.export_dates.as_ref().map(|dates| self.render_export(dates, cx)))
            .child(footer)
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
        let offset = utc_offset_secs(session.started_at);
        field(&mut csv, &format::local_date(session.started_at, offset));
        field(&mut csv, &format::local_hm(session.started_at, offset));
        field(&mut csv, &session.provider);
        field(&mut csv, &session.project);
        field(&mut csv, &session.task_name);
        field(&mut csv, &session.note);
        let _ = write!(
            csv,
            "{:.6},{:.6},{}\r\n",
            session.actual_ms as f64 / 60_000.0,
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
            non_billable: true,
            edited: false,
            status: SubmitStatus::Draft,
            waiting: false,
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
    fn title_always_says_what_to_submit() {
        let week = "This week · Mon 30 Nov – Sun 6 Dec";
        let titles = title_texts(week, 20, "9h", "8h", 14, 2);
        assert_eq!(titles[0].0, week);
        assert_eq!(titles[0].1, "20 sessions · actual 9h · billable 8h · 14 to submit · 2 queued");
        assert!(titles.iter().all(|(_, summary)| summary.contains("14 to submit")));
        assert_eq!(titles.last().unwrap(), &("This week".into(), "14 to submit".into()));
        // An older week has only its dates, and there may be nothing to submit.
        let titles = title_texts("Mon 2 Nov – Sun 8 Nov", 20, "9h", "8h", 0, 0);
        assert_eq!(titles.last().unwrap(), &("Mon 2 Nov – Sun 8 Nov".into(), String::new()));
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
mod pulse_tests {
    use super::*;
    use gpui::{TestAppContext, VisualTestContext};

    /// Stands in for Review Time, also the root of its window.
    struct Host {
        busy: bool,
        renders: usize,
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            self.renders += 1;
            let status = if self.busy { "Thinking…" } else { "Done" };
            div().child(chat_status(status.into(), self.busy))
        }
    }

    fn open(cx: &mut TestAppContext) -> (Entity<Host>, &mut VisualTestContext) {
        let (host, cx) = cx.add_window_view(|_, _| Host { busy: false, renders: 0 });
        cx.run_until_parked();
        (host, cx)
    }

    fn set_busy(host: &Entity<Host>, busy: bool, cx: &mut VisualTestContext) {
        host.update(cx, |host, cx| {
            host.busy = busy;
            cx.notify();
        });
        cx.run_until_parked();
    }

    /// How often the window is rendered in one second.
    fn renders_in_a_second(host: &Entity<Host>, cx: &mut VisualTestContext) -> usize {
        let before = host.read_with(cx, |host, _| host.renders);
        for _ in 0..100 {
            cx.executor().advance_clock(Duration::from_millis(10));
            cx.run_until_parked();
            // Nothing may ask for every frame of the display.
            assert_eq!(cx.update(|window, cx| window.simulate_next_frame(cx)), 0);
        }
        host.read_with(cx, |host, _| host.renders) - before
    }

    #[test]
    fn the_pulse_goes_to_half_and_back() {
        for (progress, opacity) in [(0., 1.), (0.25, 0.75), (0.5, 0.5), (0.75, 0.75), (1., 1.)] {
            assert_eq!(pulse_opacity(progress), opacity);
        }
    }

    #[gpui::test]
    fn frames_are_drawn_only_while_busy_and_not_many(cx: &mut TestAppContext) {
        let (host, cx) = open(cx);
        assert_eq!(renders_in_a_second(&host, cx), 0);
        set_busy(&host, true, cx);
        let renders = renders_in_a_second(&host, cx);
        assert!((15..=PULSE_FPS as usize).contains(&renders), "{renders} renders");
        set_busy(&host, false, cx);
        assert_eq!(renders_in_a_second(&host, cx), 0);
    }

    #[gpui::test]
    fn reduced_motion_keeps_the_text_still(cx: &mut TestAppContext) {
        cx.update(|cx| cx.set_reduce_motion(true));
        let (host, cx) = open(cx);
        set_busy(&host, true, cx);
        assert_eq!(renders_in_a_second(&host, cx), 0);
    }

    /// The announced element, by its id in the tree.
    fn announced(cx: &mut VisualTestContext) -> (String, serde_json::Value) {
        let json = cx.update(|window, _| window.debug_a11y_tree_json()).unwrap();
        let tree: serde_json::Value = serde_json::from_str(&json).unwrap();
        let nodes = tree["nodes"].as_object().unwrap();
        let mut labels = nodes.iter().filter(|(_, node)| node["aria"]["role"] == "Label");
        let (id, node) = labels.next().expect("the status is announced");
        assert!(labels.next().is_none(), "{tree:#}");
        (id.clone(), node["aria"].clone())
    }

    /// VoiceOver reads out an element that appears or whose value changes: a
    /// pulse must do neither, and the answer must land in the same element.
    #[gpui::test]
    fn the_pulse_is_not_announced(cx: &mut TestAppContext) {
        let (host, cx) = open(cx);
        cx.simulate_accessibility_activation();
        set_busy(&host, true, cx);
        let thinking = announced(cx);
        assert_eq!(thinking.1["value"], "Thinking…");
        renders_in_a_second(&host, cx);
        assert_eq!(announced(cx), thinking);
        set_busy(&host, false, cx);
        let done = announced(cx);
        assert_eq!((done.0, &done.1["value"]), (thinking.0, &"Done".into()));
    }
}
