//! Optional AI assistance behind a small, provider-neutral boundary.
//!
//! An [`AiProvider`] turns a [`Request`] (instructions, a short conversation
//! and optionally a JSON schema for the answer) into text. The app never
//! lets the model act directly: callers ask for structured output, then
//! validate and apply it themselves.
//!
//! Implementations:
//! * [`chatgpt::ChatGptProvider`] — "Sign in with ChatGPT": the user's
//!   ChatGPT Plus/Pro plan pays for requests (OpenAI's open-source track:
//!   loopback OAuth with PKCE, no client secret).
//! * [`openai::ApiKeyProvider`] — an OpenAI API key (billed to that key).
//! * [`apple::AppleProvider`] — Apple Intelligence's on-device model
//!   (macOS 26+): free and private, but small.
//! * [`Fallback`] — the plan first, the API key when the plan's limit is
//!   reached. Explicit, opt-in, and reported back ([`Answer::via`]) so the
//!   app can say which one paid.
//!
//! Like the project-management providers, calls block and run on background
//! threads. The web build has no threads or sockets: there callers use
//! [`AiProvider::complete_async`], which only the API-key backend implements
//! (over the browser's `fetch`).

pub mod apple;
pub mod chatgpt;
pub mod openai;
mod responses;
mod util;
#[cfg(target_family = "wasm")]
mod web;

use std::fmt;
#[cfg(target_family = "wasm")]
use std::{future::Future, pin::Pin};

use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    User,
    Assistant,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Message {
    pub role: Role,
    pub text: String,
}

impl Message {
    pub fn user(text: impl Into<String>) -> Self {
        Self { role: Role::User, text: text.into() }
    }

    pub fn assistant(text: impl Into<String>) -> Self {
        Self { role: Role::Assistant, text: text.into() }
    }
}

/// A JSON schema the answer must follow (structured output).
#[derive(Clone, Debug, PartialEq)]
pub struct Schema {
    pub name: &'static str,
    pub schema: Value,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Request {
    /// System-level guidance (sent as `instructions`, never as a system
    /// message — the ChatGPT plan route rejects those).
    pub instructions: String,
    pub messages: Vec<Message>,
    pub schema: Option<Schema>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Answer {
    pub text: String,
    /// Label of the backend that produced it, e.g. "ChatGPT plan".
    pub via: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AiError {
    /// Not signed in, or the sign-in expired/was revoked: sign in again.
    SignIn(String),
    /// The ChatGPT plan's usage limit (or this app's limit) is reached.
    UsageLimit,
    /// The account cannot use its plan here (plan, region, consent).
    NotEligible(String),
    /// The request was refused (bad model name, unsupported option, …).
    Rejected(String),
    /// Offline / timeout / temporarily unavailable.
    Network(String),
    Server(String),
}

/// Where users manage how much of their ChatGPT plan each app may use.
pub const MANAGE_USAGE_URL: &str = "https://chatgpt.com/settings/usage";

impl fmt::Display for AiError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AiError::SignIn(m) => write!(f, "{m}"),
            AiError::UsageLimit => f.write_str(
                "Usage limit reached. Review your plan or this app's limit in ChatGPT settings",
            ),
            AiError::NotEligible(m) | AiError::Rejected(m) | AiError::Server(m) => {
                write!(f, "{m}")
            }
            AiError::Network(m) => write!(f, "AI unavailable: {m}"),
        }
    }
}

impl std::error::Error for AiError {}

pub type AiResult<T> = Result<T, AiError>;

/// A future that runs on the browser's single thread.
#[cfg(target_family = "wasm")]
pub type LocalFuture<'a, T> = Pin<Box<dyn Future<Output = T> + 'a>>;

pub trait AiProvider: Send + Sync {
    /// Short name for the UI, e.g. "ChatGPT plan" or "OpenAI API key".
    fn label(&self) -> String;

    fn complete(&self, request: &Request) -> AiResult<Answer>;

    /// The web build's [`complete`](Self::complete), which must not block.
    /// Backends that can't run in a browser keep this default.
    #[cfg(target_family = "wasm")]
    fn complete_async<'a>(&'a self, _request: &'a Request) -> LocalFuture<'a, AiResult<Answer>> {
        let label = self.label();
        Box::pin(async move { Err(AiError::Network(format!("{label} doesn't work in a browser"))) })
    }

    /// Requests are paid for by the user's ChatGPT plan (shows the
    /// "Using ChatGPT plan" label and the Manage usage link).
    fn uses_chatgpt_plan(&self) -> bool {
        false
    }
}

/// Uses `primary`; when its plan limit is reached or it cannot be used at
/// all, uses `secondary` instead. The answer's `via` says which one ran.
pub struct Fallback {
    pub primary: Box<dyn AiProvider>,
    pub secondary: Box<dyn AiProvider>,
}

impl AiProvider for Fallback {
    fn label(&self) -> String {
        format!("{} (then {})", self.primary.label(), self.secondary.label())
    }

    fn complete(&self, request: &Request) -> AiResult<Answer> {
        match self.primary.complete(request) {
            Err(AiError::UsageLimit | AiError::NotEligible(_)) => {
                let mut answer = self.secondary.complete(request)?;
                answer.via = format!("{}, ChatGPT plan limit reached", answer.via);
                Ok(answer)
            }
            other => other,
        }
    }

    fn uses_chatgpt_plan(&self) -> bool {
        self.primary.uses_chatgpt_plan()
    }
}

/// Runs a request that asks for JSON and parses the answer, tolerating
/// prose or code fences around it (some routes ignore structured output).
pub fn complete_json(ai: &dyn AiProvider, request: &Request) -> AiResult<(Value, String)> {
    json_answer(ai.complete(request)?)
}

/// The web build's [`complete_json`].
#[cfg(target_family = "wasm")]
pub async fn complete_json_async(
    ai: &dyn AiProvider,
    request: &Request,
) -> AiResult<(Value, String)> {
    json_answer(ai.complete_async(request).await?)
}

fn json_answer(answer: Answer) -> AiResult<(Value, String)> {
    let value = util::extract_json(&answer.text)
        .ok_or_else(|| AiError::Server("the AI's answer was not valid JSON".into()))?;
    Ok((value, answer.via))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixed(AiResult<&'static str>, &'static str);
    impl AiProvider for Fixed {
        fn label(&self) -> String {
            self.1.into()
        }
        fn complete(&self, _: &Request) -> AiResult<Answer> {
            self.0.clone().map(|t| Answer { text: t.into(), via: self.1.into() })
        }
    }

    fn req() -> Request {
        Request { instructions: String::new(), messages: vec![Message::user("hi")], schema: None }
    }

    #[test]
    fn fallback_only_on_plan_limits_and_says_so() {
        let f = Fallback {
            primary: Box::new(Fixed(Err(AiError::UsageLimit), "ChatGPT plan")),
            secondary: Box::new(Fixed(Ok("{\"a\":1}"), "OpenAI API key")),
        };
        let a = f.complete(&req()).unwrap();
        assert!(a.via.starts_with("OpenAI API key") && a.via.contains("limit"));
        let f = Fallback {
            primary: Box::new(Fixed(Err(AiError::Network("x".into())), "ChatGPT plan")),
            secondary: Box::new(Fixed(Ok("{}"), "OpenAI API key")),
        };
        assert!(matches!(f.complete(&req()), Err(AiError::Network(_))));
    }

    #[test]
    fn json_answers_may_be_fenced() {
        let ai = Fixed(Ok("Here you go:\n```json\n{\"reply\":\"ok\"}\n```"), "x");
        let (v, _) = complete_json(&ai, &req()).unwrap();
        assert_eq!(v["reply"], "ok");
    }
}
