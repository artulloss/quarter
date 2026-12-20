//! "Review Time" window: one week of recorded sessions under a header per
//! day, their billable time and their submission state. Keyboard-first:
//!
//! * `[` / `]` page to the previous / next week (the week start is a setting).
//! * ↑/↓ select · ↵ edit billable time and description · D edit the
//!   description · B billable / non-billable · S submit · ⇧S submit
//!   everything waiting · U unqueue / revert · ⌫ discard / restore · T the
//!   task's comments / complete it · esc close.
//! * Whether an entry is billable starts as its task's default from the
//!   provider (Teamwork: the task list's, else the project's). Non-billable
//!   time shows struck through and is left out of the billable totals.
//! * Changes to submitted entries are staged like drafts: an edit shows
//!   "Edited" and ⌫ shows "Will delete" until S submits it (with auto-submit
//!   on they go out at once, and deleting takes ⌫ twice). U takes back a
//!   submitted change that hasn't gone out, then reverts it to what the
//!   provider has. Closing with changes not submitted asks once.
//! * Each row shows its description under the task name. START is the start
//!   time that is submitted (aligned to the grid when that setting is on).
//! * In the edit bar: ⇥ switches field, ↵ saves, esc cancels. Durations accept
//!   `1:15`, `75`, `1h 15m`, `1.25h`.
//! * `M` merges the selected draft with the drafts directly before and after
//!   it for the same task (same day): preview, then ↵ applies and esc cancels.
//! * With AI on, `/` opens the chat bar for the selected entry's day: describe
//!   a change ("I took lunch from 12 to 12:45"), check the preview, refine it
//!   in follow-ups, then ⌘↵ (or ↵ on an empty line) applies it and esc
//!   discards it. ⌘Z undoes the last applied edit.
//!
//! * With Context Awareness and its activity timeline on, a strip above the
//!   table points out time that looks worked but untracked ("You appear to
//!   have worked on WSP between 14:15 and 15:00 without a timer") or tracked
//!   on another project. `A` adds untracked time as a draft (an edit, so ⌘Z
//!   undoes it), `N` dismisses. Nothing is added without that confirmation.
//!
//! Actual time is never changed: the edit bar sets the billable override, and
//! chat edits supersede entries (kept and restorable) with new ones.

use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, Focusable, FontWeight, Hsla, ScrollStrategy,
    Subscription, UniformListScrollHandle, Window, actions, div, prelude::*, px, uniform_list,
};
use quarter_ai::{AiError, Message, Request, Schema};
use quarter_core::timeedit::{self, Plan, RemoteEffect, RowChange};
use quarter_core::{HOUR, Millis, TaskId, TimerState, format, now_ms};
use quarter_platform::utc_offset_secs;
use quarter_storage::{LOCAL_PROVIDER, SessionRecord, SubmitStatus};

use crate::model::AppModel;
use crate::review_ai::{day_start, next_week, prev_week, week_start};
use crate::review_list::{DayHeader, Item, group_by_day, merge_run};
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
        OpenChat,
        ChatSend,
        ChatApply,
        ChatEscape,
        UndoEdit,
        ManageUsage,
        OpenTask,
        Merge,
        MergeApply,
        MergeCancel,
        PrevWeek,
        NextWeek,
        AcceptSuggestion,
        DismissSuggestion
    ]
);

pub(crate) const CONTEXT: &str = "Review";
pub(crate) const TABLE_CONTEXT: &str = "ReviewTable";
pub(crate) const EDIT_CONTEXT: &str = "ReviewEdit";
pub(crate) const CHAT_CONTEXT: &str = "ReviewChat";
/// The table while a merge preview is shown.
pub(crate) const MERGE_CONTEXT: &str = "ReviewMerge";
const GAP: f32 = 12.;
const PAD_X: f32 = 16.;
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

struct EditState {
    session: i64,
    duration: Entity<TextInput>,
    note: Entity<TextInput>,
    error: Option<String>,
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
    export_dates: Option<[Entity<TextInput>; 2]>,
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

/// How long the first ⌫ on a sent entry stays armed.
const CONFIRM_DELETE_MS: Millis = 4_000;

impl HistoryView {
    /// The sent entry armed for deletion by a first ⌫, if still armed.
    fn armed_delete(&self) -> Option<i64> {
        self.confirm_delete.filter(|(_, at)| now_ms() - at < CONFIRM_DELETE_MS).map(|(id, _)| id)
    }

    pub fn new(model: Entity<AppModel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        focus.focus(window, cx);
        let release_model = model.clone();
        let subscriptions = vec![
            cx.observe(&model, |_, _, cx| cx.notify()),
            cx.observe_window_appearance(window, |this, window, cx| {
                this.theme = Theme::for_appearance(window.appearance());
                let colors = input_colors(&this.theme);
                if let Some(chat) = &this.chat {
                    chat.input.update(cx, |i, cx| {
                        i.colors = colors;
                        cx.notify();
                    });
                }
                for input in this.export_dates.iter().flatten() {
                    input.update(cx, |i, cx| {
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
        group_by_day(self.sessions(cx), day_start)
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
        if s.provider == LOCAL_PROVIDER {
            self.notice = Some("This entry is saved locally.".into());
        } else if !s.status.editable() {
            self.notice = Some(match s.status {
                SubmitStatus::Sending => "Being submitted right now".into(),
                SubmitStatus::Updating => "Being updated right now".into(),
                SubmitStatus::Deleting => "Being deleted right now".into(),
                _ => "Restore it first (⌫)".into(),
            });
        } else if self.model.update(cx, |m, cx| m.set_billable(s.id, !s.billable, cx)) {
            self.notice = Some(if s.billable { "Non-billable".into() } else { "Billable".into() });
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
            let mut input = TextInput::new("1:15, 75m, 1.5h", colors, cx);
            input.set_text(&format::hm(s.billable_ms), cx);
            input
        });
        let note = cx.new(|cx| {
            let mut input = TextInput::new("What did you work on?", colors, cx);
            input.set_text(&s.note, cx);
            input
        });
        if focus_note { note.focus_handle(cx) } else { duration.focus_handle(cx) }
            .focus(window, cx);
        self.editing = Some(EditState { session: s.id, duration, note, error: None });
        self.notice = None;
        cx.notify();
    }

    fn next_field(&mut self, _: &NextField, window: &mut Window, cx: &mut Context<Self>) {
        let Some(edit) = &self.editing else { return };
        let (d, n) = (edit.duration.focus_handle(cx), edit.note.focus_handle(cx));
        if d.is_focused(window) { n.focus(window, cx) } else { d.focus(window, cx) }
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
            edit.error = Some(format!("“{}” is not a duration. Try 1:15, 75m or 1.5h", raw.trim()));
            cx.notify();
            return;
        };
        let note = edit.note.read(cx).text().trim().to_string();
        let id = edit.session;
        let remote = self.sessions(cx).iter().any(|s| s.id == id && s.status.remote());
        if remote && ms < 30_000 {
            if let Some(edit) = &mut self.editing {
                edit.error = Some("Already submitted. To remove it, discard it (⌫) instead".into());
            }
            cx.notify();
            return;
        }
        let ok = self.model.update(cx, |m, cx| m.edit_session(id, ms, &note, cx));
        if ok {
            self.editing = None;
            self.focus.focus(window, cx);
        } else if let Some(edit) = &mut self.editing {
            edit.error = Some("This entry can't be edited right now".into());
        }
        cx.notify();
    }

    fn open_export(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.editing = None;
        let (start, end) = self.model.read(cx).history_week();
        let dates = [start, end - 1].map(|time| {
            cx.new(|cx| {
                let mut input = TextInput::new("YYYY-MM-DD", input_colors(&self.theme), cx);
                input.set_text(&format::local_date(time, utc_offset_secs(time)), cx);
                input
            })
        });
        dates[0].focus_handle(cx).focus(window, cx);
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
        let Some(dates) = &self.export_dates else { return };
        let [start, end] = dates.each_ref().map(|input| {
            let text = input.read(cx).text().trim();
            let (year, rest) = text.split_once('-')?;
            let (month, day) = rest.split_once('-')?;
            if year.len() != 4
                || month.len() != 2
                || day.len() != 2
                || ![year, month, day].iter().all(|part| part.bytes().all(|b| b.is_ascii_digit()))
            {
                return None;
            }
            format::days_from_civil(year.parse().ok()?, month.parse().ok()?, day.parse().ok()?)
        });
        let (Some(start), Some(end)) = (start, end) else {
            self.notice = Some("Enter both dates as YYYY-MM-DD.".into());
            cx.notify();
            return;
        };
        if start > end {
            self.notice = Some("The end date must be on or after the start date.".into());
            cx.notify();
            return;
        }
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

    fn render_export(
        &self,
        dates: &[Entity<TextInput>; 2],
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let theme = self.theme;
        let field = |label, input| {
            div().flex().gap_2().items_center().child(label).child(
                div()
                    .w(px(104.))
                    .px_2()
                    .py_1()
                    .bg(theme.bg)
                    .border_1()
                    .border_color(theme.border)
                    .rounded_md()
                    .child(input),
            )
        };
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
            .on_action(cx.listener(|this, _: &NextField, window, cx| {
                cx.stop_propagation();
                if let Some(dates) = &this.export_dates {
                    let [start, end] = dates.each_ref().map(|input| input.focus_handle(cx));
                    let target = if start.is_focused(window) { end } else { start };
                    target.focus(window, cx);
                }
            }))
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
            .child(field("From", dates[0].clone()))
            .child(field("Through", dates[1].clone()))
            .child(export_button("Cancel", &theme).on_click(cx.listener(|this, _, window, cx| {
                this.close_export(window, cx);
            })))
            .child(export_button("Save CSV…", &theme).on_click(cx.listener(
                |this, _, window, cx| {
                    this.export_csv(window, cx);
                },
            )))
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

    /// `M`: previews merging the selected draft with its consecutive
    /// same-task drafts.
    fn merge(&mut self, _: &Merge, _: &mut Window, cx: &mut Context<Self>) {
        if self.chat.is_some() {
            return;
        }
        let Some(sel) = self.selected_session(cx) else { return };
        let ids = merge_run(self.sessions(cx), sel.id, day_start);
        if ids.len() < 2 {
            self.notice = Some("Nothing to merge with".into());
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

    /// `T`: comments and completion for the selected entry's task.
    /// Untracked / misfiled time in the shown week, from the activity timeline.
    fn suggestions(&self, cx: &App) -> Vec<quarter_core::context::ReviewSuggestion> {
        let model = self.model.read(cx);
        let (start, end) = model.history_week();
        model.review_suggestions(start, end)
    }

    /// `A`: add the first suggestion's time as a draft.
    fn accept_suggestion(&mut self, _: &AcceptSuggestion, _: &mut Window, cx: &mut Context<Self>) {
        let Some(s) = self
            .suggestions(cx)
            .into_iter()
            .find(|s| s.kind == quarter_core::context::SuggestionKind::Untracked)
        else {
            return;
        };
        let result = self.model.update(cx, |m, cx| m.accept_suggestion(&s, cx));
        self.notice = Some(match result {
            Ok(summary) => format!("{summary}{}", undo_suffix()),
            Err(e) => e,
        });
        cx.notify();
    }

    /// `N`: dismiss the first suggestion.
    fn dismiss_suggestion(
        &mut self,
        _: &DismissSuggestion,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(s) = self.suggestions(cx).into_iter().next() {
            self.model.update(cx, |m, cx| m.dismiss_suggestion(&s, cx));
        }
    }

    fn render_suggestion(
        &self,
        s: &quarter_core::context::ReviewSuggestion,
        more: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        use quarter_core::context::SuggestionKind;
        let theme = self.theme;
        let model = self.model.read(cx);
        let when = |ts| model.settings.time(ts);
        let day = format::local_day_label(s.start, utc_offset_secs(s.start));
        let project = model
            .catalog
            .project(s.project)
            .map_or_else(|| "a project".to_string(), |p| p.name.clone());
        let span = format!("{day} {}–{}", when(s.start), when(s.end));
        let (text, can_add) = match s.kind {
            SuggestionKind::Untracked => {
                let task = model
                    .suggestion_task(s)
                    .and_then(|t| model.catalog.task(t))
                    .map(|t| t.name.clone());
                (
                    format!(
                        "You appear to have worked on {project} ({}) {span} without a timer{}",
                        s.label,
                        task.map_or(String::new(), |t| format!(" · add to “{t}”?")),
                    ),
                    model.suggestion_task(s).is_some(),
                )
            }
            SuggestionKind::Misclassified { tracked, .. } => {
                let other = model.catalog.project(tracked).map_or("another project", |p| &p.name);
                (
                    format!(
                        "{span} was tracked on {other}, but your activity ({}) points to {project}",
                        s.label
                    ),
                    false,
                )
            }
        };
        let add = crate::keymap::label("review.accept_suggestion", cx);
        let dismiss = crate::keymap::label("review.dismiss_suggestion", cx);
        let button = |id: &'static str, label: String| {
            div()
                .id(id)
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
        let with_key = |text: &str, key: &str| {
            if key.is_empty() { text.to_string() } else { format!("{text}  {key}") }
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
            .child(div().flex_1().min_w_0().child(text))
            .when(more > 0, |d| {
                d.child(div().flex_none().text_color(theme.faint).child(format!("+{more} more")))
            })
            .when(can_add, |d| {
                d.child(button("accept-suggestion", with_key("Add draft", &add)).on_click(
                    cx.listener(|this, _, window, cx| {
                        this.accept_suggestion(&AcceptSuggestion, window, cx)
                    }),
                ))
            })
            .child(button("dismiss-suggestion", with_key("Dismiss", &dismiss)).on_click(
                cx.listener(|this, _, window, cx| {
                    this.dismiss_suggestion(&DismissSuggestion, window, cx)
                }),
            ))
            .into_any_element()
    }

    fn open_task(&mut self, _: &OpenTask, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(s) = self.selected_session(cx).filter(|s| s.provider != LOCAL_PROVIDER) {
            self.model.update(cx, |m, cx| m.open_task(s.task_id, cx));
        }
    }

    fn undo_edit(&mut self, _: &UndoEdit, _: &mut Window, cx: &mut Context<Self>) {
        let msg = self.model.update(cx, |m, cx| m.undo_time_edit(cx));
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
            for r in &plan.preview {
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
                list = list.child(
                    table_row()
                        .h(px(ROW_HEIGHT))
                        .flex_none()
                        .border_b_1()
                        .border_color(theme.border)
                        .text_size(px(13.))
                        .when(r.change == RowChange::New, |d| d.bg(theme.row_selected))
                        .when(removed, |d| d.text_color(theme.faint).line_through())
                        .child(div().w(px(12.)).flex_none().text_color(color).child(mark))
                        .child(div().w(px(range_width)).flex_none().child(format!(
                            "{}–{}",
                            format::time_of_day(r.started_at - day, twelve_hour),
                            format::time_of_day(r.ended_at - day, twelve_hour)
                        )))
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
            for p in problems {
                list = list.child(
                    div()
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
        let hint = if chat.plan.is_some() {
            match crate::keymap::label("review.chat_apply", cx).as_str() {
                "" => "esc Discard".to_string(),
                k => format!("{k} Apply · esc Discard"),
            }
        } else if chat.busy {
            "esc Cancel".to_string()
        } else {
            "↵ Send · esc Close".to_string()
        };
        let manage = crate::keymap::hint("review.manage_usage", "Manage usage", cx);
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
                    .child(format!("AI · editing {day_label}"))
                    .child(div().flex_none().child(if chat.usage_limit {
                        manage.clone().unwrap_or_default()
                    } else if plan_usage {
                        match &manage {
                            Some(m) => format!("Using ChatGPT plan · {m}"),
                            None => "Using ChatGPT plan".to_string(),
                        }
                    } else {
                        model.ai().map(|a| a.label()).unwrap_or_default()
                    })),
            )
            .child(div().text_color(color).child(status))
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
                    .child(
                        div().flex_none().text_size(px(11.)).text_color(theme.muted).child(hint),
                    ),
            )
            .into_any_element()
    }

    fn render_edit_bar(&self, edit: &EditState) -> AnyElement {
        let theme = &self.theme;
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
                    .child(field("BILLABLE", &edit.duration, Some(150.)))
                    .child(field("DESCRIPTION", &edit.note, None)),
            )
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(if edit.error.is_some() { theme.danger } else { theme.muted })
                    .child(
                        edit.error
                            .clone()
                            .unwrap_or_else(|| "↵ Save · ⇥ Next field · esc Cancel".to_string()),
                    ),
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
fn week_button(
    id: &'static str,
    glyph: &'static str,
    enabled: bool,
    theme: &Theme,
) -> gpui::Stateful<gpui::Div> {
    div()
        .id(id)
        .w(px(20.))
        .h(px(20.))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(4.))
        .text_size(px(15.))
        .text_color(if enabled { theme.muted } else { theme.faint })
        .when(enabled, |d| d.cursor_pointer().hover(|s| s.bg(theme.row_hover)))
        .child(glyph)
}

fn day_header(h: &DayHeader, today: Millis, merge_key: &str, theme: &Theme) -> gpui::Div {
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

impl Render for HistoryView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        let cols = visible_columns(f32::from(window.viewport_size().width));
        let selected_ix = self.selected_index(cx);
        let suggestions = self.suggestions(cx);
        // Untracked time first: it is the one `A` acts on.
        let first = suggestions
            .iter()
            .find(|s| s.kind == quarter_core::context::SuggestionKind::Untracked)
            .or(suggestions.first())
            .cloned();
        let suggestion_strip = first.map(|s| self.render_suggestion(&s, suggestions.len() - 1, cx));
        let model = self.model.read(cx);
        let now = now_ms();
        let when = |ts| model.settings.time(ts);
        let items = group_by_day(&model.sessions, day_start);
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
                Some(
                    table_row()
                        .h(px(34.))
                        .flex_none()
                        .border_b_1()
                        .border_color(theme.border)
                        .bg(theme.tracking_bg)
                        .text_size(px(13.))
                        .children(cols.iter().map(|&c| match c {
                            Col::Task => cell(c).child(name.clone()),
                            Col::Project => cell(c).text_color(theme.muted).child(project.clone()),
                            Col::Start => cell(c).child(when(active.started_at)),
                            Col::Actual => cell(c).child(format::human(now - active.started_at)),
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
        let (footer_text, footer_color): (String, Hsla) = if quit_held && self.notice.is_none() {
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
                format!("“{}”", was.note)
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
        let body: AnyElement = if rows.is_empty() && live.is_none() {
            div()
                .flex_1()
                .flex()
                .items_center()
                .justify_center()
                .text_color(theme.muted)
                .child(if this_week {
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
                })
                .into_any_element()
        } else {
            let cols = cols.clone();
            uniform_list("sessions", items.len(), move |range, _, _| {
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

        let body = match (&self.merge, &self.chat) {
            (Some(m), _) => self.render_preview(
                Some(&m.plan),
                &[],
                format!("Merge {} entries · ↵ Apply · esc Cancel", m.count),
                day_start(m.start),
                cx,
            ),
            (None, Some(chat)) if chat.plan.is_some() || !chat.problems.is_empty() => {
                let hint = chat.plan.as_ref().map_or_else(String::new, |plan| {
                    let apply = match crate::keymap::label("review.chat_apply", cx).as_str() {
                        "" => String::new(),
                        k => format!("{k} Apply · "),
                    };
                    format!(
                        "Preview: {} replaced, {} new · {apply}esc Discard · or type a change",
                        plan.superseded.len(),
                        plan.created.len()
                    )
                });
                self.render_preview(chat.plan.as_ref(), &chat.problems, hint, chat.day, cx)
            }
            _ => body,
        };
        let edit_bar = self.editing.as_ref().map(|e| self.render_edit_bar(e));
        let chat_bar = self.chat.as_ref().map(|c| self.render_chat_bar(c, window, cx));
        let key = |id: &str, text: &str| crate::keymap::hint(id, text, cx);
        let weeks = {
            let prev = crate::keymap::label("review.prev_week", cx);
            let next = crate::keymap::label("review.next_week", cx);
            match (prev.is_empty(), next.is_empty()) {
                (false, false) => Some(format!("{prev} {next} Week")),
                (false, true) => Some(format!("{prev} Previous week")),
                (true, false) => Some(format!("{next} Next week")),
                (true, true) => None,
            }
        };
        let hints: Vec<String> = [
            weeks,
            Some("↵ Edit".to_string()),
            key("review.describe", "Describe"),
            key("review.merge", "Merge"),
            selected
                .filter(|s| s.provider != LOCAL_PROVIDER)
                .and_then(|_| key("review.submit", "Submit")),
            (!ai_on && drafts > 0).then(|| key("review.submit_all", "Submit all")).flatten(),
            Some("⌫ Discard".to_string()),
            ai_on.then(|| key("review.chat", "Ask AI")).flatten(),
            key("review.undo", "Undo"),
        ]
        .into_iter()
        .flatten()
        .collect();

        div()
            .key_context(CONTEXT)
            .on_action(cx.listener(Self::close))
            .on_action(cx.listener(Self::save_edit))
            .on_action(cx.listener(Self::cancel_edit))
            .on_action(cx.listener(Self::next_field))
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
                    .pl(px(84.))
                    .pr_4()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_4()
                    .border_b_1()
                    .border_color(theme.border)
                    .child(
                        div()
                            .flex_none()
                            .flex()
                            .items_center()
                            .gap_2()
                            .text_size(px(13.))
                            .child(div().font_weight(FontWeight::SEMIBOLD).child("Review Time"))
                            .child(
                                week_button("prev-week", "‹", true, &theme).on_click(
                                    cx.listener(|this, _, _, cx| this.page_week(false, cx)),
                                ),
                            )
                            .child(div().text_color(theme.muted).child(week_label))
                            .child(
                                week_button("next-week", "›", !this_week, &theme).on_click(
                                    cx.listener(|this, _, _, cx| this.page_week(true, cx)),
                                ),
                            ),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .ellipsize()
                            .text_size(px(12.))
                            .text_color(theme.muted)
                            .child(format!(
                                "{count} sessions · actual {} · billable {}{}{}",
                                format::human(total_actual),
                                format::human(total_billable),
                                if drafts > 0 {
                                    format!(" · {drafts} to submit")
                                } else {
                                    String::new()
                                },
                                if outbox > 0 {
                                    format!(" · {outbox} queued")
                                } else {
                                    String::new()
                                },
                            )),
                    )
                    .when(!cfg!(target_family = "wasm"), |d| {
                        d.child(export_button("Export CSV…", &theme).on_click(cx.listener(
                            |this, _, window, cx| {
                                this.open_export(window, cx);
                            },
                        )))
                    }),
            )
            .children(suggestion_strip)
            .child(
                // The table owns keyboard focus; the edit bar sits outside it
                // so letter shortcuts never fire while typing.
                div()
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
                    .on_action(cx.listener(Self::open_task))
                    .on_action(cx.listener(Self::merge))
                    .on_action(cx.listener(Self::merge_apply))
                    .on_action(cx.listener(Self::merge_cancel))
                    .on_action(cx.listener(Self::prev_week))
                    .on_action(cx.listener(Self::next_week))
                    .on_action(cx.listener(Self::accept_suggestion))
                    .on_action(cx.listener(Self::dismiss_suggestion))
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
            .child(
                div()
                    .h(px(32.))
                    .flex_none()
                    .px(px(PAD_X))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .border_t_1()
                    .border_color(theme.border)
                    .bg(theme.surface)
                    .text_size(px(12.))
                    .child(div().min_w_0().ellipsize().text_color(footer_color).child(footer_text))
                    .child(div().flex_none().flex().gap_2().children(hints.iter().map(|h| {
                        div()
                            .px(px(6.))
                            .py(px(1.))
                            .rounded(px(4.))
                            .bg(theme.kbd_bg)
                            .text_size(px(11.))
                            .text_color(theme.muted)
                            .child(h.clone())
                    }))),
            )
    }
}

fn export_button(label: &'static str, theme: &Theme) -> gpui::Stateful<gpui::Div> {
    div()
        .id(label)
        .flex_none()
        .cursor_pointer()
        .px_2()
        .py_1()
        .rounded_md()
        .text_size(px(12.))
        .text_color(theme.accent)
        .hover(|div| div.bg(theme.row_hover))
        .child(label)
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
