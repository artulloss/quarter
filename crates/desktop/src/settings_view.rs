//! Settings window, in tabs: General (provider and credentials, open at
//! login, updates), Time (rounding, start alignment, description prompt,
//! auto-submit, week start), AI, Email (the AI draft for tasks from
//! emails), Context (context awareness, Smart ordering, privacy controls,
//! learned associations and exclusions) and Shortcuts (view, record, revert and restore key bindings;
//! changes apply at once, not with Save & Sync, so it only shows Save for
//! edits left on other tabs). With `QUARTER_DEBUG` set there
//! is also Debug (`debug_view.rs`). One draft covers the other
//! tabs; Save & Sync saves them all.
//!
//! On Context, the choices are saved like any setting; the lists below them
//! (pin, forget, exclusions, clear history) apply at once.
//!
//! Closing with unsaved changes, by any route, first asks in the footer
//! whether to save them. So do quitting, restarting to update and running
//! setup again, through [`SettingsView::hold`].
//!
//! The settings and their rows live in `settings_form.rs`, which first-launch
//! setup shares; this window adds the tabs, Shortcuts, Debug and the footer.
//!
//! The controls are GPUI Kit's (see `kit.rs`), except text fields, which are
//! Quarter's own `TextInput`.
//!
//! Keyboard: ⌘1–⌘6 pick a tab, ⌃⇥/⌃⇧⇥ cycle tabs, ⇥/⇧⇥ move between the
//! current tab's fields, ←/→/space change a choice, ↵ or ⌘S
//! saves and syncs, ⌘U checks for updates, ⌘L signs in to / out of ChatGPT,
//! ⌘T tests AI, esc closes. In the unsaved changes prompt, ⇥/←/→ move between
//! its buttons, ↵ presses one and esc keeps editing. On Shortcuts, ↑/↓ pick a row, ↵ records a new
//! key for it, ⌫ reverts it. API keys go to the Keychain only; their fields
//! are always empty when the window opens.

use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, Focusable, FontWeight, Keystroke, Role,
    SharedString, Subscription, Task, Window, actions, div, prelude::*, px,
};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::tab::{Tab as KitTab, TabBar};

use quarter_platform::PlatformEvent;

use crate::a11y::Spoken as _;
use crate::keymap::{self, GLOBAL_DEFAULT, GLOBAL_NAME, GLOBAL_PALETTE, Group, Keymap};
use crate::model::{AppModel, SyncState};
use crate::settings::{AiKind, ProviderKind, Settings};
use crate::settings_form::{
    Field, SettingsForm, ai_fields, context_choice_fields, other_time_fields, provider_fields,
    rounding_fields,
};
use crate::theme::Theme;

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
        KeepEditing,
        NextAnswer,
        PrevAnswer,
        PressAnswer,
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
pub(crate) const TABS_CONTEXT: &str = "SettingsTabs";
pub(crate) const ROW_CONTEXT: &str = "ShortcutRow";
pub(crate) const NOTICE_CONTEXT: &str = "PlanNotice";
pub(crate) const UNSAVED_CONTEXT: &str = "UnsavedChanges";

/// What was asked of the window, and goes on once unsaved changes are dealt
/// with.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Leave {
    Close,
    Quit,
    Update,
    Setup,
}

impl Leave {
    fn question(self) -> &'static str {
        match self {
            Leave::Close => "You have unsaved changes",
            Leave::Quit => "Save your changes before quitting?",
            Leave::Update => "Save your changes before updating?",
            Leave::Setup => "Save your changes before running setup?",
        }
    }
}

/// The buttons of the unsaved changes prompt, from left to right.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Answer {
    Discard,
    KeepEditing,
    Save,
}

impl Answer {
    const ALL: [Answer; 3] = [Answer::Discard, Answer::KeepEditing, Answer::Save];

    fn label(self) -> &'static str {
        match self {
            Answer::Discard => "Discard",
            Answer::KeepEditing => "Keep Editing",
            Answer::Save => "Save",
        }
    }
}

/// The unsaved changes prompt while it is up.
struct Prompt {
    leave: Leave,
    /// What had focus before, to go back to.
    back: Option<FocusHandle>,
}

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
    match tab {
        Tab::General => {
            let mut f = provider_fields(d);
            f.extend([Field::OpenAtLogin, Field::Updates]);
            f
        }
        Tab::Time => {
            let mut f = rounding_fields(d);
            f.extend(other_time_fields(d));
            f
        }
        Tab::Ai => ai_fields(d),
        Tab::Email if d.ai != AiKind::Off => {
            vec![Field::EmailAutoDraft, Field::EmailDue, Field::EmailEstimate, Field::EmailPrompt]
        }
        Tab::Email => Vec::new(),
        Tab::Context => {
            let mut f = context_choice_fields(d);
            if !f.is_empty() && d.context_enabled {
                f.extend([Field::ExcludeKind, Field::ExcludeValue]);
            }
            f
        }
        // Rows, not fields: see `shortcut_rows`.
        Tab::Shortcuts | Tab::Debug => Vec::new(),
    }
}

const SHORTCUTS_NOTE: &str = "Shortcut changes apply immediately";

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
    model: Entity<AppModel>,
    /// The settings and their rows; `message` there is this window's too.
    form: Entity<SettingsForm>,
    tab: Tab,
    /// Keeps the Debug tab current while it is open.
    refresh: Option<Task<()>>,
    /// Tracked by the root element, so Settings keys keep working when the
    /// current tab has no fields or the focused field was just hidden.
    root_focus: FocusHandle,
    /// The tab bar, where ← → switch tabs.
    tabs_focus: FocusHandle,
    /// The tab just switched to, for VoiceOver.
    tab_said: SharedString,
    /// One handle per `shortcut_rows()` entry.
    row_focus: Vec<FocusHandle>,
    /// The Shortcuts row waiting for its new key, and the app-wide key
    /// interceptor that feeds it (see `start_recording`).
    recording: Option<usize>,
    record_sub: Option<Subscription>,
    /// Restore defaults was clicked once and waits for a second click.
    confirm_restore: bool,
    prompt: Option<Prompt>,
    /// The prompt itself, and its buttons in the order of `Answer::ALL`.
    prompt_focus: FocusHandle,
    answer_focus: [FocusHandle; 3],
    _subscriptions: Vec<Subscription>,
}

impl SettingsView {
    pub fn new(model: Entity<AppModel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let form = cx.new(|cx| SettingsForm::new(model.clone(), false, window, cx));
        form.read(cx).handle(Field::Provider, cx).focus(window, cx);
        // The red close button; the Close action asks for itself.
        let this = cx.weak_entity();
        window.on_window_should_close(cx, move |window, cx| {
            this.update(cx, |this, cx| !this.hold(Leave::Close, window, cx)).unwrap_or(true)
        });
        let release_model = model.clone();
        let subscriptions = vec![
            // The form observes the model, so this covers both.
            cx.observe(&form, |_, _, cx| cx.notify()),
            cx.on_release(move |_, cx| {
                release_model.update(cx, |model, cx| model.settings_closed(cx));
            }),
        ];
        Self {
            model,
            form,
            tab: Tab::General,
            refresh: None,
            root_focus: cx.focus_handle(),
            tabs_focus: cx.focus_handle(),
            tab_said: SharedString::default(),
            row_focus: shortcut_rows().iter().map(|_| cx.focus_handle()).collect(),
            recording: None,
            record_sub: None,
            confirm_restore: false,
            prompt: None,
            prompt_focus: cx.focus_handle(),
            answer_focus: Answer::ALL.map(|_| cx.focus_handle()),
            _subscriptions: subscriptions,
        }
    }

    fn set_message(&self, message: Option<(String, bool)>, cx: &mut App) {
        self.form.update(cx, |f, cx| {
            f.message = message;
            cx.notify();
        });
    }

    /// One line for the snapshot tool: tab, focused field and save message.
    #[cfg(feature = "snapshot")]
    pub(crate) fn debug_state(&self, window: &Window, cx: &App) -> String {
        format!(
            "tab={:?} focus={:?} message={:?}",
            self.tab,
            self.focused_field(window, cx),
            self.form.read(cx).message.as_ref().map(|m| m.0.as_str())
        )
    }

    /// The current tab's fields in tab order.
    fn fields(&self, cx: &App) -> Vec<Field> {
        fields_for(self.tab, &self.form.read(cx).draft)
    }

    fn focused_field(&self, window: &Window, cx: &App) -> Option<Field> {
        self.form.read(cx).focused(&self.fields(cx), window, cx)
    }

    fn focused_row(&self, window: &Window, cx: &App) -> Option<usize> {
        self.row_focus.iter().position(|h| h.contains_focused(window, cx))
    }

    /// The bar itself, or a tab in it: VoiceOver focuses the one it is at.
    fn on_tab_bar(&self, window: &Window, cx: &App) -> bool {
        self.tabs_focus.contains_focused(window, cx)
    }

    /// Whether something in the Tab order holds focus: the tab bar, a field of
    /// the current tab, or on Shortcuts a row.
    fn has_focus_target(&self, window: &Window, cx: &App) -> bool {
        match self.tab {
            _ if self.on_tab_bar(window, cx) => true,
            Tab::Shortcuts => self.focused_row(window, cx).is_some(),
            _ => self.focused_field(window, cx).is_some(),
        }
    }

    /// Focuses the tab's first field or row, or the root when it has none.
    fn focus_first(&self, window: &mut Window, cx: &mut App) {
        match (self.tab, self.fields(cx).first()) {
            (Tab::Shortcuts, _) => self.row_focus[0].focus(window, cx),
            (_, Some(f)) => self.form.read(cx).handle(*f, cx).focus(window, cx),
            (_, None) => self.root_focus.focus(window, cx),
        }
    }

    /// Moves focus through the tab bar and the tab's fields or rows, around at
    /// the ends.
    fn move_focus(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let mut stops = vec![self.tabs_focus.clone()];
        if self.tab == Tab::Shortcuts {
            stops.extend(self.row_focus.iter().cloned());
        } else {
            let form = self.form.read(cx);
            stops.extend(self.fields(cx).into_iter().map(|f| form.handle(f, cx)));
        }
        let next = match stops.iter().position(|h| h.contains_focused(window, cx)) {
            Some(i) => (i as isize + delta).rem_euclid(stops.len() as isize) as usize,
            None => 1.min(stops.len() - 1),
        };
        stops[next].focus(window, cx);
        cx.notify();
    }

    /// Shows `tab` and focuses its first field (the root when it has none).
    fn set_tab(&mut self, tab: Tab, window: &mut Window, cx: &mut Context<Self>) {
        if self.form.read(cx).menu_open && tab == self.tab {
            return; // the menu stays open, so it keeps the keyboard
        }
        if tab == Tab::Shortcuts || self.tab == Tab::Shortcuts {
            // The footer there shows shortcut results, not save results.
            self.set_message(None, cx);
        }
        self.tab = tab;
        self.tab_said = format!("{} tab", tab.label()).into();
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
        self.form.update(cx, |f, _| f.menu_open = false);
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
        let message = match result {
            Ok(msg) => (msg, false),
            Err(e) => (e, true),
        };
        self.set_message(Some(message), cx);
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
            let message = match self.model.update(cx, |m, cx| m.restore_default_shortcuts(cx)) {
                Ok(None) => ("Shortcuts restored to defaults".into(), false),
                Ok(Some(warning)) => (warning, true),
                Err(e) => (e, true),
            };
            self.set_message(Some(message), cx);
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

    fn step_tab(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let on_bar = self.on_tab_bar(window, cx);
        self.set_tab(self.tab.step(delta), window, cx);
        if on_bar {
            // VoiceOver reads the tab itself there.
            self.tab_said = SharedString::default();
            self.tabs_focus.focus(window, cx);
        }
    }

    fn next_tab(&mut self, _: &NextTab, window: &mut Window, cx: &mut Context<Self>) {
        self.step_tab(1, window, cx);
    }

    fn prev_tab(&mut self, _: &PrevTab, window: &mut Window, cx: &mut Context<Self>) {
        self.step_tab(-1, window, cx);
    }

    fn next_field(&mut self, _: &NextField, window: &mut Window, cx: &mut Context<Self>) {
        self.move_focus(1, window, cx);
    }

    fn prev_field(&mut self, _: &PrevField, window: &mut Window, cx: &mut Context<Self>) {
        self.move_focus(-1, window, cx);
    }

    fn choice_next(&mut self, _: &ChoiceNext, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(f) = self.focused_field(window, cx) {
            self.form.update(cx, |form, cx| form.cycle(f, 1, cx));
        }
    }

    fn choice_prev(&mut self, _: &ChoicePrev, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(f) = self.focused_field(window, cx) {
            self.form.update(cx, |form, cx| form.cycle(f, -1, cx));
        }
    }

    fn save(&mut self, _: &Save, window: &mut Window, cx: &mut Context<Self>) {
        if self.prompt.is_some() {
            return self.answer(Answer::Save, window, cx);
        }
        self.form.update(cx, |f, cx| f.save_with_login(cx));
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
        self.form.update(cx, |f, cx| f.sign_in_chatgpt(cx));
        if self.tab != Tab::Ai {
            self.set_tab(Tab::Ai, window, cx);
        }
    }

    fn test_ai(&mut self, _: &TestAi, window: &mut Window, cx: &mut Context<Self>) {
        if self.tab != Tab::Ai {
            self.set_tab(Tab::Ai, window, cx);
        }
        self.form.update(cx, |f, cx| f.test_ai(cx));
    }

    fn dismiss_notice(&mut self, _: &DismissNotice, window: &mut Window, cx: &mut Context<Self>) {
        self.form.update(cx, |f, cx| f.dismiss_notice(window, cx));
    }

    fn manage_usage(&mut self, _: &ManageUsage, _: &mut Window, _: &mut Context<Self>) {
        let _ = crate::ai::open_url(quarter_ai::MANAGE_USAGE_URL);
    }

    fn close(&mut self, _: &Close, window: &mut Window, cx: &mut Context<Self>) {
        if !self.hold(Leave::Close, window, cx) {
            window.remove_window();
        }
    }

    /// Whether the window must stay open for unsaved changes; if so, asks
    /// about them. Asking to quit or update again while that question is up
    /// goes through, so this never stops either for good.
    ///
    /// Does not touch the model, which may be calling this.
    pub(crate) fn hold(
        &mut self,
        leave: Leave,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let asked = self.prompt.as_ref().map(|p| p.leave);
        if !self.form.read(cx).has_unsaved(cx) || (asked == Some(leave) && leave != Leave::Close) {
            return false;
        }
        let back = match self.prompt.take() {
            Some(p) => p.back,
            None => window.focused(cx),
        };
        if self.form.read(cx).menu_open {
            // Goes to the menu, which has focus until it moves to Save.
            window.dispatch_action(Box::new(gpui_kit::base::actions::Cancel), cx);
        }
        self.prompt = Some(Prompt { leave, back });
        self.stop_recording();
        self.answer_focus[Answer::ALL.len() - 1].focus(window, cx);
        cx.notify();
        true
    }

    /// Takes the prompt down and goes back to what had focus.
    fn keep_editing(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(back) = self.prompt.take().and_then(|p| p.back) {
            back.focus(window, cx);
        }
        cx.notify();
    }

    fn answer(&mut self, answer: Answer, window: &mut Window, cx: &mut Context<Self>) {
        let Some(leave) = self.prompt.as_ref().map(|p| p.leave) else { return };
        let go = match answer {
            Answer::KeepEditing => false,
            Answer::Discard => true,
            Answer::Save => {
                let connection = self.form.read(cx).connection_edited(cx);
                let saved = self.form.update(cx, |f, cx| f.save_with_login(cx));
                match &self.model.read(cx).sync_state {
                    // Saved, but the provider can't be used as entered.
                    SyncState::NeedsSetup(why) if saved && connection => {
                        let why = crate::keymap::resolve(why, cx);
                        self.set_message(Some((why, true)), cx);
                        false
                    }
                    _ => saved,
                }
            }
        };
        if !go {
            return self.keep_editing(window, cx);
        }
        window.remove_window();
        let model = self.model.clone();
        // Once this window is gone, so that it is not asked again.
        cx.defer(move |cx| {
            model.update(cx, |m, cx| match leave {
                Leave::Close => {}
                Leave::Quit => m.handle_event(PlatformEvent::Quit, cx),
                Leave::Update => m.handle_event(PlatformEvent::UpdateMenu, cx),
                Leave::Setup => m.open_onboarding(cx),
            })
        });
    }

    fn move_answer(&self, delta: isize, window: &mut Window, cx: &mut App) {
        let n = self.answer_focus.len() as isize;
        // Focus is on the prompt's text after a click there.
        let at = self.answer_focus.iter().position(|h| h.is_focused(window));
        let next = at.map_or(n - 1, |i| (i as isize + delta).rem_euclid(n));
        self.answer_focus[next as usize].focus(window, cx);
    }

    fn press_answer(&mut self, _: &PressAnswer, window: &mut Window, cx: &mut Context<Self>) {
        let at = self.answer_focus.iter().position(|h| h.is_focused(window));
        self.answer(at.map_or(Answer::Save, |i| Answer::ALL[i]), window, cx);
    }

    fn tab_bar(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.form.read(cx).theme;
        let tabs = Tab::visible(crate::debug::enabled());
        let keys = [
            "settings.tab_general",
            "settings.tab_time",
            "settings.tab_ai",
            "settings.tab_email",
            "settings.tab_context",
            "settings.tab_shortcuts",
        ];
        let on_bar = self.on_tab_bar(window, cx);
        let bar_focused = self.tabs_focus.is_focused(window);
        div()
            .id("tab-bar")
            .passes_focus()
            .key_context(TABS_CONTEXT)
            .track_focus(&self.tabs_focus)
            .flex_none()
            .child(div().id("tab-said").announces(self.tab_said.clone()))
            .child(
                TabBar::new("tabs")
                    .underline()
                    .px_4()
                    .selected_index(self.tab.index())
                    .children(tabs.iter().enumerate().map(|(i, tab)| {
                        let current = *tab == self.tab;
                        KitTab::new()
                            .aria_label(tab.label())
                            .child(
                                // Shows the bar has the keyboard; the kit's
                                // tab clips a ring.
                                div()
                                    .rounded(px(3.))
                                    .when(current && on_bar, |d| d.bg(theme.accent.opacity(0.2)))
                                    .child(tab.label()),
                            )
                            .when(current && bar_focused, |t| t.aria_active_descendant())
                            .when_some(keys.get(i), |t, id| {
                                t.suffix(
                                    div()
                                        .pl_1()
                                        .text_size(px(11.))
                                        .text_color(theme.faint)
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

    fn shortcut_tab(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.form.read(cx).theme;
        let mut col = div().flex().flex_col().gap_1().child(
            div()
                .id("shortcuts-note")
                .says(SHORTCUTS_NOTE)
                .pb_2()
                .text_size(px(12.))
                .text_color(theme.muted)
                .child(SHORTCUTS_NOTE),
        );
        let mut last = None;
        for (i, (group, _, name, _)) in shortcut_rows().into_iter().enumerate() {
            if last != Some(group) {
                last = Some(group);
                col = col.child(
                    div()
                        .id(group.label())
                        .role(Role::Heading)
                        .aria_label(group.label())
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
        let theme = self.form.read(cx).theme;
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
        let keys = match () {
            _ if recording => "press the new keys".to_string(),
            _ if state.key.is_empty() => "no shortcut".to_string(),
            _ => keymap::glyphs(&state.key),
        };
        div()
            .key_context(ROW_CONTEXT)
            .child(self.form.read(cx).reveal.marker(&self.row_focus[i], 0))
            .h(px(30.))
            .px_2()
            .flex()
            .items_center()
            .gap_3()
            .rounded(px(6.))
            .border_1()
            .border_color(if focused { theme.accent } else { gpui::transparent_black() })
            .child(
                // One button for VoiceOver: it has the keyboard focus, and
                // pressing it is the same as clicking the key.
                div()
                    .id(("shortcut", i))
                    .button(name, "")
                    .aria_value(keys)
                    .when(recording, |d| d.live())
                    .aria_description("Return records a new shortcut, Delete reverts it")
                    .on_a11y_action(gpui::accesskit::Action::Click, {
                        let this = cx.weak_entity();
                        move |_, window, cx| {
                            this.update(cx, |this, cx| this.start_recording(i, window, cx)).ok();
                        }
                    })
                    .track_focus(&self.row_focus[i])
                    .flex()
                    .items_center()
                    .gap_3()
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
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.start_recording(i, window, cx)
                            })),
                    ),
            )
            .when(state.overridden, |d| {
                d.child(
                    div()
                        .id(("shortcut-revert", i))
                        .button(&format!("{name}: {tip}"), "")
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
        let message = &self.form.read(cx).message;
        if let Some(m) = message
            && (m.1 || self.tab == Tab::Shortcuts)
        {
            return m.clone();
        }
        if let Some(m) = &model.ai_state.message {
            return (crate::keymap::resolve(&m.0, cx), m.1);
        }
        if self.form.read(cx).has_unsaved(cx) {
            let text = match self.tab {
                Tab::Shortcuts => "Unsaved changes in other tabs",
                _ => "Unsaved changes",
            };
            return (text.into(), false);
        }
        if let Some(e) = &cx.global::<crate::keymap::Keymap>().hotkey_error {
            return (e.clone(), true);
        }
        let who = model.signed_in_as.as_deref().map(|n| format!(" as {n}")).unwrap_or_default();
        if model.settings.provider == ProviderKind::Local {
            return ("Local tracking".into(), false);
        }
        match &model.sync_state {
            SyncState::Idle => (message.clone().map_or("Not synced yet".into(), |m| m.0), false),
            SyncState::Syncing => ("Syncing…".into(), false),
            SyncState::Synced => (format!("Connected to {}{who}", model.provider_label()), false),
            SyncState::Offline(m) => (crate::keymap::resolve(m, cx), false),
            SyncState::NeedsSetup(m) | SyncState::Error(m) => (crate::keymap::resolve(m, cx), true),
        }
    }
}

impl SettingsView {
    /// The status and Save, or the question about unsaved changes. Grows
    /// with its text, so that errors can be read in full.
    fn footer(&self, cx: &mut Context<Self>) -> AnyElement {
        let form = self.form.read(cx);
        let theme = form.theme;
        let local = form.draft.provider == ProviderKind::Local;
        // Shortcuts apply at once: Save there is for edits on other tabs.
        let show_save = self.tab != Tab::Shortcuts || form.has_unsaved(cx);
        let bar = div()
            .min_h(px(44.))
            .flex_none()
            .px_4()
            .py_2()
            .flex()
            .items_center()
            .justify_between()
            .gap_3()
            .border_t_1()
            .border_color(theme.border)
            .bg(theme.surface);
        if let Some(prompt) = &self.prompt {
            let question = prompt.leave.question();
            return bar
                .id("unsaved-changes")
                .key_context(UNSAVED_CONTEXT)
                .track_focus(&self.prompt_focus)
                .role(Role::AlertDialog)
                .aria_label(question)
                .on_action(
                    cx.listener(|this, _: &KeepEditing, window, cx| this.keep_editing(window, cx)),
                )
                .on_action(
                    cx.listener(|this, _: &NextAnswer, window, cx| this.move_answer(1, window, cx)),
                )
                .on_action(
                    cx.listener(|this, _: &PrevAnswer, window, cx| {
                        this.move_answer(-1, window, cx)
                    }),
                )
                .on_action(cx.listener(Self::press_answer))
                .child(div().flex_1().min_w_0().child(question))
                .child(div().flex().flex_none().gap_2().children(
                    Answer::ALL.into_iter().zip(&self.answer_focus).map(|(answer, focus)| {
                        Button::new(answer.label())
                            .track_focus(focus)
                            .when(answer == Answer::Save, |b| b.primary())
                            .h(px(28.))
                            .label(answer.label())
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.answer(answer, window, cx)
                            }))
                    }),
                ))
                .into_any_element();
        }
        let (status, is_error) = self.status_line(self.model.read(cx), cx);
        bar.child(
            div()
                .id("settings-status")
                .announces(status.clone())
                .flex_1()
                .min_w_0()
                .max_h(px(120.))
                .overflow_y_scroll()
                .text_size(px(12.))
                .text_color(if is_error { theme.danger } else { theme.muted })
                .child(status),
        )
        .when(show_save, |d| {
            d.child(
                Button::new("save")
                    .primary()
                    .flex_none()
                    .h(px(28.))
                    .label(match (local, self.tab) {
                        // ↵ records a shortcut there.
                        (true, Tab::Shortcuts) => "Save",
                        (false, Tab::Shortcuts) => "Save & Sync",
                        (true, _) => "Save  ↵",
                        (false, _) => "Save & Sync  ↵",
                    })
                    .on_click(cx.listener(|this, _, window, cx| this.save(&Save, window, cx))),
            )
        })
        .into_any_element()
    }
}

impl Focusable for SettingsView {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.form.read(cx).handle(Field::Provider, cx)
    }
}

impl Render for SettingsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = self.form.read(cx).theme;
        // The first-sign-in notice is about the AI settings; show them behind it.
        if self.model.read(cx).ai_state.welcome {
            self.tab = Tab::Ai;
        }
        let form = self.form.read(cx);
        let rows = match self.tab {
            Tab::General => {
                let mut rows = form.provider_rows(window, cx);
                rows.extend(form.general_rows(window, cx));
                rows
            }
            Tab::Time => {
                let mut rows = form.rounding_rows(window, cx);
                rows.extend(form.other_time_rows(window, cx));
                rows
            }
            Tab::Ai => form.ai_rows(window, cx),
            Tab::Email => form.email_rows(window, cx),
            Tab::Context => form.context_choice_rows(window, cx),
            Tab::Shortcuts => vec![self.shortcut_tab(window, cx)],
            Tab::Debug => crate::debug_view::rows(&self.model, &theme, cx),
        };
        if let Some(row) = self.recording
            && !self.row_focus[row].is_focused(window)
        {
            // Focus moved away (a click elsewhere): keys are no longer ours.
            self.stop_recording();
        }

        if self.prompt.is_some()
            && !self.prompt_focus.is_focused(window)
            && !self.answer_focus.iter().any(|h| h.is_focused(window))
        {
            // A click elsewhere, or a key for another tab: back to editing.
            self.prompt = None;
        }
        let asking = self.prompt.is_some();
        // The notice waits for the prompt.
        let welcome = self.model.read(cx).ai_state.welcome && !asking;
        let form = self.form.read(cx);
        let menu_open = form.menu_open;
        let notice_focus = form.notice_focus.clone();
        let reveal = form.reveal.clone();
        if welcome && !notice_focus.is_focused(window) {
            notice_focus.focus(window, cx);
        } else if !welcome
            && !asking
            && !self.root_focus.is_focused(window)
            && !self.has_focus_target(window, cx)
            && !menu_open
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
            .on_action(cx.listener(Self::dismiss_notice))
            .on_action(cx.listener(Self::manage_usage))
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
            .child(self.tab_bar(window, cx))
            .child(
                reveal.area(
                    div()
                        .id(("rows", self.tab.index()))
                        .flex_1()
                        .min_h_0()
                        .p_5()
                        .flex()
                        .flex_col()
                        .gap_4()
                        .children(rows),
                    self.tab.index(),
                    window,
                ),
            )
            .child(self.footer(cx))
            .child(self.form.read(cx).plan_notice(welcome))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use quarter_core::{RoundingMode, RoundingPolicy};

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
    fn consolidating_is_offered_only_when_rounding_up() {
        let has = |minutes, mode| {
            let d = Settings {
                rounding: RoundingPolicy::minutes(minutes, mode),
                ..Settings::default()
            };
            fields_for(Tab::Time, &d).contains(&Field::ConsolidateShort)
        };
        assert!(has(15, RoundingMode::Up));
        assert!(!has(0, RoundingMode::Up));
        assert!(!has(15, RoundingMode::Nearest));
        assert!(!has(15, RoundingMode::Down));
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
        assert_eq!(shortcut_rows()[0], (Group::Global, GLOBAL_PALETTE, "Open Task Picker", 0));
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
