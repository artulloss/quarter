//! Settings window, in tabs: General (provider and credentials, open at
//! login, updates), Time (rounding, start alignment, description prompt,
//! auto-submit, week start), AI, Email (the AI draft for tasks from
//! emails), Context (context awareness, Smart ordering, privacy controls,
//! learned associations and exclusions) and Shortcuts (view, record, revert and restore key bindings;
//! changes apply at once, not with Save & Sync). With `QUARTER_DEBUG` set there
//! is also Debug (`debug_view.rs`). One draft covers the other
//! tabs; Save & Sync saves them all.
//!
//! On Context, the choices are saved like any setting; the lists below them
//! (pin, forget, exclusions, clear history) apply at once.
//!
//! The controls are GPUI Kit's (see `kit.rs`), except text fields, which are
//! Quarter's own `TextInput`.
//!
//! Keyboard: ⌘1–⌘6 pick a tab, ⌃⇥/⌃⇧⇥ cycle tabs, ⇥/⇧⇥ move between the
//! current tab's fields, ←/→/space change a choice, ↵ or ⌘S
//! saves and syncs, ⌘U checks for updates, ⌘L signs in to / out of ChatGPT,
//! ⌘T tests AI, esc closes. On Shortcuts, ↑/↓ pick a row, ↵ records a new
//! key for it, ⌫ reverts it. API keys go to the Keychain only; their fields
//! are always empty when the window opens.

use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, Focusable, FontWeight, Keystroke, SharedString,
    Subscription, Task, WeakEntity, Window, actions, div, prelude::*, px,
};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::tab::{Tab as KitTab, TabBar};
use gpui_kit::component::{Sizable as _, Size};
use quarter_core::{MINUTE, RoundingMode, RoundingPolicy};
use quarter_platform::login_item::{self, LoginItemStatus};
use quarter_platform::notify::{self, Permission};

use crate::keymap::{self, GLOBAL_DEFAULT, GLOBAL_NAME, GLOBAL_PALETTE, Group, Keymap};
use crate::model::{AppModel, SyncState};
use crate::settings::{
    self, ALIGN_INCREMENTS, AiKind, DEFAULT_EMAIL_PROMPT, INCREMENTS, POLL_SECS, ProviderKind,
    REMIND_MINUTES, RETENTION_DAYS, Settings,
};
use crate::text_input::{InputChanged, InputColors, TextInput};
use crate::theme::{Ellipsize, Theme};
use quarter_core::context::{Ordering, Target};
use quarter_storage::ExclusionKind;

actions!(
    settings_view,
    [
        Save,
        Close,
        NextField,
        PrevField,
        ChoiceNext,
        ChoicePrev,
        CheckUpdates,
        ChatGptSignIn,
        TestAi,
        DismissNotice,
        ManageUsage,
        ShowGeneral,
        ShowTime,
        ShowAi,
        ShowEmail,
        ShowContext,
        ShowShortcuts,
        RecordShortcut,
        RevertShortcut,
        NextTab,
        PrevTab
    ]
);

pub(crate) const CONTEXT: &str = "Settings";
pub(crate) const CHOICE_CONTEXT: &str = "Choice";
pub(crate) const ROW_CONTEXT: &str = "ShortcutRow";
pub(crate) const NOTICE_CONTEXT: &str = "PlanNotice";
const MODES: [RoundingMode; 3] = [RoundingMode::Nearest, RoundingMode::Up, RoundingMode::Down];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Tab {
    General,
    Time,
    Ai,
    Email,
    Context,
    Shortcuts,
    Debug,
}

impl Tab {
    const ALL: [Tab; 7] =
        [Tab::General, Tab::Time, Tab::Ai, Tab::Email, Tab::Context, Tab::Shortcuts, Tab::Debug];

    /// The tabs to show; Debug is last and only there when `debug`.
    fn visible(debug: bool) -> &'static [Tab] {
        &Self::ALL[..Self::ALL.len() - usize::from(!debug)]
    }

    fn label(self) -> &'static str {
        match self {
            Tab::General => "General",
            Tab::Time => "Time",
            Tab::Ai => "AI",
            Tab::Email => "Email",
            Tab::Context => "Context",
            Tab::Shortcuts => "Shortcuts",
            Tab::Debug => "Debug",
        }
    }

    fn index(self) -> usize {
        Self::ALL.iter().position(|t| *t == self).unwrap_or(0)
    }

    fn step(self, delta: isize) -> Tab {
        let tabs = Self::visible(crate::debug::enabled());
        let n = tabs.len() as isize;
        tabs[(self.index() as isize + delta).rem_euclid(n) as usize]
    }
}

/// The tab's fields in tab order; fields that don't apply (Teamwork with
/// another provider, AI fields with AI off) are left out.
fn fields_for(tab: Tab, d: &Settings) -> Vec<Field> {
    let mut f = Vec::new();
    match tab {
        Tab::General => {
            f.push(Field::Provider);
            if d.provider == ProviderKind::Teamwork {
                f.extend([Field::Site, Field::ApiKey]);
            }
            f.extend([Field::OpenAtLogin, Field::Updates]);
        }
        Tab::Time => {
            f.extend([Field::Increment, Field::Mode]);
            if d.provider != ProviderKind::Local {
                f.push(Field::Align);
            }
            f.push(Field::AskDescription);
            if d.provider != ProviderKind::Local {
                f.push(Field::AutoSubmit);
            }
            f.extend([Field::WeekStart, Field::Clock]);
        }
        Tab::Ai => {
            f.push(Field::Ai);
            match d.ai {
                // On-device: nothing to sign in to or choose.
                AiKind::Off | AiKind::Apple => {}
                AiKind::ChatGpt => {
                    f.push(Field::AiFallback);
                    if d.ai_fallback {
                        f.push(Field::AiKey);
                    }
                    f.push(Field::AiModel);
                }
                AiKind::ApiKey => f.extend([Field::AiKey, Field::AiModel]),
            }
        }
        Tab::Email => {
            if d.ai != AiKind::Off {
                f.extend([
                    Field::EmailAutoDraft,
                    Field::EmailDue,
                    Field::EmailEstimate,
                    Field::EmailPrompt,
                ]);
            }
        }
        Tab::Context => {
            if quarter_platform::context::supported() {
                f.push(Field::ContextEnabled);
                if d.context_enabled {
                    f.extend([
                        Field::TaskOrdering,
                        Field::SmartMatching,
                        Field::ContextBrowser,
                        Field::ContextTitles,
                        Field::ContextTimeline,
                    ]);
                    if d.context_timeline {
                        f.extend([Field::ContextRetention, Field::ReviewSuggestions]);
                    }
                    f.push(Field::RemindEnabled);
                    if d.remind_enabled {
                        f.push(Field::RemindAfter);
                    }
                    f.push(Field::RemindSwitch);
                    if d.remind_switch_enabled {
                        f.push(Field::RemindSwitchAfter);
                    }
                    f.extend([Field::ContextPoll, Field::ExcludeKind, Field::ExcludeValue]);
                }
            }
        }
        // Rows, not fields: see `shortcut_rows`.
        Tab::Shortcuts | Tab::Debug => {}
    }
    f
}

/// Shortcuts tab rows as (group, id, name, slot): the global hotkey first,
/// then every editable entry's slots by group, in table order.
fn shortcut_rows() -> Vec<(Group, &'static str, &'static str, usize)> {
    let mut rows = vec![(Group::Global, GLOBAL_PALETTE, GLOBAL_NAME, 0)];
    for group in [Group::Palette, Group::Review, Group::Task, Group::Email, Group::Settings] {
        for e in keymap::ENTRIES.iter().filter(|e| e.group == group && keymap::editable(e)) {
            rows.extend((0..e.defaults.len()).map(|slot| (group, e.id, e.name, slot)));
        }
    }
    rows
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Field {
    Provider,
    Site,
    ApiKey,
    Increment,
    Mode,
    Align,
    AskDescription,
    AutoSubmit,
    WeekStart,
    Clock,
    OpenAtLogin,
    Updates,
    Ai,
    AiFallback,
    AiKey,
    AiModel,
    EmailAutoDraft,
    EmailDue,
    EmailEstimate,
    EmailPrompt,
    ContextEnabled,
    TaskOrdering,
    SmartMatching,
    ContextBrowser,
    ContextTitles,
    ContextTimeline,
    ContextRetention,
    ReviewSuggestions,
    RemindEnabled,
    RemindAfter,
    RemindSwitch,
    RemindSwitchAfter,
    ContextPoll,
    ExcludeKind,
    ExcludeValue,
}

const EXCLUDE_KINDS: [ExclusionKind; 3] =
    [ExclusionKind::Host, ExclusionKind::App, ExclusionKind::Workspace];

fn exclude_kind_label(k: ExclusionKind) -> &'static str {
    match k {
        ExclusionKind::Host => "Site",
        ExclusionKind::App => "App (bundle id)",
        ExclusionKind::Workspace => "Workspace",
    }
}

/// What a choice field offers: the label of every value, and which is set.
struct Options {
    labels: Vec<SharedString>,
    current: usize,
}

impl Options {
    fn new<T: Copy + PartialEq, L: Into<SharedString>>(
        items: &[T],
        current: T,
        label: impl Fn(T) -> L,
    ) -> Self {
        Self {
            labels: items.iter().map(|x| label(*x).into()).collect(),
            current: items.iter().position(|x| *x == current).unwrap_or(0),
        }
    }

    /// The first label is for `true`.
    fn two(value: bool, yes: impl Into<SharedString>, no: impl Into<SharedString>) -> Self {
        Self { labels: vec![yes.into(), no.into()], current: usize::from(!value) }
    }
}

const ORDERINGS: [Ordering; 2] = [Ordering::MostRecent, Ordering::Smart];

struct ShortcutState {
    /// `""` = unbound.
    key: String,
    default: &'static str,
    overridden: bool,
}

/// Hover text of the revert button.
struct Tip {
    text: SharedString,
    theme: Theme,
}

impl Render for Tip {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .px_2()
            .py_1()
            .rounded(px(6.))
            .border_1()
            .border_color(self.theme.border)
            .bg(self.theme.surface)
            .text_color(self.theme.text)
            .text_size(px(12.))
            .child(self.text.clone())
    }
}

pub struct SettingsView {
    this: WeakEntity<Self>,
    model: Entity<AppModel>,
    draft: Settings,
    tab: Tab,
    /// Keeps the Debug tab current while it is open.
    refresh: Option<Task<()>>,
    site: Entity<TextInput>,
    api_key: Entity<TextInput>,
    openai_key: Entity<TextInput>,
    ai_model: Entity<TextInput>,
    email_prompt: Entity<TextInput>,
    exclude_value: Entity<TextInput>,
    exclude_kind: ExclusionKind,
    notice_focus: FocusHandle,
    /// Tracked by the root element, so Settings keys keep working when the
    /// current tab has no fields or the focused field was just hidden.
    root_focus: FocusHandle,
    /// Focus handles for the choice fields (text fields use their input's).
    choice_focus: [(Field, FocusHandle); 29],
    /// One handle per `shortcut_rows()` entry.
    row_focus: Vec<FocusHandle>,
    /// The Shortcuts row waiting for its new key, and the app-wide key
    /// interceptor that feeds it (see `start_recording`).
    recording: Option<usize>,
    record_sub: Option<Subscription>,
    /// Restore defaults was clicked once and waits for a second click.
    confirm_restore: bool,
    /// Open at login as the system reports it, and as edited here. Kept by
    /// macOS (System Settings › Login Items), not in our database.
    login_status: LoginItemStatus,
    login: bool,
    /// A dropdown menu is open and has the keyboard.
    menu_open: bool,
    /// Result of the last save: (text, is_error).
    message: Option<(String, bool)>,
    theme: Theme,
    _subscriptions: Vec<Subscription>,
}

impl SettingsView {
    pub fn new(model: Entity<AppModel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        crate::kit::ensure_init(cx);
        crate::kit::sync_theme(window.appearance(), cx);
        let theme = Theme::for_appearance(window.appearance());
        let draft = model.read(cx).settings.clone();
        let colors = input_colors(&theme);
        let site = cx.new(|cx| {
            let mut input =
                TextInput::new("yourcompany  (or yourcompany.eu.teamwork.com)", colors, cx);
            input.set_text(&draft.teamwork_site, cx);
            input
        });
        let api_key =
            cx.new(|cx| TextInput::new(key_placeholder(&draft.teamwork_site), colors, cx).masked());
        let choice_focus = [
            (Field::Provider, cx.focus_handle()),
            (Field::Increment, cx.focus_handle()),
            (Field::Mode, cx.focus_handle()),
            (Field::Align, cx.focus_handle()),
            (Field::AskDescription, cx.focus_handle()),
            (Field::AutoSubmit, cx.focus_handle()),
            (Field::WeekStart, cx.focus_handle()),
            (Field::Clock, cx.focus_handle()),
            (Field::OpenAtLogin, cx.focus_handle()),
            (Field::Updates, cx.focus_handle()),
            (Field::Ai, cx.focus_handle()),
            (Field::AiFallback, cx.focus_handle()),
            (Field::EmailAutoDraft, cx.focus_handle()),
            (Field::EmailDue, cx.focus_handle()),
            (Field::EmailEstimate, cx.focus_handle()),
            (Field::ContextEnabled, cx.focus_handle()),
            (Field::TaskOrdering, cx.focus_handle()),
            (Field::SmartMatching, cx.focus_handle()),
            (Field::ContextBrowser, cx.focus_handle()),
            (Field::ContextTitles, cx.focus_handle()),
            (Field::ContextTimeline, cx.focus_handle()),
            (Field::ContextRetention, cx.focus_handle()),
            (Field::ReviewSuggestions, cx.focus_handle()),
            (Field::RemindEnabled, cx.focus_handle()),
            (Field::RemindAfter, cx.focus_handle()),
            (Field::RemindSwitch, cx.focus_handle()),
            (Field::RemindSwitchAfter, cx.focus_handle()),
            (Field::ContextPoll, cx.focus_handle()),
            (Field::ExcludeKind, cx.focus_handle()),
        ];
        let openai_key = cx.new(|cx| TextInput::new(openai_key_placeholder(), colors, cx).masked());
        let ai_model = cx.new(|cx| {
            let mut input = TextInput::new("Default", colors, cx);
            input.set_text(&draft.ai_model, cx);
            input
        });
        let email_prompt = cx.new(|cx| {
            let mut input = TextInput::new("Default prompt", colors, cx).multiline();
            input.set_text(draft.email_prompt(), cx);
            input
        });
        let exclude_value =
            cx.new(|cx| TextInput::new("e.g. bank.com, com.example.App, personal", colors, cx));
        let login_status = login_item::status();
        choice_focus[0].1.focus(window, cx);
        let release_model = model.clone();
        let subscriptions = vec![
            // Notification permission may have changed in System Settings.
            cx.observe_window_activation(window, |_, window, _| {
                if window.is_window_active() {
                    notify::check_permission();
                }
            }),
            cx.observe(&model, |_, _, cx| cx.notify()),
            // Shows or hides Reset to default.
            cx.subscribe(&email_prompt, |_, _, _: &InputChanged, cx| cx.notify()),
            cx.observe_window_appearance(window, |this, window, cx| {
                this.theme = Theme::for_appearance(window.appearance());
                crate::kit::sync_theme(window.appearance(), cx);
                let colors = input_colors(&this.theme);
                let inputs = [&this.site, &this.api_key, &this.openai_key, &this.ai_model];
                for input in inputs.into_iter().chain([&this.email_prompt, &this.exclude_value]) {
                    input.update(cx, |i, cx| {
                        i.colors = colors;
                        cx.notify();
                    });
                }
                cx.notify();
            }),
            cx.on_release(move |_, cx| {
                release_model.update(cx, |model, cx| model.settings_closed(cx));
            }),
        ];
        Self {
            this: cx.weak_entity(),
            model,
            draft,
            tab: Tab::General,
            refresh: None,
            site,
            api_key,
            openai_key,
            ai_model,
            email_prompt,
            exclude_value,
            exclude_kind: ExclusionKind::Host,
            notice_focus: cx.focus_handle(),
            root_focus: cx.focus_handle(),
            choice_focus,
            row_focus: shortcut_rows().iter().map(|_| cx.focus_handle()).collect(),
            recording: None,
            record_sub: None,
            confirm_restore: false,
            login_status,
            login: login_status != LoginItemStatus::Disabled,
            menu_open: false,
            message: None,
            theme,
            _subscriptions: subscriptions,
        }
    }

    /// One line for the snapshot tool: tab, focused field and save message.
    #[cfg(feature = "snapshot")]
    pub(crate) fn debug_state(&self, window: &Window, cx: &App) -> String {
        format!(
            "tab={:?} focus={:?} message={:?}",
            self.tab,
            self.focused_field(window, cx),
            self.message.as_ref().map(|m| m.0.as_str())
        )
    }

    /// The current tab's fields in tab order.
    fn fields(&self) -> Vec<Field> {
        fields_for(self.tab, &self.draft)
    }

    fn handle(&self, field: Field, cx: &App) -> FocusHandle {
        match field {
            Field::Site => self.site.focus_handle(cx),
            Field::ApiKey => self.api_key.focus_handle(cx),
            Field::AiKey => self.openai_key.focus_handle(cx),
            Field::AiModel => self.ai_model.focus_handle(cx),
            Field::EmailPrompt => self.email_prompt.focus_handle(cx),
            Field::ExcludeValue => self.exclude_value.focus_handle(cx),
            other => {
                self.choice_focus.iter().find(|(f, _)| *f == other).map(|(_, h)| h.clone()).unwrap()
            }
        }
    }

    fn focused_field(&self, window: &Window, cx: &App) -> Option<Field> {
        self.fields().into_iter().find(|f| self.handle(*f, cx).contains_focused(window, cx))
    }

    fn focused_row(&self, window: &Window, cx: &App) -> Option<usize> {
        self.row_focus.iter().position(|h| h.contains_focused(window, cx))
    }

    /// Whether a handle of the current tab holds focus: a field, or on
    /// Shortcuts a row.
    fn has_focus_target(&self, window: &Window, cx: &App) -> bool {
        match self.tab {
            Tab::Shortcuts => self.focused_row(window, cx).is_some(),
            _ => self.focused_field(window, cx).is_some(),
        }
    }

    /// Focuses the tab's first field or row, or the root when it has none.
    fn focus_first(&self, window: &mut Window, cx: &mut App) {
        match (self.tab, self.fields().first()) {
            (Tab::Shortcuts, _) => self.row_focus[0].focus(window, cx),
            (_, Some(f)) => self.handle(*f, cx).focus(window, cx),
            (_, None) => self.root_focus.focus(window, cx),
        }
    }

    fn move_focus(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        if self.tab == Tab::Shortcuts {
            let n = self.row_focus.len() as isize;
            let next = match self.focused_row(window, cx) {
                Some(i) => (i as isize + delta).rem_euclid(n) as usize,
                None => 0,
            };
            self.row_focus[next].focus(window, cx);
            cx.notify();
            return;
        }
        let fields = self.fields();
        if fields.is_empty() {
            return;
        }
        let current =
            self.focused_field(window, cx).and_then(|f| fields.iter().position(|x| *x == f));
        let next = match current {
            Some(i) => (i as isize + delta).rem_euclid(fields.len() as isize) as usize,
            None => 0,
        };
        self.handle(fields[next], cx).focus(window, cx);
        cx.notify();
    }

    /// Shows `tab` and focuses its first field (the root when it has none).
    fn set_tab(&mut self, tab: Tab, window: &mut Window, cx: &mut Context<Self>) {
        if self.menu_open && tab == self.tab {
            return; // the menu stays open, so it keeps the keyboard
        }
        if tab == Tab::Shortcuts || self.tab == Tab::Shortcuts {
            // The footer there shows shortcut results, not save results.
            self.message = None;
        }
        self.tab = tab;
        if tab == Tab::Debug {
            self.model.update(cx, |m, _| m.measure_accuracy());
        }
        self.refresh = (tab == Tab::Debug).then(|| {
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor().timer(std::time::Duration::from_secs(1)).await;
                    if this.update(cx, |_, cx| cx.notify()).is_err() {
                        break;
                    }
                }
            })
        });
        self.stop_recording();
        self.confirm_restore = false;
        self.menu_open = false;
        self.focus_first(window, cx);
        cx.notify();
    }

    fn show_shortcuts(&mut self, _: &ShowShortcuts, window: &mut Window, cx: &mut Context<Self>) {
        self.set_tab(Tab::Shortcuts, window, cx);
    }

    fn stop_recording(&mut self) {
        self.recording = None;
        self.record_sub = None;
    }

    /// Starts waiting for the new key of row `row`. Bindings run before key
    /// listeners in gpui 0.2.2 (`Window::dispatch_key_event` matches and
    /// dispatches actions first, and `.capture_key_down` listeners only run
    /// afterwards in `dispatch_key_down_up_event`), so a capture listener
    /// can't keep ⌘W from closing the window. An app-wide interceptor runs
    /// before any binding, and `stop_propagation` there cancels them all.
    fn start_recording(&mut self, row: usize, window: &mut Window, cx: &mut Context<Self>) {
        self.row_focus[row].focus(window, cx);
        self.recording = Some(row);
        self.confirm_restore = false;
        let this = cx.entity().downgrade();
        let handle = window.window_handle();
        self.record_sub = Some(cx.intercept_keystrokes(move |event, window, cx| {
            if window.window_handle() != handle {
                return;
            }
            cx.stop_propagation();
            this.update(cx, |this, cx| this.record_key(&event.keystroke, cx)).ok();
        }));
        cx.notify();
    }

    fn record_key(&mut self, keystroke: &Keystroke, cx: &mut Context<Self>) {
        let Some(row) = self.recording else { return };
        let key = keystroke.key.as_str();
        if matches!(
            key,
            "shift" | "control" | "alt" | "platform" | "function" | "cmd" | "ctrl" | "fn"
        ) {
            return;
        }
        let plain = !keystroke.modifiers.modified();
        if plain && key == "escape" {
            self.stop_recording();
            cx.notify();
            return;
        }
        let new =
            if plain && key == "backspace" { String::new() } else { keymap::unparse(keystroke) };
        self.stop_recording();
        self.change_shortcut(row, Some(&new), cx);
    }

    /// Sets (`Some`), unbinds (`Some("")`) or reverts (`None`) row `row`.
    fn change_shortcut(&mut self, row: usize, key: Option<&str>, cx: &mut Context<Self>) {
        let (_, id, _, slot) = shortcut_rows()[row];
        let result = self.model.update(cx, |m, cx| m.set_shortcut(id, slot, key, cx));
        self.message = Some(match result {
            Ok(msg) => (msg, false),
            Err(e) => (e, true),
        });
        self.confirm_restore = false;
        cx.notify();
    }

    fn record_shortcut(&mut self, _: &RecordShortcut, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(row) = self.focused_row(window, cx) {
            self.start_recording(row, window, cx);
        }
    }

    fn revert_shortcut(&mut self, _: &RevertShortcut, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(row) = self.focused_row(window, cx)
            && self.shortcut_state(row, cx).overridden
        {
            self.change_shortcut(row, None, cx);
        }
    }

    fn restore_defaults(&mut self, cx: &mut Context<Self>) {
        if !self.confirm_restore {
            self.confirm_restore = true;
        } else {
            self.confirm_restore = false;
            self.message =
                Some(match self.model.update(cx, |m, cx| m.restore_default_shortcuts(cx)) {
                    Ok(None) => ("Shortcuts restored to defaults".into(), false),
                    Ok(Some(warning)) => (warning, true),
                    Err(e) => (e, true),
                });
        }
        cx.notify();
    }

    /// Current key, default and whether the user changed it, for row `row`.
    fn shortcut_state(&self, row: usize, cx: &App) -> ShortcutState {
        let (_, id, _, slot) = shortcut_rows()[row];
        let km = cx.global::<Keymap>();
        if id == GLOBAL_PALETTE {
            return ShortcutState {
                key: km.hotkey.clone(),
                default: GLOBAL_DEFAULT,
                overridden: km.hotkey != GLOBAL_DEFAULT,
            };
        }
        let entry = keymap::find(id).expect("row ids come from the table");
        ShortcutState {
            key: keymap::effective(entry, &km.overrides)[slot].clone(),
            default: entry.defaults[slot],
            overridden: km.overrides.get(id, slot).is_some(),
        }
    }

    fn show_general(&mut self, _: &ShowGeneral, window: &mut Window, cx: &mut Context<Self>) {
        self.set_tab(Tab::General, window, cx);
    }

    fn show_time(&mut self, _: &ShowTime, window: &mut Window, cx: &mut Context<Self>) {
        self.set_tab(Tab::Time, window, cx);
    }

    fn show_ai(&mut self, _: &ShowAi, window: &mut Window, cx: &mut Context<Self>) {
        self.set_tab(Tab::Ai, window, cx);
    }

    fn show_context(&mut self, _: &ShowContext, window: &mut Window, cx: &mut Context<Self>) {
        self.set_tab(Tab::Context, window, cx);
    }

    fn show_email(&mut self, _: &ShowEmail, window: &mut Window, cx: &mut Context<Self>) {
        self.set_tab(Tab::Email, window, cx);
    }

    fn next_tab(&mut self, _: &NextTab, window: &mut Window, cx: &mut Context<Self>) {
        self.set_tab(self.tab.step(1), window, cx);
    }

    fn prev_tab(&mut self, _: &PrevTab, window: &mut Window, cx: &mut Context<Self>) {
        self.set_tab(self.tab.step(-1), window, cx);
    }

    fn next_field(&mut self, _: &NextField, window: &mut Window, cx: &mut Context<Self>) {
        self.move_focus(1, window, cx);
    }

    fn prev_field(&mut self, _: &PrevField, window: &mut Window, cx: &mut Context<Self>) {
        self.move_focus(-1, window, cx);
    }

    fn choice_next(&mut self, _: &ChoiceNext, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(f) = self.focused_field(window, cx) {
            self.cycle(f, 1, cx);
        }
    }

    fn choice_prev(&mut self, _: &ChoicePrev, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(f) = self.focused_field(window, cx) {
            self.cycle(f, -1, cx);
        }
    }

    /// The values of a choice field, or `None` for a text field.
    fn options(&self, field: Field, cx: &App) -> Option<Options> {
        let d = &self.draft;
        let on_off = |on| Options::two(on, "On", "Off");
        let minutes = |n: i64| format!("{n} minutes");
        let infer = |on| Options::two(on, "Infer with AI", "Leave empty");
        Some(match field {
            Field::Provider => Options::new(&ProviderKind::ALL, d.provider, |p| p.label()),
            Field::Increment => {
                Options::new(INCREMENTS, d.rounding.increment_ms / MINUTE, |n| match n {
                    0 => "Off".to_string(),
                    n => format!("{n} min"),
                })
            }
            Field::Mode => Options::new(&MODES, d.rounding.mode, settings::mode_label),
            Field::Align => Options::new(ALIGN_INCREMENTS, d.align_minutes, |n| match n {
                0 => "Off (actual start)".to_string(),
                n => format!("Nearest {n} min"),
            }),
            Field::AskDescription => {
                Options::two(d.ask_description, "When switching or stopping", "Never")
            }
            Field::AutoSubmit => Options::two(d.auto_submit, "Automatically", "After review"),
            Field::WeekStart => Options::two(d.week_starts_monday, "Monday", "Sunday"),
            Field::Clock => Options::two(d.twelve_hour, "12-hour (2:30 PM)", "24-hour (14:30)"),
            Field::OpenAtLogin => on_off(self.login),
            Field::Updates => on_off(d.auto_update),
            Field::Ai => Options::new(AiKind::ALL, d.ai, |k| k.label()),
            Field::AiFallback => Options::two(d.ai_fallback, "Use API key", "Stop"),
            Field::EmailAutoDraft => {
                let request = match crate::keymap::label("email.draft", cx).as_str() {
                    "" => "On request".to_string(),
                    k => format!("On {k}"),
                };
                Options::two(d.email_auto_draft, "As soon as an email opens", request)
            }
            Field::EmailDue => infer(d.email_infer_due),
            Field::EmailEstimate => infer(d.email_infer_estimate),
            Field::ContextEnabled => on_off(d.context_enabled),
            Field::TaskOrdering => Options::new(&ORDERINGS, d.task_ordering, |o| o.label()),
            Field::SmartMatching => on_off(d.smart_matching),
            Field::ContextBrowser => on_off(d.context_browser),
            Field::ContextTitles => on_off(d.context_titles),
            Field::ContextTimeline => on_off(d.context_timeline),
            Field::ContextRetention => {
                Options::new(RETENTION_DAYS, d.context_retention_days, |n| match n {
                    1 => "1 day".to_string(),
                    n => format!("{n} days"),
                })
            }
            Field::ReviewSuggestions => on_off(d.review_suggestions),
            Field::RemindEnabled => on_off(d.remind_enabled),
            Field::RemindAfter => Options::new(REMIND_MINUTES, d.remind_minutes, minutes),
            Field::RemindSwitch => on_off(d.remind_switch_enabled),
            Field::RemindSwitchAfter => {
                Options::new(REMIND_MINUTES, d.remind_switch_minutes, minutes)
            }
            Field::ContextPoll => {
                Options::new(POLL_SECS, d.context_poll_secs, |n| format!("{n} s"))
            }
            Field::ExcludeKind => {
                Options::new(&EXCLUDE_KINDS, self.exclude_kind, exclude_kind_label)
            }
            Field::Site
            | Field::ApiKey
            | Field::AiKey
            | Field::AiModel
            | Field::EmailPrompt
            | Field::ExcludeValue => return None,
        })
    }

    /// Sets a choice field to entry `ix` of its [`Self::options`].
    fn choose(&mut self, field: Field, ix: usize, cx: &mut Context<Self>) {
        let yes = ix == 0;
        let d = &mut self.draft;
        match field {
            Field::Provider => d.provider = ProviderKind::ALL[ix],
            Field::Increment => {
                d.rounding = RoundingPolicy { increment_ms: INCREMENTS[ix] * MINUTE, ..d.rounding };
            }
            Field::Mode => d.rounding.mode = MODES[ix],
            Field::Align => d.align_minutes = ALIGN_INCREMENTS[ix],
            Field::AskDescription => d.ask_description = yes,
            Field::AutoSubmit => d.auto_submit = yes,
            Field::WeekStart => d.week_starts_monday = yes,
            Field::Clock => d.twelve_hour = yes,
            Field::OpenAtLogin => self.login = yes,
            Field::Updates => d.auto_update = yes,
            Field::Ai => d.ai = AiKind::ALL[ix],
            Field::AiFallback => d.ai_fallback = yes,
            Field::EmailAutoDraft => d.email_auto_draft = yes,
            Field::EmailDue => d.email_infer_due = yes,
            Field::EmailEstimate => d.email_infer_estimate = yes,
            Field::ContextEnabled => d.context_enabled = yes,
            Field::TaskOrdering => d.task_ordering = ORDERINGS[ix],
            Field::SmartMatching => d.smart_matching = yes,
            Field::ContextBrowser => d.context_browser = yes,
            Field::ContextTitles => d.context_titles = yes,
            Field::ContextTimeline => d.context_timeline = yes,
            Field::ContextRetention => d.context_retention_days = RETENTION_DAYS[ix],
            Field::ReviewSuggestions => d.review_suggestions = yes,
            Field::RemindEnabled => d.remind_enabled = yes,
            Field::RemindAfter => d.remind_minutes = REMIND_MINUTES[ix],
            Field::RemindSwitch => d.remind_switch_enabled = yes,
            Field::RemindSwitchAfter => d.remind_switch_minutes = REMIND_MINUTES[ix],
            Field::ContextPoll => d.context_poll_secs = POLL_SECS[ix],
            Field::ExcludeKind => self.exclude_kind = EXCLUDE_KINDS[ix],
            Field::Site
            | Field::ApiKey
            | Field::AiKey
            | Field::AiModel
            | Field::EmailPrompt
            | Field::ExcludeValue => return,
        }
        self.message = None;
        cx.notify();
    }

    fn cycle(&mut self, field: Field, delta: isize, cx: &mut Context<Self>) {
        if let Some(o) = self.options(field, cx) {
            let n = o.labels.len() as isize;
            self.choose(field, (o.current as isize + delta).rem_euclid(n) as usize, cx);
        }
    }

    fn save(&mut self, _: &Save, _: &mut Window, cx: &mut Context<Self>) {
        let mut new = self.draft.clone();
        new.teamwork_site = self.site.read(cx).text().trim().to_string();
        new.ai_model = self.ai_model.read(cx).text().trim().to_string();
        new.email_ai_prompt = self.email_prompt.read(cx).text().trim().to_string();
        let exclude = self.exclude_value.read(cx).text().trim().to_string();
        if !exclude.is_empty() {
            let kind = self.exclude_kind;
            self.model.update(cx, |m, cx| m.exclude_context(kind, &exclude, cx));
            self.exclude_value.update(cx, |i, cx| i.set_text("", cx));
        }
        let openai_key = self.openai_key.read(cx).text().trim().to_string();
        if !openai_key.is_empty() {
            if let Err(e) = self.model.update(cx, |m, _| m.save_openai_key(&openai_key)) {
                self.message = Some((e, true));
                cx.notify();
                return;
            }
            self.openai_key.update(cx, |i, cx| {
                i.set_text("", cx);
                i.set_placeholder(openai_key_placeholder(), cx);
            });
        }
        let key = self.api_key.read(cx).text().trim().to_string();
        let key = (!key.is_empty()).then_some(key);
        let had_key = key.is_some();
        let result = self.model.update(cx, |m, cx| {
            m.ai_state.message = None;
            m.apply_settings(new.clone(), key, cx)
        });
        self.message = Some(match result {
            Ok(()) => {
                self.draft = new;
                if had_key {
                    let placeholder = key_placeholder(&self.draft.teamwork_site);
                    self.api_key.update(cx, |i, cx| {
                        i.set_text("", cx);
                        i.set_placeholder(placeholder, cx);
                    });
                }
                match self.apply_login_item() {
                    Ok(()) => ("Saved".into(), false),
                    Err(e) => (e, true),
                }
            }
            Err(e) => (e, true),
        });
        cx.notify();
    }

    /// Registers or unregisters the login item if the choice changed.
    fn apply_login_item(&mut self) -> Result<(), String> {
        let registered = self.login_status != LoginItemStatus::Disabled;
        if self.login != registered {
            let result = login_item::set_enabled(self.login);
            self.login_status = login_item::status();
            self.login = self.login_status != LoginItemStatus::Disabled;
            result?;
        }
        if self.login_status == LoginItemStatus::RequiresApproval {
            login_item::open_system_settings();
            return Err("Allow Quarter in System Settings › Login Items to open at login".into());
        }
        Ok(())
    }

    fn check_updates(&mut self, _: &CheckUpdates, _: &mut Window, cx: &mut Context<Self>) {
        self.model.update(cx, |m, cx| m.check_for_updates(cx));
    }

    /// ⌘L: sign in with ChatGPT; signs out when already signed in, cancels
    /// a sign-in that is waiting for the browser.
    fn chatgpt_sign_in(&mut self, _: &ChatGptSignIn, window: &mut Window, cx: &mut Context<Self>) {
        if cfg!(target_family = "wasm") {
            return; // not offered in a browser (see `AiKind::ALL`)
        }
        self.message = None;
        self.model.update(cx, |m, cx| {
            let declined = settings::chatgpt_credentials().is_some_and(|c| !c.plan_granted());
            if m.ai_state.signing_in.is_some() || m.ai_state.account.is_none() || declined {
                m.chatgpt_sign_in(declined, cx);
            } else {
                m.chatgpt_sign_out(cx);
            }
        });
        if self.draft.ai != AiKind::ChatGpt {
            self.draft.ai = AiKind::ChatGpt;
        }
        if self.tab != Tab::Ai {
            self.set_tab(Tab::Ai, window, cx);
        }
        cx.notify();
    }

    fn test_ai(&mut self, _: &TestAi, window: &mut Window, cx: &mut Context<Self>) {
        self.message = None;
        if self.tab != Tab::Ai {
            self.set_tab(Tab::Ai, window, cx);
        }
        let mut draft = self.draft.clone();
        draft.ai_model = self.ai_model.read(cx).text().trim().to_string();
        self.model.update(cx, |m, cx| m.test_ai(&draft, cx));
    }

    fn dismiss_notice(&mut self, _: &DismissNotice, window: &mut Window, cx: &mut Context<Self>) {
        self.model.update(cx, |m, cx| {
            m.ai_state.welcome = false;
            cx.notify();
        });
        self.handle(Field::Ai, cx).focus(window, cx);
    }

    fn manage_usage(&mut self, _: &ManageUsage, _: &mut Window, _: &mut Context<Self>) {
        let _ = crate::ai::open_url(quarter_ai::MANAGE_USAGE_URL);
    }

    fn close(&mut self, _: &Close, window: &mut Window, _: &mut Context<Self>) {
        window.remove_window();
    }

    fn row(&self, label: &'static str, control: AnyElement, help: Option<String>) -> AnyElement {
        let theme = &self.theme;
        div()
            .flex()
            .flex_col()
            .gap_1()
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_3()
                    .child(div().w(px(120.)).flex_none().text_color(theme.muted).child(label))
                    .child(div().flex_1().min_w_0().child(control)),
            )
            .when_some(help, |d, h| {
                d.child(div().pl(px(132.)).text_size(px(11.)).text_color(theme.faint).child(h))
            })
            .into_any_element()
    }

    /// A dropdown of the field's values. ←/→/space step through them without
    /// opening it.
    fn choice(&self, field: Field, cx: &App) -> AnyElement {
        let Some(Options { labels, current }) = self.options(field, cx) else {
            return div().into_any_element();
        };
        let handle = self.handle(field, cx);
        let this = self.this.clone();
        let open = self.this.clone();
        Button::new(SharedString::from(format!("{field:?}")))
            .key_context(CHOICE_CONTEXT)
            .track_focus(&handle)
            .h(px(28.))
            .label(labels[current].clone())
            .dropdown_caret(true)
            .dropdown_menu(move |menu, _, _| {
                labels.iter().enumerate().fold(menu.min_w(px(160.)), |menu, (ix, label)| {
                    let (this, handle) = (this.clone(), handle.clone());
                    menu.item(PopupMenuItem::new(label.clone()).checked(ix == current).on_click(
                        move |_, window, cx| {
                            this.update(cx, |this, cx| this.choose(field, ix, cx)).ok();
                            handle.focus(window, cx);
                        },
                    ))
                })
            })
            .on_open_change(move |is_open, _, cx| {
                let is_open = *is_open;
                open.update(cx, |this, _| this.menu_open = is_open).ok();
            })
            .into_any_element()
    }

    /// A row with a switch for an on/off field.
    fn toggle_row(
        &self,
        label: &'static str,
        field: Field,
        window: &Window,
        cx: &App,
        help: Option<String>,
    ) -> AnyElement {
        let on = self.options(field, cx).is_some_and(|o| o.current == 0);
        let handle = self.handle(field, cx);
        let focused = handle.contains_focused(window, cx);
        let this = self.this.clone();
        let control = div()
            .flex()
            .child(
                div()
                    .key_context(CHOICE_CONTEXT)
                    .track_focus(&handle)
                    .p(px(1.))
                    .rounded_full()
                    .border_1()
                    .border_color(if focused {
                        self.theme.accent
                    } else {
                        gpui::transparent_black()
                    })
                    .child(
                        Switch::new(SharedString::from(format!("{field:?}")))
                            .accessibility_label(label)
                            .checked(on)
                            .on_click(move |on, _, cx| {
                                let ix = usize::from(!*on);
                                this.update(cx, |this, cx| this.choose(field, ix, cx)).ok();
                            }),
                    ),
            )
            .into_any_element();
        self.row(label, control, help)
    }

    fn text_field(&self, input: &Entity<TextInput>, window: &Window, cx: &App) -> AnyElement {
        let theme = &self.theme;
        let focused = input.focus_handle(cx).is_focused(window);
        div()
            .h(px(28.))
            .px_2()
            .flex()
            .items_center()
            .rounded(px(6.))
            .border_1()
            .border_color(if focused { theme.accent } else { theme.border })
            .bg(theme.bg)
            .child(input.clone())
            .into_any_element()
    }

    fn multiline_field(&self, input: &Entity<TextInput>, window: &Window, cx: &App) -> AnyElement {
        let theme = &self.theme;
        let focused = input.focus_handle(cx).is_focused(window);
        div()
            .min_h(px(64.))
            .px_2()
            .py_1()
            .rounded(px(6.))
            .border_1()
            .border_color(if focused { theme.accent } else { theme.border })
            .bg(theme.bg)
            .child(input.clone())
            .into_any_element()
    }

    fn ai_rows(&self, window: &Window, cx: &App) -> Vec<AnyElement> {
        let d = &self.draft;
        let state = &self.model.read(cx).ai_state;
        let account = state.account.clone();
        let mut rows = Vec::new();
        let key = |id: &str, text: &str| crate::keymap::hint(id, text, cx);
        let dotted = |first: &str, rest: Vec<Option<String>>| {
            let mut parts = vec![first.to_string()];
            parts.extend(rest.into_iter().flatten());
            parts.join(" · ")
        };
        let help = match d.ai {
            AiKind::Off => {
                "Optional: chat edits in Review Time, tasks from emails, comment cleanup"
                    .to_string()
            }
            AiKind::ChatGpt => match (&state.signing_in, &account) {
                (Some(_), _) => match key("settings.chatgpt", "cancels") {
                    Some(k) => format!("Waiting for the browser…  {k}"),
                    None => "Waiting for the browser…".to_string(),
                },
                (None, Some(_)) => dotted(
                    "Using ChatGPT plan",
                    vec![key("settings.chatgpt", "sign out"), key("settings.test_ai", "test")],
                ),
                (None, None) => match crate::keymap::label("settings.chatgpt", cx).as_str() {
                    "" => "Continue with ChatGPT (Plus or Pro)".to_string(),
                    k => format!("Continue with ChatGPT: {k}  (Plus or Pro)"),
                },
            },
            AiKind::ApiKey => {
                dotted("Billed to your OpenAI API account", vec![key("settings.test_ai", "test")])
            }
            AiKind::Apple => match quarter_ai::apple::availability().problem() {
                Some(problem) => problem.to_string(),
                None => dotted(
                    "On this Mac: free and private, but a small model",
                    vec![key("settings.test_ai", "test")],
                ),
            },
        };
        rows.push(self.row("AI", self.choice(Field::Ai, cx), Some(help)));
        if d.ai == AiKind::ChatGpt {
            rows.push(self.row(
                "ChatGPT",
                self.chatgpt_button(account, state.signing_in.is_some(), cx),
                None,
            ));
            rows.push(self.row(
                "At plan limit",
                self.choice(Field::AiFallback, cx),
                Some("Plus shares one 5-hour limit across apps".into()),
            ));
        }
        let key_needed = d.ai == AiKind::ApiKey || (d.ai == AiKind::ChatGpt && d.ai_fallback);
        if key_needed {
            // In a browser any script on the page could use the key.
            let help = cfg!(target_family = "wasm")
                .then(|| "Use a restricted key: any script on this site could use it".into());
            rows.push(self.row(
                "OpenAI API key",
                self.text_field(&self.openai_key, window, cx),
                help,
            ));
        }
        if !matches!(d.ai, AiKind::Off | AiKind::Apple) {
            let help = match d.ai {
                AiKind::ApiKey => format!("Empty = {}", quarter_ai::openai::DEFAULT_MODEL),
                _ => "Empty = the first model your plan offers".into(),
            };
            rows.push(self.row("Model", self.text_field(&self.ai_model, window, cx), Some(help)));
        }
        rows
    }

    fn email_rows(&self, window: &Window, cx: &App) -> Vec<AnyElement> {
        let d = &self.draft;
        let mut rows = Vec::new();
        if d.ai == AiKind::Off {
            rows.push(
                div()
                    .text_color(self.theme.muted)
                    .child(match crate::keymap::label("settings.tab_ai", cx).as_str() {
                        "" => "Turn on AI in the AI tab to draft tasks from emails".to_string(),
                        k => format!("Turn on AI in the AI tab to draft tasks from emails  {k}"),
                    })
                    .into_any_element(),
            );
        } else {
            rows.push(self.row(
                "Email AI draft",
                self.choice(Field::EmailAutoDraft, cx),
                Some("New Task from Email: clean up the name and description with AI".into()),
            ));
            rows.push(self.row(
                "Email due date",
                self.choice(Field::EmailDue, cx),
                Some("Filled in by the AI draft when the email sets a deadline".into()),
            ));
            rows.push(self.row(
                "Email estimate",
                self.choice(Field::EmailEstimate, cx),
                Some("The AI draft guesses how long the task will take".into()),
            ));
            let custom = self.email_prompt.read(cx).text().trim() != DEFAULT_EMAIL_PROMPT;
            rows.push(self.row(
                "Email AI prompt",
                self.multiline_field(&self.email_prompt, window, cx),
                Some({
                    let mut help = "How the AI draft writes the name and description · due \
                             date, estimate and projects are added automatically"
                        .to_string();
                    if let Some(save) = crate::keymap::hint("settings.save", "saves", cx) {
                        help = format!("{help} · {save}");
                    }
                    help
                }),
            ));
            if custom {
                rows.push(self.row("", self.reset_prompt_button(), None));
            }
        }
        rows
    }

    fn reset_prompt_button(&self) -> AnyElement {
        let input = self.email_prompt.clone();
        self.button("reset-email-prompt", "Reset to default", move |cx| {
            input.update(cx, |i, cx| i.set_text(DEFAULT_EMAIL_PROMPT, cx));
        })
    }

    fn chatgpt_button(&self, account: Option<String>, waiting: bool, cx: &App) -> AnyElement {
        let key = match crate::keymap::label("settings.chatgpt", cx).as_str() {
            "" => String::new(),
            k => format!("  {k}"),
        };
        let label = match (waiting, &account) {
            (true, _) => format!("Cancel sign-in{key}"),
            (false, Some(email)) => format!("Signed in as {email} · Sign out{key}"),
            (false, None) => format!("Continue with ChatGPT{key}"),
        };
        Button::new("chatgpt")
            .h(px(28.))
            .when(account.is_none() && !waiting, |b| b.primary())
            .label(label)
            .on_click(|_, window, cx| window.dispatch_action(Box::new(ChatGptSignIn), cx))
            .into_any_element()
    }

    /// One-time notice after the first ChatGPT sign-in.
    fn plan_notice(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = &self.theme;
        div()
            .absolute()
            .inset_0()
            .flex()
            .items_center()
            .justify_center()
            .bg(gpui::black().opacity(0.35))
            .child(
                div()
                    .key_context(NOTICE_CONTEXT)
                    .track_focus(&self.notice_focus)
                    .on_action(cx.listener(Self::dismiss_notice))
                    .on_action(cx.listener(Self::manage_usage))
                    .w(px(360.))
                    .p_5()
                    .flex()
                    .flex_col()
                    .gap_3()
                    .rounded(px(10.))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.surface)
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_size(px(15.))
                            .child("You're using your ChatGPT plan"),
                    )
                    .child(div().text_color(theme.muted).child(
                        "Eligible usage in this app uses your ChatGPT plan. \
                         Manage usage in your ChatGPT settings.",
                    ))
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap_2()
                            .child(
                                Button::new("manage-usage")
                                    .h(px(28.))
                                    .label(
                                        match crate::keymap::label("settings.manage_usage", cx)
                                            .as_str()
                                        {
                                            "" => "Manage usage".to_string(),
                                            k => format!("Manage usage  {k}"),
                                        },
                                    )
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        this.manage_usage(&ManageUsage, w, cx)
                                    })),
                            )
                            .child(
                                Button::new("got-it")
                                    .primary()
                                    .h(px(28.))
                                    .label("Got it  ↵")
                                    .on_click(cx.listener(|this, _, w, cx| {
                                        this.dismiss_notice(&DismissNotice, w, cx)
                                    })),
                            ),
                    ),
            )
            .into_any_element()
    }

    fn button(
        &self,
        id: impl Into<gpui::ElementId>,
        label: impl Into<SharedString>,
        on_click: impl Fn(&mut App) + 'static,
    ) -> AnyElement {
        // In a flex box, so it keeps its own width in a full-width row.
        div()
            .flex()
            .flex_none()
            .child(
                Button::new(id)
                    .with_size(Size::Small)
                    .label(label)
                    .on_click(move |_, _, cx| on_click(cx)),
            )
            .into_any_element()
    }

    fn section(&self, title: &str) -> AnyElement {
        div()
            .pt_2()
            .text_size(px(12.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(self.theme.muted)
            .child(title.to_string())
            .into_any_element()
    }

    fn context_rows(&self, window: &Window, cx: &App) -> Vec<AnyElement> {
        let theme = self.theme;
        let d = &self.draft;
        let model = self.model.read(cx);
        let mut rows = Vec::new();
        if !quarter_platform::context::supported() {
            rows.push(
                div()
                    .text_color(theme.muted)
                    .child("Context awareness is not available on this platform yet")
                    .into_any_element(),
            );
            return rows;
        }
        rows.push(self.toggle_row("Context awareness", Field::ContextEnabled, window, cx,
            Some(
                "Learns which projects your apps, sites and workspaces belong to. Stays on this \
                 Mac; no screenshots, keystrokes or page contents"
                    .into(),
            ),
        ));
        if !d.context_enabled {
            return rows;
        }
        rows.push(self.row(
            "Task order",
            self.choice(Field::TaskOrdering, cx),
            Some(match d.task_ordering {
                Ordering::MostRecent => "The picker lists recently tracked tasks first".into(),
                Ordering::Smart => {
                    "Tasks your current app, site or workspace points to come first (◆)".into()
                }
            }),
        ));
        rows.push(self.toggle_row("Smart matching", Field::SmartMatching, window, cx,
            Some(
                "Keeps your last project for up to 3 minutes when Quarter can't tell what you're \
                 on. Stays on this Mac."
                    .into(),
            ),
        ));
        let denied = model.context.browser_denied.clone();
        rows.push(self.toggle_row("Browser tabs", Field::ContextBrowser, window, cx,
            Some(match denied {
                Some(app) if d.context_browser => format!(
                    "{app} refused access: allow Quarter in System Settings › Privacy & Security › Automation"
                ),
                _ => "Site of the active tab in Safari and Chromium browsers (asks once per browser)"
                    .into(),
            }),
        ));
        let trusted = quarter_platform::context::accessibility_trusted();
        rows.push(self.toggle_row(
            "Window titles",
            Field::ContextTitles,
            window,
            cx,
            Some(if d.context_titles && !trusted {
                let page =
                    quarter_platform::context::access_page(quarter_platform::context::os_version());
                format!(
                    "Needs access: turn on Quarter in System Settings › Privacy & Security › {page}"
                )
            } else {
                "Finds editor workspaces and terminal folders".into()
            }),
        ));
        if d.context_titles && !trusted {
            rows.push(self.row(
                "",
                self.button("grant-ax", "Open System Settings…", |_| {
                    quarter_platform::context::request_accessibility()
                }),
                None,
            ));
        }
        rows.push(self.toggle_row(
            "Activity timeline",
            Field::ContextTimeline,
            window,
            cx,
            Some("Learns projects from tracked activity and helps Review Time".into()),
        ));
        if d.context_timeline {
            rows.push(self.row(
                "Keep history for",
                self.choice(Field::ContextRetention, cx),
                Some(
                    "Tracked learning uses this history; explicit choices remain until forgotten"
                        .into(),
                ),
            ));
            rows.push(self.toggle_row(
                "Suggest entries in Review Time",
                Field::ReviewSuggestions,
                window,
                cx,
                Some("For time that looks untracked or filed under the wrong project".into()),
            ));
        }
        let denied = model.reminder.permission == Permission::Denied;
        let reminding = d.remind_enabled || d.remind_switch_enabled;
        rows.push(
            self.toggle_row(
                "Remind me to track",
                Field::RemindEnabled,
                window,
                cx,
                Some(
                    if !notify::supported() {
                        "Available in the installed app, not in development builds"
                    } else if denied && d.remind_enabled {
                        "Notifications are off for Quarter in System Settings"
                    } else {
                        "Suggests a task when you work without a timer"
                    }
                    .into(),
                ),
            ),
        );
        if d.remind_enabled {
            rows.push(self.row("Remind after", self.choice(Field::RemindAfter, cx), None));
        }
        rows.push(
            self.toggle_row(
                "Remind me to switch",
                Field::RemindSwitch,
                window,
                cx,
                Some(
                    if !notify::supported() {
                        "Available in the installed app, not in development builds"
                    } else if denied && d.remind_switch_enabled {
                        "Notifications are off for Quarter in System Settings"
                    } else {
                        "When you work on another project than the one being tracked"
                    }
                    .into(),
                ),
            ),
        );
        if d.remind_switch_enabled {
            rows.push(self.row(
                "Switch reminder after",
                self.choice(Field::RemindSwitchAfter, cx),
                None,
            ));
        }
        if denied && reminding {
            rows.push(self.row(
                "",
                self.button("notify-settings", "Open System Settings…", |_| {
                    notify::open_system_settings()
                }),
                None,
            ));
        }
        rows.push(self.row(
            "Check every",
            self.choice(Field::ContextPoll, cx),
            Some("App switches are noticed at once; this catches tab changes".into()),
        ));

        // ---- Applies at once ----
        let m = self.model.clone();
        let paused = model.settings.context_paused;
        let saved_on = model.settings.context_enabled;
        let status = if !saved_on {
            "Not running yet: save to turn on".to_string()
        } else if paused {
            "Paused".to_string()
        } else {
            "Collecting".to_string()
        };
        let count = model.activity_count();
        rows.push(
            self.row(
                "Status",
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().min_w_0().ellipsize().child(status))
                    .when(saved_on, |d| {
                        let m = m.clone();
                        d.child(self.button(
                            "pause",
                            if paused { "Resume" } else { "Pause" },
                            move |cx| m.update(cx, |m, cx| m.set_context_paused(!paused, cx)),
                        ))
                    })
                    .into_any_element(),
                None,
            ),
        );
        rows.push(
            self.row(
                "History",
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().flex_1().min_w_0().child(match count {
                        0 => "No activity recorded".to_string(),
                        1 => "1 stretch of activity".to_string(),
                        n => format!("{n} stretches of activity"),
                    }))
                    .when(count > 0, |d| {
                        let m = m.clone();
                        d.child(self.button("clear-history", "Clear", move |cx| {
                            m.update(cx, |m, cx| m.clear_activity(cx))
                        }))
                    })
                    .into_any_element(),
                None,
            ),
        );

        let assocs = model.associations();
        rows.push(self.section(&format!("Learned ({})", assocs.len())));
        if assocs.is_empty() {
            rows.push(
                div()
                    .text_size(px(12.))
                    .text_color(theme.faint)
                    .child(
                        "Track time while working or start tasks from the picker to teach Quarter \
                         which project a context belongs to. ⌘P in the picker pins the current \
                         context to a task.",
                    )
                    .into_any_element(),
            );
        }
        for row in crate::context::shown_rows(&assocs) {
            let a = &row.association;
            let target =
                model.target_label(a.target).unwrap_or_else(|| "(no longer available)".into());
            let level = match a.target {
                Target::Project(_) => "project",
                Target::Task(_) => "task",
            };
            let detail = if a.pinned {
                "pinned".to_string()
            } else {
                let mut parts = Vec::new();
                // Learned from time alone: no choices to count.
                if a.positive > 0 || a.tracked_support <= 0.0 {
                    parts.push(format!("{}×", a.positive));
                }
                if a.wrong_block {
                    parts.push("marked “Not this”".into());
                }
                if a.negative > 0 {
                    parts.push(format!("{} rejected", a.negative));
                }
                if a.tracked_support > 0.0 {
                    parts.push("learned from tracked time".into());
                }
                parts.join(" · ")
            };
            // By identity, so a click can't land on another row's button.
            let id = |action: &str| {
                let (kind, target) = (a.key.kind.as_str(), a.target.kind_str());
                SharedString::from(format!(
                    "{action}-{kind}-{}-{target}-{}",
                    a.key.value,
                    a.target.id()
                ))
            };
            let pin_row = row.clone();
            let forget_row = row.clone();
            let pinned = a.pinned;
            let (m1, m2) = (m.clone(), m.clone());
            rows.push(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_size(px(12.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(div().ellipsize().child(format!("{} → {target}", a.key.value)))
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(theme.faint)
                                    .ellipsize()
                                    .child(format!("{} · {level} · {detail}", a.key.kind.label())),
                            ),
                    )
                    .child(self.button(
                        id("pin"),
                        if pinned { "Unpin" } else { "Pin" },
                        move |cx| {
                            m1.update(cx, |m, cx| m.set_association_pinned(&pin_row, !pinned, cx))
                        },
                    ))
                    .child(self.button(id("forget"), "Forget", move |cx| {
                        m2.update(cx, |m, cx| m.forget_association(&forget_row, cx))
                    }))
                    .into_any_element(),
            );
        }
        if !assocs.is_empty() {
            let m = m.clone();
            rows.push(self.row(
                "",
                self.button("forget-all", "Forget Everything Learned", move |cx| {
                    m.update(cx, |m, cx| m.forget_all_associations(cx))
                }),
                None,
            ));
        }

        let ex = &model.context.exclusions;
        rows.push(self.section("Never observe"));
        let excluded: Vec<(ExclusionKind, String)> = ex
            .hosts
            .iter()
            .map(|v| (ExclusionKind::Host, v.clone()))
            .chain(ex.apps.iter().map(|v| (ExclusionKind::App, v.clone())))
            .chain(ex.workspaces.iter().map(|v| (ExclusionKind::Workspace, v.clone())))
            .collect();
        for (i, (kind, value)) in excluded.into_iter().enumerate() {
            let m = m.clone();
            let v = value.clone();
            rows.push(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .text_size(px(12.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .ellipsize()
                            .child(format!("{value}  ·  {}", exclude_kind_label(kind))),
                    )
                    .child(self.button(("unexclude", i as u64), "Remove", move |cx| {
                        m.update(cx, |m, cx| m.remove_exclusion(kind, &v, cx))
                    }))
                    .into_any_element(),
            );
        }
        rows.push(self.row("Exclude", self.choice(Field::ExcludeKind, cx), None));
        rows.push(self.row(
            "",
            self.text_field(&self.exclude_value, window, cx),
            Some(
                "Added on Save; also forgets what was recorded for it. In the picker, > Exclude \
                 excludes what you are looking at, and > Undo Exclude reverses it. Private browser windows are always skipped"
                    .into(),
            ),
        ));
        rows
    }

    fn tab_bar(&self, cx: &mut Context<Self>) -> AnyElement {
        let tabs = Tab::visible(crate::debug::enabled());
        let keys = [
            "settings.tab_general",
            "settings.tab_time",
            "settings.tab_ai",
            "settings.tab_email",
            "settings.tab_context",
            "settings.tab_shortcuts",
        ];
        div()
            .flex_none()
            .child(
                TabBar::new("tabs")
                    .underline()
                    .px_4()
                    .selected_index(self.tab.index())
                    .children(tabs.iter().enumerate().map(|(i, tab)| {
                        KitTab::new().label(tab.label()).when_some(keys.get(i), |t, id| {
                            t.suffix(
                                div()
                                    .pl_1()
                                    .text_size(px(11.))
                                    .text_color(self.theme.faint)
                                    .child(crate::keymap::label(id, cx)),
                            )
                        })
                    }))
                    .on_click(cx.listener(move |this, ix: &usize, window, cx| {
                        this.set_tab(tabs[*ix], window, cx)
                    })),
            )
            .into_any_element()
    }

    fn general_rows(&self, window: &Window, cx: &App) -> Vec<AnyElement> {
        let d = &self.draft;
        let teamwork = d.provider == ProviderKind::Teamwork;
        let provider_help = match d.provider {
            ProviderKind::Mock => Some("Generated data for trying things out".into()),
            ProviderKind::Local => {
                Some("Track time against projects and tasks saved on this device".into())
            }
            ProviderKind::Teamwork => None,
        };

        let mut rows = vec![self.row("Provider", self.choice(Field::Provider, cx), provider_help)];
        if teamwork {
            rows.push(self.row("Teamwork site", self.text_field(&self.site, window, cx), None));
            rows.push(self.row(
                "API key",
                self.text_field(&self.api_key, window, cx),
                Some("In Teamwork: your avatar › Edit my details › API & Mobile".into()),
            ));
        }
        let approval = (self.login && self.login_status == LoginItemStatus::RequiresApproval)
            .then(|| "Needs approval in System Settings › Login Items".into());
        rows.push(self.toggle_row("Open at login", Field::OpenAtLogin, window, cx, approval));
        rows.push(self.toggle_row(
            "Auto-update",
            Field::Updates,
            window,
            cx,
            Some(self.model.read(cx).updater.state.describe(cx)),
        ));
        rows
    }

    fn time_rows(&self, cx: &App) -> Vec<AnyElement> {
        let d = &self.draft;
        let mut rows = Vec::new();
        rows.push(self.row(
            "Round to",
            self.choice(Field::Increment, cx),
            Some("Actual time is always kept; rounding sets the billable time".into()),
        ));
        rows.push(self.row("Rounding", self.choice(Field::Mode, cx), None));
        if d.provider != ProviderKind::Local {
            rows.push(self.row(
                "Align start to",
                self.choice(Field::Align, cx),
                Some("Submitted entries start on the grid, e.g. 9:00, 9:15, 9:30".into()),
            ));
        }
        rows.push(self.row("Ask what you did", self.choice(Field::AskDescription, cx), None));
        if d.provider != ProviderKind::Local {
            rows.push(self.row(
            "Submit time",
            self.choice(Field::AutoSubmit, cx),
            Some(if d.auto_submit {
                "Entries go out when stopped; edits and deletions of sent ones go out at once"
                    .into()
            } else {
                let keys = crate::keymap::labels(&["review.submit", "review.submit_all"], cx);
                if keys.is_empty() {
                    "Entries, edits and deletions wait in Review until you submit them".into()
                } else {
                    format!(
                        "Entries, edits and deletions wait in Review until you submit them ({keys})"
                    )
                }
            }),
        ));
        }
        rows.push(self.row(
            "Week starts on",
            self.choice(Field::WeekStart, cx),
            Some({
                let prev = crate::keymap::hint("review.prev_week", "previous", cx);
                let next = crate::keymap::hint("review.next_week", "next", cx);
                let keys: Vec<String> = [prev, next].into_iter().flatten().collect();
                if keys.is_empty() {
                    "Review Time pages by week".to_string()
                } else {
                    format!("Review Time pages by week: {}", keys.join(", "))
                }
            }),
        ));
        rows.push(self.row("Show times as", self.choice(Field::Clock, cx), None));
        rows
    }

    fn shortcut_tab(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.theme;
        let mut col = div().flex().flex_col().gap_1().child(
            div()
                .pb_2()
                .text_size(px(12.))
                .text_color(theme.muted)
                .child("Changes apply immediately"),
        );
        let mut last = None;
        for (i, (group, _, name, _)) in shortcut_rows().into_iter().enumerate() {
            if last != Some(group) {
                last = Some(group);
                col = col.child(
                    div()
                        .pt_3()
                        .pb_1()
                        .px_2()
                        .text_size(px(11.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(theme.faint)
                        .child(group.label()),
                );
            }
            col = col.child(self.shortcut_row(i, name, window, cx));
        }
        col.child(
            div().pt_4().flex().child(
                Button::new("restore-defaults")
                    .h(px(28.))
                    .when(self.confirm_restore, |b| b.danger().outline())
                    .label(if self.confirm_restore {
                        "Confirm restore"
                    } else {
                        "Restore defaults"
                    })
                    .on_click(cx.listener(|this, _, _, cx| this.restore_defaults(cx))),
            ),
        )
        .into_any_element()
    }

    fn shortcut_row(
        &self,
        i: usize,
        name: &'static str,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = self.theme;
        let state = self.shortcut_state(i, cx);
        let focused = self.row_focus[i].is_focused(window);
        let recording = self.recording == Some(i);
        let cell = if recording {
            div().text_color(theme.accent).child("Press keys…")
        } else if state.key.is_empty() {
            div().text_color(theme.faint).child("None")
        } else {
            div()
                .text_color(if state.overridden { theme.accent } else { theme.text })
                .child(keymap::glyphs(&state.key))
        };
        let tip: SharedString = format!("Revert to {}", keymap::glyphs(state.default)).into();
        div()
            .id(("shortcut", i))
            .key_context(ROW_CONTEXT)
            .track_focus(&self.row_focus[i])
            .h(px(30.))
            .px_2()
            .flex()
            .items_center()
            .gap_3()
            .rounded(px(6.))
            .border_1()
            .border_color(if focused { theme.accent } else { gpui::transparent_black() })
            .child(div().w(px(220.)).flex_none().text_color(theme.muted).child(name))
            .child(
                div()
                    .id(("shortcut-key", i))
                    .min_w(px(120.))
                    .h(px(24.))
                    .px_2()
                    .flex()
                    .items_center()
                    .rounded(px(6.))
                    .border_1()
                    .border_color(if recording { theme.accent } else { theme.border })
                    .bg(theme.bg)
                    .font_weight(FontWeight::MEDIUM)
                    .cursor_pointer()
                    .child(cell)
                    .on_click(
                        cx.listener(move |this, _, window, cx| this.start_recording(i, window, cx)),
                    ),
            )
            .when(state.overridden, |d| {
                d.child(
                    div()
                        .id(("shortcut-revert", i))
                        .px_2()
                        .rounded(px(6.))
                        .text_color(theme.muted)
                        .cursor_pointer()
                        .child("↺")
                        .tooltip(move |_, cx| cx.new(|_| Tip { text: tip.clone(), theme }).into())
                        .on_click(
                            cx.listener(move |this, _, _, cx| this.change_shortcut(i, None, cx)),
                        ),
                )
            })
            .into_any_element()
    }

    fn status_line(&self, model: &AppModel, cx: &App) -> (String, bool) {
        if let Some(m) = &self.message
            && (m.1 || self.tab == Tab::Shortcuts)
        {
            return m.clone();
        }
        if let Some(m) = &model.ai_state.message {
            return (crate::keymap::resolve(&m.0, cx), m.1);
        }
        if let Some(e) = &cx.global::<crate::keymap::Keymap>().hotkey_error {
            return (e.clone(), true);
        }
        let who = model.signed_in_as.as_deref().map(|n| format!(" as {n}")).unwrap_or_default();
        if model.settings.provider == ProviderKind::Local {
            return ("Local tracking".into(), false);
        }
        match &model.sync_state {
            SyncState::Idle => {
                (self.message.clone().map_or("Not synced yet".into(), |m| m.0), false)
            }
            SyncState::Syncing => ("Syncing…".into(), false),
            SyncState::Synced => (format!("Connected to {}{who}", model.provider_label()), false),
            SyncState::Offline(m) => (crate::keymap::resolve(m, cx), false),
            SyncState::NeedsSetup(m) | SyncState::Error(m) => (crate::keymap::resolve(m, cx), true),
        }
    }
}

fn key_placeholder(site: &str) -> String {
    if !site.trim().is_empty() && settings::has_teamwork_key(site) {
        "Stored in Keychain. Leave blank to keep".into()
    } else {
        "Paste your API key".into()
    }
}

fn openai_key_placeholder() -> String {
    if settings::openai_key().is_some() && cfg!(target_family = "wasm") {
        "Saved in this browser, encrypted. Leave blank to keep".into()
    } else if settings::openai_key().is_some() {
        "Stored in Keychain. Leave blank to keep".into()
    } else {
        "sk-…  (platform.openai.com › API keys)".into()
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

impl Focusable for SettingsView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.choice_focus[0].1.clone()
    }
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.theme;
        // The first-sign-in notice is about the AI settings; show them behind it.
        if self.model.read(cx).ai_state.welcome {
            self.tab = Tab::Ai;
        }
        let rows = match self.tab {
            Tab::General => self.general_rows(window, cx),
            Tab::Time => self.time_rows(cx),
            Tab::Ai => self.ai_rows(window, cx),
            Tab::Email => self.email_rows(window, cx),
            Tab::Context => self.context_rows(window, cx),
            Tab::Shortcuts => vec![self.shortcut_tab(window, cx)],
            Tab::Debug => crate::debug_view::rows(&self.model, &theme, cx),
        };
        if let Some(row) = self.recording
            && !self.row_focus[row].is_focused(window)
        {
            // Focus moved away (a click elsewhere): keys are no longer ours.
            self.stop_recording();
        }

        let (status, is_error) = self.status_line(self.model.read(cx), cx);
        let welcome = self.model.read(cx).ai_state.welcome;
        if welcome && !self.notice_focus.is_focused(window) {
            self.notice_focus.focus(window, cx);
        } else if !welcome
            && !self.root_focus.is_focused(window)
            && !self.has_focus_target(window, cx)
            && !self.menu_open
        {
            // The focused field was hidden (a choice changed, ⌘L switched AI
            // mode): an unrendered handle would leave every key dead. On
            // Shortcuts a focused row counts as visible.
            self.focus_first(window, cx);
        }

        div()
            .key_context(CONTEXT)
            .track_focus(&self.root_focus)
            .on_action(cx.listener(Self::save))
            .on_action(cx.listener(Self::close))
            .on_action(cx.listener(Self::next_field))
            .on_action(cx.listener(Self::prev_field))
            .on_action(cx.listener(Self::choice_next))
            .on_action(cx.listener(Self::choice_prev))
            .on_action(cx.listener(Self::show_general))
            .on_action(cx.listener(Self::show_time))
            .on_action(cx.listener(Self::show_ai))
            .on_action(cx.listener(Self::show_email))
            .on_action(cx.listener(Self::show_context))
            .on_action(cx.listener(Self::show_shortcuts))
            .on_action(cx.listener(Self::record_shortcut))
            .on_action(cx.listener(Self::revert_shortcut))
            .on_action(cx.listener(Self::next_tab))
            .on_action(cx.listener(Self::prev_tab))
            .on_action(cx.listener(Self::check_updates))
            .on_action(cx.listener(Self::chatgpt_sign_in))
            .on_action(cx.listener(Self::test_ai))
            .relative()
            .size_full()
            .flex()
            .flex_col()
            .bg(theme.bg)
            .text_color(theme.text)
            .text_size(px(13.))
            .font(crate::theme::ui_font())
            .child(
                div()
                    .h(px(40.))
                    .flex_none()
                    .pl(px(84.))
                    .flex()
                    .items_center()
                    .border_b_1()
                    .border_color(theme.border)
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Settings"),
            )
            .child(self.tab_bar(cx))
            .child(
                div()
                    .id("rows")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_5()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .children(rows),
            )
            .child(
                div()
                    .h(px(44.))
                    .flex_none()
                    .px_4()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_3()
                    .border_t_1()
                    .border_color(theme.border)
                    .bg(theme.surface)
                    .child(
                        div()
                            .min_w_0()
                            .ellipsize()
                            .text_size(px(12.))
                            .text_color(if is_error { theme.danger } else { theme.muted })
                            .child(status),
                    )
                    .child(
                        Button::new("save")
                            .primary()
                            .h(px(28.))
                            .label(if self.draft.provider == ProviderKind::Local {
                                "Save  ↵"
                            } else {
                                "Save & Sync  ↵"
                            })
                            .on_click(
                                cx.listener(|this, _, window, cx| this.save(&Save, window, cx)),
                            ),
                    ),
            )
            .when(welcome, |d| d.child(self.plan_notice(cx)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn general_teamwork_has_site_and_key() {
        let d = Settings { provider: ProviderKind::Teamwork, ..Settings::default() };
        assert_eq!(
            fields_for(Tab::General, &d),
            vec![Field::Provider, Field::Site, Field::ApiKey, Field::OpenAtLogin, Field::Updates]
        );
    }

    #[test]
    fn general_mock_hides_teamwork_fields() {
        let d = Settings { provider: ProviderKind::Mock, ..Settings::default() };
        assert_eq!(
            fields_for(Tab::General, &d),
            vec![Field::Provider, Field::OpenAtLogin, Field::Updates]
        );
    }

    #[test]
    fn debug_tab_is_last_and_only_when_enabled() {
        assert!(!Tab::visible(false).contains(&Tab::Debug));
        assert_eq!(Tab::visible(false).len(), 6);
        assert_eq!(Tab::visible(true).last(), Some(&Tab::Debug));
    }

    #[test]
    fn time_tab_order() {
        assert_eq!(
            fields_for(
                Tab::Time,
                &Settings { provider: ProviderKind::Teamwork, ..Settings::default() }
            ),
            vec![
                Field::Increment,
                Field::Mode,
                Field::Align,
                Field::AskDescription,
                Field::AutoSubmit,
                Field::WeekStart,
                Field::Clock
            ]
        );
    }

    #[test]
    fn local_time_settings_omit_submission_fields() {
        assert_eq!(
            fields_for(Tab::Time, &Settings::default()),
            vec![
                Field::Increment,
                Field::Mode,
                Field::AskDescription,
                Field::WeekStart,
                Field::Clock
            ]
        );
    }

    #[test]
    fn ai_tab_follows_ai_kind() {
        let mut d = Settings { ai: AiKind::Off, ..Settings::default() };
        assert_eq!(fields_for(Tab::Ai, &d), vec![Field::Ai]);
        d.ai = AiKind::Apple;
        assert_eq!(fields_for(Tab::Ai, &d), vec![Field::Ai]);
        d.ai = AiKind::ApiKey;
        assert_eq!(fields_for(Tab::Ai, &d), vec![Field::Ai, Field::AiKey, Field::AiModel]);
        d.ai = AiKind::ChatGpt;
        d.ai_fallback = false;
        assert_eq!(fields_for(Tab::Ai, &d), vec![Field::Ai, Field::AiFallback, Field::AiModel]);
        d.ai_fallback = true;
        assert_eq!(
            fields_for(Tab::Ai, &d),
            vec![Field::Ai, Field::AiFallback, Field::AiKey, Field::AiModel]
        );
    }

    #[test]
    fn email_tab_empty_when_ai_off() {
        let mut d = Settings { ai: AiKind::Off, ..Settings::default() };
        assert!(fields_for(Tab::Email, &d).is_empty());
        d.ai = AiKind::ApiKey;
        assert_eq!(
            fields_for(Tab::Email, &d),
            vec![Field::EmailAutoDraft, Field::EmailDue, Field::EmailEstimate, Field::EmailPrompt]
        );
    }

    #[test]
    fn context_tab_shows_details_only_when_on() {
        if !quarter_platform::context::supported() {
            return;
        }
        let mut d = Settings::default();
        assert_eq!(fields_for(Tab::Context, &d), vec![Field::ContextEnabled]);
        d.context_enabled = true;
        assert_eq!(
            fields_for(Tab::Context, &d),
            vec![
                Field::ContextEnabled,
                Field::TaskOrdering,
                Field::SmartMatching,
                Field::ContextBrowser,
                Field::ContextTitles,
                Field::ContextTimeline,
                Field::ContextRetention,
                Field::ReviewSuggestions,
                Field::RemindEnabled,
                Field::RemindSwitch,
                Field::ContextPoll,
                Field::ExcludeKind,
                Field::ExcludeValue
            ]
        );
        d.context_timeline = false;
        assert!(!fields_for(Tab::Context, &d).contains(&Field::ContextRetention));
        assert!(!fields_for(Tab::Context, &d).contains(&Field::ReviewSuggestions));
        d.remind_enabled = true;
        let fields = fields_for(Tab::Context, &d);
        let at = fields.iter().position(|f| *f == Field::ContextTimeline).unwrap();
        assert_eq!(
            fields[at + 1..at + 4],
            [Field::RemindEnabled, Field::RemindAfter, Field::RemindSwitch]
        );
        d.remind_enabled = false;
        d.remind_switch_enabled = true;
        let fields = fields_for(Tab::Context, &d);
        assert_eq!(
            fields[at + 1..at + 4],
            [Field::RemindEnabled, Field::RemindSwitch, Field::RemindSwitchAfter]
        );
    }

    #[test]
    fn tab_step_wraps() {
        assert_eq!(Tab::Shortcuts.step(1), Tab::General);
        assert_eq!(Tab::General.step(-1), Tab::Shortcuts);
        assert_eq!(Tab::General.step(1), Tab::Time);
    }

    #[test]
    fn shortcut_rows_start_with_global() {
        assert_eq!(shortcut_rows()[0], (Group::Global, GLOBAL_PALETTE, "Open palette", 0));
    }

    #[test]
    fn shortcut_rows_skip_fixed_only() {
        let rows = shortcut_rows();
        assert!(rows.iter().all(|r| r.1 != "palette.page_down" && r.1 != "review.discard"));
    }

    #[test]
    fn shortcut_rows_grouped() {
        let mut groups: Vec<Group> = shortcut_rows().iter().map(|r| r.0).collect();
        groups.dedup();
        assert_eq!(
            groups,
            [
                Group::Global,
                Group::Palette,
                Group::Review,
                Group::Task,
                Group::Email,
                Group::Settings
            ]
        );
    }

    #[test]
    fn shortcuts_tab_has_no_fields() {
        assert!(fields_for(Tab::Shortcuts, &Settings::default()).is_empty());
    }
}
