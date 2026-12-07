//! User settings (stored in SQLite) and provider construction.
//!
//! This is the only place that knows which concrete providers exist. API
//! keys are kept in the Keychain (in the browser: an encrypted store), never
//! in the database.

use std::sync::Arc;

use quarter_ai::AiProvider;
use quarter_core::{MINUTE, MockProvider, Provider, RoundingMode, RoundingPolicy};
use quarter_platform::secrets;
use quarter_storage::Store;
use quarter_teamwork::{TeamworkProvider, normalize_site};

/// Number of generated tasks for the mock provider.
pub const MOCK_TASKS: usize = 1000;

/// Rounding increments offered in Settings (minutes; 0 = off).
pub const INCREMENTS: &[i64] = &[0, 1, 5, 6, 10, 15, 30, 60];

/// Start-time alignment grids offered in Settings (minutes; 0 = off).
pub const ALIGN_INCREMENTS: &[i64] = &[0, 5, 10, 15, 30, 60];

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
            auto_submit: false,
            align_minutes: 0,
            ask_description: false,
            auto_update: true,
            ai: AiKind::Off,
            ai_model: String::new(),
            ai_fallback: false,
            week_starts_monday: true,
            email_infer_due: true,
            email_infer_estimate: true,
            email_auto_draft: false,
            email_ai_prompt: String::new(),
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
            email_infer_due: get("email.infer_due").is_none_or(|v| v != "0"),
            email_infer_estimate: get("email.infer_estimate").is_none_or(|v| v != "0"),
            email_auto_draft: get("email.auto_draft").is_some_and(|v| v == "1"),
            email_ai_prompt: get("email.ai_prompt").unwrap_or_default(),
        }
    }

    pub fn save(&self, store: &mut Store) -> quarter_storage::Result<()> {
        store.set_setting("provider", self.provider.key())?;
        store.set_setting("teamwork.site", self.teamwork_site.trim())?;
        store
            .set_setting("rounding.minutes", &(self.rounding.increment_ms / MINUTE).to_string())?;
        store.set_setting("rounding.mode", mode_key(self.rounding.mode))?;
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
        store.set_setting("email.infer_due", if self.email_infer_due { "1" } else { "0" })?;
        store.set_setting(
            "email.infer_estimate",
            if self.email_infer_estimate { "1" } else { "0" },
        )?;
        store.set_setting("email.auto_draft", if self.email_auto_draft { "1" } else { "0" })?;
        // The default is stored as empty so it follows future app updates.
        let prompt = self.email_ai_prompt.trim();
        let prompt = if prompt == DEFAULT_EMAIL_PROMPT { "" } else { prompt };
        store.set_setting("email.ai_prompt", prompt)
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

/// Builds the configured provider. `Err` carries a message for the user
/// (e.g. missing API key); the app keeps working from its cache meanwhile.
pub fn build_provider(
    settings: &Settings,
    settings_name: &str,
) -> Result<Option<Arc<dyn Provider>>, String> {
    match settings.provider {
        ProviderKind::Local => Ok(None),
        ProviderKind::Mock => Ok(Some(Arc::new(MockProvider::from_env(MOCK_TASKS)))),
        ProviderKind::Teamwork => {
            let site = settings.teamwork_site.trim();
            if site.is_empty() {
                return Err(format!("Set your Teamwork site in {settings_name}"));
            }
            let account = teamwork_account(site)
                .ok_or_else(|| format!("“{site}” is not a valid Teamwork site"))?;
            let key = std::env::var("QUARTER_TEAMWORK_API_KEY")
                .ok()
                .or_else(|| stored_secret(&account))
                .ok_or_else(|| format!("Add your Teamwork API key in {settings_name}"))?;
            Ok(Some(Arc::new(TeamworkProvider::new(site, &key)?)))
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
            auto_submit: true,
            align_minutes: 15,
            ask_description: true,
            auto_update: false,
            ai: AiKind::ChatGpt,
            ai_model: "gpt-x".into(),
            ai_fallback: true,
            week_starts_monday: false,
            email_infer_due: false,
            email_infer_estimate: false,
            email_auto_draft: true,
            email_ai_prompt: "Write tasks in Spanish.\n- Keep it short".into(),
        };
        s.save(&mut store).unwrap();
        if std::env::var_os("QUARTER_PROVIDER").is_none()
            && std::env::var_os("QUARTER_TEAMWORK_SITE").is_none()
        {
            assert_eq!(Settings::load(&store), s);
        }
    }

    #[test]
    fn teamwork_without_site_is_a_user_facing_error() {
        let s = Settings { provider: ProviderKind::Teamwork, ..Settings::default() };
        assert!(build_provider(&s, "Settings").err().unwrap().contains("Settings"));
        assert_eq!(teamwork_account("acme").as_deref(), Some("teamwork:https://acme.teamwork.com"));
    }
}
