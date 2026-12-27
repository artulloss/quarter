//! First-launch setup: Welcome, provider, time settings, AI, context awareness
//! and the global shortcut. It opens at launch until [`COMPLETED`] is set, and
//! again from Settings › General.
//!
//! The settings and their rows are those of Settings (`settings_form.rs`).
//! Next saves the fields of its own step, Skip puts them back as they were
//! saved. Closing the window midway keeps what was saved and leaves
//! [`COMPLETED`] unset. On the last step, opening the picker finishes setup.
//!
//! Keyboard: as in Settings (its key context is on the root too), where ↵ and
//! ⌘S are Next; ⌘[ goes back.

use std::time::Duration;

use gpui::{
    AnyElement, App, Context, ElementId, Entity, FocusHandle, Focusable, FontWeight, Hsla,
    Modifiers, ModifiersChangedEvent, Subscription, Window, actions, div, prelude::*, px,
};
use gpui_kit::base::{
    Disableable as _, Easing, Interpolate as _, Presence, Stagger, StaggerOrigin, Transition,
    transition,
};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use quarter_core::Provider as _;

use crate::keymap::{self, Keycap, Keymap};
use crate::model::AppModel;
use crate::motion;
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

/// How long the pressed shortcut stays lit before setup closes.
const LIT: Duration = Duration::from_millis(400);

/// How long a step takes to arrive, in milliseconds.
const ARRIVE: u64 = 280;

/// How far a step slides, in pixels: less than the padding around it.
const ARRIVE_FROM: f32 = 16.;

/// How long a key takes to go dark once released, and to light once the
/// shortcut has worked, in milliseconds.
const KEY_FADE: u64 = 300;
const KEY_LIGHT: u64 = 120;

/// Once the shortcut has worked its keys hop one after another, held or not:
/// how long each takes, in milliseconds, and how high it goes, in pixels.
const KEY_HOP: u64 = 260;
const KEY_HEIGHT: f32 = 10.;
const KEY_STAGGER: Stagger = Stagger::new(Duration::from_millis(50), StaggerOrigin::First);

/// How long `count` keys take to hop. The picker opens over them, so it waits.
fn hopping(count: usize) -> Duration {
    KEY_STAGGER.delay(count.saturating_sub(1), count) + Duration::from_millis(KEY_HOP)
}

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
            Step::Time => {
                let mut f = vec![Field::Clock];
                f.extend(rounding_fields(d));
                f
            }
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
                to.twelve_hour = from.twelve_hour;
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
    /// How many times the step has changed, and whether it last went forward:
    /// each arrival is a new animation, coming from the side it leads to.
    turns: usize,
    forward: bool,
    /// The id of the latest check, and whether it is still wanted.
    check: u64,
    checking: bool,
}

impl Flow {
    fn new() -> Self {
        Self { step: Step::Welcome, turns: 0, forward: true, check: 0, checking: false }
    }

    fn go(&mut self, index: usize) {
        let step = Step::ALL[index.min(Step::ALL.len() - 1)];
        if step != self.step {
            self.turns += 1;
            self.forward = step.index() > self.step.index();
            self.step = step;
        }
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

/// Fades and slides `area`, the content of the current step, into place. The
/// step the window opens on is simply there.
///
/// The whole area moves, by a relative offset, so nothing in it or around it is
/// laid out anew. Its padding is wider than the slide, so nothing is cut off.
fn arrive<E: Styled>(area: E, flow: &Flow, window: &mut Window, cx: &mut App) -> E {
    if flow.turns == 0 {
        return area;
    }
    let shown = Presence::new(ElementId::from(("arrive", flow.turns)), true)
        .transition(motion::transition(ARRIVE))
        .sample(window, cx)
        .progress;
    let from = if flow.forward { ARRIVE_FROM } else { -ARRIVE_FROM };
    area.relative().left(px(from * (1. - shown))).opacity(shown)
}

/// A progress dot's colour, `lit` of the way from `idle` to `accent`. The idle
/// one is a grey, whose own hue would lead through unrelated colours.
fn dot_color(idle: Hsla, accent: Hsla, lit: f32) -> Hsla {
    if lit <= 0. { idle } else { Hsla { h: accent.h, ..idle }.interpolate(&accent, lit) }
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
    Ready(Vec<Keycap>),
    Unset,
    /// Why macOS refused it.
    Refused(String),
}

fn shortcut(hotkey: &str, error: Option<&str>) -> Shortcut {
    match (hotkey, error) {
        ("", _) => Shortcut::Unset,
        (_, Some(e)) => Shortcut::Refused(e.to_string()),
        (key, None) => Shortcut::Ready(setup_keycaps(key)),
    }
}

/// The shortcut's keys with ⌘ first, the way people say it ("Command Shift
/// Space"). Labels elsewhere keep Apple's order, which puts ⌘ last.
fn setup_keycaps(key: &str) -> Vec<Keycap> {
    let mut caps = keymap::keycaps(key);
    caps.sort_by_key(|cap| cap.modifier != Modifiers::command());
    caps
}

/// The picker being opened from the last step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Try {
    Shortcut,
    MenuBar,
}

/// Whether a keycap is lit. macOS keeps the shortcut's last key from every
/// window, so that one lights only once the whole shortcut has fired.
fn lit(cap: &Keycap, held: Modifiers, trying: Option<Try>) -> bool {
    trying == Some(Try::Shortcut)
        || (cap.modifier != Modifiers::none() && cap.modifier.is_subset_of(&held))
}

/// The shortcut's keys.
fn keycaps(caps: Vec<Keycap>, held: Modifiers, trying: Option<Try>, theme: Theme) -> Vec<Key> {
    let count = caps.len();
    let worked = trying == Some(Try::Shortcut);
    let key = |(index, cap): (usize, Keycap)| {
        let on = lit(&cap, held, trying);
        let turn = KEY_STAGGER.delay(index, count);
        let motion = if lit(&cap, held, None) {
            // Pressing a key must show at once.
            motion::transition(0)
        } else if on {
            motion::transition(KEY_LIGHT).delay(turn)
        } else {
            motion::transition(KEY_FADE)
        };
        let hop = if worked {
            Transition::new(Duration::from_millis(KEY_HOP)).easing(Easing::Linear).delay(turn)
        } else {
            motion::transition(0)
        };
        Key { index, label: cap.label, on, motion, worked, hop, theme }
    };
    caps.into_iter().enumerate().map(key).collect()
}

/// One key of the shortcut, on its way to being lit or not.
#[derive(IntoElement)]
struct Key {
    index: usize,
    label: String,
    on: bool,
    motion: Transition,
    worked: bool,
    hop: Transition,
    theme: Theme,
}

impl Key {
    /// How far the key is lit, from 0 to 1.
    fn lit(&self, window: &mut Window, cx: &mut App) -> f32 {
        let target = if self.on { 1. } else { 0. };
        transition(ElementId::from(("key", self.index)), target, self.motion.clone(), window, cx)
    }

    /// How far the key is off the ground, in pixels: up and down once.
    fn height(&self, window: &mut Window, cx: &mut App) -> f32 {
        let target = if self.worked { 1. } else { 0. };
        let id = ElementId::from(("key-hop", self.index));
        let along = transition(id, target, self.hop.clone(), window, cx);
        // Exactly 0 at the end, which the sine is not.
        if along >= 1. { 0. } else { KEY_HEIGHT * (along * std::f32::consts::PI).sin() }
    }
}

impl RenderOnce for Key {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let (fill, border, text) = key_colors(&self.theme, self.lit(window, cx));
        let height = self.height(window, cx);
        div()
            .relative()
            .top(px(-height))
            .min_w(px(44.))
            .px_3()
            .py_2()
            .flex()
            .justify_center()
            .rounded(px(8.))
            .border_1()
            .border_color(border)
            .bg(fill)
            .text_color(text)
            .text_size(px(20.))
            .font_weight(FontWeight::MEDIUM)
            .child(self.label)
    }
}

/// The fill, border and text of a key that is `lit` of the way from 0 to 1.
fn key_colors(theme: &Theme, lit: f32) -> (Hsla, Hsla, Hsla) {
    let fill = theme.surface.blend(theme.accent_fill.opacity(lit));
    // It is drawn over the fill, so a lit key's edge is all fill.
    let border = theme.border.opacity(1. - lit);
    // Fading dark text to white would lead through the fill's own brightness,
    // where it cannot be read. It changes over where both are legible.
    let text = if lit > 0.8 { gpui::white() } else { theme.text };
    (fill, border, text)
}

pub struct OnboardingView {
    model: Entity<AppModel>,
    form: Entity<SettingsForm>,
    flow: Flow,
    /// As of when the window opened: saving a step must not change them.
    used_before: bool,
    completed: bool,
    /// The modifiers held down while this window has the keyboard.
    held: Modifiers,
    trying: Option<Try>,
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
            // Keys released in another window are never reported here.
            cx.observe_window_activation(window, |this, _, cx| {
                this.held = Modifiers::none();
                cx.notify();
            }),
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
            held: Modifiers::none(),
            trying: None,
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
        self.trying = None;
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

    fn modifiers_changed(
        &mut self,
        event: &ModifiersChangedEvent,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.held = event.modifiers;
        cx.notify();
    }

    /// The picker is about to open. Returns how long it is to wait, so that the
    /// keys are not covered while they hop.
    pub(crate) fn trying(&mut self, by_shortcut: bool, cx: &mut Context<Self>) -> Duration {
        if self.flow.step != Step::Done {
            return Duration::ZERO;
        }
        let again = self.trying == Some(Try::Shortcut);
        self.trying = Some(if by_shortcut { Try::Shortcut } else { Try::MenuBar });
        cx.notify();
        if !by_shortcut || again || cx.reduce_motion() {
            return Duration::ZERO;
        }
        let km = cx.global::<Keymap>();
        match shortcut(&km.hotkey, km.hotkey_error.as_deref()) {
            Shortcut::Ready(keys) => hopping(keys.len()),
            _ => Duration::ZERO,
        }
    }

    /// The picker opened, or failed to: once it has, setup is finished, and
    /// its window closes after the lit keys were seen.
    pub(crate) fn tried(&mut self, opened: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.trying.is_none() || self.flow.step != Step::Done {
            return;
        }
        cx.notify();
        if !opened {
            self.trying = None;
            return;
        }
        if let Err(e) = self.model.update(cx, |m, cx| m.finish_onboarding(cx)) {
            self.trying = None;
            self.fail(e, cx);
            return;
        }
        cx.spawn_in(window, async move |this, cx| {
            cx.background_executor().timer(LIT).await;
            let _ = this.update_in(cx, |this, window, _| {
                // Unless they went back meanwhile.
                if this.trying.is_some() {
                    window.remove_window();
                }
            });
        })
        .detach();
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
            Step::Time => {
                let mut rows = vec![form.clock_row(cx)];
                rows.extend(form.rounding_rows(window, cx));
                rows
            }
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
                        Some(self.keycaps(keys, &theme)),
                        "Press it in any app to open Quarter. Try it now to finish setup.".into(),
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

    fn keycaps(&self, caps: Vec<Keycap>, theme: &Theme) -> AnyElement {
        let keys = keycaps(caps, self.held, self.trying, *theme);
        div().flex().gap_2().children(keys).into_any_element()
    }

    fn dots(&self, theme: &Theme, window: &mut Window, cx: &mut App) -> AnyElement {
        let idle = theme.text.opacity(0.2);
        div()
            .flex()
            .gap(px(6.))
            .children(Step::ALL.into_iter().map(|step| {
                let lit = transition(
                    ElementId::from(("dot", step.index())),
                    if step == self.flow.step { 1. } else { 0. },
                    motion::transition(ARRIVE),
                    window,
                    cx,
                );
                div().size(px(6.)).rounded_full().bg(dot_color(idle, theme.accent, lit))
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
fn centered(
    title: &'static str,
    keys: Option<AnyElement>,
    text: String,
    theme: &Theme,
) -> AnyElement {
    div()
        .flex_1()
        .flex()
        .flex_col()
        .items_center()
        .justify_center()
        .gap_4()
        .child(div().text_size(px(22.)).font_weight(FontWeight::SEMIBOLD).child(title))
        .children(keys)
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
        let reveal = form.reveal.clone();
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
        let content = div()
            .id(("step", step.index()))
            .flex_1()
            .min_h_0()
            .p_5()
            .flex()
            .flex_col()
            .gap_4()
            .children(self.rows(window, cx));
        let content = arrive(content, &self.flow, window, cx);

        div()
            .key_context("Settings Onboarding")
            .track_focus(&self.root_focus)
            .on_modifiers_changed(cx.listener(Self::modifiers_changed))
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
                    .child(self.dots(&theme, window, cx)),
            )
            .child(reveal.area(content, step.index(), window))
            .child(self.footer(cx))
            .child(self.form.read(cx).plan_notice(welcome))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::reveal::Reveal;
    use crate::settings::{AiKind, ProviderKind, Settings};
    use gpui::{TestAppContext, VisualTestContext};

    /// A step's scrolling area between a header and a footer, with a focused
    /// control far down in it.
    struct Host {
        flow: Flow,
        reveal: Reveal,
        focus: FocusHandle,
    }

    impl Render for Host {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let step = self.flow.step.index();
            let area = div()
                .id(("step", step))
                .debug_selector(|| "area".into())
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .child(div().h(px(2000.)).flex_none())
                .child(
                    div()
                        .debug_selector(|| "control".into())
                        .h(px(40.))
                        .flex_none()
                        .track_focus(&self.focus)
                        .child(self.reveal.marker(&self.focus, 0)),
                );
            let area = arrive(area, &self.flow, window, cx);
            div()
                .size_full()
                .flex()
                .flex_col()
                .child(self.reveal.area(area, step, window))
                .child(div().debug_selector(|| "footer".into()).h(px(44.)).flex_none())
        }
    }

    fn open(cx: &mut TestAppContext) -> (Entity<Host>, &mut VisualTestContext) {
        let (view, cx) = cx.add_window_view(|window, cx| {
            let focus = cx.focus_handle();
            focus.focus(window, cx);
            Host { flow: Flow::new(), reveal: Reveal::default(), focus }
        });
        cx.run_until_parked();
        (view, cx)
    }

    fn turn(view: &Entity<Host>, go: fn(&mut Flow), cx: &mut VisualTestContext) {
        view.update(cx, |v, cx| {
            go(&mut v.flow);
            cx.notify();
        });
        cx.run_until_parked();
    }

    /// Draws the frame `ms` later; false when none was asked for.
    fn frame(ms: u64, cx: &mut VisualTestContext) -> bool {
        cx.executor().advance_clock(Duration::from_millis(ms));
        let asked = cx.update(|window, cx| window.simulate_next_frame(cx)) > 0;
        cx.run_until_parked();
        asked
    }

    fn left(cx: &mut VisualTestContext) -> f32 {
        cx.debug_bounds("area").unwrap().left().into()
    }

    #[gpui::test]
    fn a_step_arrives_from_the_side_it_leads_to(cx: &mut TestAppContext) {
        let (view, cx) = open(cx);
        assert_eq!(left(cx), 0.);
        assert!(!frame(16, cx), "the first screen does not move");
        let footer = cx.debug_bounds("footer");

        turn(&view, Flow::back, cx);
        assert_eq!(left(cx), 0., "there is nothing before Welcome");

        turn(&view, Flow::next, cx);
        assert_eq!(left(cx), ARRIVE_FROM);
        assert!(frame(50, cx));
        assert!(left(cx) > 0. && left(cx) < ARRIVE_FROM, "{}", left(cx));
        assert_eq!(cx.debug_bounds("footer"), footer);
        frame(ARRIVE - 50, cx);
        assert_eq!(left(cx), 0.);
        frame(16, cx);
        assert!(!frame(16, cx), "it comes to rest");

        turn(&view, Flow::back, cx);
        assert_eq!(left(cx), -ARRIVE_FROM);
        frame(ARRIVE, cx);
        assert_eq!(left(cx), 0.);
    }

    #[gpui::test]
    fn turning_back_midway_starts_from_the_other_side(cx: &mut TestAppContext) {
        let (view, cx) = open(cx);
        turn(&view, Flow::next, cx);
        frame(50, cx);
        turn(&view, Flow::next, cx);
        assert_eq!(left(cx), ARRIVE_FROM);
        frame(50, cx);
        turn(&view, Flow::back, cx);
        assert_eq!(left(cx), -ARRIVE_FROM);
        // Two turns in one frame end on the same step.
        view.update(cx, |v, _| v.flow.next());
        turn(&view, Flow::back, cx);
        assert_eq!(left(cx), -ARRIVE_FROM);
        frame(ARRIVE, cx);
        assert_eq!(left(cx), 0.);
    }

    #[gpui::test]
    fn the_focused_control_is_in_view_as_its_step_arrives(cx: &mut TestAppContext) {
        let (view, cx) = open(cx);
        turn(&view, Flow::next, cx);
        let area = cx.debug_bounds("area").unwrap();
        let control = cx.debug_bounds("control").unwrap();
        assert!(control.top() >= area.top() && control.bottom() <= area.bottom());
        assert_eq!(control.left(), area.left(), "it only scrolls down");
        assert!(view.update_in(cx, |v, window, _| v.focus.is_focused(window)));
        frame(ARRIVE, cx);
        assert_eq!(cx.debug_bounds("control").unwrap().top(), control.top());
    }

    #[gpui::test]
    fn reduced_motion_shows_a_step_at_once(cx: &mut TestAppContext) {
        let (view, cx) = open(cx);
        cx.update(|_, cx| cx.set_reduce_motion(true));
        turn(&view, Flow::next, cx);
        assert_eq!(left(cx), 0.);
    }

    #[test]
    fn a_dot_turns_blue_without_other_colours() {
        for appearance in [gpui::WindowAppearance::Light, gpui::WindowAppearance::Dark] {
            let theme = Theme::for_appearance(appearance);
            let idle = theme.text.opacity(0.2);
            assert_eq!(dot_color(idle, theme.accent, 0.), idle);
            assert_eq!(dot_color(idle, theme.accent, 0.5).h, theme.accent.h);
            assert_eq!(dot_color(idle, theme.accent, 1.), theme.accent);
        }
    }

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
        assert_eq!(
            shortcut("cmd-shift-space", None),
            Shortcut::Ready(setup_keycaps("cmd-shift-space"))
        );
        assert_eq!(shortcut("", None), Shortcut::Unset);
        assert_eq!(shortcut("cmd-k", Some("taken")), Shortcut::Refused("taken".into()));
    }

    #[test]
    fn each_key_lights_as_it_goes_down() {
        let caps = setup_keycaps("cmd-shift-space");
        let labels: Vec<_> = caps.iter().map(|c| c.label.as_str()).collect();
        assert_eq!(labels, ["⌘", "⇧", "Space"]);
        let on = |held, trying| caps.iter().map(|c| lit(c, held, trying)).collect::<Vec<_>>();
        assert_eq!(on(Modifiers::none(), None), [false, false, false]);
        assert_eq!(on(Modifiers::command(), None), [true, false, false]);
        assert_eq!(on(Modifiers::command_shift(), None), [true, true, false]);
        assert_eq!(on(Modifiers::none(), Some(Try::Shortcut)), [true, true, true]);
        // Opened from the menu bar: no key was pressed.
        assert_eq!(on(Modifiers::none(), Some(Try::MenuBar)), [false, false, false]);
    }

    /// The shortcut's keys, and how far each was lit in the last frame.
    #[derive(Default)]
    struct Keys {
        held: Modifiers,
        trying: Option<Try>,
        lit: Vec<f32>,
        heights: Vec<f32>,
    }

    impl Render for Keys {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let caps = setup_keycaps("cmd-shift-space");
            let theme = Theme::for_appearance(gpui::WindowAppearance::Light);
            let keys = keycaps(caps, self.held, self.trying, theme);
            self.lit = keys.iter().map(|k| k.lit(window, cx)).collect();
            self.heights = keys.iter().map(|k| k.height(window, cx)).collect();
            div().children(keys)
        }
    }

    /// Draws the keys after `change`, without time passing.
    fn press(view: &Entity<Keys>, change: fn(&mut Keys), cx: &mut VisualTestContext) -> Vec<f32> {
        view.update(cx, |v, cx| {
            change(v);
            cx.notify();
        });
        cx.run_until_parked();
        view.update(cx, |v, _| v.lit.clone())
    }

    fn keys_after(ms: u64, view: &Entity<Keys>, cx: &mut VisualTestContext) -> Vec<f32> {
        frame(ms, cx);
        view.update(cx, |v, _| v.lit.clone())
    }

    fn between(lit: f32) -> bool {
        lit > 0. && lit < 1.
    }

    #[gpui::test]
    fn a_key_lights_at_once_and_fades_when_released(cx: &mut TestAppContext) {
        let (view, cx) = cx.add_window_view(|_, _| Keys::default());
        cx.run_until_parked();
        assert_eq!(view.update(cx, |v, _| v.lit.clone()), [0., 0., 0.]);
        assert!(!frame(16, cx), "nothing moves at first");

        assert_eq!(press(&view, |v| v.held = Modifiers::command(), cx), [1., 0., 0.]);
        assert!(!frame(500, cx), "a held key rests");
        assert_eq!(press(&view, |v| v.held = Modifiers::none(), cx), [1., 0., 0.]);
        let fading = keys_after(30, &view, cx)[0];
        assert!(between(fading), "{fading}");

        // Pressed again midway, then released: a whole fade.
        assert_eq!(press(&view, |v| v.held = Modifiers::command(), cx), [1., 0., 0.]);
        assert_eq!(press(&view, |v| v.held = Modifiers::none(), cx), [1., 0., 0.]);
        assert_eq!(keys_after(30, &view, cx)[0], fading);
        assert_eq!(keys_after(KEY_FADE - 30, &view, cx), [0., 0., 0.]);
        frame(16, cx);
        assert!(!frame(16, cx), "it comes to rest");
    }

    #[gpui::test]
    fn the_last_key_lights_when_the_shortcut_fires(cx: &mut TestAppContext) {
        let (view, cx) = cx.add_window_view(|_, _| Keys::default());
        press(&view, |v| v.held = Modifiers::command_shift(), cx);
        // The picker takes the keyboard before the next frame.
        let fire = |v: &mut Keys| {
            v.held = Modifiers::none();
            v.trying = Some(Try::Shortcut);
        };
        assert_eq!(press(&view, fire, cx), [1., 1., 0.]);
        // The last one lights as its turn to hop comes.
        assert_eq!(keys_after(100, &view, cx), [1., 1., 0.]);
        assert!(between(keys_after(30, &view, cx)[2]));
        assert_eq!(keys_after(90, &view, cx), [1., 1., 1.]);
    }

    #[gpui::test]
    fn keys_light_in_turn_when_none_was_seen_held(cx: &mut TestAppContext) {
        let (view, cx) = cx.add_window_view(|_, _| Keys::default());
        cx.run_until_parked();
        let fire = |v: &mut Keys| v.trying = Some(Try::Shortcut);
        assert_eq!(press(&view, fire, cx), [0., 0., 0.]);
        let lit = keys_after(70, &view, cx);
        assert!(lit[0] > lit[1] && between(lit[1]) && lit[2] == 0., "{lit:?}");

        // The picker failed to open: they go back from where they are.
        assert_eq!(press(&view, |v| v.trying = None, cx), lit);
        assert_eq!(keys_after(KEY_FADE, &view, cx), [0., 0., 0.]);
    }

    #[gpui::test]
    fn every_key_hops_in_turn_even_when_held(cx: &mut TestAppContext) {
        let (view, cx) = cx.add_window_view(|_, _| Keys::default());
        let heights = |cx: &mut VisualTestContext| view.update(cx, |v, _| v.heights.clone());
        press(&view, |v| v.held = Modifiers::command_shift(), cx);
        frame(100, cx);
        assert_eq!(heights(cx), [0., 0., 0.], "only the whole shortcut makes them hop");

        let fire = |v: &mut Keys| {
            v.held = Modifiers::none();
            v.trying = Some(Try::Shortcut);
        };
        press(&view, fire, cx);
        frame(80, cx);
        let up = heights(cx);
        assert!(up[0] > up[1] && up[1] > 0. && up[2] == 0., "{up:?}");
        frame(50, cx);
        assert!(heights(cx)[0] > KEY_HEIGHT * 0.95, "the first is at the top halfway");
        let left = hopping(3) - Duration::from_millis(130);
        frame(left.as_millis() as u64, cx);
        assert_eq!(heights(cx), [0., 0., 0.], "all are down when the picker opens");
        frame(16, cx);
        assert!(!frame(16, cx), "they hop once");
        assert!(hopping(5) < Duration::from_millis(500), "with every modifier too");
    }

    #[gpui::test]
    fn reduced_motion_lights_and_darkens_keys_at_once(cx: &mut TestAppContext) {
        let (view, cx) = cx.add_window_view(|_, _| Keys::default());
        cx.update(|_, cx| cx.set_reduce_motion(true));
        assert_eq!(press(&view, |v| v.trying = Some(Try::Shortcut), cx), [1., 1., 1.]);
        assert_eq!(view.update(cx, |v, _| v.heights.clone()), [0., 0., 0.]);
        assert_eq!(press(&view, |v| v.trying = None, cx), [0., 0., 0.]);
    }

    #[test]
    fn a_key_is_legible_while_it_fades() {
        for appearance in [gpui::WindowAppearance::Light, gpui::WindowAppearance::Dark] {
            let theme = Theme::for_appearance(appearance);
            assert_eq!(key_colors(&theme, 0.), (theme.surface, theme.border, theme.text));
            let (fill, border, text) = key_colors(&theme, 1.);
            assert_eq!((fill, border.a, text), (theme.accent_fill, 0., gpui::white()));
            for step in 0..=100 {
                let (fill, _, text) = key_colors(&theme, step as f32 / 100.);
                let ratio = crate::theme::contrast(text, fill);
                assert!(ratio >= 3.5, "{appearance:?} {step}%: {ratio:.2}:1");
            }
        }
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
            twelve_hour: false,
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
        assert_eq!(after(Step::Time), Settings { align_minutes: 15, twelve_hour: false, ..d() });
        assert_eq!(after(Step::Ai), Settings { ai: AiKind::ApiKey, ..d() });
        assert_eq!(after(Step::Context), Settings { context_enabled: true, ..d() });
        assert_eq!(after(Step::Done), d());
    }
}
