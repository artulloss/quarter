//! The settings themselves, without a window around them: the draft, its
//! fields and rows, and saving. Settings (`settings_view.rs`) and first-launch
//! setup (`onboarding.rs`) each hold one and show parts of it.
//!
//! The host window handles the actions and passes in the fields it shows, in
//! tab order, whenever focus is involved.

use std::cell::Cell;

use gpui::{
    AnyElement, App, Bounds, ContentMask, Context, Entity, FocusHandle, Focusable, FontWeight,
    Role, SharedString, Subscription, Toggled, WeakEntity, Window, accesskit, canvas, div,
    prelude::*, px,
};
use gpui_kit::base::{Disableable as _, Presence, transition};
use gpui_kit::component::button::{Button, ButtonVariants as _};
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Sizable as _, Size};
use quarter_core::context::{Ordering, Target};
use quarter_core::{MINUTE, RoundingMode, RoundingPolicy};
use quarter_platform::login_item::{self, LoginItemStatus};
use quarter_platform::notify::{self, Permission};
use quarter_storage::ExclusionKind;
use quarter_teamwork::{TeamworkProvider, normalize_site};

use crate::a11y::Spoken as _;
use crate::model::AppModel;
use crate::motion;
use crate::reveal::Reveal;
use crate::settings::{
    self, ALIGN_INCREMENTS, AiKind, DEFAULT_EMAIL_PROMPT, INCREMENTS, POLL_SECS, ProviderKind,
    REMIND_MINUTES, RETENTION_DAYS, Settings,
};
use crate::settings_view::{
    CHOICE_CONTEXT, ChatGptSignIn, DismissNotice, ManageUsage, NOTICE_CONTEXT,
};
use crate::text_input::{InputChanged, InputColors, TextInput};
use crate::theme::{Ellipsize, Theme};

const MODES: [RoundingMode; 3] = [RoundingMode::Nearest, RoundingMode::Up, RoundingMode::Down];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Field {
    Provider,
    Site,
    ApiKey,
    Increment,
    Mode,
    ConsolidateShort,
    Align,
    AskDescription,
    AutoSubmit,
    WeekStart,
    Clock,
    ReviewView,
    DiffView,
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

/// Provider, and what the chosen one needs.
pub(crate) fn provider_fields(d: &Settings) -> Vec<Field> {
    let mut f = vec![Field::Provider];
    if d.provider == ProviderKind::Teamwork {
        f.extend([Field::Site, Field::ApiKey]);
    }
    f
}

/// How tracked time is rounded.
pub(crate) fn rounding_fields(d: &Settings) -> Vec<Field> {
    let mut f = vec![Field::Increment, Field::Mode];
    if d.rounding.rounds_up() {
        f.push(Field::ConsolidateShort);
    }
    if d.provider != ProviderKind::Local {
        f.push(Field::Align);
    }
    f
}

/// The time settings that are not about rounding.
pub(crate) fn other_time_fields(d: &Settings) -> Vec<Field> {
    let mut f = vec![Field::AskDescription];
    if d.provider != ProviderKind::Local {
        f.push(Field::AutoSubmit);
    }
    f.extend([Field::WeekStart, Field::Clock, Field::ReviewView, Field::DiffView]);
    f
}

pub(crate) fn ai_fields(d: &Settings) -> Vec<Field> {
    let mut f = vec![Field::Ai];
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
    f
}

/// Context awareness, without its exclusions.
pub(crate) fn context_choice_fields(d: &Settings) -> Vec<Field> {
    let mut f = Vec::new();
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
            f.push(Field::ContextPoll);
        }
    }
    f
}

/// The providers on offer. First-launch setup leaves out mock data, except
/// for someone already using it (`saved`).
pub(crate) fn provider_choices(saved: ProviderKind, onboarding: bool) -> Vec<ProviderKind> {
    ProviderKind::ALL
        .into_iter()
        .filter(|k| !onboarding || *k != ProviderKind::Mock || saved == ProviderKind::Mock)
        .collect()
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

pub(crate) struct SettingsForm {
    this: WeakEntity<Self>,
    model: Entity<AppModel>,
    /// Shown by first-launch setup, not by Settings.
    onboarding: bool,
    pub(crate) draft: Settings,
    /// What the draft started from or was last saved as (see [`unsaved`]).
    saved: Settings,
    site: Entity<TextInput>,
    api_key: Entity<TextInput>,
    openai_key: Entity<TextInput>,
    ai_model: Entity<TextInput>,
    email_prompt: Entity<TextInput>,
    exclude_value: Entity<TextInput>,
    exclude_kind: ExclusionKind,
    /// The AI whose rows are shown, or were last: they are still there while
    /// they close.
    ai_shown: Cell<AiKind>,
    /// The first-sign-in notice (see [`Self::plan_notice`]).
    pub(crate) notice_focus: FocusHandle,
    /// Focus handles for the choice fields (text fields use their input's).
    choice_focus: [(Field, FocusHandle); 32],
    /// Open at login as the system reports it, and as edited here. Kept by
    /// macOS (System Settings › Login Items), not in our database.
    login_status: LoginItemStatus,
    login: bool,
    /// A dropdown menu is open and has the keyboard.
    pub(crate) menu_open: bool,
    /// For the host's scrolling part, which has the rows.
    pub(crate) reveal: Reveal,
    /// Result of the last save: (text, is_error).
    pub(crate) message: Option<(String, bool)>,
    pub(crate) theme: Theme,
    _subscriptions: Vec<Subscription>,
}

impl SettingsForm {
    pub(crate) fn new(
        model: Entity<AppModel>,
        onboarding: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        crate::kit::ensure_init(cx);
        crate::kit::sync_theme(window.appearance(), cx);
        let theme = Theme::for_appearance(window.appearance());
        let draft = model.read(cx).settings.clone();
        let colors = input_colors(&theme);
        let site = cx.new(|cx| {
            let mut input =
                TextInput::new("yourcompany  (or yourcompany.eu.teamwork.com)", colors, cx)
                    .labelled("Teamwork site");
            input.set_text(&draft.teamwork_site, cx);
            input
        });
        let api_key = cx.new(|cx| {
            TextInput::new(key_placeholder(&draft.teamwork_site), colors, cx)
                .masked()
                .labelled("Teamwork API key")
        });
        let choice_focus = [
            (Field::Provider, cx.focus_handle()),
            (Field::Increment, cx.focus_handle()),
            (Field::Mode, cx.focus_handle()),
            (Field::ConsolidateShort, cx.focus_handle()),
            (Field::Align, cx.focus_handle()),
            (Field::AskDescription, cx.focus_handle()),
            (Field::AutoSubmit, cx.focus_handle()),
            (Field::WeekStart, cx.focus_handle()),
            (Field::Clock, cx.focus_handle()),
            (Field::ReviewView, cx.focus_handle()),
            (Field::DiffView, cx.focus_handle()),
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
        let openai_key = cx.new(|cx| {
            TextInput::new(openai_key_placeholder(), colors, cx).masked().labelled("OpenAI API key")
        });
        let ai_model = cx.new(|cx| {
            let mut input = TextInput::new("Default", colors, cx).labelled("AI model");
            input.set_text(&draft.ai_model, cx);
            input
        });
        let email_prompt = cx.new(|cx| {
            let mut input = TextInput::new("Default prompt", colors, cx)
                .multiline()
                .labelled("Email AI prompt");
            input.set_text(draft.email_prompt(), cx);
            input
        });
        let exclude_value = cx.new(|cx| {
            TextInput::new("e.g. bank.com, com.example.App, personal", colors, cx)
                .labelled("Never observe")
        });
        let login_status = login_item::status();
        let subscriptions = vec![
            // Notification permission may have changed in System Settings.
            // So may Accessibility, which the rows read as they are drawn.
            cx.observe_window_activation(window, |_, window, cx| {
                if window.is_window_active() {
                    notify::check_permission();
                    cx.notify();
                }
            }),
            cx.observe(&model, |this, model, cx| {
                follow(&mut this.draft, &mut this.saved, &model.read(cx).settings);
                cx.notify();
            }),
            // Enables or disables "Get API key…".
            cx.subscribe(&site, |_, _, _: &InputChanged, cx| cx.notify()),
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
        ];
        Self {
            this: cx.weak_entity(),
            model,
            onboarding,
            saved: draft.clone(),
            ai_shown: Cell::new(draft.ai),
            draft,
            site,
            api_key,
            openai_key,
            ai_model,
            email_prompt,
            exclude_value,
            exclude_kind: ExclusionKind::Host,
            notice_focus: cx.focus_handle(),
            choice_focus,
            login_status,
            login: login_status != LoginItemStatus::Disabled,
            menu_open: false,
            reveal: Reveal::default(),
            message: None,
            theme,
            _subscriptions: subscriptions,
        }
    }

    pub(crate) fn handle(&self, field: Field, cx: &App) -> FocusHandle {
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

    /// Which of the host's `fields` holds focus.
    pub(crate) fn focused(&self, fields: &[Field], window: &Window, cx: &App) -> Option<Field> {
        fields.iter().copied().find(|f| self.handle(*f, cx).contains_focused(window, cx))
    }

    /// Moves focus through the host's `fields`, around at the ends.
    pub(crate) fn move_focus(
        &self,
        fields: &[Field],
        delta: isize,
        window: &mut Window,
        cx: &mut App,
    ) {
        if fields.is_empty() {
            return;
        }
        let current =
            self.focused(fields, window, cx).and_then(|f| fields.iter().position(|x| *x == f));
        let next = match current {
            Some(i) => (i as isize + delta).rem_euclid(fields.len() as isize) as usize,
            None => 0,
        };
        self.handle(fields[next], cx).focus(window, cx);
    }

    fn providers(&self, cx: &App) -> Vec<ProviderKind> {
        provider_choices(self.model.read(cx).settings.provider, self.onboarding)
    }

    /// The values of a choice field, or `None` for a text field.
    fn options(&self, field: Field, cx: &App) -> Option<Options> {
        let d = &self.draft;
        let on_off = |on| Options::two(on, "On", "Off");
        let minutes = |n: i64| format!("{n} minutes");
        let infer = |on| Options::two(on, "Infer with AI", "Leave empty");
        Some(match field {
            Field::Provider => Options::new(&self.providers(cx), d.provider, |p| p.label()),
            Field::Increment => {
                Options::new(INCREMENTS, d.rounding.increment_ms / MINUTE, |n| match n {
                    0 => "Off".to_string(),
                    n => format!("{n} min"),
                })
            }
            Field::Mode => Options::new(&MODES, d.rounding.mode, settings::mode_label),
            Field::ConsolidateShort => on_off(d.consolidate_short),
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
            Field::ReviewView => Options::two(d.review_timeline, "Timeline", "Table"),
            Field::DiffView => Options::two(d.diff_timeline, "Timeline", "Table"),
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
        let providers = self.providers(cx);
        let d = &mut self.draft;
        match field {
            Field::Provider => d.provider = providers[ix],
            Field::Increment => {
                d.rounding = RoundingPolicy { increment_ms: INCREMENTS[ix] * MINUTE, ..d.rounding };
            }
            Field::Mode => d.rounding.mode = MODES[ix],
            Field::ConsolidateShort => d.consolidate_short = yes,
            Field::Align => d.align_minutes = ALIGN_INCREMENTS[ix],
            Field::AskDescription => d.ask_description = yes,
            Field::AutoSubmit => d.auto_submit = yes,
            Field::WeekStart => d.week_starts_monday = yes,
            Field::Clock => d.twelve_hour = yes,
            Field::ReviewView => d.review_timeline = yes,
            Field::DiffView => d.diff_timeline = yes,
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

    pub(crate) fn cycle(&mut self, field: Field, delta: isize, cx: &mut Context<Self>) {
        if let Some(o) = self.options(field, cx) {
            let n = o.labels.len() as isize;
            self.choose(field, (o.current as isize + delta).rem_euclid(n) as usize, cx);
        }
    }

    /// The draft with what is typed in the text fields, without the keys.
    pub(crate) fn values(&self, cx: &App) -> Settings {
        Settings {
            teamwork_site: self.site.read(cx).text().trim().to_string(),
            ai_model: self.ai_model.read(cx).text().trim().to_string(),
            email_ai_prompt: self.email_prompt.read(cx).text().trim().to_string(),
            ..self.draft.clone()
        }
    }

    /// Whether Save would change anything, on any tab. What is typed in the
    /// key fields counts; an exclusion's kind does not without its value.
    pub(crate) fn has_unsaved(&self, cx: &App) -> bool {
        let typed =
            [&self.api_key, &self.openai_key, &self.exclude_value].map(|i| typed(i, cx).is_some());
        let login = self.login != (self.login_status != LoginItemStatus::Disabled);
        login || typed.contains(&true) || unsaved(&self.saved, &self.values(cx))
    }

    /// Whether the unsaved changes are to the provider or its credentials.
    pub(crate) fn connection_edited(&self, cx: &App) -> bool {
        let new = self.values(cx);
        new.provider != self.saved.provider
            || new.teamwork_site != self.saved.teamwork_site.trim()
            || self.typed_api_key(cx).is_some()
    }

    /// The Teamwork key typed, if any.
    pub(crate) fn typed_api_key(&self, cx: &App) -> Option<String> {
        typed(&self.api_key, cx)
    }

    /// The OpenAI key typed, if any.
    pub(crate) fn typed_openai_key(&self, cx: &App) -> Option<String> {
        typed(&self.openai_key, cx)
    }

    /// Puts `saved` in the text fields for the provider and AI, and empties
    /// both key fields.
    pub(crate) fn reset_text(&mut self, saved: &Settings, cx: &mut Context<Self>) {
        for (input, text) in [
            (&self.site, saved.teamwork_site.as_str()),
            (&self.ai_model, saved.ai_model.as_str()),
            (&self.api_key, ""),
            (&self.openai_key, ""),
        ] {
            input.update(cx, |i, cx| i.set_text(text, cx));
        }
        cx.notify();
    }

    /// The Teamwork connection as typed, to check before saving it. `None`
    /// with another provider.
    pub(crate) fn check_connection(&self, cx: &App) -> Option<Result<TeamworkProvider, String>> {
        (self.draft.provider == ProviderKind::Teamwork).then(|| {
            settings::teamwork_provider(
                self.site.read(cx).text(),
                self.api_key.read(cx).text(),
                settings::stored_teamwork_key,
                "the fields above",
            )
        })
    }

    /// Saves the whole draft and what was typed.
    pub(crate) fn commit(&mut self, cx: &mut Context<Self>) -> Result<(), String> {
        let mut new = self.values(cx);
        // Paused and resumed at once, here and in the Task Picker.
        new.context_paused = self.model.read(cx).settings.context_paused;
        let exclude = self.exclude_value.read(cx).text().trim().to_string();
        if !exclude.is_empty() {
            let kind = self.exclude_kind;
            self.model.update(cx, |m, cx| m.exclude_context(kind, &exclude, cx));
            self.exclude_value.update(cx, |i, cx| i.set_text("", cx));
        }
        let (api_key, openai_key) = (self.typed_api_key(cx), self.typed_openai_key(cx));
        self.store(new.clone(), api_key, openai_key, cx)?;
        self.draft = new;
        Ok(())
    }

    /// Saves `new` and the keys given, and empties the fields of those keys.
    pub(crate) fn store(
        &mut self,
        new: Settings,
        api_key: Option<String>,
        openai_key: Option<String>,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if let Some(openai_key) = openai_key {
            self.model.update(cx, |m, _| m.save_openai_key(&openai_key))?;
            self.openai_key.update(cx, |i, cx| {
                i.set_text("", cx);
                i.set_placeholder(openai_key_placeholder(), cx);
            });
        }
        let had_key = api_key.is_some();
        let site = new.teamwork_site.clone();
        self.model.update(cx, |m, cx| {
            m.ai_state.message = None;
            m.apply_settings(new.clone(), api_key, cx)
        })?;
        self.saved = new;
        if had_key {
            let placeholder = key_placeholder(&site);
            self.api_key.update(cx, |i, cx| {
                i.set_text("", cx);
                i.set_placeholder(placeholder, cx);
            });
        }
        Ok(())
    }

    /// [`Self::commit`], then the login item; the result goes to `message`.
    /// Returns whether all of it was saved.
    pub(crate) fn save_with_login(&mut self, cx: &mut Context<Self>) -> bool {
        let result = self.commit(cx).and_then(|()| self.apply_login_item());
        let saved = result.is_ok();
        self.message = Some(match result {
            Ok(()) => ("Saved".into(), false),
            Err(e) => (e, true),
        });
        cx.notify();
        saved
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

    /// Signs in with ChatGPT; signs out when already signed in, cancels a
    /// sign-in that is waiting for the browser.
    pub(crate) fn sign_in_chatgpt(&mut self, cx: &mut Context<Self>) {
        self.message = None;
        self.model.update(cx, |m, cx| {
            let declined = settings::chatgpt_credentials().is_some_and(|c| !c.plan_granted());
            if m.ai_state.signing_in.is_some() || m.ai_state.account.is_none() || declined {
                m.chatgpt_sign_in(declined, cx);
            } else {
                m.chatgpt_sign_out(cx);
            }
        });
        self.draft.ai = AiKind::ChatGpt;
        cx.notify();
    }

    /// Tests the AI choice as shown, saved or not.
    pub(crate) fn test_ai(&mut self, cx: &mut Context<Self>) {
        self.message = None;
        let mut draft = self.draft.clone();
        draft.ai_model = self.ai_model.read(cx).text().trim().to_string();
        self.model.update(cx, |m, cx| m.test_ai(&draft, cx));
    }

    /// Closes the notice and goes back to the AI choice behind it.
    pub(crate) fn dismiss_notice(&self, window: &mut Window, cx: &mut App) {
        self.model.update(cx, |m, cx| {
            m.ai_state.welcome = false;
            cx.notify();
        });
        self.handle(Field::Ai, cx).focus(window, cx);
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
                d.child(
                    div()
                        .id(SharedString::from(format!("help-{label}")))
                        .says(h.clone())
                        .pl(px(132.))
                        .text_size(px(11.))
                        .text_color(theme.faint)
                        .child(h),
                )
            })
            .into_any_element()
    }

    /// The rows that a choice opens, which `rows` makes. `fields` are those
    /// in it that can have the keyboard.
    fn opened(
        &self,
        id: &'static str,
        open: bool,
        fields: &[Field],
        rows: fn(&Self, &Window, &App) -> Vec<AnyElement>,
        window: &Window,
        cx: &App,
    ) -> AnyElement {
        let this = self.this.clone();
        Opened {
            id,
            open,
            focused: self.focused(fields, window, cx).is_some(),
            rows: Box::new(move |window, cx| {
                this.upgrade().map(|form| rows(form.read(cx), window, cx)).unwrap_or_default()
            }),
        }
        .into_any_element()
    }

    /// A dropdown of the field's values. ←/→/space step through them without
    /// opening it.
    fn choice(&self, name: &'static str, field: Field, cx: &App) -> AnyElement {
        let Some(Options { labels, current }) = self.options(field, cx) else {
            return div().into_any_element();
        };
        let handle = self.handle(field, cx);
        let this = self.this.clone();
        let open = self.this.clone();
        let marker = self.reveal.marker(&handle, 0);
        let button = Button::new(SharedString::from(format!("{field:?}")))
            .key_context(CHOICE_CONTEXT)
            .track_focus(&handle)
            .h(px(28.))
            .label(labels[current].clone())
            .role(Role::ComboBox)
            .accessibility_label(name)
            .accessibility_value(labels[current].clone())
            .dropdown_caret(true)
            .on_click(crate::a11y::press)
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
            });
        div().child(button).child(marker).into_any_element()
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
        self.row(label, self.switch(label, field, false, window, cx), help)
    }

    /// The switch of an on/off field.
    fn switch(
        &self,
        label: &'static str,
        field: Field,
        disabled: bool,
        window: &Window,
        cx: &App,
    ) -> AnyElement {
        let on = self.options(field, cx).is_some_and(|o| o.current == 0);
        let handle = self.handle(field, cx);
        let focused = handle.contains_focused(window, cx);
        let this = self.this.clone();
        div()
            .flex()
            .child(
                // This has the keyboard focus, so it is the switch VoiceOver
                // reads. Pressing it clicks the one drawn inside.
                div()
                    .id(SharedString::from(format!("{field:?}-switch")))
                    .role(Role::Switch)
                    .aria_label(label)
                    .aria_toggled(if on { Toggled::True } else { Toggled::False })
                    .dimmed(disabled)
                    .on_a11y_action(accesskit::Action::Click, {
                        let this = this.clone();
                        move |_, _, cx| {
                            if !disabled {
                                let ix = usize::from(on);
                                this.update(cx, |this, cx| this.choose(field, ix, cx)).ok();
                            }
                        }
                    })
                    .key_context(CHOICE_CONTEXT)
                    .track_focus(&handle)
                    .child(self.reveal.marker(&handle, 0))
                    .p(px(1.))
                    .rounded_full()
                    .border_1()
                    .border_color(if focused {
                        self.theme.accent
                    } else {
                        gpui::transparent_black()
                    })
                    .child(
                        div().id("drawn").unspoken().child(
                            Switch::new(SharedString::from(format!("{field:?}")))
                                .checked(on)
                                .disabled(disabled)
                                .tab_stop(false)
                                .on_click(move |on, window, cx| {
                                    let ix = usize::from(!*on);
                                    this.update(cx, |this, cx| this.choose(field, ix, cx)).ok();
                                    // The click focused the one drawn inside.
                                    handle.focus(window, cx);
                                }),
                        ),
                    ),
            )
            .into_any_element()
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
            .child(self.reveal.marker(&input.focus_handle(cx), 0))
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
            .child(self.reveal.marker(&input.focus_handle(cx), 0))
            .into_any_element()
    }

    pub(crate) fn ai_rows(&self, window: &Window, cx: &App) -> Vec<AnyElement> {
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
        rows.push(self.row("AI", self.choice("AI", Field::Ai, cx), Some(help)));
        let open = !matches!(d.ai, AiKind::Off | AiKind::Apple);
        if open {
            self.ai_shown.set(d.ai);
        }
        let fields = &ai_fields(d)[1..];
        rows.push(self.opened("ai-rows", open, fields, Self::ai_opened, window, cx));
        rows
    }

    /// What the AI in `ai_shown` needs.
    fn ai_opened(&self, window: &Window, cx: &App) -> Vec<AnyElement> {
        let mut rows = Vec::new();
        let help = if self.ai_shown.get() == AiKind::ChatGpt {
            let state = &self.model.read(cx).ai_state;
            rows.push(self.row(
                "ChatGPT",
                self.chatgpt_button(state.account.clone(), state.signing_in.is_some(), cx),
                None,
            ));
            rows.push(self.row(
                "At plan limit",
                self.choice("At plan limit", Field::AiFallback, cx),
                Some("Plus shares one 5-hour limit across apps".into()),
            ));
            let open = self.draft.ai_fallback;
            let fields = [Field::AiKey];
            rows.push(self.opened("ai-key", open, &fields, Self::ai_key_rows, window, cx));
            "Empty = the first model your plan offers".into()
        } else {
            rows.extend(self.ai_key_rows(window, cx));
            format!("Empty = {}", quarter_ai::openai::DEFAULT_MODEL)
        };
        rows.push(self.row("Model", self.text_field(&self.ai_model, window, cx), Some(help)));
        rows
    }

    fn ai_key_rows(&self, window: &Window, cx: &App) -> Vec<AnyElement> {
        // In a browser any script on the page could use the key.
        let help = cfg!(target_family = "wasm")
            .then(|| "Use a restricted key: any script on this site could use it".into());
        vec![self.row("OpenAI API key", self.text_field(&self.openai_key, window, cx), help)]
    }

    pub(crate) fn email_rows(&self, window: &Window, cx: &App) -> Vec<AnyElement> {
        let d = &self.draft;
        let mut rows = Vec::new();
        if d.ai == AiKind::Off {
            rows.push(
                text(
                    "email-needs-ai",
                    match crate::keymap::label("settings.tab_ai", cx).as_str() {
                        "" => "Turn on AI in the AI tab to draft tasks from emails".to_string(),
                        k => format!("Turn on AI in the AI tab to draft tasks from emails  {k}"),
                    },
                )
                .text_color(self.theme.muted)
                .into_any_element(),
            );
        } else {
            rows.push(self.row(
                "Email AI draft",
                self.choice("Email AI draft", Field::EmailAutoDraft, cx),
                Some("New Task from Email: clean up the name and description with AI".into()),
            ));
            rows.push(self.row(
                "Email due date",
                self.choice("Email due date", Field::EmailDue, cx),
                Some("Filled in by the AI draft when the email sets a deadline".into()),
            ));
            rows.push(self.row(
                "Email estimate",
                self.choice("Email estimate", Field::EmailEstimate, cx),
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

    /// One-time notice after the first ChatGPT sign-in. The host handles the
    /// actions, and always draws this, so that the notice can fade out.
    pub(crate) fn plan_notice(&self, open: bool) -> impl IntoElement + use<> {
        PlanNotice { open, focus: self.notice_focus.clone(), theme: self.theme }
    }

    pub(crate) fn button(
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
            .id(SharedString::from(format!("section-{title}")))
            .role(Role::Heading)
            .aria_label(title.to_string())
            .pt_2()
            .text_size(px(12.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(self.theme.muted)
            .child(title.to_string())
            .into_any_element()
    }

    /// The choices of context awareness, saved like any setting, and in
    /// Settings what [`Self::context_manage_rows`] adds.
    pub(crate) fn context_choice_rows(&self, window: &Window, cx: &App) -> Vec<AnyElement> {
        let theme = self.theme;
        let d = &self.draft;
        let mut rows = Vec::new();
        if !quarter_platform::context::supported() {
            rows.push(
                text("no-context", "Context awareness is not available on this platform yet")
                    .text_color(theme.muted)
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
        let mut fields = context_choice_fields(d).split_off(1);
        fields.extend([Field::ExcludeKind, Field::ExcludeValue]);
        let open = d.context_enabled;
        rows.push(self.opened("context-rows", open, &fields, Self::context_opened, window, cx));
        rows
    }

    /// What turning on context awareness opens.
    fn context_opened(&self, window: &Window, cx: &App) -> Vec<AnyElement> {
        let d = &self.draft;
        let model = self.model.read(cx);
        let mut rows = Vec::new();
        rows.push(self.row(
            "Task order",
            self.choice("Task order", Field::TaskOrdering, cx),
            Some(match d.task_ordering {
                Ordering::MostRecent => "The picker lists recently tracked tasks first".into(),
                Ordering::Smart => {
                    "Tasks your current app, site, task page or workspace points to come first (◆)".into()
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
                _ => "Site of the active tab, or the task whose page it shows, in Safari and Chromium browsers (asks once per browser)"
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
        let open = d.context_titles && !trusted;
        rows.push(self.opened("titles-rows", open, &[], Self::titles_rows, window, cx));
        rows.push(self.toggle_row(
            "Activity timeline",
            Field::ContextTimeline,
            window,
            cx,
            Some("Learns projects from tracked activity and helps Review Time".into()),
        ));
        let open = d.context_timeline;
        let fields = [Field::ContextRetention, Field::ReviewSuggestions];
        rows.push(self.opened("timeline-rows", open, &fields, Self::timeline_rows, window, cx));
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
        let (open, fields) = (d.remind_enabled, [Field::RemindAfter]);
        rows.push(self.opened("remind-rows", open, &fields, Self::remind_rows, window, cx));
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
                        "When you work on another project, or open another task's page, while tracking"
                    }
                    .into(),
                ),
            ),
        );
        let (open, fields) = (d.remind_switch_enabled, [Field::RemindSwitchAfter]);
        rows.push(self.opened("switch-rows", open, &fields, Self::switch_rows, window, cx));
        let ask = self.onboarding && model.reminder.permission == Permission::NotAsked;
        let open = reminding && (ask || denied);
        rows.push(self.opened("notify-rows", open, &[], Self::notify_rows, window, cx));
        rows.push(self.row(
            "Check every",
            self.choice("Check every", Field::ContextPoll, cx),
            Some("App switches are noticed at once; this catches tab changes".into()),
        ));
        if !self.onboarding {
            rows.extend(self.context_manage_rows(window, cx));
        }
        rows
    }

    fn titles_rows(&self, _: &Window, _: &App) -> Vec<AnyElement> {
        let button = self.button("grant-ax", "Open System Settings…", |_| {
            quarter_platform::context::request_accessibility()
        });
        vec![self.row("", button, None)]
    }

    fn timeline_rows(&self, window: &Window, cx: &App) -> Vec<AnyElement> {
        vec![
            self.row(
                "Keep history for",
                self.choice("Keep history for", Field::ContextRetention, cx),
                Some(
                    "Tracked learning uses this history; explicit choices remain until forgotten"
                        .into(),
                ),
            ),
            self.toggle_row(
                "Suggest entries in Review Time",
                Field::ReviewSuggestions,
                window,
                cx,
                Some("For time that looks untracked or filed under the wrong project".into()),
            ),
        ]
    }

    fn remind_rows(&self, _: &Window, cx: &App) -> Vec<AnyElement> {
        let label = "Remind after";
        vec![self.row(label, self.choice(label, Field::RemindAfter, cx), None)]
    }

    fn switch_rows(&self, _: &Window, cx: &App) -> Vec<AnyElement> {
        let label = "Switch reminder after";
        vec![self.row(label, self.choice(label, Field::RemindSwitchAfter, cx), None)]
    }

    /// Asks for notifications, or leads to where they were turned off.
    fn notify_rows(&self, _: &Window, cx: &App) -> Vec<AnyElement> {
        let denied = self.model.read(cx).reminder.permission == Permission::Denied;
        let button = if self.onboarding && !denied {
            self.button("allow-notifications", "Allow notifications…", |_| {
                notify::request_permission()
            })
        } else {
            self.button("notify-settings", "Open System Settings…", |_| {
                notify::open_system_settings()
            })
        };
        vec![self.row("", button, None)]
    }

    /// What applies at once: status, history, learned associations and
    /// exclusions.
    fn context_manage_rows(&self, window: &Window, cx: &App) -> Vec<AnyElement> {
        let mut rows = Vec::new();
        let theme = self.theme;
        let model = self.model.read(cx);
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
                    .child(text("context-status", status).flex_1().min_w_0().ellipsize())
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
                    .child(
                        text(
                            "context-history",
                            match count {
                                0 => "No activity recorded".to_string(),
                                1 => "1 stretch of activity".to_string(),
                                n => format!("{n} stretches of activity"),
                            },
                        )
                        .flex_1()
                        .min_w_0(),
                    )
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
                text(
                    "nothing-learned",
                    "Track time while working or start tasks from the picker to teach Quarter \
                     which project a context belongs to. ⌘P in the picker pins the current \
                     context to a task.",
                )
                .text_size(px(12.))
                .text_color(theme.faint)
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
                            .child(
                                text(id("learned"), format!("{} → {target}", a.key.value))
                                    .ellipsize(),
                            )
                            .child(
                                text(
                                    id("detail"),
                                    format!("{} · {level} · {detail}", a.key.kind.label()),
                                )
                                .text_size(px(11.))
                                .text_color(theme.faint)
                                .ellipsize(),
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
                        text(
                            ("excluded", i as u64),
                            format!("{value}  ·  {}", exclude_kind_label(kind)),
                        )
                        .flex_1()
                        .min_w_0()
                        .ellipsize(),
                    )
                    .child(self.button(("unexclude", i as u64), "Remove", move |cx| {
                        m.update(cx, |m, cx| m.remove_exclusion(kind, &v, cx))
                    }))
                    .into_any_element(),
            );
        }
        rows.push(self.row("Exclude", self.choice("Exclude", Field::ExcludeKind, cx), None));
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

    pub(crate) fn provider_rows(&self, window: &Window, cx: &App) -> Vec<AnyElement> {
        let d = &self.draft;
        let teamwork = d.provider == ProviderKind::Teamwork;
        let provider_help = match d.provider {
            ProviderKind::Mock => Some("Generated data for trying things out".into()),
            ProviderKind::Local => {
                Some("Track time against projects and tasks saved on this device".into())
            }
            ProviderKind::Teamwork => None,
        };

        let mut rows =
            vec![self.row("Provider", self.choice("Provider", Field::Provider, cx), provider_help)];
        let fields = &provider_fields(d)[1..];
        rows.push(self.opened("teamwork", teamwork, fields, Self::teamwork_rows, window, cx));
        rows
    }

    fn teamwork_rows(&self, window: &Window, cx: &App) -> Vec<AnyElement> {
        let mut rows = vec![
            self.row("Teamwork site", self.text_field(&self.site, window, cx), None),
            self.row(
                "API key",
                self.text_field(&self.api_key, window, cx),
                Some("In Teamwork: your avatar › Edit my details › API & Mobile".into()),
            ),
        ];
        if self.onboarding {
            rows.push(self.row("", self.get_key_button(cx), None));
        }
        rows
    }

    /// Opens the user's Teamwork site: it has no documented link to the page
    /// with the key.
    fn get_key_button(&self, cx: &App) -> AnyElement {
        let site = normalize_site(self.site.read(cx).text());
        div()
            .flex()
            .child(
                Button::new("get-api-key")
                    .with_size(Size::Small)
                    .label("Get API key…")
                    .disabled(site.is_none())
                    .when_some(site, |b, site| {
                        b.on_click(move |_, _, _| {
                            if let Err(e) = crate::ai::open_url(&site) {
                                eprintln!("quarter: {e}");
                            }
                        })
                    }),
            )
            .into_any_element()
    }

    /// Open at login, updates and running first-launch setup again.
    pub(crate) fn general_rows(&self, window: &Window, cx: &App) -> Vec<AnyElement> {
        let mut rows = Vec::new();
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
        // The website's demo has no first-launch setup.
        if !cfg!(target_family = "wasm") {
            let model = self.model.clone();
            rows.push(self.row(
                "Setup",
                self.button("run-setup", "Run setup again", move |cx| {
                    model.update(cx, |m, cx| m.open_onboarding(cx))
                }),
                None,
            ));
            let model = self.model.clone();
            rows.push(self.row(
                "What’s New",
                self.button("whats-new", "View release notes", move |cx| {
                    model.update(cx, |m, cx| m.open_whats_new(cx))
                }),
                None,
            ));
        }
        rows
    }

    pub(crate) fn rounding_rows(&self, window: &Window, cx: &App) -> Vec<AnyElement> {
        let d = &self.draft;
        let mut rows = Vec::new();
        rows.push(self.row(
            "Round to",
            self.choice("Round to", Field::Increment, cx),
            Some("Actual time is always kept; rounding sets the billable time".into()),
        ));
        rows.push(self.row("Rounding", self.choice("Rounding", Field::Mode, cx), None));
        let label = "Consolidate short entries within the same project";
        let available = d.rounding.rounds_up();
        let control = div()
            .flex()
            .items_center()
            .gap_2()
            .child(self.switch(label, Field::ConsolidateShort, !available, window, cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .when(!available, |d| d.text_color(self.theme.faint))
                    .child(label),
            )
            .into_any_element();
        rows.push(self.row(
            "Short entries",
            control,
            Some(if available {
                let interval = d.rounding.increment_ms / MINUTE;
                format!("Consecutive entries that fit in {interval} min go to the latest task")
            } else {
                "Only when rounding is always up".into()
            }),
        ));
        if d.provider != ProviderKind::Local {
            rows.push(self.row(
                "Align start to",
                self.choice("Align start to", Field::Align, cx),
                Some("Submitted entries start on the grid, e.g. 9:00, 9:15, 9:30".into()),
            ));
        }
        rows
    }

    pub(crate) fn other_time_rows(&self, _: &Window, cx: &App) -> Vec<AnyElement> {
        let d = &self.draft;
        let mut rows = Vec::new();
        rows.push(self.row(
            "Ask what you did",
            self.choice("Ask what you did", Field::AskDescription, cx),
            None,
        ));
        if d.provider != ProviderKind::Local {
            rows.push(self.row(
            "Submit time",
            self.choice("Submit time", Field::AutoSubmit, cx),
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
            self.choice("Week starts on", Field::WeekStart, cx),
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
        rows.push(self.clock_row(cx));
        rows.push(self.row("Review View", self.choice("Review View", Field::ReviewView, cx), None));
        rows.push(self.row(
            "Diff View",
            self.choice("Diff View", Field::DiffView, cx),
            Some("Default for AI edits and conflict resolution".into()),
        ));
        rows
    }

    /// 12- or 24-hour times; also asked during setup.
    pub(crate) fn clock_row(&self, cx: &App) -> AnyElement {
        self.row("Show times as", self.choice("Show times as", Field::Clock, cx), None)
    }
}

/// How long the rows a choice opens take to come and to go, in milliseconds.
const UNFOLD: u64 = 340;
const FOLD: u64 = 240;

/// How far above their place they start, in pixels.
const ROWS_FROM: f32 = 16.;

type MakeRows = Box<dyn FnOnce(&Window, &App) -> Vec<AnyElement>>;

/// Rows that a choice opens, among rows that are `gap_4` apart. They come and
/// go as one, and are not there at all once closed.
///
/// Not the kit's `MotionReveal`: it lays its content out too late for `Reveal`
/// to find the focused control, and has no height to start from when it closes
/// rows that were drawn without it.
#[derive(IntoElement)]
struct Opened {
    id: &'static str,
    open: bool,
    /// One of the rows has the keyboard. They are then open at once, as
    /// `Reveal` scrolls to where the control is in this frame.
    focused: bool,
    rows: MakeRows,
}

impl RenderOnce for Opened {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self { id, open, focused, rows } = self;
        let ms = match open {
            true if focused => 0,
            true => UNFOLD,
            false => FOLD,
        };
        let target = if open { 1. } else { 0. };
        let shown = transition((id, "shown"), target, motion::unfold(ms), window, cx);
        // Where the rows start, and how high they are.
        let key = (gpui::ElementId::from(id), "place");
        let place = window.use_keyed_state(key, cx, |_, _| (px(0.), px(0.)));
        // Takes back the gap above it, which the rows bring themselves, so
        // that nothing jumps when they come and go.
        let group = div().flex_none().mt_neg_4();
        if !open && shown == 0. {
            return group;
        }
        let (start, full) = *place.read(cx);
        // Rows that go on below the window only move as far as can be seen:
        // most of the time would otherwise pass out of view.
        let seen = full.min((window.viewport_size().height - start).max(px(0.)));
        let above = px(ROWS_FROM * (1. - shown));
        let measure = canvas(
            move |bounds, _, cx| {
                place.update(cx, |p, _| *p = (bounds.top() + above, bounds.size.height))
            },
            |_, _, _, _| {},
        );
        let content = div()
            .id(id)
            .relative()
            .top(-above)
            .flex()
            .flex_col()
            .gap_4()
            .pt_4()
            .child(measure.absolute().size_full())
            .children(rows(window, cx))
            .when(!open, |d| d.unspoken());
        group
            .relative()
            // Only while moving: it would cut off focus rings.
            .when(shown < 1., |d| {
                // Legible early on, so that the edge is seen to move.
                d.h(seen * shown).overflow_hidden().opacity((shown * 2.).min(1.))
            })
            .child(content)
            // Rows that are closing take no clicks.
            .when(!open, |d| d.child(div().absolute().inset_0().block_mouse_except_scroll()))
    }
}

/// See [`SettingsForm::plan_notice`].
#[derive(IntoElement)]
struct PlanNotice {
    open: bool,
    focus: FocusHandle,
    theme: Theme,
}

impl RenderOnce for PlanNotice {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let Self { open, focus, theme } = self;
        let sample = Presence::new("plan-notice", open)
            .transition(motion::transition(if open { 200 } else { 150 }))
            .sample(window, cx);
        let layer = div().id("plan-notice-layer").absolute().inset_0();
        if !sample.should_render() {
            return layer;
        }
        let shown = sample.progress;
        let card = div()
            .id("plan-notice")
            .debug_selector(|| "notice".into())
            .role(Role::Group)
            .aria_label("You're using your ChatGPT plan")
            .aria_description(
                "Eligible usage in this app uses your ChatGPT plan. \
                 Manage usage in your ChatGPT settings.",
            )
            .when(open, |d| d.key_context(NOTICE_CONTEXT).track_focus(&focus))
            .relative()
            .top(px(motion::SLIDE * (1. - shown)))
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
                                match crate::keymap::label("settings.manage_usage", cx).as_str() {
                                    "" => "Manage usage".to_string(),
                                    k => format!("Manage usage  {k}"),
                                },
                            )
                            .on_click(|_, window, cx| {
                                window.dispatch_action(Box::new(ManageUsage), cx)
                            }),
                    )
                    .child(Button::new("got-it").primary().h(px(28.)).label("Got it  ↵").on_click(
                        |_, window, cx| window.dispatch_action(Box::new(DismissNotice), cx),
                    )),
            );
        let layer = layer
            .flex()
            .items_center()
            .justify_center()
            .bg(gpui::black().opacity(0.35))
            .opacity(shown);
        if open {
            // Clicks and scrolling stop here, not at the form behind.
            layer.occlude().child(card)
        } else {
            // The form has the keyboard and the mouse again.
            layer.child(untouchable(card)).unspoken()
        }
    }
}

/// Draws `element`, centered, without any part of it noticing the mouse: what
/// is behind it does. The kit's buttons would keep a click from giving focus.
fn untouchable(element: impl IntoElement) -> impl IntoElement {
    let element = div().size_full().flex().items_center().justify_center().child(element);
    let mut element = element.into_any_element();
    canvas(
        move |bounds, window, cx| {
            // The mouse only counts within the mask set here; drawing has its own.
            let nowhere = ContentMask { bounds: Bounds::default() };
            window.with_content_mask(Some(nowhere), |window| {
                element.prepaint_as_root(bounds.origin, bounds.size.into(), window, cx)
            });
            element
        },
        |_, mut element, window, cx| element.paint(window, cx),
    )
    .size_full()
}

/// Plain text, which VoiceOver reads too.
fn text(
    id: impl Into<gpui::ElementId>,
    text: impl Into<SharedString>,
) -> gpui::Stateful<gpui::Div> {
    let text = text.into();
    div().id(id).says(text.clone()).child(text)
}

/// Whether `shown` differs from `saved` in anything Save would change. Text
/// is compared as it is used: trimmed, and an empty prompt is the default.
fn unsaved(saved: &Settings, shown: &Settings) -> bool {
    let used = |s: &Settings| Settings {
        teamwork_site: s.teamwork_site.trim().to_string(),
        ai_model: s.ai_model.trim().to_string(),
        email_ai_prompt: s.email_prompt().to_string(),
        // Applied at once, never by Save.
        context_paused: false,
        ..s.clone()
    };
    used(saved) != used(shown)
}

/// Takes over what was saved elsewhere while the form is open: a ChatGPT
/// sign-in turns that AI on, and collection can be paused. A choice already
/// edited here is kept.
fn follow(draft: &mut Settings, saved: &mut Settings, now: &Settings) {
    if saved.ai != now.ai {
        if draft.ai == saved.ai {
            draft.ai = now.ai;
        }
        saved.ai = now.ai;
    }
    saved.context_paused = now.context_paused;
    draft.context_paused = now.context_paused;
}

fn typed(input: &Entity<TextInput>, cx: &App) -> Option<String> {
    let text = input.read(cx).text().trim();
    (!text.is_empty()).then(|| text.to_string())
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;
    use std::time::Duration;

    use gpui::{Modifiers, Render, TestAppContext, VisualTestContext, size};

    /// A choice that opens two rows of 40, with a row of 20 on either side.
    struct Host {
        open: bool,
        /// Has the keyboard focus of the second of the two.
        focus: FocusHandle,
        reveal: Reveal,
        clicks: Rc<Cell<usize>>,
    }

    impl Render for Host {
        fn render(&mut self, window: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let (focus, clicks) = (self.focus.clone(), self.clicks.clone());
            let marker = self.reveal.marker(&focus, 0);
            let opened = Opened {
                id: "opened",
                open: self.open,
                focused: self.open && focus.is_focused(window),
                rows: Box::new(move |_, _| {
                    let first = div()
                        .id("first")
                        .debug_selector(|| "first".into())
                        .says("first")
                        .on_click(move |_, _, _| clicks.set(clicks.get() + 1));
                    let second =
                        div().debug_selector(|| "second".into()).track_focus(&focus).child(marker);
                    vec![first.h(px(40.)).into_any_element(), second.h(px(40.)).into_any_element()]
                }),
            };
            let row = |name: &'static str| {
                div().debug_selector(move || name.into()).h(px(20.)).flex_none()
            };
            let area = div().id("area").size_full().flex().flex_col().gap_4();
            let area = area.child(row("above")).child(opened).child(row("below"));
            self.reveal.area(area, 0, window)
        }
    }

    const CLOSED: f32 = 20. + 16.;
    const OPEN: f32 = CLOSED + 2. * (40. + 16.);

    fn host(open: bool, cx: &mut TestAppContext) -> (Entity<Host>, &mut VisualTestContext) {
        let (view, cx) = cx.add_window_view(|_, cx| Host {
            open,
            focus: cx.focus_handle(),
            reveal: Reveal::default(),
            clicks: Rc::default(),
        });
        cx.run_until_parked();
        (view, cx)
    }

    fn set(open: bool, view: &Entity<Host>, cx: &mut VisualTestContext) {
        view.update(cx, |v, cx| {
            v.open = open;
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

    fn top(name: &'static str, cx: &mut VisualTestContext) -> f32 {
        cx.debug_bounds(name).unwrap().top().into()
    }

    #[gpui::test]
    fn rows_open_and_close_without_a_jump(cx: &mut TestAppContext) {
        let (view, cx) = host(false, cx);
        assert_eq!(top("below", cx), CLOSED);
        assert!(cx.debug_bounds("first").is_none());

        set(true, &view, cx);
        assert_eq!(top("below", cx), CLOSED, "starts from nothing");
        assert!(frame(30, cx));
        let midway = top("below", cx);
        assert!(midway > CLOSED && midway < OPEN, "{midway}");
        let first = top("first", cx);
        assert!(first < CLOSED && first > CLOSED - ROWS_FROM, "on its way down: {first}");
        frame(UNFOLD - 30, cx);
        assert_eq!(top("below", cx), OPEN);
        frame(16, cx);
        assert!(!frame(16, cx), "comes to rest");

        set(false, &view, cx);
        assert_eq!(top("below", cx), OPEN, "starts from its full height");
        frame(20, cx);
        let midway = top("below", cx);
        assert!(midway > CLOSED && midway < OPEN, "{midway}");
        set(true, &view, cx);
        assert_eq!(top("below", cx), midway, "turns around where it is");
        set(false, &view, cx);
        frame(FOLD, cx);
        assert_eq!(top("below", cx), CLOSED);
        assert!(cx.debug_bounds("first").is_none(), "gone, not just hidden");
    }

    #[gpui::test]
    fn rows_below_the_window_do_not_hurry_the_rest(cx: &mut TestAppContext) {
        let (view, cx) = host(false, cx);
        set(true, &view, cx);
        frame(60, cx);
        let whole = top("below", cx);
        set(false, &view, cx);
        frame(FOLD, cx);

        let window = CLOSED + (OPEN - CLOSED) / 2.;
        cx.simulate_resize(size(px(300.), px(window)));
        set(true, &view, cx);
        frame(60, cx);
        let cut = top("below", cx);
        assert!(cut > CLOSED && cut < whole && cut < window, "{cut} {whole}");
        frame(UNFOLD, cx);
        assert_eq!(top("below", cx), OPEN, "all there in the end");
    }

    #[gpui::test]
    fn rows_already_open_do_not_move(cx: &mut TestAppContext) {
        let (_, cx) = host(true, cx);
        assert_eq!(top("below", cx), OPEN);
        assert!(!frame(16, cx));
        assert_eq!(top("below", cx), OPEN);
    }

    #[gpui::test]
    fn closing_rows_take_no_clicks_and_are_not_read(cx: &mut TestAppContext) {
        let (view, cx) = host(true, cx);
        cx.simulate_accessibility_activation();
        // The tree does not list what is hidden, only the group that is.
        let hidden = |cx: &mut VisualTestContext| {
            let tree = cx.update(|window, cx| {
                window.draw(cx).clear(cx);
                window.debug_a11y_tree_json().unwrap().to_string()
            });
            assert!(tree.contains("first"), "{tree}");
            tree.contains("Group")
        };
        let clicks = view.read_with(cx, |v, _| v.clicks.clone());
        let at = cx.debug_bounds("first").unwrap().center();
        cx.simulate_click(at, Modifiers::default());
        assert_eq!(clicks.get(), 1);
        assert!(!hidden(cx));
        set(false, &view, cx);
        assert!(cx.debug_bounds("first").is_some());
        cx.simulate_click(at, Modifiers::default());
        assert_eq!(clicks.get(), 1);
        assert!(hidden(cx));
    }

    #[gpui::test]
    fn a_control_focused_while_its_rows_open_is_in_view(cx: &mut TestAppContext) {
        let (view, cx) = host(false, cx);
        cx.simulate_resize(size(px(300.), px(100.)));
        set(true, &view, cx);
        frame(20, cx);
        view.update_in(cx, |v, window, cx| v.focus.clone().focus(window, cx));
        cx.run_until_parked();
        let control = cx.debug_bounds("second").unwrap();
        assert!(control.top() >= px(0.) && control.bottom() <= px(100.), "{control:?}");
        assert_eq!(top("below", cx) - top("above", cx), OPEN, "open at once");
        frame(20, cx);
        assert_eq!(cx.debug_bounds("second"), Some(control));
    }

    #[gpui::test]
    fn reduced_motion_opens_and_closes_at_once(cx: &mut TestAppContext) {
        let (view, cx) = host(false, cx);
        cx.update(|_, cx| cx.set_reduce_motion(true));
        set(true, &view, cx);
        assert_eq!(top("below", cx), OPEN);
        set(false, &view, cx);
        assert_eq!(top("below", cx), CLOSED);
        assert!(cx.debug_bounds("first").is_none());
    }

    /// The notice over a form that is one large field, used as in the windows.
    struct NoticeHost {
        open: bool,
        field: FocusHandle,
        notice: FocusHandle,
        clicks: usize,
        dismissed: usize,
        managed: usize,
    }

    impl Render for NoticeHost {
        fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            if self.open && !self.notice.is_focused(window) {
                self.notice.focus(window, cx);
            }
            let theme = Theme::for_appearance(gpui::WindowAppearance::Light);
            let form = div()
                .id("form")
                .size_full()
                .track_focus(&self.field)
                .on_click(cx.listener(|this, _, _, _| this.clicks += 1));
            div()
                .size_full()
                .relative()
                .on_action(cx.listener(|this, _: &DismissNotice, window, cx| {
                    this.dismissed += 1;
                    this.open = false;
                    this.field.focus(window, cx);
                    cx.notify();
                }))
                .on_action(cx.listener(|this, _: &ManageUsage, _, _| this.managed += 1))
                .child(form)
                .child(PlanNotice { open: self.open, focus: self.notice.clone(), theme })
        }
    }

    fn notice_host(cx: &mut TestAppContext) -> (Entity<NoticeHost>, &mut VisualTestContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            let store = quarter_storage::Store::open_in_memory().unwrap();
            cx.set_global(crate::keymap::load(&store));
            crate::keymap::apply(cx);
        });
        let (view, cx) = cx.add_window_view(|window, cx| {
            let field = cx.focus_handle();
            field.focus(window, cx);
            let notice = cx.focus_handle();
            NoticeHost { open: false, field, notice, clicks: 0, dismissed: 0, managed: 0 }
        });
        cx.run_until_parked();
        (view, cx)
    }

    fn show_notice(view: &Entity<NoticeHost>, cx: &mut VisualTestContext) {
        view.update(cx, |v, cx| {
            v.open = true;
            cx.notify();
        });
        cx.run_until_parked();
    }

    #[gpui::test]
    fn the_notice_rises_into_place_and_leaves_the_same_way(cx: &mut TestAppContext) {
        let (view, cx) = notice_host(cx);
        assert!(cx.debug_bounds("notice").is_none());
        show_notice(&view, cx);
        let start = top("notice", cx);
        assert!(frame(50, cx));
        let midway = top("notice", cx);
        assert!(midway < start && midway > start - 8., "{midway}");

        cx.simulate_keystrokes("enter");
        assert_eq!(top("notice", cx), midway, "turns around where it is");
        frame(20, cx);
        let leaving = top("notice", cx);
        assert!(leaving > midway && leaving < start, "{leaving}");
        show_notice(&view, cx);
        assert_eq!(top("notice", cx), leaving, "and again");
        frame(200, cx);
        assert_eq!(top("notice", cx), start - 8.);
        frame(16, cx);
        assert!(!frame(16, cx), "comes to rest");

        cx.simulate_keystrokes("enter");
        assert_eq!(top("notice", cx), start - 8.);
        frame(140, cx);
        assert!(cx.debug_bounds("notice").is_some());
        frame(10, cx);
        assert!(cx.debug_bounds("notice").is_none());
        assert!(!frame(16, cx));
    }

    #[gpui::test]
    fn the_notice_has_the_keyboard_until_dismissed(cx: &mut TestAppContext) {
        let (view, cx) = notice_host(cx);
        show_notice(&view, cx);
        frame(50, cx);
        cx.simulate_keystrokes("enter");
        assert!(cx.debug_bounds("notice").is_some());
        cx.simulate_keystrokes("enter escape cmd-m");
        view.update_in(cx, |v, window, _| {
            assert_eq!((v.dismissed, v.managed), (1, 0));
            assert!(v.field.is_focused(window));
        });
    }

    #[gpui::test]
    fn an_open_notice_keeps_clicks_from_the_form(cx: &mut TestAppContext) {
        let (view, cx) = notice_host(cx);
        show_notice(&view, cx);
        frame(200, cx);
        let card = cx.debug_bounds("notice").unwrap();
        // Beside the card, on its text, and on "Got it".
        let beside = card.origin - gpui::point(px(10.), px(10.));
        let on_text = card.origin + gpui::point(px(30.), px(30.));
        let got_it = card.bottom_right() - gpui::point(px(40.), px(34.));
        for at in [beside, on_text, got_it] {
            cx.simulate_click(at, Modifiers::default());
            assert_eq!(view.read_with(cx, |v, _| v.clicks), 0, "{at:?}");
        }
        assert_eq!(view.read_with(cx, |v, _| v.dismissed), 1);
    }

    #[gpui::test]
    fn a_leaving_notice_lets_clicks_through_and_is_not_read(cx: &mut TestAppContext) {
        let (view, cx) = notice_host(cx);
        cx.simulate_accessibility_activation();
        // The tree does not say what is hidden, but only lists the layer when
        // it hides what is in it.
        let hidden = |cx: &mut VisualTestContext| {
            let tree = cx.update(|window, cx| {
                window.draw(cx).clear(cx);
                window.debug_a11y_tree_json().unwrap().to_string()
            });
            tree.contains("plan-notice-layer")
        };
        show_notice(&view, cx);
        frame(200, cx);
        assert!(!hidden(cx));
        // In the card's bottom right corner, inside its padding of 20.
        let card = cx.debug_bounds("notice").unwrap();
        let got_it = card.bottom_right() - gpui::point(px(40.), px(34.));
        cx.simulate_click(got_it, Modifiers::default());
        assert_eq!(view.read_with(cx, |v, _| v.dismissed), 1);
        assert_eq!(cx.debug_bounds("notice"), Some(card), "still there, in place");
        assert!(hidden(cx));

        // Even a click on its button reaches the form, and focuses it.
        view.update_in(cx, |v, window, cx| {
            v.clicks = 0;
            window.blur(cx);
        });
        cx.simulate_click(got_it, Modifiers::default());
        assert!(cx.debug_bounds("notice").is_some());
        view.update_in(cx, |v, window, _| {
            assert_eq!((v.dismissed, v.clicks), (1, 1));
            assert!(v.field.is_focused(window));
        });
    }

    #[gpui::test]
    fn reduced_motion_shows_and_drops_the_notice_at_once(cx: &mut TestAppContext) {
        let (view, cx) = notice_host(cx);
        cx.update(|_, cx| cx.set_reduce_motion(true));
        show_notice(&view, cx);
        assert!(cx.debug_bounds("notice").is_some());
        assert!(!frame(16, cx));
        cx.simulate_keystrokes("enter");
        assert!(cx.debug_bounds("notice").is_none());
    }

    #[test]
    fn rounding_fields_leave_out_the_other_time_settings() {
        let d = Settings { provider: ProviderKind::Teamwork, ..Settings::default() };
        assert_eq!(rounding_fields(&d), [Field::Increment, Field::Mode, Field::Align]);
    }

    #[test]
    fn context_choices_leave_out_exclusions() {
        let d = Settings { context_enabled: true, ..Settings::default() };
        let f = context_choice_fields(&d);
        assert!(!f.contains(&Field::ExcludeKind) && !f.contains(&Field::ExcludeValue));
    }

    #[test]
    fn only_real_edits_are_unsaved() {
        let saved = Settings { teamwork_site: " acme ".into(), ..Settings::default() };
        let mut shown = Settings {
            teamwork_site: "acme".into(),
            // The field shows the default prompt when none is saved.
            email_ai_prompt: DEFAULT_EMAIL_PROMPT.into(),
            ..saved.clone()
        };
        assert!(!unsaved(&saved, &shown));
        shown.email_ai_prompt.clear();
        assert!(!unsaved(&saved, &shown));
        shown.email_ai_prompt = "Be brief".into();
        assert!(unsaved(&saved, &shown));
        shown.email_ai_prompt.clear();
        shown.align_minutes = 15;
        assert!(unsaved(&saved, &shown));
        shown.align_minutes = saved.align_minutes;
        assert!(!unsaved(&saved, &shown));
    }

    #[test]
    fn changes_saved_elsewhere_are_not_unsaved() {
        let mut saved = Settings::default();
        let mut draft = Settings { twelve_hour: false, ..saved.clone() };
        let now = Settings { ai: AiKind::ApiKey, context_paused: true, ..saved.clone() };
        follow(&mut draft, &mut saved, &now);
        assert_eq!((draft.ai, draft.context_paused), (AiKind::ApiKey, true));
        assert!(unsaved(&saved, &draft), "the edit here is kept");
        draft.twelve_hour = true;
        assert!(!unsaved(&saved, &draft));
    }

    #[test]
    fn a_choice_edited_here_outlives_one_saved_elsewhere() {
        let mut saved = Settings::default();
        let mut draft = Settings { ai: AiKind::ApiKey, ..saved.clone() };
        let now = Settings { ai: AiKind::ChatGpt, ..saved.clone() };
        follow(&mut draft, &mut saved, &now);
        assert_eq!((draft.ai, saved.ai), (AiKind::ApiKey, AiKind::ChatGpt));
    }

    #[test]
    fn onboarding_offers_mock_only_to_those_using_it() {
        use ProviderKind::*;
        assert_eq!(provider_choices(Local, true), [Local, Teamwork]);
        assert_eq!(provider_choices(Mock, true), [Local, Teamwork, Mock]);
        assert_eq!(provider_choices(Local, false), ProviderKind::ALL);
    }
}
