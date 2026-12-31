//! AI on the model: the configured backend, Sign in with ChatGPT, and a
//! helper for views to run a request off the main thread.
//!
//! AI is optional. With it off (the default) nothing here does any work and
//! every AI-assisted action in the UI is simply absent.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use gpui::Context;
use quarter_ai::{AiProvider, AiResult, Message, Request, Schema, chatgpt};
use quarter_platform::secrets;
use serde_json::{Value, json};

use crate::model::AppModel;
use crate::settings::{self, AiKind, CHATGPT_ACCOUNT, OPENAI_KEY_ACCOUNT};
use crate::sync::off_thread;

#[derive(Default)]
pub struct AiState {
    /// Why the configured backend can't be used (e.g. not signed in).
    pub problem: Option<String>,
    /// Signed-in ChatGPT account (email).
    pub account: Option<String>,
    /// Set while the browser sign-in is waiting; setting it cancels.
    pub signing_in: Option<Arc<AtomicBool>>,
    /// Result of the last sign-in / test: (text, is_error).
    pub message: Option<(String, bool)>,
    /// Show the one-time "You're using your ChatGPT plan" notice.
    pub welcome: bool,
}

/// Runs a JSON request on a background thread.
#[cfg(not(target_family = "wasm"))]
pub async fn run_json(ai: Arc<dyn AiProvider>, request: Request) -> AiResult<(Value, String)> {
    off_thread(move || quarter_ai::complete_json(ai.as_ref(), &request))
        .await
        .unwrap_or_else(|| Err(quarter_ai::AiError::Network("could not start a thread".into())))
}

/// Runs a plain-text request on a background thread.
#[cfg(not(target_family = "wasm"))]
pub async fn run_text(ai: Arc<dyn AiProvider>, request: Request) -> AiResult<String> {
    off_thread(move || ai.complete(&request).map(|a| a.text))
        .await
        .unwrap_or_else(|| Err(quarter_ai::AiError::Network("could not start a thread".into())))
}

/// The web build's [`run_json`]: no threads there, so the request is awaited
/// on the page's event loop (it goes out through `fetch`).
#[cfg(target_family = "wasm")]
pub async fn run_json(ai: Arc<dyn AiProvider>, request: Request) -> AiResult<(Value, String)> {
    quarter_ai::complete_json_async(ai.as_ref(), &request).await
}

/// The web build's [`run_text`].
#[cfg(target_family = "wasm")]
pub async fn run_text(ai: Arc<dyn AiProvider>, request: Request) -> AiResult<String> {
    ai.complete_async(&request).await.map(|a| a.text)
}

/// What an AI choice still needs before it can be saved in first-launch
/// setup. `built` is the outcome of building its backend.
pub(crate) fn missing(settings: &settings::Settings, built: Result<(), String>) -> Option<String> {
    if settings.ai == AiKind::Off { None } else { built.err() }
}

impl AppModel {
    /// The AI backend, if AI is on and usable.
    pub fn ai(&self) -> Option<Arc<dyn AiProvider>> {
        self.ai.clone()
    }

    pub(crate) fn rebuild_ai(&mut self) {
        self.ai_state.account =
            settings::chatgpt_credentials().map(|c| c.email).filter(|e| !e.is_empty());
        match settings::build_ai(&self.settings, &crate::keymap::settings_token()) {
            Ok(ai) => {
                self.ai = ai;
                self.ai_state.problem = None;
            }
            Err(msg) => {
                self.ai = None;
                self.ai_state.problem = Some(msg);
            }
        }
    }

    pub fn save_openai_key(&mut self, key: &str) -> Result<(), String> {
        secrets::set(OPENAI_KEY_ACCOUNT, key.trim())
    }

    /// Opens the browser to sign in with ChatGPT; a second call while the
    /// browser is pending cancels it. `consent` asks again for plan usage.
    pub fn chatgpt_sign_in(&mut self, consent: bool, cx: &mut Context<Self>) {
        if let Some(cancel) = self.ai_state.signing_in.take() {
            cancel.store(true, Ordering::Relaxed);
            self.ai_state.message = Some(("Sign-in cancelled".into(), false));
            cx.notify();
            return;
        }
        let host_id = settings::ai_host_id(&mut self.store);
        let client_id = self.store.setting("ai.chatgpt.client_id").ok().flatten();
        let hint = settings::chatgpt_credentials().map(|c| c.email);
        let cancel = Arc::new(AtomicBool::new(false));
        self.ai_state.signing_in = Some(cancel.clone());
        let again = crate::keymap::token("settings.chatgpt", " (", " again to cancel)");
        self.ai_state.message = Some((format!("Continue in your browser…{again}"), false));
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = off_thread(move || {
                chatgpt::sign_in(&chatgpt::SignIn {
                    host_id: &host_id,
                    client_id: client_id.as_deref(),
                    consent,
                    login_hint: hint.as_deref(),
                    open_browser: &open_url,
                    cancel: &cancel,
                })
            })
            .await
            .unwrap_or_else(|| Err(quarter_ai::AiError::Network("could not start".into())));
            let _ = this.update(cx, |m, cx| {
                m.ai_state.signing_in = None;
                m.ai_state.message = Some(match result {
                    Ok(creds) => m.finish_sign_in(creds),
                    Err(e) => (e.to_string(), true),
                });
                m.rebuild_ai();
                cx.notify();
            });
        })
        .detach();
    }

    fn finish_sign_in(&mut self, creds: chatgpt::Credentials) -> (String, bool) {
        if let Err(e) = secrets::set(CHATGPT_ACCOUNT, &creds.to_json()) {
            return (e, true);
        }
        let _ = self.store.set_setting("ai.chatgpt.client_id", &creds.client_id);
        if self.settings.ai != AiKind::ChatGpt {
            self.settings.ai = AiKind::ChatGpt;
            let _ = self.settings.save(&mut self.store);
        }
        if !creds.plan_granted() {
            let key = crate::keymap::token("settings.chatgpt", " (", ")");
            return (
                format!("Signed in, but plan usage wasn't allowed. Sign in again to allow it{key}"),
                true,
            );
        }
        if self.store.setting("ai.chatgpt.welcomed").ok().flatten().is_none() {
            let _ = self.store.set_setting("ai.chatgpt.welcomed", "1");
            self.ai_state.welcome = true;
        }
        let who =
            if creds.email.is_empty() { String::new() } else { format!(" as {}", creds.email) };
        (format!("Signed in with ChatGPT{who}"), false)
    }

    /// Signs out: revokes the refresh token (best effort) and forgets it.
    pub fn chatgpt_sign_out(&mut self, cx: &mut Context<Self>) {
        let Some(creds) = settings::chatgpt_credentials() else {
            return;
        };
        secrets::delete(CHATGPT_ACCOUNT);
        self.ai_state.message = Some(("Signed out of ChatGPT".into(), false));
        self.rebuild_ai();
        cx.notify();
        cx.background_executor()
            .spawn(async move {
                let _ = off_thread(move || chatgpt::revoke(&creds)).await;
            })
            .detach();
    }

    /// Sends a tiny structured request and reports which path answered — so
    /// the user can confirm their account works before relying on it.
    /// Tests `draft` (what Settings shows, saved or not), not the saved choice.
    pub fn test_ai(&mut self, draft: &settings::Settings, cx: &mut Context<Self>) {
        let ai = match settings::build_ai(draft, &crate::keymap::settings_token()) {
            Ok(Some(ai)) => ai,
            Ok(None) => {
                self.ai_state.message = Some(("AI is off".into(), true));
                cx.notify();
                return;
            }
            Err(msg) => {
                self.ai_state.message = Some((msg, true));
                cx.notify();
                return;
            }
        };
        self.ai_state.message = Some(("Testing…".into(), false));
        cx.notify();
        let request = Request {
            instructions: "You are a connectivity check. Answer with ok=true and a two-word reply."
                .into(),
            messages: vec![Message::user("Ping")],
            schema: Some(Schema {
                name: "ping",
                schema: json!({
                    "type": "object", "additionalProperties": false,
                    "required": ["ok", "reply"],
                    "properties": { "ok": { "type": "boolean" }, "reply": { "type": "string" } }
                }),
            }),
        };
        cx.spawn(async move |this, cx| {
            let result = run_json(ai, request).await;
            let _ = this.update(cx, |m, cx| {
                m.ai_state.message = Some(match result {
                    Ok((v, via)) if v.get("ok").and_then(Value::as_bool) == Some(true) => {
                        let how = if via.contains("text JSON") {
                            "works (JSON from text; schema not enforced on this route)"
                        } else {
                            "works (structured output)"
                        };
                        (format!("{} {how}", via.replace(" (text JSON)", "")), false)
                    }
                    Ok((_, via)) => {
                        (format!("{via} answered, but not in the expected shape"), true)
                    }
                    Err(e) => (e.to_string(), true),
                });
                cx.notify();
            });
        })
        .detach();
    }
}

pub use quarter_platform::open_url;

/// Dev-only: `QUARTER_FAKE_AI=<file>` replaces the AI with the answers in that
/// file, so AI-assisted windows can be checked without an account
/// (docs/development.md, "Scripted AI").
#[cfg(feature = "snapshot")]
pub(crate) mod fake {
    use std::collections::VecDeque;
    use std::sync::{Arc, Mutex, OnceLock};

    use quarter_ai::{AiError, AiProvider, AiResult, Answer, Request, Role};
    use serde_json::Value;

    pub(crate) struct Fake {
        /// The answers left, or why there are none.
        answers: Mutex<Result<VecDeque<Value>, String>>,
    }

    /// The scripted AI, if asked for. One for the whole run: rebuilding the
    /// backend must not start the answers over.
    pub(crate) fn from_env() -> Option<Arc<dyn AiProvider>> {
        static FAKE: OnceLock<Option<Arc<Fake>>> = OnceLock::new();
        let fake = FAKE.get_or_init(|| {
            let file = std::env::var_os("QUARTER_FAKE_AI")?;
            let script = std::fs::read_to_string(&file)
                .map_err(|e| format!("can't read {}: {e}", file.to_string_lossy()));
            Some(Arc::new(Fake::new(script)))
        });
        fake.clone().map(|f| f as Arc<dyn AiProvider>)
    }

    impl Fake {
        /// `script` is the file's text, or why it could not be read.
        fn new(script: Result<String, String>) -> Self {
            let answers = script.and_then(|s| {
                serde_json::from_str(&s).map_err(|e| format!("not a JSON array: {e}"))
            });
            if let Err(e) = &answers {
                eprintln!("[fake-ai] {e}");
            }
            Self { answers: Mutex::new(answers) }
        }
    }

    fn print(heading: &str, text: &str) {
        eprintln!("[fake-ai] {heading}:");
        for line in text.lines() {
            eprintln!("[fake-ai] {line}");
        }
    }

    impl AiProvider for Fake {
        fn label(&self) -> String {
            "Fake AI".into()
        }

        fn complete(&self, request: &Request) -> AiResult<Answer> {
            // Held while printing, so two requests don't interleave.
            let mut answers = self.answers.lock().unwrap_or_else(|e| e.into_inner());
            print("instructions", &request.instructions);
            for m in &request.messages {
                let who = match m.role {
                    Role::User => "user",
                    Role::Assistant => "assistant",
                };
                print(who, &m.text);
            }
            let next = match &mut *answers {
                Ok(left) => left.pop_front().ok_or_else(|| "no answers left".to_string()),
                Err(e) => Err(e.clone()),
            };
            let answer = next.map_err(|e| AiError::Server(format!("fake AI: {e}")))?;
            if let Some(error) = answer.get("error").and_then(Value::as_str) {
                return Err(AiError::Server(error.into()));
            }
            // A string is the answer's text as it is, for plain-text requests.
            let text = match answer {
                Value::String(s) => s,
                other => other.to_string(),
            };
            Ok(Answer { text, via: self.label() })
        }
    }

    #[cfg(test)]
    mod tests {
        use super::*;
        use quarter_ai::Message;

        fn ask(ai: &Fake) -> AiResult<String> {
            let request = Request {
                instructions: "a\nb".into(),
                messages: vec![Message::user("hi")],
                schema: None,
            };
            ai.complete(&request).map(|a| a.text)
        }

        #[test]
        fn answers_come_in_order_then_run_out() {
            let ai = Fake::new(Ok(r#"[{"reply":"one"}, {"error":"boom"}, "two"]"#.into()));
            assert_eq!(ask(&ai).unwrap(), r#"{"reply":"one"}"#);
            assert_eq!(ask(&ai), Err(AiError::Server("boom".into())));
            assert_eq!(ask(&ai).unwrap(), "two");
            assert_eq!(ask(&ai), Err(AiError::Server("fake AI: no answers left".into())));
        }

        #[test]
        fn a_bad_script_is_every_answer() {
            for script in [Ok("{}".to_string()), Err("no such file".to_string())] {
                let ai = Fake::new(script);
                assert!(matches!(ask(&ai), Err(AiError::Server(e)) if e.starts_with("fake AI: ")));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::Settings;

    #[test]
    fn ai_without_credentials_is_reported() {
        let on = Settings { ai: AiKind::ApiKey, ..Settings::default() };
        let err = || Err("Add an OpenAI API key".to_string());
        assert_eq!(missing(&on, err()).as_deref(), Some("Add an OpenAI API key"));
        assert_eq!(missing(&on, Ok(())), None);
        assert_eq!(missing(&Settings::default(), err()), None);
    }
}
