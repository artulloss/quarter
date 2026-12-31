//! User settings (stored in SQLite) and provider construction.
//!
//! This is the only place that knows which concrete providers exist. API
//! keys are kept in the Keychain (in the browser: an encrypted store), never
//! in the database.

use std::sync::Arc;

use quarter_ai::AiProvider;
use quarter_core::context::Ordering;
use quarter_core::{
    MINUTE, MergeRule, Millis, MockProvider, Provider, ProviderError, RoundingMode, RoundingPolicy,
    SECOND, format,
};
use quarter_platform::{secrets, utc_offset_secs};
use quarter_storage::Store;
use quarter_teamwork::{TeamworkProvider, normalize_site};

/// Number of generated tasks for the mock provider.
pub const MOCK_TASKS: usize = 1000;

/// Rounding increments offered in Settings (minutes; 0 = off).
pub const INCREMENTS: &[i64] = &[0, 1, 5, 6, 10, 15, 30, 60];

/// Start-time alignment grids offered in Settings (minutes; 0 = off).
pub const ALIGN_INCREMENTS: &[i64] = &[0, 5, 10, 15, 30, 60];

/// Activity history retention offered in Settings (days).
pub const RETENTION_DAYS: &[i64] = &[1, 3, 7, 14, 30];

/// Context polling intervals offered in Settings (seconds).
pub const POLL_SECS: &[u64] = &[5, 10, 15, 30, 60];

/// Minutes before a reminder, as offered in Settings.
pub const REMIND_MINUTES: &[i64] = &[2, 3, 5, 10, 15];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProviderKind {
    Local,
    Mock,
    Teamwork,
}

impl ProviderKind {
    pub const ALL: [ProviderKind; 3] = [Self::Local, Self::Teamwork, Self::Mock];

    /// Same as the provider's `key()`; used to tag cached rows and sessions.
    pub fn key(self) -> &'static str {
        match self {
            Self::Local => quarter_storage::LOCAL_PROVIDER,
            ProviderKind::Mock => "mock",
            ProviderKind::Teamwork => "teamwork",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Local => "Local",
            ProviderKind::Mock => "Mock data",
            ProviderKind::Teamwork => "Teamwork",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.key() == s)
    }
}

/// Which AI backend (if any) helps with reviews, emails and comments.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AiKind {
    Off,
    /// Sign in with ChatGPT: the user's Plus/Pro plan pays.
    ChatGpt,
    /// An OpenAI API key.
    ApiKey,
    /// Apple Intelligence's on-device model (macOS 26+).
    Apple,
}

impl AiKind {
    /// The ChatGPT plan needs a local sign-in server and a backend that
    /// refuses browser requests, so the web build offers only the API key.
    #[cfg(target_os = "macos")]
    pub const ALL: &[AiKind] = &[AiKind::Off, AiKind::ChatGpt, AiKind::ApiKey, AiKind::Apple];
    #[cfg(not(any(target_family = "wasm", target_os = "macos")))]
    pub const ALL: &[AiKind] = &[AiKind::Off, AiKind::ChatGpt, AiKind::ApiKey];
    #[cfg(target_family = "wasm")]
    pub const ALL: &[AiKind] = &[AiKind::Off, AiKind::ApiKey];

    pub fn key(self) -> &'static str {
        match self {
            AiKind::Off => "off",
            AiKind::ChatGpt => "chatgpt",
            AiKind::ApiKey => "openai",
            AiKind::Apple => "apple",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            AiKind::Off => "Off",
            AiKind::ChatGpt => "ChatGPT plan",
            AiKind::ApiKey => "OpenAI API key",
            AiKind::Apple => "Apple Intelligence",
        }
    }

    fn parse(s: &str) -> Option<Self> {
        if cfg!(target_family = "wasm") && s == AiKind::ChatGpt.key() {
            return Some(AiKind::ApiKey);
        }
        Self::ALL.iter().copied().find(|k| k.key() == s)
    }
}

/// AI when nothing is saved: off, except that the website's demo (whose
/// settings start over on every reload) turns it on for a key saved in
/// the browser.
fn default_ai() -> AiKind {
    if cfg!(target_family = "wasm") && openai_key().is_some() {
        AiKind::ApiKey
    } else {
        AiKind::Off
    }
}

/// Keychain accounts for AI credentials.
pub const CHATGPT_ACCOUNT: &str = "chatgpt:plan";
pub const OPENAI_KEY_ACCOUNT: &str = "openai:api-key";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Settings {
    pub provider: ProviderKind,
    /// As typed by the user; normalised when the provider is built.
    pub teamwork_site: String,
    pub rounding: RoundingPolicy,
    /// With rounding up: bill consecutive entries of a project that fit in one
    /// interval together, on the latest task.
    pub consolidate_short: bool,
    /// Queue sessions for submission as soon as they are recorded.
    pub auto_submit: bool,
    /// Line submitted start times up on this grid (minutes; 0 = actual start).
    pub align_minutes: i64,
    /// Ask "what did you work on?" when a session ends by switching or stopping.
    pub ask_description: bool,
    /// Check for, download and offer updates in the background.
    pub auto_update: bool,
    pub ai: AiKind,
    /// Model name; empty = the backend's default.
    pub ai_model: String,
    /// With the ChatGPT plan: use the API key when the plan's limit is hit.
    pub ai_fallback: bool,
    /// Review Time pages by week starting Monday (else Sunday).
    pub week_starts_monday: bool,
    /// Show times as `2:05 PM` (else `14:05`). Follows the system until saved.
    pub twelve_hour: bool,
    /// Open Review Time in the timeline by default.
    pub review_timeline: bool,
    /// Open edit and conflict previews in the timeline by default.
    pub diff_timeline: bool,
    /// New Task from Email: let the AI draft (⌘E) fill in a due date the
    /// email states or implies.
    pub email_infer_due: bool,
    /// New Task from Email: let the AI draft (⌘E) estimate the time needed.
    pub email_infer_estimate: bool,
    /// New Task from Email: draft with AI as soon as an email opens.
    pub email_auto_draft: bool,
    /// New Task from Email: the editable part of the AI draft's prompt (how
    /// the name and description read). Empty = [`DEFAULT_EMAIL_PROMPT`].
    pub email_ai_prompt: String,
    /// Context awareness: observe the front app, window and browser tab
    /// (locally) to learn which projects they belong to. Off by default.
    pub context_enabled: bool,
    /// Context awareness is on but collection is paused for now.
    pub context_paused: bool,
    /// The picker's order for an empty query. Smart needs context awareness.
    pub task_ordering: Ordering,
    /// Keep the last recognized project for a few minutes when the context
    /// says nothing (see `quarter_core::context::guess`).
    pub smart_matching: bool,
    /// Read the active browser tab's URL (asks for Automation access).
    pub context_browser: bool,
    /// Read window titles (needs Accessibility access).
    pub context_titles: bool,
    /// Keep a local timeline of activity, for learning from tracked time and
    /// for Review Time suggestions.
    pub context_timeline: bool,
    /// Suggest entries in Review Time. Needs the timeline.
    pub review_suggestions: bool,
    /// Days of activity history kept; learned associations are kept apart.
    pub context_retention_days: i64,
    /// Seconds between context polls (app switches are seen at once).
    pub context_poll_secs: u64,
    /// Notify when work Quarter recognizes goes on without a timer. Needs
    /// context awareness and notification permission.
    pub remind_enabled: bool,
    /// Minutes of untracked work before the reminder.
    pub remind_minutes: i64,
    /// Notify when work goes on in another project than the running timer's, or
    /// on another task's page.
    /// Same needs as `remind_enabled`, but independent of it.
    pub remind_switch_enabled: bool,
    /// Minutes in the other project before that reminder.
    pub remind_switch_minutes: i64,
}

/// The editable part of the email AI draft's prompt. Due date, estimate, the
/// project list and the response format are added by the app.
pub const DEFAULT_EMAIL_PROMPT: &str = "Turn the email into a task for the person who \
received it. \"name\": a short, specific, imperative task title (max 80 characters, no \
ticket prefixes). \"description\": what needs to be done and any details needed to do it \
(steps, URLs, versions, deadlines, who asked), as plain text with short paragraphs or '- ' \
bullet lists; no greetings, signatures or quoted history; do not invent facts. End with a \
line 'Requested by <sender> on <date if known>'. \"project_id\": the most likely project \
from the list below, or null if unsure.";

impl Settings {
    /// A timestamp's local time of day, in the chosen clock format.
    pub fn time(&self, ts: Millis) -> String {
        format::local_time(ts, utc_offset_secs(ts), self.twelve_hour)
    }

    /// Which entries Review Time may merge: everything that offers or checks
    /// a merge uses this.
    pub fn merge_rule(&self) -> MergeRule<'static> {
        MergeRule {
            rounding: self.rounding,
            align_ms: self.align_minutes * MINUTE,
            utc_offset_ms: &|ts| Millis::from(utc_offset_secs(ts)) * SECOND,
        }
    }

    /// Whether Review Time suggests entries.
    pub fn suggests_in_review(&self) -> bool {
        self.context_enabled && self.context_timeline && self.review_suggestions
    }

    /// Whether the picker uses Smart ordering right now.
    pub fn smart_ordering(&self) -> bool {
        self.context_enabled && self.task_ordering == Ordering::Smart
    }

    /// Whether context is being collected right now.
    pub fn collecting_context(&self) -> bool {
        self.context_enabled && !self.context_paused && quarter_platform::context::supported()
    }

    /// The email AI draft's prompt, falling back to the default.
    pub fn email_prompt(&self) -> &str {
        match self.email_ai_prompt.trim() {
            "" => DEFAULT_EMAIL_PROMPT,
            p => p,
        }
    }
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            provider: ProviderKind::Local,
            teamwork_site: String::new(),
            rounding: RoundingPolicy::default(),
            consolidate_short: true,
            auto_submit: false,
            align_minutes: 0,
            ask_description: false,
            auto_update: true,
            ai: AiKind::Off,
            ai_model: String::new(),
            ai_fallback: false,
            week_starts_monday: true,
            twelve_hour: true,
            review_timeline: true,
            diff_timeline: true,
            email_infer_due: true,
            email_infer_estimate: true,
            email_auto_draft: false,
            email_ai_prompt: String::new(),
            context_enabled: false,
            context_paused: false,
            task_ordering: Ordering::MostRecent,
            smart_matching: true,
            context_browser: true,
            context_titles: true,
            context_timeline: true,
            review_suggestions: true,
            context_retention_days: 7,
            context_poll_secs: 10,
            remind_enabled: false,
            remind_minutes: 3,
            remind_switch_enabled: false,
            remind_switch_minutes: 5,
        }
    }
}

pub fn mode_key(mode: RoundingMode) -> &'static str {
    match mode {
        RoundingMode::Nearest => "nearest",
        RoundingMode::Up => "up",
        RoundingMode::Down => "down",
    }
}

pub fn mode_label(mode: RoundingMode) -> &'static str {
    match mode {
        RoundingMode::Nearest => "Nearest",
        RoundingMode::Up => "Always up",
        RoundingMode::Down => "Always down",
    }
}

impl Settings {
    /// Reads settings; `QUARTER_PROVIDER` / `QUARTER_TEAMWORK_SITE` override
    /// the stored values (development and scripted runs).
    pub fn load(store: &Store) -> Self {
        let get = |k: &str| store.setting(k).ok().flatten();
        let d = Settings::default();
        let provider = std::env::var("QUARTER_PROVIDER")
            .ok()
            .or_else(|| get("provider"))
            .and_then(|p| ProviderKind::parse(&p))
            .unwrap_or_else(|| {
                if store.has_cached_projects(ProviderKind::Mock.key()).unwrap_or(false) {
                    ProviderKind::Mock
                } else {
                    d.provider
                }
            });
        let minutes =
            get("rounding.minutes").and_then(|m| m.parse::<i64>().ok()).filter(|m| *m >= 0);
        let mode = match get("rounding.mode").as_deref() {
            Some("up") => RoundingMode::Up,
            Some("down") => RoundingMode::Down,
            _ => RoundingMode::Nearest,
        };
        Self {
            provider,
            teamwork_site: std::env::var("QUARTER_TEAMWORK_SITE")
                .ok()
                .or_else(|| get("teamwork.site"))
                .unwrap_or_default(),
            rounding: RoundingPolicy {
                increment_ms: minutes.map_or(d.rounding.increment_ms, |m| m * MINUTE),
                mode,
            },
            consolidate_short: get("rounding.consolidate").is_none_or(|v| v != "0"),
            auto_submit: get("submit.auto").is_some_and(|v| v == "1"),
            align_minutes: get("submit.align_minutes")
                .and_then(|m| m.parse::<i64>().ok())
                .filter(|m| ALIGN_INCREMENTS.contains(m))
                .unwrap_or(d.align_minutes),
            ask_description: get("describe.ask").is_some_and(|v| v == "1"),
            auto_update: get("updates.auto").is_none_or(|v| v != "0"),
            ai: get("ai.provider").and_then(|k| AiKind::parse(&k)).unwrap_or_else(default_ai),
            ai_model: get("ai.model").unwrap_or_default(),
            ai_fallback: get("ai.fallback").is_some_and(|v| v == "1"),
            week_starts_monday: get("review.week_start").is_none_or(|v| v != "sunday"),
            twelve_hour: get("display.clock")
                .map_or_else(quarter_platform::prefers_twelve_hour, |v| v != "24"),
            review_timeline: get("review.view").is_none_or(|v| v != "table"),
            diff_timeline: get("diff.view").is_none_or(|v| v != "table"),
            email_infer_due: get("email.infer_due").is_none_or(|v| v != "0"),
            email_infer_estimate: get("email.infer_estimate").is_none_or(|v| v != "0"),
            email_auto_draft: get("email.auto_draft").is_some_and(|v| v == "1"),
            email_ai_prompt: get("email.ai_prompt").unwrap_or_default(),
            context_enabled: get("context.enabled").is_some_and(|v| v == "1"),
            context_paused: get("context.paused").is_some_and(|v| v == "1"),
            task_ordering: get("picker.ordering")
                .and_then(|v| Ordering::parse(&v))
                .unwrap_or(d.task_ordering),
            smart_matching: get("context.smart_matching").is_none_or(|v| v != "0"),
            context_browser: get("context.browser").is_none_or(|v| v != "0"),
            context_titles: get("context.titles").is_none_or(|v| v != "0"),
            context_timeline: get("context.timeline").is_none_or(|v| v != "0"),
            review_suggestions: get("context.review_suggestions").is_none_or(|v| v != "0"),
            context_retention_days: get("context.retention_days")
                .and_then(|v| v.parse::<i64>().ok())
                .filter(|v| RETENTION_DAYS.contains(v))
                .unwrap_or(d.context_retention_days),
            context_poll_secs: get("context.poll_secs")
                .and_then(|v| v.parse::<u64>().ok())
                .filter(|v| POLL_SECS.contains(v))
                .unwrap_or(d.context_poll_secs),
            remind_enabled: get("context.remind").is_some_and(|v| v == "1"),
            remind_minutes: get("context.remind_minutes")
                .and_then(|v| v.parse::<i64>().ok())
                .filter(|v| REMIND_MINUTES.contains(v))
                .unwrap_or(d.remind_minutes),
            remind_switch_enabled: get("context.remind_switch").is_some_and(|v| v == "1"),
            remind_switch_minutes: get("context.remind_switch_minutes")
                .and_then(|v| v.parse::<i64>().ok())
                .filter(|v| REMIND_MINUTES.contains(v))
                .unwrap_or(d.remind_switch_minutes),
        }
    }

    pub fn save(&self, store: &mut Store) -> quarter_storage::Result<()> {
        store.set_setting("provider", self.provider.key())?;
        store.set_setting("teamwork.site", self.teamwork_site.trim())?;
        store
            .set_setting("rounding.minutes", &(self.rounding.increment_ms / MINUTE).to_string())?;
        store.set_setting("rounding.mode", mode_key(self.rounding.mode))?;
        store
            .set_setting("rounding.consolidate", if self.consolidate_short { "1" } else { "0" })?;
        store.set_setting("submit.auto", if self.auto_submit { "1" } else { "0" })?;
        store.set_setting("submit.align_minutes", &self.align_minutes.to_string())?;
        store.set_setting("describe.ask", if self.ask_description { "1" } else { "0" })?;
        store.set_setting("updates.auto", if self.auto_update { "1" } else { "0" })?;
        store.set_setting("ai.provider", self.ai.key())?;
        store.set_setting("ai.model", self.ai_model.trim())?;
        store.set_setting("ai.fallback", if self.ai_fallback { "1" } else { "0" })?;
        store.set_setting(
            "review.week_start",
            if self.week_starts_monday { "monday" } else { "sunday" },
        )?;
        store.set_setting("display.clock", if self.twelve_hour { "12" } else { "24" })?;
        let view = |timeline| if timeline { "timeline" } else { "table" };
        store.set_setting("review.view", view(self.review_timeline))?;
        store.set_setting("diff.view", view(self.diff_timeline))?;
        store.set_setting("email.infer_due", if self.email_infer_due { "1" } else { "0" })?;
        store.set_setting(
            "email.infer_estimate",
            if self.email_infer_estimate { "1" } else { "0" },
        )?;
        store.set_setting("email.auto_draft", if self.email_auto_draft { "1" } else { "0" })?;
        // The default is stored as empty so it follows future app updates.
        let prompt = self.email_ai_prompt.trim();
        let prompt = if prompt == DEFAULT_EMAIL_PROMPT { "" } else { prompt };
        store.set_setting("email.ai_prompt", prompt)?;
        let flag = |b: bool| if b { "1" } else { "0" };
        store.set_setting("context.enabled", flag(self.context_enabled))?;
        store.set_setting("context.paused", flag(self.context_paused))?;
        store.set_setting("picker.ordering", self.task_ordering.key())?;
        store.set_setting("context.smart_matching", flag(self.smart_matching))?;
        store.set_setting("context.browser", flag(self.context_browser))?;
        store.set_setting("context.titles", flag(self.context_titles))?;
        store.set_setting("context.timeline", flag(self.context_timeline))?;
        store.set_setting("context.review_suggestions", flag(self.review_suggestions))?;
        store.set_setting("context.retention_days", &self.context_retention_days.to_string())?;
        store.set_setting("context.poll_secs", &self.context_poll_secs.to_string())?;
        store.set_setting("context.remind", flag(self.remind_enabled))?;
        store.set_setting("context.remind_minutes", &self.remind_minutes.to_string())?;
        store.set_setting("context.remind_switch", flag(self.remind_switch_enabled))?;
        store.set_setting("context.remind_switch_minutes", &self.remind_switch_minutes.to_string())
    }
}

/// A saved secret. Native demo mode (`QUARTER_DEMO`) runs on fake data and
/// never reads the user's real Keychain, which would also block launch on a
/// permission prompt. The website's demo reads its own browser store, where
/// only keys pasted into the demo live.
fn stored_secret(account: &str) -> Option<String> {
    if crate::demo::enabled() && !cfg!(target_family = "wasm") {
        return None;
    }
    secrets::get(account)
}

/// Keychain account for a Teamwork site (one key per site).
pub fn teamwork_account(site: &str) -> Option<String> {
    normalize_site(site).map(|base| format!("teamwork:{base}"))
}

pub fn has_teamwork_key(site: &str) -> bool {
    std::env::var_os("QUARTER_TEAMWORK_API_KEY").is_some()
        || teamwork_account(site).and_then(|a| stored_secret(&a)).is_some()
}

/// The saved Teamwork key for a Keychain account; `QUARTER_TEAMWORK_API_KEY`
/// overrides it (development and scripted runs).
pub(crate) fn stored_teamwork_key(account: &str) -> Option<String> {
    std::env::var("QUARTER_TEAMWORK_API_KEY").ok().or_else(|| stored_secret(account))
}

/// Builds a Teamwork provider from a site and the key typed for it. With no
/// key typed, `stored` is asked for the one saved under the site's account.
pub(crate) fn teamwork_provider(
    site: &str,
    typed_key: &str,
    stored: impl Fn(&str) -> Option<String>,
    settings_name: &str,
) -> Result<TeamworkProvider, String> {
    let site = site.trim();
    if site.is_empty() {
        return Err(format!("Set your Teamwork site in {settings_name}"));
    }
    let account =
        teamwork_account(site).ok_or_else(|| format!("“{site}” is not a valid Teamwork site"))?;
    let key = match typed_key.trim() {
        "" => stored(&account)
            .ok_or_else(|| format!("Add your Teamwork API key in {settings_name}"))?,
        typed => typed.to_string(),
    };
    TeamworkProvider::new(site, &key)
}

/// Why checking a new connection failed, in terms of what to fix.
pub(crate) fn connection_error(e: &ProviderError) -> String {
    match e {
        ProviderError::Auth(_) => "Teamwork rejected this API key".into(),
        ProviderError::Network(_) => {
            "Could not reach Teamwork. Check the site and your connection".into()
        }
        other => other.to_string(),
    }
}

/// Builds the configured provider. `Err` carries a message for the user
/// (e.g. missing API key); the app keeps working from its cache meanwhile.
pub fn build_provider(
    settings: &Settings,
    settings_name: &str,
) -> Result<Option<Arc<dyn Provider>>, String> {
    match settings.provider {
        ProviderKind::Local => Ok(None),
        ProviderKind::Mock => {
            let mut mock = MockProvider::from_env(MOCK_TASKS);
            // The demo's sent entries are seeded or saved with the page.
            mock.only_issued_readable = crate::demo::enabled();
            Ok(Some(Arc::new(mock)))
        }
        ProviderKind::Teamwork => {
            let site = &settings.teamwork_site;
            Ok(Some(Arc::new(teamwork_provider(site, "", stored_teamwork_key, settings_name)?)))
        }
    }
}

/// A stable random id for this Mac (`ext_agent_host_id` for Sign in with
/// ChatGPT), created on first use.
pub fn ai_host_id(store: &mut Store) -> String {
    if let Some(id) = store
        .setting("ai.host_id")
        .ok()
        .flatten()
        .filter(|s| quarter_ai::chatgpt::is_valid_host_id(s))
    {
        return id;
    }
    let id = quarter_ai::chatgpt::new_host_id();
    let _ = store.set_setting("ai.host_id", &id);
    id
}

pub fn chatgpt_credentials() -> Option<quarter_ai::chatgpt::Credentials> {
    stored_secret(CHATGPT_ACCOUNT).and_then(|s| quarter_ai::chatgpt::Credentials::from_json(&s))
}

pub fn openai_key() -> Option<String> {
    std::env::var("QUARTER_OPENAI_API_KEY").ok().or_else(|| stored_secret(OPENAI_KEY_ACCOUNT))
}

/// Builds the configured AI backend. `Ok(None)` = AI is off; `Err` carries a
/// message for Settings (e.g. "Sign in with ChatGPT").
pub fn build_ai(
    settings: &Settings,
    settings_name: &str,
) -> Result<Option<Arc<dyn AiProvider>>, String> {
    use quarter_ai::{Fallback, chatgpt::ChatGptProvider, openai::ApiKeyProvider};
    // Whatever is configured, even nothing.
    #[cfg(feature = "snapshot")]
    if let Some(fake) = crate::ai::fake::from_env() {
        return Ok(Some(fake));
    }
    let api = || -> Result<ApiKeyProvider, String> {
        let key =
            openai_key().ok_or_else(|| format!("Add an OpenAI API key in {settings_name}"))?;
        ApiKeyProvider::new(&key, &settings.ai_model)
    };
    match settings.ai {
        AiKind::Off => Ok(None),
        AiKind::ApiKey => Ok(Some(Arc::new(api()?))),
        AiKind::Apple => match quarter_ai::apple::availability().problem() {
            Some(problem) => Err(problem.into()),
            None => Ok(Some(Arc::new(quarter_ai::apple::AppleProvider))),
        },
        AiKind::ChatGpt => {
            let creds = chatgpt_credentials()
                .ok_or_else(|| format!("Sign in with ChatGPT in {settings_name}"))?;
            let save = Box::new(|c: &quarter_ai::chatgpt::Credentials| {
                if let Err(e) = secrets::set(CHATGPT_ACCOUNT, &c.to_json()) {
                    eprintln!("quarter: could not store refreshed ChatGPT sign-in: {e}");
                }
            });
            let plan = ChatGptProvider::new(creds, &settings.ai_model, save);
            match (settings.ai_fallback, api()) {
                (true, Ok(key)) => Ok(Some(Arc::new(Fallback {
                    primary: Box::new(plan),
                    secondary: Box::new(key),
                }))),
                _ => Ok(Some(Arc::new(plan))),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_round_trip_through_the_store() {
        let mut store = Store::open_in_memory().unwrap();
        let s = Settings {
            provider: ProviderKind::Teamwork,
            teamwork_site: "acme".into(),
            rounding: RoundingPolicy::minutes(6, RoundingMode::Up),
            consolidate_short: false,
            auto_submit: true,
            align_minutes: 15,
            ask_description: true,
            auto_update: false,
            ai: AiKind::ChatGpt,
            ai_model: "gpt-x".into(),
            ai_fallback: true,
            week_starts_monday: false,
            twelve_hour: false,
            review_timeline: false,
            diff_timeline: false,
            email_infer_due: false,
            email_infer_estimate: false,
            email_auto_draft: true,
            email_ai_prompt: "Write tasks in Spanish.\n- Keep it short".into(),
            context_enabled: true,
            context_paused: true,
            task_ordering: Ordering::Smart,
            smart_matching: false,
            context_browser: false,
            context_titles: false,
            context_timeline: false,
            review_suggestions: false,
            context_retention_days: 14,
            context_poll_secs: 30,
            remind_enabled: true,
            remind_minutes: 10,
            remind_switch_enabled: true,
            remind_switch_minutes: 15,
        };
        s.save(&mut store).unwrap();
        if std::env::var_os("QUARTER_PROVIDER").is_none()
            && std::env::var_os("QUARTER_TEAMWORK_SITE").is_none()
        {
            assert_eq!(Settings::load(&store), s);
        }
    }

    #[test]
    fn the_clock_follows_the_system_until_chosen() {
        let mut store = Store::open_in_memory().unwrap();
        assert_eq!(Settings::load(&store).twelve_hour, quarter_platform::prefers_twelve_hour());
        for (saved, twelve_hour) in [("12", true), ("24", false)] {
            store.set_setting("display.clock", saved).unwrap();
            assert_eq!(Settings::load(&store).twelve_hour, twelve_hour);
        }
    }

    #[test]
    fn context_awareness_is_off_and_ordering_most_recent_by_default() {
        let store = Store::open_in_memory().unwrap();
        let s = Settings::load(&store);
        assert!(!s.context_enabled);
        assert_eq!(s.task_ordering, Ordering::MostRecent);
        assert_eq!(s.context_retention_days, 7);
        assert!(s.smart_matching);
        assert!(!s.smart_ordering());
        // Smart needs context awareness.
        let s = Settings { task_ordering: Ordering::Smart, ..s };
        assert!(!s.smart_ordering());
        assert!(Settings { context_enabled: true, ..s }.smart_ordering());
    }

    #[test]
    fn review_suggestions_are_on_by_default_and_need_the_timeline() {
        let store = Store::open_in_memory().unwrap();
        let s = Settings::load(&store);
        assert!(s.review_suggestions);
        assert!(!s.suggests_in_review(), "context awareness is off");
        let s = Settings { context_enabled: true, ..s };
        assert!(s.suggests_in_review());
        assert!(!Settings { context_timeline: false, ..s.clone() }.suggests_in_review());
        assert!(!Settings { review_suggestions: false, ..s }.suggests_in_review());
    }

    #[test]
    fn remind_settings_are_off_by_default_and_reject_unknown_delays() {
        let mut store = Store::open_in_memory().unwrap();
        let s = Settings::load(&store);
        assert_eq!((s.remind_enabled, s.remind_minutes), (false, 3));
        store.set_setting("context.remind_minutes", "7").unwrap();
        assert_eq!(Settings::load(&store).remind_minutes, 3);
        assert_eq!((s.remind_switch_enabled, s.remind_switch_minutes), (false, 5));
        store.set_setting("context.remind_switch_minutes", "7").unwrap();
        assert_eq!(Settings::load(&store).remind_switch_minutes, 5);
    }

    #[test]
    fn teamwork_without_site_is_a_user_facing_error() {
        let s = Settings { provider: ProviderKind::Teamwork, ..Settings::default() };
        assert!(build_provider(&s, "Settings").err().unwrap().contains("Settings"));
        assert_eq!(teamwork_account("acme").as_deref(), Some("teamwork:https://acme.teamwork.com"));
    }

    #[test]
    fn a_blank_key_uses_the_stored_one() {
        let stored = |a: &str| (a == "teamwork:https://acme.teamwork.com").then(|| "k".to_string());
        assert!(teamwork_provider("acme", " ", stored, "Settings").is_ok());
        let err = teamwork_provider("other", "", stored, "Settings").err().unwrap();
        assert!(err.contains("API key"));
        assert!(teamwork_provider("other", "typed", stored, "Settings").is_ok());
    }

    #[test]
    fn connection_errors_say_what_to_fix() {
        let msg = |e| connection_error(&e);
        assert_eq!(msg(ProviderError::Auth("401".into())), "Teamwork rejected this API key");
        assert_eq!(
            msg(ProviderError::Network("dns".into())),
            "Could not reach Teamwork. Check the site and your connection"
        );
        let other = ProviderError::Server("500".into());
        assert_eq!(connection_error(&other), other.to_string());
    }
}
