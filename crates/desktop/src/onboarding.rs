//! First-launch setup: Welcome, provider, time settings, AI, context awareness
//! and the global shortcut. It opens at launch until [`COMPLETED`] is set, and
//! again from Settings › General.
//!
//! The settings and their rows are those of Settings (`settings_form.rs`).
//! Next saves the fields of its own step, Skip puts them back as they were
//! saved. Closing the window midway keeps what was saved and leaves
//! [`COMPLETED`] unset.
//!
//! Keyboard: as in Settings (its key context is on the root too), where ↵ and
//! ⌘S are Next; ⌘[ goes back.

use gpui::{
    AnyElement, App, Context, Entity, FocusHandle, Focusable, FontWeight, Subscription, Window,
    actions, div, prelude::*, px,
};
use gpui_kit::base::Disableable as _;
use gpui_kit::component::button::{Button, ButtonVariants as _};
use quarter_core::Provider as _;

use crate::keymap::{self, Keymap};
use crate::model::AppModel;
use crate::settings::{self, AiKind, ProviderKind, Settings};
use crate::settings_form::{
    Field, SettingsForm, ai_fields, context_choice_fields, provider_fields, rounding_fields,
};
use crate::settings_view::{
    ChatGptSignIn, ChoiceNext, ChoicePrev, Close, DismissNotice, ManageUsage, NextField, PrevField,
    Save, TestAi,
};
use crate::sync::off_thread;
use crate::theme::Theme;

actions!(onboarding, [Back]);

pub(crate) const CONTEXT: &str = "Onboarding";

/// Setting that is `"1"` once setup was finished or skipped.
pub(crate) const COMPLETED: &str = "onboarding_completed";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step {
    Welcome,
    Provider,
    Time,
    Ai,
    Context,
    Done,
}

impl Step {
    pub(crate) const ALL: [Step; 6] =
        [Step::Welcome, Step::Provider, Step::Time, Step::Ai, Step::Context, Step::Done];

    fn title(self) -> &'static str {
        match self {
            Step::Welcome => "Welcome to Quarter",
            Step::Provider => "Choose Provider",
            Step::Time => "Time Settings",
            Step::Ai => "AI",
            Step::Context => "Context Awareness",
            Step::Done => "Quarter is ready",
        }
    }

    fn skippable(self) -> bool {
        matches!(self, Step::Ai | Step::Context)
    }

    fn index(self) -> usize {
        Self::ALL.iter().position(|s| *s == self).unwrap_or(0)
    }

    /// The step's fields in tab order.
    fn fields(self, d: &Settings) -> Vec<Field> {
        match self {
            Step::Provider => provider_fields(d),
            Step::Time => rounding_fields(d),
            Step::Ai => ai_fields(d),
            Step::Context => context_choice_fields(d),
            Step::Welcome | Step::Done => Vec::new(),
        }
    }

    /// Copies the settings this step edits.
    fn copy(self, from: &Settings, to: &mut Settings) {
        match self {
            Step::Welcome | Step::Done => {}
            Step::Provider => {
                to.provider = from.provider;
                if from.provider == ProviderKind::Teamwork {
                    to.teamwork_site = from.teamwork_site.clone();
                }
            }
            Step::Time => {
                to.rounding = from.rounding;
                to.consolidate_short = from.consolidate_short;
                to.align_minutes = from.align_minutes;
            }
            Step::Ai => {
                to.ai = from.ai;
                to.ai_model = from.ai_model.clone();
                to.ai_fallback = from.ai_fallback;
            }
            Step::Context => {
                to.context_enabled = from.context_enabled;
                to.task_ordering = from.task_ordering;
                to.smart_matching = from.smart_matching;
                to.context_browser = from.context_browser;
                to.context_titles = from.context_titles;
                to.context_timeline = from.context_timeline;
                to.context_retention_days = from.context_retention_days;
                to.review_suggestions = from.review_suggestions;
                to.remind_enabled = from.remind_enabled;
                to.remind_minutes = from.remind_minutes;
                to.remind_switch_enabled = from.remind_switch_enabled;
                to.remind_switch_minutes = from.remind_switch_minutes;
                to.context_poll_secs = from.context_poll_secs;
            }
        }
    }
}

/// Where setup is, and whether a connection check is running. Moving to
/// another step abandons the check: its late answer is ignored.
struct Flow {
    step: Step,
    /// The id of the latest check, and whether it is still wanted.
    check: u64,
    checking: bool,
}

impl Flow {
    fn new() -> Self {
        Self { step: Step::Welcome, check: 0, checking: false }
    }

    fn go(&mut self, index: usize) {
        self.step = Step::ALL[index.min(Step::ALL.len() - 1)];
        self.checking = false;
    }

    fn next(&mut self) {
        self.go(self.step.index() + 1);
    }

    fn back(&mut self) {
        self.go(self.step.index().saturating_sub(1));
    }

    fn begin_check(&mut self) -> u64 {
        self.check += 1;
        self.checking = true;
        self.check
    }

    /// Ends check `id`; false when it is no longer the one waited for.
    fn finish_check(&mut self, id: u64) -> bool {
        let current = self.checking && self.check == id;
        if current {
            self.checking = false;
        }
        current
    }

    fn checking(&self) -> bool {
        self.checking
    }
}

/// Whether setup opens by itself at launch.
pub(crate) fn should_open(completed: Option<&str>, scripted: bool) -> bool {
    !scripted && completed != Some("1")
}

/// Whether to offer leaving everything as it is: to someone who used Quarter
/// before setup existed.
fn offers_skip_setup(step: Step, used_before: bool, completed: bool) -> bool {
    step == Step::Welcome && used_before && !completed
}

#[derive(Debug, PartialEq, Eq)]
enum Shortcut {
    /// Its glyphs.
    Ready(String),
    Unset,
    /// Why macOS refused it.
    Refused(String),
}

fn shortcut(hotkey: &str, error: Option<&str>) -> Shortcut {
    match (hotkey, error) {
        ("", _) => Shortcut::Unset,
        (_, Some(e)) => Shortcut::Refused(e.to_string()),
        (key, None) => Shortcut::Ready(keymap::glyphs(key)),
    }
}

pub struct OnboardingView {
    model: Entity<AppModel>,
    form: Entity<SettingsForm>,
    flow: Flow,
    /// As of when the window opened: saving a step must not change them.
    used_before: bool,
    completed: bool,
    /// Tracked by the root element, so keys work on steps without fields.
    root_focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl OnboardingView {
    pub fn new(model: Entity<AppModel>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let form = cx.new(|cx| SettingsForm::new(model.clone(), true, window, cx));
        let root_focus = cx.focus_handle();
        root_focus.focus(window, cx);
        let store = &model.read(cx).store;
        let used_before = store.used_before().unwrap_or(false);
        let completed = store.setting(COMPLETED).ok().flatten().as_deref() == Some("1");
        let release_model = model.clone();
        let subscriptions = vec![
            // The form observes the model, so this covers both.
            cx.observe(&form, |_, _, cx| cx.notify()),
            cx.on_release(move |_, cx| {
                release_model.update(cx, |model, cx| model.onboarding_closed(cx));
            }),
        ];
        Self {
            model,
            form,
            flow: Flow::new(),
            used_before,
            completed,
            root_focus,
            _subscriptions: subscriptions,
        }
    }

    fn fields(&self, cx: &App) -> Vec<Field> {
        self.flow.step.fields(&self.form.read(cx).draft)
    }

    fn focused_field(&self, window: &Window, cx: &App) -> Option<Field> {
        self.form.read(cx).focused(&self.fields(cx), window, cx)
    }

    /// Focuses the step's first field, or the root when it has none.
    fn focus_first(&self, window: &mut Window, cx: &mut App) {
        match self.fields(cx).first() {
            Some(f) => self.form.read(cx).handle(*f, cx).focus(window, cx),
            None => self.root_focus.focus(window, cx),
        }
    }

    fn fail(&self, error: String, cx: &mut App) {
        self.form.update(cx, |f, cx| {
            f.message = Some((error, true));
            cx.notify();
        });
    }

    /// Moves with `go` and starts afresh on the step it leads to.
    fn turn(&mut self, go: fn(&mut Flow), window: &mut Window, cx: &mut Context<Self>) {
        go(&mut self.flow);
        self.form.update(cx, |f, _| {
            f.message = None;
            f.menu_open = false;
        });
        self.focus_first(window, cx);
        cx.notify();
    }

    fn advance(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.flow.step == Step::Ai {
            // A sign-in answered later would turn AI on by itself.
            self.model.update(cx, |m, cx| {
                if m.ai_state.signing_in.is_some() {
                    m.chatgpt_sign_in(false, cx);
                }
            });
        }
        self.turn(Flow::next, window, cx);
    }

    /// Shows this step's settings as they are saved.
    fn reset_step(&self, cx: &mut App) {
        let saved = self.model.read(cx).settings.clone();
        let step = self.flow.step;
        self.form.update(cx, |f, cx| {
            step.copy(&saved, &mut f.draft);
            if matches!(step, Step::Provider | Step::Ai) {
                // Only these two have text fields; keep what the other's hold.
                let mut text = f.values(cx);
                step.copy(&saved, &mut text);
                f.reset_text(&text, cx);
            }
        });
    }

    /// Saves this step's part of `values` and the keys given, then moves on.
    /// Does nothing to the settings when nothing changed, as saving restarts
    /// syncing.
    fn save_and_advance(
        &mut self,
        values: &Settings,
        api_key: Option<String>,
        openai_key: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let saved = &self.model.read(cx).settings;
        let mut new = saved.clone();
        self.flow.step.copy(values, &mut new);
        if new != *saved || api_key.is_some() || openai_key.is_some() {
            let result = self.form.update(cx, |f, cx| f.store(new, api_key, openai_key, cx));
            if let Err(e) = result {
                self.fail(e, cx);
                return;
            }
        }
        self.reset_step(cx);
        self.advance(window, cx);
    }

    fn next(&mut self, _: &Save, window: &mut Window, cx: &mut Context<Self>) {
        if self.flow.checking() {
            return;
        }
        let form = self.form.read(cx);
        let values = form.values(cx);
        match self.flow.step {
            Step::Welcome => self.advance(window, cx),
            Step::Provider => match form.check_connection(cx) {
                None => self.save_and_advance(&values, None, None, window, cx),
                Some(Err(e)) => self.fail(e, cx),
                Some(Ok(provider)) => {
                    let key = form.typed_api_key(cx);
                    self.check(provider, values, key, window, cx);
                }
            },
            Step::Time | Step::Context => self.save_and_advance(&values, None, None, window, cx),
            Step::Ai => {
                // A key typed for a choice that no longer shows it stays out.
                let key = form
                    .typed_openai_key(cx)
                    .filter(|_| ai_fields(&values).contains(&Field::AiKey));
                let built = if values.ai == AiKind::ApiKey && key.is_some() {
                    Ok(())
                } else {
                    settings::build_ai(&values, "the fields above").map(|_| ())
                };
                match crate::ai::missing(&values, built) {
                    Some(e) => self.fail(e, cx),
                    None => self.save_and_advance(&values, None, key, window, cx),
                }
            }
            Step::Done => self.finish(window, cx),
        }
    }

    /// Asks Teamwork who the key belongs to, then saves exactly the site and
    /// key that were checked.
    fn check(
        &mut self,
        provider: quarter_teamwork::TeamworkProvider,
        values: Settings,
        key: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let id = self.flow.begin_check();
        self.form.update(cx, |f, cx| {
            f.message = None;
            cx.notify();
        });
        cx.spawn_in(window, async move |this, cx| {
            let result = off_thread(move || provider.identity()).await;
            let _ = this.update_in(cx, |this, window, cx| {
                if !this.flow.finish_check(id) {
                    return;
                }
                cx.notify();
                // Another provider was picked meanwhile: this answer is moot.
                if this.form.read(cx).draft.provider != ProviderKind::Teamwork {
                    return;
                }
                match result {
                    Some(Ok(_)) => this.save_and_advance(&values, key, None, window, cx),
                    Some(Err(e)) => this.fail(settings::connection_error(&e), cx),
                    None => this.fail("Could not start the check".into(), cx),
                }
            });
        })
        .detach();
    }

    fn back(&mut self, _: &Back, window: &mut Window, cx: &mut Context<Self>) {
        self.turn(Flow::back, window, cx);
    }

    /// Moves on without this step's edits.
    fn skip(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.reset_step(cx);
        self.advance(window, cx);
    }

    /// Finish Setup and Skip Setup.
    fn finish(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.model.update(cx, |m, cx| m.finish_onboarding(cx)) {
            Ok(()) => window.remove_window(),
            Err(e) => self.fail(e, cx),
        }
    }

    fn close(&mut self, _: &Close, window: &mut Window, _: &mut Context<Self>) {
        window.remove_window();
    }

    fn move_focus(&mut self, delta: isize, window: &mut Window, cx: &mut Context<Self>) {
        let fields = self.fields(cx);
        self.form.update(cx, |f, cx| f.move_focus(&fields, delta, window, cx));
        cx.notify();
    }

    fn next_field(&mut self, _: &NextField, window: &mut Window, cx: &mut Context<Self>) {
        self.move_focus(1, window, cx);
    }

    fn prev_field(&mut self, _: &PrevField, window: &mut Window, cx: &mut Context<Self>) {
        self.move_focus(-1, window, cx);
    }

    fn cycle(&mut self, delta: isize, window: &Window, cx: &mut Context<Self>) {
        if let Some(field) = self.focused_field(window, cx) {
            self.form.update(cx, |f, cx| f.cycle(field, delta, cx));
        }
    }

    fn choice_next(&mut self, _: &ChoiceNext, window: &mut Window, cx: &mut Context<Self>) {
        self.cycle(1, window, cx);
    }

    fn choice_prev(&mut self, _: &ChoicePrev, window: &mut Window, cx: &mut Context<Self>) {
        self.cycle(-1, window, cx);
    }

    fn chatgpt_sign_in(&mut self, _: &ChatGptSignIn, _: &mut Window, cx: &mut Context<Self>) {
        // Not offered in a browser (see `AiKind::ALL`).
        if self.flow.step == Step::Ai && !cfg!(target_family = "wasm") {
            self.form.update(cx, |f, cx| f.sign_in_chatgpt(cx));
        }
    }

    fn test_ai(&mut self, _: &TestAi, _: &mut Window, cx: &mut Context<Self>) {
        if self.flow.step == Step::Ai {
            self.form.update(cx, |f, cx| f.test_ai(cx));
        }
    }

    fn dismiss_notice(&mut self, _: &DismissNotice, window: &mut Window, cx: &mut Context<Self>) {
        self.form.update(cx, |f, cx| f.dismiss_notice(window, cx));
    }

    fn manage_usage(&mut self, _: &ManageUsage, _: &mut Window, _: &mut Context<Self>) {
        let _ = crate::ai::open_url(quarter_ai::MANAGE_USAGE_URL);
    }

    /// The error or result to show in the footer.
    fn status(&self, cx: &App) -> Option<(String, bool)> {
        if let Some(m) = &self.form.read(cx).message {
            return Some(m.clone());
        }
        let ai = self.model.read(cx).ai_state.message.as_ref();
        ai.filter(|_| self.flow.step == Step::Ai).map(|m| (keymap::resolve(&m.0, cx), m.1))
    }

    /// One line for the snapshot tool.
    #[cfg(feature = "snapshot")]
    pub(crate) fn debug_state(&self, window: &Window, cx: &App) -> String {
        format!(
            "step={:?} focus={:?} message={:?}",
            self.flow.step,
            self.focused_field(window, cx),
            self.status(cx).map(|m| m.0)
        )
    }

    fn rows(&self, window: &Window, cx: &App) -> Vec<AnyElement> {
        let form = self.form.read(cx);
        let theme = form.theme;
        let text = |s: &'static str| div().text_color(theme.muted).child(s).into_any_element();
        match self.flow.step {
            Step::Welcome => vec![centered(
                self.flow.step.title(),
                None,
                "A keyboard-first time tracker that lives in your macOS menu bar.".into(),
                &theme,
            )],
            Step::Provider => form.provider_rows(window, cx),
            Step::Time => form.rounding_rows(window, cx),
            Step::Ai => {
                let mut rows = vec![text(
                    "Fix your day in plain English, turn emails into tasks and tidy up comments. \
                     Optional, and off until you choose a provider.",
                )];
                rows.extend(form.ai_rows(window, cx));
                rows
            }
            Step::Context => {
                let mut rows = vec![
                    text(
                        "Quarter can notice which apps, sites and folders you work in, learn which \
                         projects they belong to, put likely tasks first and remind you when a \
                         timer was forgotten.",
                    ),
                    text(
                        "What it learns stays on this Mac. It never reads page contents, \
                         keystrokes, the clipboard or your screen, skips private browser windows, \
                         and never starts or stops a timer. It is off until you turn it on.",
                    ),
                ];
                rows.extend(form.context_choice_rows(window, cx));
                rows
            }
            Step::Done => {
                let km = cx.global::<Keymap>();
                let elsewhere = "Open Quarter from the Q in the menu bar, and choose a shortcut in \
                                 Settings › Shortcuts.";
                vec![match shortcut(&km.hotkey, km.hotkey_error.as_deref()) {
                    Shortcut::Ready(keys) => centered(
                        self.flow.step.title(),
                        Some(keys),
                        "Press it in any app to open Quarter. Try it now.".into(),
                        &theme,
                    ),
                    Shortcut::Unset => centered(
                        self.flow.step.title(),
                        None,
                        format!("No global shortcut is set. {elsewhere}"),
                        &theme,
                    ),
                    Shortcut::Refused(why) => centered(
                        self.flow.step.title(),
                        None,
                        format!("{why}. {elsewhere}"),
                        &theme,
                    ),
                }]
            }
        }
    }

    fn dots(&self, theme: &Theme) -> AnyElement {
        div()
            .flex()
            .gap(px(6.))
            .children(Step::ALL.into_iter().map(|step| {
                div().size(px(6.)).rounded_full().bg(if step == self.flow.step {
                    theme.accent
                } else {
                    theme.faint
                })
            }))
            .into_any_element()
    }

    fn footer(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = self.form.read(cx).theme;
        let step = self.flow.step;
        let checking = self.flow.checking();
        let (status, is_error) = self.status(cx).unwrap_or_default();
        let back = match keymap::label("onboarding.back", cx).as_str() {
            "" => "Back".to_string(),
            k => format!("Back  {k}"),
        };
        let primary = match step {
            _ if checking => "Checking…",
            Step::Welcome => "Get Started  ↵",
            Step::Done => "Finish Setup  ↵",
            _ => "Next  ↵",
        };
        div()
            .min_h(px(44.))
            .flex_none()
            .px_4()
            .py_2()
            .flex()
            .items_center()
            .gap_3()
            .border_t_1()
            .border_color(theme.border)
            .bg(theme.surface)
            .when(step != Step::Welcome, |d| {
                d.child(
                    Button::new("back")
                        .h(px(28.))
                        .label(back)
                        .on_click(cx.listener(|this, _, window, cx| this.back(&Back, window, cx))),
                )
            })
            // Wraps: an error says what to fix, so it is never cut off.
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(12.))
                    .text_color(if is_error { theme.danger } else { theme.muted })
                    .child(status),
            )
            .when(step.skippable(), |d| {
                d.child(
                    Button::new("skip")
                        .h(px(28.))
                        .label("Skip")
                        .on_click(cx.listener(|this, _, window, cx| this.skip(window, cx))),
                )
            })
            .when(offers_skip_setup(step, self.used_before, self.completed), |d| {
                d.child(
                    Button::new("skip-setup")
                        .h(px(28.))
                        .label("Skip Setup")
                        .on_click(cx.listener(|this, _, window, cx| this.finish(window, cx))),
                )
            })
            .child(
                Button::new("next")
                    .primary()
                    .h(px(28.))
                    .label(primary)
                    .disabled(checking)
                    .on_click(cx.listener(|this, _, window, cx| this.next(&Save, window, cx))),
            )
            .into_any_element()
    }
}

/// The body of the steps without settings: a heading, keys and a line.
fn centered(title: &'static str, keys: Option<String>, text: String, theme: &Theme) -> AnyElement {
    div()
        .flex_1()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap_4()
        .child(div().text_size(px(22.)).font_weight(FontWeight::SEMIBOLD).child(title))
        .when_some(keys, |d, keys| {
            d.child(
                div()
                    .px_4()
                    .py_2()
                    .rounded(px(8.))
                    .border_1()
                    .border_color(theme.border)
                    .bg(theme.surface)
                    .text_size(px(20.))
                    .font_weight(FontWeight::MEDIUM)
                    .child(keys),
            )
        })
        .child(div().max_w(px(440.)).text_center().text_color(theme.muted).child(text))
        .into_any_element()
}

impl Focusable for OnboardingView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.root_focus.clone()
    }
}

impl Render for OnboardingView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let welcome = self.model.read(cx).ai_state.welcome;
        let form = self.form.read(cx);
        let (theme, menu_open) = (form.theme, form.menu_open);
        let notice_focus = form.notice_focus.clone();
        if welcome && !notice_focus.is_focused(window) {
            notice_focus.focus(window, cx);
        } else if !welcome
            && !self.root_focus.is_focused(window)
            && self.focused_field(window, cx).is_none()
            && !menu_open
        {
            // The focused field was hidden: an unrendered handle would leave
            // every key dead.
            self.focus_first(window, cx);
        }
        let step = self.flow.step;
        let plain = matches!(step, Step::Welcome | Step::Done);

        div()
            .key_context("Settings Onboarding")
            .track_focus(&self.root_focus)
            .on_action(cx.listener(Self::next))
            .on_action(cx.listener(Self::back))
            .on_action(cx.listener(Self::close))
            .on_action(cx.listener(Self::next_field))
            .on_action(cx.listener(Self::prev_field))
            .on_action(cx.listener(Self::choice_next))
            .on_action(cx.listener(Self::choice_prev))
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
                    .pr_4()
                    .flex()
                    .items_center()
                    .justify_between()
                    .border_b_1()
                    .border_color(theme.border)
                    // The steps without settings have their own heading.
                    .child(
                        div()
                            .font_weight(FontWeight::SEMIBOLD)
                            .when(!plain, |d| d.child(step.title())),
                    )
                    .child(self.dots(&theme)),
            )
            .child(
                div()
                    // By step, so each starts scrolled to the top.
                    .id(("step", step.index()))
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_5()
                    .flex()
                    .flex_col()
                    .gap_4()
                    .children(self.rows(window, cx)),
            )
            .child(self.footer(cx))
            .when(welcome, |d| d.child(self.form.read(cx).plan_notice(cx)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::{AiKind, ProviderKind, Settings};

    #[test]
    fn steps_stop_at_both_ends() {
        let mut f = Flow::new();
        f.back();
        assert_eq!(f.step, Step::Welcome);
        for s in &Step::ALL[1..] {
            f.next();
            assert_eq!(f.step, *s);
        }
        f.next();
        assert_eq!(f.step, Step::Done);
    }

    #[test]
    fn only_ai_and_context_can_be_skipped() {
        let s: Vec<_> = Step::ALL.into_iter().filter(|s| s.skippable()).collect();
        assert_eq!(s, [Step::Ai, Step::Context]);
    }

    #[test]
    fn a_late_answer_is_ignored() {
        let mut f = Flow::new();
        f.next();
        let old = f.begin_check();
        f.back();
        assert!(!f.finish_check(old));
        f.next();
        let new = f.begin_check();
        assert!(!f.finish_check(old));
        assert!(f.checking());
        assert!(f.finish_check(new));
        assert!(!f.checking());
    }

    #[test]
    fn opens_until_completed_but_never_in_scripted_runs() {
        assert!(should_open(None, false));
        assert!(should_open(Some("0"), false));
        assert!(should_open(Some("false"), false));
        assert!(!should_open(Some("1"), false));
        assert!(!should_open(None, true));
    }

    #[test]
    fn only_existing_users_can_skip_setup_and_only_at_the_start() {
        assert!(offers_skip_setup(Step::Welcome, true, false));
        assert!(!offers_skip_setup(Step::Welcome, false, false)); // new user
        assert!(!offers_skip_setup(Step::Welcome, true, true)); // run again from Settings
        assert!(!offers_skip_setup(Step::Time, true, false));
    }

    #[test]
    fn completion_never_shows_a_dead_shortcut() {
        assert_eq!(shortcut("cmd-shift-space", None), Shortcut::Ready("⇧⌘Space".into()));
        assert_eq!(shortcut("", None), Shortcut::Unset);
        assert_eq!(shortcut("cmd-k", Some("taken")), Shortcut::Refused("taken".into()));
    }

    /// A site whose check failed is still in its hidden field when another
    /// provider is picked instead.
    #[test]
    fn an_unchecked_site_is_not_saved_with_another_provider() {
        let draft = Settings { teamwork_site: "wrong".into(), ..Settings::default() };
        let mut saved = Settings { teamwork_site: "acme".into(), ..Settings::default() };
        Step::Provider.copy(&draft, &mut saved);
        assert_eq!(saved.teamwork_site, "acme");
    }

    /// An AI choice left unfinished must not be saved by Next on another step.
    #[test]
    fn a_step_saves_only_its_own_settings() {
        let draft = Settings {
            provider: ProviderKind::Teamwork,
            teamwork_site: "acme".into(),
            align_minutes: 15,
            ai: AiKind::ApiKey,
            context_enabled: true,
            ..Settings::default()
        };
        let after = |step: Step| {
            let mut s = Settings::default();
            step.copy(&draft, &mut s);
            s
        };
        let d = Settings::default;
        assert_eq!(after(Step::Welcome), d());
        assert_eq!(
            after(Step::Provider),
            Settings { provider: ProviderKind::Teamwork, teamwork_site: "acme".into(), ..d() }
        );
        assert_eq!(after(Step::Time), Settings { align_minutes: 15, ..d() });
        assert_eq!(after(Step::Ai), Settings { ai: AiKind::ApiKey, ..d() });
        assert_eq!(after(Step::Context), Settings { context_enabled: true, ..d() });
        assert_eq!(after(Step::Done), d());
    }
}
