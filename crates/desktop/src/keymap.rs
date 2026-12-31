//! Every keyboard binding in one table, plus the pure logic around it:
//! user overrides, conflict checks and glyph labels. The views own their
//! actions and contexts; this module only lists which key triggers what.

use gpui::{
    Action, App, KeyBinding, KeyBindingContextPredicate, Keystroke, Modifiers, OperatingSystem,
};
use quarter_storage::Store;
use std::collections::BTreeMap;
use std::rc::Rc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    Global,
    Palette,
    Review,
    Task,
    Email,
    Settings,
}

impl Group {
    pub fn label(self) -> &'static str {
        match self {
            Group::Global => "Global",
            Group::Palette => "Task Picker",
            Group::Review => "Review Time",
            Group::Task => "Task",
            Group::Email => "Email",
            Group::Settings => "Settings",
        }
    }
}

pub struct Entry {
    pub id: &'static str,
    pub group: Group,
    /// Shown in the Shortcuts tab; empty for hidden (fixed-only) entries.
    pub name: &'static str,
    pub context: &'static str,
    /// Always bound, never editable.
    pub fixed: &'static [&'static str],
    /// One editable slot per item.
    pub defaults: &'static [&'static str],
    /// Keys without cmd/ctrl/alt are allowed.
    pub bare_ok: bool,
    pub action: fn() -> Box<dyn Action>,
}

pub const GLOBAL_PALETTE: &str = "global.palette";
pub const GLOBAL_NAME: &str = "Open Task Picker";
pub const GLOBAL_DEFAULT: &str = "cmd-shift-space";

/// Keys that only move around; never shown or editable.
const FIXED_KEYS: &[&str] = &[
    "up",
    "down",
    "left",
    "right",
    "tab",
    "shift-tab",
    "escape",
    "enter",
    "space",
    "backspace",
    "delete",
    "pageup",
    "pagedown",
];

/// Every key bound by `text_input::bind_keys` (both contexts), except ⌘Z and
/// ⇧⌘Z: a field with nothing to undo or redo passes them on, so a window can
/// use them too.
const TEXT_KEYS: &[&str] = &[
    "backspace",
    "delete",
    "alt-backspace",
    "cmd-backspace",
    "left",
    "right",
    "cmd-left",
    "cmd-right",
    "home",
    "end",
    "ctrl-a",
    "ctrl-e",
    "alt-left",
    "alt-right",
    "shift-left",
    "shift-right",
    "alt-shift-left",
    "alt-shift-right",
    "cmd-shift-left",
    "cmd-shift-right",
    "shift-home",
    "shift-end",
    "cmd-a",
    "cmd-v",
    "cmd-c",
    "cmd-x",
    "enter",
    "shift-enter",
    "up",
    "down",
    "shift-up",
    "shift-down",
    "cmd-up",
    "cmd-down",
    "cmd-shift-up",
    "cmd-shift-down",
];

macro_rules! entry {
    ($id:expr, $group:ident, $name:expr, $ctx:expr, [$($fixed:expr),*], [$($def:expr),*], $bare:expr, $action:expr) => {
        Entry {
            id: $id,
            group: Group::$group,
            name: $name,
            context: $ctx,
            fixed: &[$($fixed),*],
            defaults: &[$($def),*],
            bare_ok: $bare,
            action: || Box::new($action),
        }
    };
}

use crate::{
    email_view as ev, history as hi, onboarding as ob, palette as pa, settings_view as se,
    task_view as tv,
};

/// ⌘1–⌘3 in the chat tick its extras. Fixed, so they are no rows in Settings.
macro_rules! extra {
    ($n:literal, $i:literal) => {
        entry!(
            concat!("review.extra_", $n),
            Review,
            "",
            hi::CHAT_CONTEXT,
            [concat!("cmd-", $n)],
            [],
            false,
            hi::ToggleExtra($i)
        )
    };
}

pub static ENTRIES: &[Entry] = &[
    // Palette
    entry!(
        "palette.select_next",
        Palette,
        "Select next",
        pa::CONTEXT,
        ["down"],
        ["ctrl-n"],
        false,
        pa::SelectNext
    ),
    entry!(
        "palette.select_prev",
        Palette,
        "Select previous",
        pa::CONTEXT,
        ["up"],
        ["ctrl-p"],
        false,
        pa::SelectPrev
    ),
    entry!("palette.page_down", Palette, "", pa::CONTEXT, ["pagedown"], [], false, pa::PageDown),
    entry!("palette.page_up", Palette, "", pa::CONTEXT, ["pageup"], [], false, pa::PageUp),
    entry!("palette.confirm", Palette, "", pa::CONTEXT, ["enter"], [], false, pa::Confirm),
    entry!(
        "palette.create_only",
        Palette,
        "Create without starting",
        pa::CONTEXT,
        [],
        ["cmd-enter"],
        false,
        pa::CreateOnly
    ),
    entry!("palette.enter_project", Palette, "", pa::CONTEXT, ["tab"], [], false, pa::EnterProject),
    entry!(
        "palette.leave_project",
        Palette,
        "",
        pa::CONTEXT,
        ["shift-tab"],
        [],
        false,
        pa::LeaveProject
    ),
    entry!(
        "palette.dismiss",
        Palette,
        "Close",
        pa::CONTEXT,
        ["escape"],
        ["cmd-w"],
        false,
        pa::Dismiss
    ),
    entry!("palette.stop", Palette, "Stop timer", pa::CONTEXT, [], ["cmd-."], false, pa::StopTimer),
    entry!(
        "palette.history",
        Palette,
        "Review Time",
        pa::CONTEXT,
        [],
        ["cmd-y"],
        false,
        pa::ShowHistory
    ),
    entry!(
        "palette.settings",
        Palette,
        "Settings",
        pa::CONTEXT,
        [],
        ["cmd-,"],
        false,
        pa::ShowSettings
    ),
    entry!(
        "palette.open_task",
        Palette,
        "Open task",
        pa::CONTEXT,
        [],
        ["cmd-i"],
        false,
        pa::OpenTask
    ),
    entry!(
        "palette.open_browser",
        Palette,
        "Open in browser",
        pa::CONTEXT,
        [],
        ["ctrl-o"],
        false,
        pa::OpenInBrowser
    ),
    entry!(
        "palette.import_email",
        Palette,
        "New task from email",
        pa::CONTEXT,
        [],
        ["cmd-shift-e"],
        false,
        pa::ImportEmail
    ),
    entry!(
        "palette.pin_context",
        Palette,
        "Pin context to selection",
        pa::CONTEXT,
        [],
        ["cmd-p"],
        false,
        pa::PinContext
    ),
    entry!(
        "palette.not_this",
        Palette,
        "Not this suggestion",
        pa::CONTEXT,
        [],
        ["cmd-shift-backspace"],
        false,
        pa::NotThis
    ),
    // Review
    entry!("review.close", Review, "Close", hi::CONTEXT, [], ["cmd-w"], false, hi::CloseHistory),
    entry!(
        "review.close_table",
        Review,
        "",
        hi::TABLE_CONTEXT,
        ["escape"],
        [],
        true,
        hi::EscapeTable
    ),
    entry!(
        "review.select_next",
        Review,
        "Select next",
        hi::TABLE_CONTEXT,
        ["down"],
        ["j"],
        true,
        hi::SelectNext
    ),
    entry!(
        "review.select_prev",
        Review,
        "Select previous",
        hi::TABLE_CONTEXT,
        ["up"],
        ["k"],
        true,
        hi::SelectPrev
    ),
    entry!("review.edit", Review, "Edit", hi::TABLE_CONTEXT, ["enter"], ["e"], true, hi::Edit),
    entry!("review.describe", Review, "Describe", hi::TABLE_CONTEXT, [], ["d"], true, hi::Describe),
    entry!(
        "review.billable",
        Review,
        "Billable / non-billable",
        hi::TABLE_CONTEXT,
        [],
        ["b"],
        true,
        hi::ToggleBillable
    ),
    entry!(
        "review.submit",
        Review,
        "Submit selected",
        hi::TABLE_CONTEXT,
        [],
        ["s"],
        true,
        hi::Submit
    ),
    entry!(
        "review.submit_all",
        Review,
        "Submit all",
        hi::TABLE_CONTEXT,
        [],
        ["shift-s"],
        true,
        hi::SubmitAll
    ),
    entry!("review.unqueue", Review, "Unqueue", hi::TABLE_CONTEXT, [], ["u"], true, hi::Unqueue),
    entry!(
        "review.discard",
        Review,
        "",
        hi::TABLE_CONTEXT,
        ["backspace", "delete"],
        [],
        true,
        hi::DiscardOrRestore
    ),
    entry!("review.chat", Review, "Ask AI", hi::TABLE_CONTEXT, [], ["/"], true, hi::OpenChat),
    entry!(
        "review.undo",
        Review,
        "Undo edit",
        hi::TABLE_CONTEXT,
        [],
        ["cmd-z"],
        true,
        hi::UndoEdit
    ),
    entry!(
        "review.redo",
        Review,
        "Redo edit",
        hi::TABLE_CONTEXT,
        [],
        ["cmd-shift-z"],
        true,
        hi::RedoEdit
    ),
    entry!(
        "review.open_task",
        Review,
        "Open task",
        hi::TABLE_CONTEXT,
        [],
        ["t"],
        true,
        hi::OpenTask
    ),
    entry!("review.merge", Review, "Merge", hi::TABLE_CONTEXT, [], ["m"], true, hi::Merge),
    entry!(
        "review.accept_suggestion",
        Review,
        "Apply suggestion",
        hi::TABLE_CONTEXT,
        [],
        ["a"],
        true,
        hi::AcceptSuggestion
    ),
    entry!(
        "review.dismiss_suggestion",
        Review,
        "Dismiss suggestion",
        hi::TABLE_CONTEXT,
        [],
        ["n"],
        true,
        hi::DismissSuggestion
    ),
    entry!(
        "review.reject_suggestion",
        Review,
        "Reject suggestion",
        hi::TABLE_CONTEXT,
        [],
        ["shift-n"],
        true,
        hi::RejectSuggestion
    ),
    entry!(
        "review.prev_week",
        Review,
        "Previous week",
        hi::TABLE_CONTEXT,
        [],
        ["["],
        true,
        hi::PrevWeek
    ),
    entry!(
        "review.next_week",
        Review,
        "Next week",
        hi::TABLE_CONTEXT,
        [],
        ["]"],
        true,
        hi::NextWeek
    ),
    entry!(
        "review.export",
        Review,
        "Export CSV",
        hi::TABLE_CONTEXT,
        [],
        ["cmd-shift-e"],
        true,
        hi::Export
    ),
    entry!(
        "review.add",
        Review,
        "Add time entry",
        hi::TABLE_CONTEXT,
        [],
        ["c"],
        true,
        hi::AddEntry
    ),
    entry!(
        "review.view",
        Review,
        "Table / timeline",
        hi::VIEWS_CONTEXT,
        [],
        ["v"],
        true,
        hi::SwitchView
    ),
    entry!(
        "review.save_times",
        Review,
        "Save changed times",
        hi::TABLE_CONTEXT,
        [],
        ["cmd-s"],
        true,
        hi::SaveTimes
    ),
    // Review, only in the timeline
    entry!(
        "review.prev_day",
        Review,
        "Previous day",
        hi::TIMELINE_CONTEXT,
        ["left"],
        ["h"],
        true,
        hi::PrevDay
    ),
    entry!(
        "review.next_day",
        Review,
        "Next day",
        hi::TIMELINE_CONTEXT,
        ["right"],
        ["l"],
        true,
        hi::NextDay
    ),
    entry!(
        "review.move_earlier",
        Review,
        "Move earlier",
        hi::TIMELINE_CONTEXT,
        [],
        ["alt-up"],
        true,
        hi::MoveEarlier
    ),
    entry!(
        "review.move_later",
        Review,
        "Move later",
        hi::TIMELINE_CONTEXT,
        [],
        ["alt-down"],
        true,
        hi::MoveLater
    ),
    entry!(
        "review.end_earlier",
        Review,
        "End earlier",
        hi::TIMELINE_CONTEXT,
        [],
        ["alt-shift-up"],
        true,
        hi::EndEarlier
    ),
    entry!(
        "review.end_later",
        Review,
        "End later",
        hi::TIMELINE_CONTEXT,
        [],
        ["alt-shift-down"],
        true,
        hi::EndLater
    ),
    entry!(
        "review.start_earlier",
        Review,
        "Start earlier",
        hi::TIMELINE_CONTEXT,
        [],
        ["cmd-alt-up"],
        true,
        hi::StartEarlier
    ),
    entry!(
        "review.start_later",
        Review,
        "Start later",
        hi::TIMELINE_CONTEXT,
        [],
        ["cmd-alt-down"],
        true,
        hi::StartLater
    ),
    entry!(
        "review.save_edit",
        Review,
        "",
        hi::EDIT_CONTEXT,
        ["enter", "cmd-s"],
        [],
        false,
        hi::SaveEdit
    ),
    entry!(
        "review.cancel_edit",
        Review,
        "",
        hi::EDIT_CONTEXT,
        ["escape"],
        [],
        false,
        hi::CancelEdit
    ),
    entry!("review.next_field", Review, "", hi::EDIT_CONTEXT, ["tab"], [], false, hi::NextField),
    entry!(
        "review.prev_field",
        Review,
        "",
        hi::EDIT_CONTEXT,
        ["shift-tab"],
        [],
        false,
        hi::PrevField
    ),
    entry!(
        "review.toggle_field",
        Review,
        "",
        hi::CHECK_CONTEXT,
        ["space"],
        [],
        false,
        hi::ToggleField
    ),
    entry!(
        "review.change_task",
        Review,
        "",
        hi::TASK_BUTTON_CONTEXT,
        ["enter", "space"],
        [],
        false,
        hi::ChangeTask
    ),
    entry!(
        "review.merge_apply",
        Review,
        "",
        hi::MERGE_CONTEXT,
        ["enter"],
        [],
        false,
        hi::MergeApply
    ),
    entry!(
        "review.merge_cancel",
        Review,
        "",
        hi::MERGE_CONTEXT,
        ["escape"],
        [],
        false,
        hi::MergeCancel
    ),
    entry!(
        "review.keep_quarter",
        Review,
        "Conflict: keep Quarter's",
        hi::CONFLICT_CONTEXT,
        [],
        ["1"],
        true,
        hi::KeepQuarter
    ),
    entry!(
        "review.use_provider",
        Review,
        "Conflict: use the provider's",
        hi::CONFLICT_CONTEXT,
        [],
        ["2"],
        true,
        hi::UseProvider
    ),
    entry!(
        "review.conflict_cancel",
        Review,
        "",
        hi::CONFLICT_CONTEXT,
        ["escape"],
        [],
        false,
        hi::ConflictCancel
    ),
    entry!("review.chat_send", Review, "", hi::CHAT_CONTEXT, ["enter"], [], false, hi::ChatSend),
    // Before the other chat actions: a key saved for one of them wins.
    entry!(
        "review.check_day",
        Review,
        hi::CHECK_NAME,
        hi::CHAT_CONTEXT,
        [],
        ["cmd-d"],
        false,
        hi::CheckDay
    ),
    entry!(
        "review.chat_more",
        Review,
        "AI chat: whole reply",
        hi::CHAT_CONTEXT,
        [],
        ["cmd-shift-m"],
        false,
        hi::ToggleReply
    ),
    entry!(
        "review.prev_change",
        Review,
        "AI preview: previous changed day",
        hi::CHAT_CONTEXT,
        [],
        ["cmd-["],
        false,
        hi::PrevChange
    ),
    entry!(
        "review.next_change",
        Review,
        "AI preview: next changed day",
        hi::CHAT_CONTEXT,
        [],
        ["cmd-]"],
        false,
        hi::NextChange
    ),
    entry!(
        "review.chat_escape",
        Review,
        "",
        hi::CHAT_CONTEXT,
        ["escape"],
        [],
        false,
        hi::ChatEscape
    ),
    entry!(
        "review.chat_apply",
        Review,
        "Apply AI changes",
        hi::CHAT_CONTEXT,
        [],
        ["cmd-enter"],
        false,
        hi::ChatApply
    ),
    entry!(
        "review.manage_usage",
        Review,
        "Manage ChatGPT usage",
        hi::CHAT_CONTEXT,
        [],
        ["cmd-m"],
        false,
        hi::ManageUsage
    ),
    extra!("1", 0),
    extra!("2", 1),
    extra!("3", 2),
    // Task
    entry!("task.close", Task, "Close", tv::CONTEXT, ["escape"], ["cmd-w"], false, tv::Close),
    entry!("task.post", Task, "Post comment", tv::CONTEXT, [], ["cmd-enter"], false, tv::Post),
    entry!(
        "task.post_complete",
        Task,
        "Post and complete",
        tv::CONTEXT,
        [],
        ["cmd-shift-enter"],
        false,
        tv::PostAndComplete
    ),
    entry!("task.attach", Task, "Attach file", tv::CONTEXT, [], ["cmd-o"], false, tv::Attach),
    entry!(
        "task.remove_attachment",
        Task,
        "Remove attachment",
        tv::CONTEXT,
        [],
        ["cmd-shift-backspace"],
        false,
        tv::RemoveAttachment
    ),
    entry!("task.improve", Task, "Improve with AI", tv::CONTEXT, [], ["cmd-e"], false, tv::Improve),
    entry!(
        "task.restore",
        Task,
        "Restore text",
        tv::CONTEXT,
        [],
        ["cmd-z"],
        false,
        tv::RestoreText
    ),
    entry!("task.reload", Task, "Reload", tv::CONTEXT, [], ["cmd-r"], false, tv::Reload),
    // Email
    entry!("email.close", Email, "Close", ev::CONTEXT, ["escape"], ["cmd-w"], false, ev::Close),
    entry!("email.create", Email, "Create task", ev::CONTEXT, [], ["cmd-enter"], false, ev::Create),
    entry!(
        "email.create_start",
        Email,
        "Create and start",
        ev::CONTEXT,
        [],
        ["cmd-shift-enter"],
        false,
        ev::CreateAndStart
    ),
    entry!(
        "email.open_file",
        Email,
        "Open email file",
        ev::CONTEXT,
        [],
        ["cmd-o"],
        false,
        ev::OpenFile
    ),
    entry!("email.draft", Email, "Draft with AI", ev::CONTEXT, [], ["cmd-e"], false, ev::Draft),
    entry!("email.next_field", Email, "", ev::CONTEXT, ["tab"], [], false, ev::NextField),
    entry!("email.prev_field", Email, "", ev::CONTEXT, ["shift-tab"], [], false, ev::PrevField),
    entry!("email.project_up", Email, "", ev::PROJECT_CONTEXT, ["up"], [], false, ev::Up),
    entry!("email.project_down", Email, "", ev::PROJECT_CONTEXT, ["down"], [], false, ev::Down),
    entry!("email.pick", Email, "", ev::PROJECT_CONTEXT, ["enter"], [], false, ev::Pick),
    entry!(
        "email.list_next",
        Email,
        "",
        ev::LIST_CONTEXT,
        ["right", "space"],
        [],
        false,
        ev::ListNext
    ),
    entry!("email.list_prev", Email, "", ev::LIST_CONTEXT, ["left"], [], false, ev::ListPrev),
    entry!("email.pick_date", Email, "", ev::DUE_CONTEXT, ["down"], [], false, ev::PickDate),
    entry!("email.files_up", Email, "", ev::FILES_CONTEXT, ["up"], [], false, ev::Up),
    entry!("email.files_down", Email, "", ev::FILES_CONTEXT, ["down"], [], false, ev::Down),
    entry!("email.files_toggle", Email, "", ev::FILES_CONTEXT, ["space"], [], false, ev::Toggle),
    // Settings
    entry!(
        "settings.save",
        Settings,
        "Save & Sync",
        se::CONTEXT,
        ["enter"],
        ["cmd-s"],
        false,
        se::Save
    ),
    entry!(
        "settings.close",
        Settings,
        "Close",
        se::CONTEXT,
        ["escape"],
        ["cmd-w"],
        false,
        se::Close
    ),
    entry!(
        "settings.check_updates",
        Settings,
        "Check for updates",
        se::CONTEXT,
        [],
        ["cmd-u"],
        false,
        se::CheckUpdates
    ),
    entry!(
        "settings.chatgpt",
        Settings,
        "ChatGPT sign in/out",
        se::CONTEXT,
        [],
        ["cmd-l"],
        false,
        se::ChatGptSignIn
    ),
    entry!("settings.test_ai", Settings, "Test AI", se::CONTEXT, [], ["cmd-t"], false, se::TestAi),
    entry!(
        "settings.tab_general",
        Settings,
        "General tab",
        se::CONTEXT,
        [],
        ["cmd-1"],
        false,
        se::ShowGeneral
    ),
    entry!(
        "settings.tab_time",
        Settings,
        "Time tab",
        se::CONTEXT,
        [],
        ["cmd-2"],
        false,
        se::ShowTime
    ),
    entry!("settings.tab_ai", Settings, "AI tab", se::CONTEXT, [], ["cmd-3"], false, se::ShowAi),
    entry!(
        "settings.tab_email",
        Settings,
        "Email tab",
        se::CONTEXT,
        [],
        ["cmd-4"],
        false,
        se::ShowEmail
    ),
    entry!(
        "settings.tab_context",
        Settings,
        "Context tab",
        se::CONTEXT,
        [],
        ["cmd-5"],
        false,
        se::ShowContext
    ),
    entry!(
        "settings.tab_shortcuts",
        Settings,
        "Shortcuts tab",
        se::CONTEXT,
        [],
        ["cmd-6"],
        false,
        se::ShowShortcuts
    ),
    entry!(
        "settings.next_tab",
        Settings,
        "Next tab",
        se::CONTEXT,
        [],
        ["ctrl-tab"],
        false,
        se::NextTab
    ),
    entry!(
        "settings.prev_tab",
        Settings,
        "Previous tab",
        se::CONTEXT,
        [],
        ["ctrl-shift-tab"],
        false,
        se::PrevTab
    ),
    entry!("settings.tab_right", Settings, "", se::TABS_CONTEXT, ["right"], [], false, se::NextTab),
    entry!("settings.tab_left", Settings, "", se::TABS_CONTEXT, ["left"], [], false, se::PrevTab),
    entry!("onboarding.back", Settings, "Setup: back", ob::CONTEXT, [], ["cmd-["], false, ob::Back),
    entry!("settings.next_field", Settings, "", se::CONTEXT, ["tab"], [], false, se::NextField),
    entry!(
        "settings.prev_field",
        Settings,
        "",
        se::CONTEXT,
        ["shift-tab"],
        [],
        false,
        se::PrevField
    ),
    entry!("settings.row_down", Settings, "", se::ROW_CONTEXT, ["down"], [], false, se::NextField),
    entry!("settings.row_up", Settings, "", se::ROW_CONTEXT, ["up"], [], false, se::PrevField),
    entry!(
        "settings.row_record",
        Settings,
        "",
        se::ROW_CONTEXT,
        ["enter"],
        [],
        false,
        se::RecordShortcut
    ),
    entry!(
        "settings.row_revert",
        Settings,
        "",
        se::ROW_CONTEXT,
        ["backspace"],
        [],
        false,
        se::RevertShortcut
    ),
    entry!(
        "settings.dismiss_notice",
        Settings,
        "",
        se::NOTICE_CONTEXT,
        ["enter", "escape"],
        [],
        false,
        se::DismissNotice
    ),
    entry!(
        "settings.manage_usage",
        Settings,
        "Manage ChatGPT usage",
        se::NOTICE_CONTEXT,
        [],
        ["cmd-m"],
        false,
        se::ManageUsage
    ),
    entry!(
        "settings.keep_editing",
        Settings,
        "",
        se::UNSAVED_CONTEXT,
        ["escape"],
        [],
        false,
        se::KeepEditing
    ),
    entry!(
        "settings.next_answer",
        Settings,
        "",
        se::UNSAVED_CONTEXT,
        ["tab", "right"],
        [],
        false,
        se::NextAnswer
    ),
    entry!(
        "settings.prev_answer",
        Settings,
        "",
        se::UNSAVED_CONTEXT,
        ["shift-tab", "left"],
        [],
        false,
        se::PrevAnswer
    ),
    entry!(
        "settings.press_answer",
        Settings,
        "",
        se::UNSAVED_CONTEXT,
        ["enter", "space"],
        [],
        false,
        se::PressAnswer
    ),
    entry!(
        "settings.choice_down",
        Settings,
        "",
        se::CHOICE_CONTEXT,
        ["down"],
        [],
        false,
        se::NextField
    ),
    entry!(
        "settings.choice_up",
        Settings,
        "",
        se::CHOICE_CONTEXT,
        ["up"],
        [],
        false,
        se::PrevField
    ),
    entry!(
        "settings.choice_next",
        Settings,
        "",
        se::CHOICE_CONTEXT,
        ["right", "space"],
        [],
        false,
        se::ChoiceNext
    ),
    entry!(
        "settings.choice_prev",
        Settings,
        "",
        se::CHOICE_CONTEXT,
        ["left"],
        [],
        false,
        se::ChoicePrev
    ),
];

pub fn editable(entry: &Entry) -> bool {
    !entry.defaults.is_empty()
}

pub fn find(id: &str) -> Option<&'static Entry> {
    ENTRIES.iter().find(|e| e.id == id)
}

/// Decides how gpui names the platform modifier (`cmd`, `super`).
const KEY_NAMES: OperatingSystem =
    if cfg!(target_os = "macos") { OperatingSystem::Mac } else { OperatingSystem::Linux };

/// Parses a key string that is not known at compile time.
pub fn parse(key: &str) -> Result<Keystroke, gpui::InvalidKeystrokeError> {
    Keystroke::parse_with_os(key, KEY_NAMES)
}

pub fn unparse(key: &Keystroke) -> String {
    key.unparse(KEY_NAMES)
}

/// The form of a key that `Keystroke::unparse` produces, so spellings compare.
fn canon(key: &str) -> String {
    parse(key).map(|k| unparse(&k)).unwrap_or_else(|_| key.to_string())
}

/// User changes to the default keys, as `id -> one key per default slot`
/// (`""` = unbound). Only entries that differ from the defaults are kept.
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Overrides(BTreeMap<String, Vec<String>>);

impl Overrides {
    /// Lenient: bad JSON gives no overrides; unknown ids are dropped, and
    /// keys that don't parse fall back to the default.
    pub fn from_json(json: &str) -> Overrides {
        let Ok(raw) = serde_json::from_str::<BTreeMap<String, serde_json::Value>>(json) else {
            return Overrides::default();
        };
        let mut o = Overrides::default();
        for (id, value) in raw {
            let Some(e) = find(&id) else { continue };
            let Ok(keys) = serde_json::from_value::<Vec<String>>(value) else { continue };
            for (slot, k) in keys.iter().enumerate().take(e.defaults.len()) {
                if k.is_empty() {
                    o.set(&id, slot, Some(""));
                } else if parse(k).is_ok() && !ticks_an_extra(e, &canon(k)) {
                    o.set(&id, slot, Some(k));
                }
            }
        }
        o
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(&self.0).unwrap_or_else(|_| "{}".into())
    }

    /// The overridden key for a slot (`""` = unbound); `None` when it is the default.
    pub fn get(&self, id: &str, slot: usize) -> Option<&str> {
        let e = find(id)?;
        let k = self.0.get(id)?.get(slot)?;
        (k != e.defaults.get(slot)?).then_some(k.as_str())
    }

    /// `None` reverts the slot to its default.
    pub fn set(&mut self, id: &str, slot: usize, key: Option<&str>) {
        let Some(e) = find(id) else { return };
        if slot >= e.defaults.len() {
            return;
        }
        let mut keys: Vec<String> = self
            .0
            .get(id)
            .cloned()
            .unwrap_or_else(|| e.defaults.iter().map(|d| d.to_string()).collect());
        keys[slot] = match key {
            Some(k) => canon_or_empty(k),
            None => e.defaults[slot].to_string(),
        };
        if keys.iter().zip(e.defaults).all(|(k, d)| k == d) {
            self.0.remove(id);
        } else {
            self.0.insert(id.to_string(), keys);
        }
    }
}

fn canon_or_empty(key: &str) -> String {
    if key.is_empty() { String::new() } else { canon(key) }
}

/// One key per default slot; `""` = unbound.
pub fn effective(entry: &Entry, o: &Overrides) -> Vec<String> {
    entry
        .defaults
        .iter()
        .enumerate()
        .map(|(slot, d)| o.get(entry.id, slot).unwrap_or(d).to_string())
        .collect()
}

/// The chat actions whose keys its bar shows, so they also work from the
/// entries. Its ↵ and esc are the table's own there.
fn also_beside_chat(e: &Entry) -> bool {
    e.context == crate::history::CHAT_CONTEXT
        && !matches!(e.id, "review.chat_send" | "review.chat_escape")
}

/// Every fixed key plus every bound effective key, of every entry.
pub fn bindings(o: &Overrides, cx: &App) -> Vec<KeyBinding> {
    let mut out = Vec::new();
    for e in ENTRIES {
        let context: Rc<_> =
            KeyBindingContextPredicate::parse(e.context).expect("entry contexts parse").into();
        let bind = |key: &str| {
            KeyBinding::load(key, (e.action)(), Some(context.clone()), false, None, cx)
                .expect("defaults and overrides are checked to parse")
        };
        for k in e.fixed {
            out.push(bind(k));
        }
        for k in effective(e, o).iter().filter(|k| !k.is_empty()) {
            out.push(bind(k));
        }
    }
    let open: Rc<_> = KeyBindingContextPredicate::parse(crate::history::CHAT_OPEN_CONTEXT)
        .expect("parses")
        .into();
    let beside = ENTRIES.iter().filter(|e| also_beside_chat(e)).flat_map(|e| {
        let saved = effective(e, o).into_iter().filter(|k| !k.is_empty());
        let keys = e.fixed.iter().map(|k| k.to_string()).chain(saved);
        keys.map(|key| {
            KeyBinding::load(&key, (e.action)(), Some(open.clone()), false, None, cx)
                .expect("defaults and overrides are checked to parse")
        })
    });
    // Before the others: of two on one element the later wins, so a key saved
    // for the table stays the table's.
    let beside: Vec<_> = beside.collect();
    beside.into_iter().chain(out).collect()
}

#[derive(Debug, PartialEq)]
pub enum Refusal {
    Fixed,
    Taken {
        name: &'static str,
        group: Group,
    },
    TextEditing,
    Global,
    NeedsModifier,
    /// Not a key string gpui can parse.
    Invalid,
}

impl Refusal {
    pub fn message(&self, key_glyphs: &str) -> String {
        match self {
            Refusal::Fixed => format!("{key_glyphs} is reserved for moving around"),
            Refusal::Taken { name, group } => {
                format!("{key_glyphs} is already {name} in {}", group.label())
            }
            Refusal::TextEditing => format!("{key_glyphs} is used for text editing"),
            Refusal::Global => format!("{key_glyphs} is the global shortcut for the Task Picker"),
            Refusal::NeedsModifier => "Use ⌘, ⌃ or ⌥ with this key".into(),
            Refusal::Invalid => format!("{key_glyphs} isn't a key Quarter can use"),
        }
    }
}

fn in_list(list: &[&str], key: &str) -> bool {
    list.iter().any(|k| canon(k) == key)
}

/// Whether `key` in `entry`'s place already ticks an extra in the chat.
fn ticks_an_extra(entry: &Entry, key: &str) -> bool {
    entry.context == crate::history::CHAT_CONTEXT
        && ENTRIES.iter().any(|e| e.id.starts_with("review.extra_") && in_list(e.fixed, key))
}

/// May `key` be bound to slot `slot` of `id` (or to the global hotkey when
/// `id` is `GLOBAL_PALETTE`)? `hotkey` is the current global hotkey.
pub fn check(id: &str, slot: usize, key: &str, o: &Overrides, hotkey: &str) -> Result<(), Refusal> {
    if key.is_empty() {
        return Ok(());
    }
    if parse(key).is_err() {
        return Err(Refusal::Invalid);
    }
    let key = canon(key);
    let is_global = id == GLOBAL_PALETTE;
    let entry = if is_global { None } else { find(id) };
    if !is_global && entry.is_none() {
        return Ok(());
    }

    let current = match entry {
        Some(e) => effective(e, o).get(slot).map(|k| canon_or_empty(k)),
        None => Some(canon(hotkey)),
    };
    if current.as_deref() == Some(key.as_str()) {
        return Ok(());
    }

    let modified = parse(&key)
        .map(|k| k.modifiers.control || k.modifiers.alt || k.modifiers.platform)
        .unwrap_or(false);

    match entry {
        None => {
            if !modified {
                return Err(Refusal::NeedsModifier);
            }
            if in_list(TEXT_KEYS, &key) {
                return Err(Refusal::TextEditing);
            }
            for e in ENTRIES {
                if let Some(r) = taken_by(e, &key, o, None) {
                    return Err(r);
                }
            }
        }
        Some(me) => {
            if in_list(FIXED_KEYS, &key) {
                return Err(Refusal::Fixed);
            }
            if in_list(TEXT_KEYS, &key) {
                return Err(Refusal::TextEditing);
            }
            // The chat's fixed number keys have no row to name.
            if ticks_an_extra(me, &key) {
                return Err(Refusal::Taken { name: "Tick an AI extra", group: me.group });
            }
            if canon(hotkey) == key {
                return Err(Refusal::Global);
            }
            if !modified && !me.bare_ok {
                return Err(Refusal::NeedsModifier);
            }
            for e in ENTRIES.iter().filter(|e| e.group == me.group) {
                if let Some(r) = taken_by(e, &key, o, Some((me.id, slot))) {
                    return Err(r);
                }
            }
        }
    }
    Ok(())
}

/// `Taken` when `e` binds `key`, ignoring the slot being edited.
fn taken_by(e: &Entry, key: &str, o: &Overrides, own: Option<(&str, usize)>) -> Option<Refusal> {
    effective(e, o)
        .iter()
        .enumerate()
        .any(|(s, k)| own != Some((e.id, s)) && !k.is_empty() && canon(k) == key)
        .then_some(Refusal::Taken { name: e.name, group: e.group })
}

/// Apple-style label: modifiers in ⌃⌥⇧⌘ order, then the key.
pub fn glyphs(key: &str) -> String {
    keycaps(key).into_iter().map(|cap| cap.label).collect()
}

/// One key of a shortcut, as drawn on its own keycap.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Keycap {
    pub label: String,
    /// The modifier this is; none for the key itself.
    pub modifier: Modifiers,
}

/// The keys of a shortcut in the order [`glyphs`] shows them.
pub fn keycaps(key: &str) -> Vec<Keycap> {
    let Ok(k) = parse(key) else {
        return vec![Keycap { label: key.to_string(), modifier: Modifiers::none() }];
    };
    let mut caps: Vec<Keycap> = [
        (k.modifiers.control, "⌃", Modifiers::control()),
        (k.modifiers.alt, "⌥", Modifiers::alt()),
        (k.modifiers.shift, "⇧", Modifiers::shift()),
        (k.modifiers.platform, "⌘", Modifiers::command()),
    ]
    .into_iter()
    .filter(|(used, ..)| *used)
    .map(|(_, label, modifier)| Keycap { label: label.to_string(), modifier })
    .collect();
    let mut out = String::new();
    match k.key.as_str() {
        "enter" => out.push('↵'),
        "tab" => out.push('⇥'),
        "escape" => out.push('⎋'),
        "backspace" => out.push('⌫'),
        "delete" => out.push('⌦'),
        "up" => out.push('↑'),
        "down" => out.push('↓'),
        "left" => out.push('←'),
        "right" => out.push('→'),
        "space" => out.push_str("Space"),
        s if s.chars().count() == 1 => out.extend(s.chars().flat_map(char::to_uppercase)),
        s => out.push_str(s),
    }
    caps.push(Keycap { label: out, modifier: Modifiers::none() });
    caps
}

const OVERRIDES_ROW: &str = "keymap.overrides";
const HOTKEY_ROW: &str = "hotkey.palette";

/// The live shortcut state: user overrides plus the global palette hotkey.
pub struct Keymap {
    pub overrides: Overrides,
    pub hotkey: String,
    /// Set when the OS refused to register `hotkey`.
    pub hotkey_error: Option<String>,
}

impl gpui::Global for Keymap {}

pub fn load(store: &Store) -> Keymap {
    let overrides = store
        .setting(OVERRIDES_ROW)
        .ok()
        .flatten()
        .map(|json| Overrides::from_json(&json))
        .unwrap_or_default();
    // An empty row means the user unbound the global hotkey on purpose.
    let hotkey = store
        .setting(HOTKEY_ROW)
        .ok()
        .flatten()
        .filter(|k| k.is_empty() || parse(k).is_ok())
        .unwrap_or_else(|| GLOBAL_DEFAULT.to_string());
    Keymap { overrides, hotkey, hotkey_error: None }
}

/// The user-facing reason a global hotkey could not be registered.
pub fn hotkey_error_message(key: &str, parse_failed: bool) -> String {
    let shown = glyphs(key);
    if parse_failed {
        format!("{shown} can't be a global shortcut")
    } else {
        format!("{shown} is in use by another app")
    }
}

/// `hotkey_error_message` for a hotkey the platform refused.
pub fn hotkey_refusal(key: &str) -> String {
    hotkey_error_message(key, quarter_platform::parse_hotkey(key).is_err())
}

/// The outcome of an accepted shortcut change, before it is applied.
#[derive(Debug, PartialEq)]
pub struct Change {
    pub overrides: Overrides,
    /// The global hotkey to register and store (`""` = none).
    pub hotkey: String,
    pub message: String,
}

/// Decide a change (`Some(key)`), unbind (`Some("")`) or revert (`None`) of
/// one slot, without touching the app. Every non-empty target key, including
/// a revert's default, is conflict-checked.
pub fn plan_change(
    km: &Keymap,
    id: &str,
    slot: usize,
    key: Option<&str>,
) -> Result<Change, String> {
    let is_global = id == GLOBAL_PALETTE;
    let entry = find(id);
    let name =
        if is_global { GLOBAL_NAME } else { entry.map(|e| e.name).ok_or("unknown shortcut")? };
    let default = if is_global {
        GLOBAL_DEFAULT.to_string()
    } else {
        entry.and_then(|e| e.defaults.get(slot)).map(|d| d.to_string()).unwrap_or_default()
    };
    let target = key.map_or(default.as_str(), |k| k);
    check(id, slot, target, &km.overrides, &km.hotkey).map_err(|r| r.message(&glyphs(target)))?;
    let mut overrides = km.overrides.clone();
    let mut hotkey = km.hotkey.clone();
    if is_global {
        hotkey = target.to_string();
    } else {
        overrides.set(id, slot, key);
    }
    let shown = glyphs(target);
    let message = match key {
        Some("") => format!("{name} has no shortcut"),
        Some(_) => format!("{name} is now {shown} · ↺ to revert"),
        None => format!("{name} is back to {shown}"),
    };
    Ok(Change { overrides, hotkey, message })
}

/// The keymap after "Restore defaults", given whether the OS accepted the
/// default hotkey. When it refused, a working custom hotkey is kept (the old
/// one stays registered) and the returned text explains it.
pub fn plan_restore(km: &Keymap, default_accepted: bool) -> (Keymap, Option<String>) {
    if default_accepted {
        return (
            Keymap {
                overrides: Overrides::default(),
                hotkey: GLOBAL_DEFAULT.to_string(),
                hotkey_error: None,
            },
            None,
        );
    }
    let refusal = hotkey_refusal(GLOBAL_DEFAULT);
    let (hotkey, hotkey_error, warning) = if km.hotkey.is_empty() || km.hotkey == GLOBAL_DEFAULT {
        (km.hotkey.clone(), Some(refusal.clone()), refusal)
    } else {
        let warning = format!("Shortcuts restored; {refusal}, kept {}", glyphs(&km.hotkey));
        (km.hotkey.clone(), km.hotkey_error.clone(), warning)
    };
    (Keymap { overrides: Overrides::default(), hotkey, hotkey_error }, Some(warning))
}

/// Replace every key binding with text editing plus the table, as overridden.
pub fn apply(cx: &mut App) {
    cx.clear_key_bindings();
    crate::text_input::bind_keys(cx);
    crate::kit::bind_keys(cx);
    let list = bindings(&cx.global::<Keymap>().overrides, cx);
    cx.bind_keys(list);
}

/// Glyphs of the first bound key of `id`, or `""` when it has none.
pub fn label(id: &str, cx: &App) -> String {
    let km = cx.global::<Keymap>();
    if id == GLOBAL_PALETTE {
        return glyphs(&km.hotkey);
    }
    find(id)
        .and_then(|e| effective(e, &km.overrides).into_iter().find(|k| !k.is_empty()))
        .map(|k| glyphs(&k))
        .unwrap_or_default()
}

/// A footer hint such as `⌘↵ Create`: the bound key of `id` then `text`, or
/// `None` when `id` is unbound so the caller can leave the hint out.
pub fn hint(id: &str, text: &str, cx: &App) -> Option<String> {
    let key = label(id, cx);
    (!key.is_empty()).then(|| format!("{key} {text}"))
}

/// The bound keys of `ids` joined with " / ", skipping unbound ones.
pub fn labels(ids: &[&str], cx: &App) -> String {
    let all: Vec<String> = ids.iter().map(|id| label(id, cx)).filter(|k| !k.is_empty()).collect();
    all.join(" / ")
}

const TOKEN: char = '\u{1f}';

/// A placeholder for stored messages: `resolve` turns it into
/// `before + <glyphs of id> + after` at render time (nothing when `id` is
/// unbound), so the text follows later rebinds.
pub fn token(id: &str, before: &str, after: &str) -> String {
    format!("{TOKEN}{id}|{before}|{after}{TOKEN}")
}

/// "Settings" plus a token for its shortcut, for messages kept in state.
pub fn settings_token() -> String {
    format!("Settings{}", token("palette.settings", " (", ")"))
}

/// Replace every `token` in `text` with the current key text.
pub fn resolve(text: &str, cx: &App) -> String {
    resolve_with(text, |ids| labels(ids, cx))
}

/// `resolve` with the label lookup passed in (the glyphs of the bound ids).
pub(crate) fn resolve_with(text: &str, lookup: impl Fn(&[&str]) -> String) -> String {
    if !text.contains(TOKEN) {
        return text.to_string();
    }
    let mut out = String::new();
    let mut parts = text.split(TOKEN);
    out.push_str(parts.next().unwrap_or_default());
    while let (Some(tok), rest) = (parts.next(), parts.next()) {
        let mut f = tok.splitn(3, '|');
        if let (Some(id), Some(before), Some(after)) = (f.next(), f.next(), f.next()) {
            let key = lookup(&id.split('+').collect::<Vec<_>>());
            if !key.is_empty() {
                out.push_str(&format!("{before}{key}{after}"));
            }
        }
        out.push_str(rest.unwrap_or_default());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hotkey_error_copy() {
        assert_eq!(
            hotkey_error_message("cmd-shift-space", false),
            "⇧⌘Space is in use by another app"
        );
        assert_eq!(hotkey_error_message("cmd-pageup", true), "⌘pageup can't be a global shortcut");
    }
    use std::collections::HashSet;

    #[test]
    fn tokens_resolve_to_current_keys() {
        let text = format!("Set up in Settings{} now", token("palette.settings", " (", ")"));
        let bound = |ids: &[&str]| ids.join("/").to_uppercase();
        let unbound = |_: &[&str]| String::new();
        assert_eq!(resolve_with(&text, bound), "Set up in Settings (PALETTE.SETTINGS) now");
        assert_eq!(resolve_with(&text, unbound), "Set up in Settings now");
        let two = token("a+b", "[", "]");
        assert_eq!(resolve_with(&two, |ids| ids.join(" / ")), "[a / b]");
        assert_eq!(resolve_with("plain", bound), "plain");
    }

    fn ok(id: &str, key: &str, o: &Overrides) -> Result<(), Refusal> {
        check(id, 0, key, o, GLOBAL_DEFAULT)
    }

    #[test]
    fn defaults_have_no_conflicts() {
        let mut seen = HashSet::new();
        for e in ENTRIES.iter().filter(|e| editable(e)) {
            for d in e.defaults {
                let k = canon(d);
                assert!(seen.insert((e.group.label(), k.clone())), "duplicate {} in {}", d, e.id);
                assert!(!in_list(FIXED_KEYS, &k), "{} default {d} is fixed", e.id);
                assert!(!in_list(TEXT_KEYS, &k), "{} default {d} is a text key", e.id);
                assert_ne!(k, canon(GLOBAL_DEFAULT), "{} default {d} is the hotkey", e.id);
            }
        }
    }

    #[test]
    fn ids_are_unique() {
        let ids: HashSet<_> = ENTRIES.iter().map(|e| e.id).collect();
        assert_eq!(ids.len(), ENTRIES.len());
    }

    #[test]
    fn binding_count_matches_old_bind_keys() {
        // 103 before context awareness added pin, not-this, the Context tab
        // and the three Review Time suggestion keys; 109 before ↓ opened the
        // email window's due date calendar; 111 before first-launch setup
        // got its Back key; 112 before Settings asked about unsaved changes;
        // 119 before Review Time's CSV export got its key; 120 before ← →
        // switched Settings tabs; 122 before Space ticked Billable in Review
        // Time's edit bar; 123 before entries could be added by hand and moved
        // in the timeline; 137 before a conflict got its three keys;
        // 140 before ↵ and Space pressed the edit bar's Change task button;
        // 142 before ⌘1–⌘9 ticked the AI chat's extras; 151 before ⌘D checked
        // the day; 152 before the chat could edit a week; 155 before the chat's
        // shown keys also worked from the entries;
        // 170 before ⌘4–⌘9 went with the limit of three suggestions; 158
        // before the chat chose between day and week itself; 156 before
        // ⇧⌘M opened a long reply.
        let cx = gpui::TestAppContext::single();
        assert_eq!(cx.read(|cx| bindings(&Overrides::default(), cx).len()), 158);
    }

    #[test]
    fn overrides_round_trip() {
        let mut o = Overrides::default();
        o.set("review.submit", 0, Some("x"));
        assert_eq!(o.to_json(), r#"{"review.submit":["x"]}"#);
        assert_eq!(Overrides::from_json(&o.to_json()), o);
    }

    #[test]
    fn overrides_skip_unknown_ids() {
        let o = Overrides::from_json(r#"{"nope.gone":["x"],"review.submit":["x"]}"#);
        assert_eq!(o.get("nope.gone", 0), None);
        assert_eq!(o.get("review.submit", 0), Some("x"));
    }

    #[test]
    fn overrides_bad_json_is_empty() {
        assert_eq!(Overrides::from_json("{oops"), Overrides::default());
    }

    #[test]
    fn set_none_reverts_and_prunes() {
        let mut o = Overrides::default();
        o.set("review.submit", 0, Some("x"));
        o.set("review.submit", 0, None);
        assert_eq!(o, Overrides::default());
    }

    #[test]
    fn refuses_taken() {
        let r = ok("review.submit", "d", &Overrides::default());
        assert_eq!(r, Err(Refusal::Taken { name: "Describe", group: Group::Review }));
        assert_eq!(r.unwrap_err().message("D"), "D is already Describe in Review Time");
    }

    #[test]
    fn the_keys_that_tick_extras_are_kept_in_the_chat() {
        let o = Overrides::default();
        for n in 1..=3 {
            assert!(ok("review.chat_apply", &format!("cmd-{n}"), &o).is_err(), "⌘{n}");
        }
        assert_eq!(ok("review.chat_apply", "cmd-4", &o), Ok(()), "at most three are offered");
        assert_eq!(ok("review.submit", "cmd-1", &o), Ok(()));
    }

    #[gpui::test]
    fn the_chats_keys_work_beside_it_and_yield_to_the_tables(cx: &mut gpui::TestAppContext) {
        let pressed = |o: &Overrides, key: &str, context: &str, cx: &mut gpui::TestAppContext| {
            let keymap = gpui::Keymap::new(cx.update(|cx| bindings(o, cx)));
            let context = [gpui::KeyContext::parse(context).unwrap()];
            let (found, _) = keymap.bindings_for_input(&[parse(key).unwrap()], &context);
            found.first().map(|b| b.action().name().to_string())
        };
        let ends = |name: Option<String>, action: &str| {
            assert!(name.as_ref().is_some_and(|n| n.ends_with(action)), "{name:?} {action}");
        };
        let beside = "ReviewTable ReviewChatOpen";
        let o = Overrides::default();
        for (key, action) in [
            ("cmd-enter", "ChatApply"),
            ("cmd-d", "CheckDay"),
            ("cmd-shift-m", "ToggleReply"),
            ("cmd-[", "PrevChange"),
            ("cmd-]", "NextChange"),
            ("cmd-1", "ToggleExtra"),
        ] {
            ends(pressed(&o, key, beside, cx), action);
            assert_eq!(pressed(&o, key, "ReviewTable", cx), None, "{key} without the chat");
        }
        ends(pressed(&o, "enter", beside, cx), "Edit");
        ends(pressed(&o, "escape", beside, cx), "EscapeTable");
        let mut saved = Overrides::default();
        saved.set("review.submit", 0, Some("cmd-1"));
        ends(pressed(&saved, "cmd-1", beside, cx), "Submit");
    }

    #[test]
    fn a_saved_override_on_an_extra_key_is_dropped_from_the_chat() {
        let o = Overrides::from_json(
            r#"{"review.chat_apply":["cmd-2"],"review.manage_usage":["cmd-3"],"review.submit":["cmd-1"]}"#,
        );
        assert_eq!(o.get("review.chat_apply", 0), None);
        assert_eq!(o.get("review.manage_usage", 0), None);
        assert_eq!(o.get("review.submit", 0), Some("cmd-1"), "no clash outside the chat");
    }

    #[test]
    fn refuses_fixed() {
        assert_eq!(ok("review.submit", "escape", &Overrides::default()), Err(Refusal::Fixed));
    }

    #[test]
    fn refuses_text_editing() {
        assert_eq!(ok("palette.stop", "cmd-a", &Overrides::default()), Err(Refusal::TextEditing));
    }

    #[test]
    fn refuses_bare_outside_table() {
        assert_eq!(ok("palette.stop", "x", &Overrides::default()), Err(Refusal::NeedsModifier));
    }

    #[test]
    fn bare_ok_in_review_table() {
        assert_eq!(ok("review.submit", "x", &Overrides::default()), Ok(()));
    }

    #[test]
    fn global_conflicts_both_ways() {
        let o = Overrides::default();
        assert_eq!(
            ok(GLOBAL_PALETTE, "cmd-y", &o),
            Err(Refusal::Taken { name: "Review Time", group: Group::Palette })
        );
        assert_eq!(ok("palette.stop", "cmd-shift-space", &o), Err(Refusal::Global));
        assert_eq!(ok(GLOBAL_PALETTE, "space", &o), Err(Refusal::NeedsModifier));
    }

    #[test]
    fn same_key_in_other_group_is_fine() {
        assert_eq!(ok("task.improve", "cmd-e", &Overrides::default()), Ok(()));
    }

    #[test]
    fn export_key_is_free_in_review() {
        // ⇧⌘E is also the picker's "New task from email", in another window.
        let o = Overrides::default();
        let export = find("review.export").unwrap();
        assert!(editable(export));
        assert_eq!(effective(export, &o), ["cmd-shift-e"]);
        assert_eq!(
            ok("review.submit", "cmd-shift-e", &o),
            Err(Refusal::Taken { name: "Export CSV", group: Group::Review })
        );
    }

    #[test]
    fn overridden_key_frees_old_one() {
        let mut o = Overrides::default();
        o.set("review.describe", 0, Some("x"));
        assert_eq!(ok("review.submit", "d", &o), Ok(()));
    }

    #[test]
    fn glyph_formatting() {
        assert_eq!(glyphs("cmd-shift-space"), "⇧⌘Space");
        assert_eq!(glyphs("shift-s"), "⇧S");
        assert_eq!(glyphs("ctrl-alt-k"), "⌃⌥K");
        assert_eq!(glyphs("cmd-enter"), "⌘↵");
        assert_eq!(glyphs("cmd-shift-backspace"), "⇧⌘⌫");
        assert_eq!(glyphs("["), "[");
    }

    #[test]
    fn label_unbound_is_empty() {
        let mut o = Overrides::default();
        o.set("review.submit", 0, Some(""));
        let e = ENTRIES.iter().find(|e| e.id == "review.submit").unwrap();
        assert_eq!(effective(e, &o), vec![String::new()]);
    }

    #[test]
    fn overrides_skip_bad_entry() {
        let o = Overrides::from_json(r#"{"review.submit":5,"review.describe":["x"]}"#);
        assert_eq!(o.get("review.submit", 0), None);
        assert_eq!(o.get("review.describe", 0), Some("x"));
    }

    #[test]
    fn load_reads_rows() {
        let mut store = Store::open_in_memory().unwrap();
        store.set_setting("keymap.overrides", r#"{"review.submit":["x"]}"#).unwrap();
        let k = load(&store);
        assert_eq!(k.overrides.get("review.submit", 0), Some("x"));
        assert_eq!(k.hotkey, "cmd-shift-space");
    }

    #[test]
    fn load_keeps_unbound_hotkey() {
        let mut store = Store::open_in_memory().unwrap();
        store.set_setting("hotkey.palette", "").unwrap();
        assert_eq!(load(&store).hotkey, "");
        assert_eq!(glyphs(&load(&store).hotkey), "");
    }

    #[test]
    fn overrides_skip_unparsable_key() {
        let o = Overrides::from_json(r#"{"review.submit":["a-b"],"review.describe":[""]}"#);
        assert_eq!(o.get("review.submit", 0), None);
        assert_eq!(o.get("review.describe", 0), Some(""));
    }

    #[test]
    fn refuses_unparsable() {
        let r = ok("review.submit", "a-b", &Overrides::default());
        assert_eq!(r, Err(Refusal::Invalid));
        assert_eq!(r.unwrap_err().message("?"), "? isn't a key Quarter can use");
    }

    fn km(hotkey: &str) -> Keymap {
        Keymap { overrides: Overrides::default(), hotkey: hotkey.into(), hotkey_error: None }
    }

    fn apply_change(k: &mut Keymap, id: &str, key: Option<&str>) -> Result<String, String> {
        let c = plan_change(k, id, 0, key)?;
        k.overrides = c.overrides;
        k.hotkey = c.hotkey;
        Ok(c.message)
    }

    #[test]
    fn revert_into_in_app_conflict_is_refused() {
        let mut k = km(GLOBAL_DEFAULT);
        apply_change(&mut k, "palette.stop", Some("cmd-k")).unwrap();
        apply_change(&mut k, "palette.history", Some("cmd-.")).unwrap();
        let before = k.overrides.clone();
        assert_eq!(
            apply_change(&mut k, "palette.stop", None),
            Err("⌘. is already Review Time in Task Picker".to_string())
        );
        assert_eq!(k.overrides, before);
    }

    #[test]
    fn revert_global_into_in_app_key_is_refused() {
        let mut k = km("ctrl-alt-k");
        apply_change(&mut k, "palette.stop", Some("cmd-shift-space")).unwrap();
        assert_eq!(
            apply_change(&mut k, GLOBAL_PALETTE, None),
            Err("⇧⌘Space is already Stop timer in Task Picker".to_string())
        );
        assert_eq!(k.hotkey, "ctrl-alt-k");
    }

    #[test]
    fn revert_in_app_into_global_hotkey_is_refused() {
        let mut k = km(GLOBAL_DEFAULT);
        apply_change(&mut k, "palette.stop", Some("cmd-k")).unwrap();
        apply_change(&mut k, GLOBAL_PALETTE, Some("cmd-.")).unwrap();
        assert_eq!(
            apply_change(&mut k, "palette.stop", None),
            Err("⌘. is the global shortcut for the Task Picker".to_string())
        );
    }

    #[test]
    fn clean_revert_and_unbind_succeed() {
        let mut k = km(GLOBAL_DEFAULT);
        apply_change(&mut k, "palette.stop", Some("cmd-k")).unwrap();
        assert_eq!(apply_change(&mut k, "palette.stop", None).unwrap(), "Stop timer is back to ⌘.");
        assert_eq!(k.overrides, Overrides::default());
        assert_eq!(
            apply_change(&mut k, "palette.stop", Some("")).unwrap(),
            "Stop timer has no shortcut"
        );
        apply_change(&mut k, GLOBAL_PALETTE, Some("ctrl-alt-k")).unwrap();
        assert_eq!(
            apply_change(&mut k, GLOBAL_PALETTE, None).unwrap(),
            "Open Task Picker is back to ⇧⌘Space"
        );
        assert_eq!(k.hotkey, GLOBAL_DEFAULT);
    }

    #[test]
    fn restore_ok_resets_everything() {
        let mut k = km("ctrl-alt-k");
        apply_change(&mut k, "palette.stop", Some("cmd-k")).unwrap();
        let (r, warn) = plan_restore(&k, true);
        assert_eq!(
            (r.hotkey.as_str(), warn, r.overrides),
            (GLOBAL_DEFAULT, None, Overrides::default())
        );
    }

    #[test]
    fn restore_refused_keeps_working_hotkey_and_says_so() {
        let mut k = km("ctrl-alt-k");
        apply_change(&mut k, "palette.stop", Some("cmd-k")).unwrap();
        let (r, warn) = plan_restore(&k, false);
        assert_eq!(r.hotkey, "ctrl-alt-k");
        assert_eq!(r.overrides, Overrides::default());
        assert!(r.hotkey_error.is_none());
        assert_eq!(warn.unwrap(), "Shortcuts restored; ⇧⌘Space is in use by another app, kept ⌃⌥K");
        let (r, warn) = plan_restore(&km(GLOBAL_DEFAULT), false);
        assert_eq!(r.hotkey_error.as_deref(), Some("⇧⌘Space is in use by another app"));
        assert!(warn.is_some());
    }
}
