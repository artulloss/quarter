//! Apple Intelligence: the on-device model from Apple's Foundation Models
//! framework (macOS 26+, Apple silicon, Apple Intelligence turned on).
//! Free, private and offline — nothing leaves the Mac — but the model is
//! small, with a short context window.
//!
//! The framework is Swift-only; `swift/AppleIntelligence.swift` wraps it in
//! three C functions that `build.rs` compiles in on macOS.

use crate::{AiError, AiProvider, AiResult, Answer, Request, Role};

/// Whether this Mac can run Apple Intelligence right now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Availability {
    Available,
    /// Before macOS 26, or a build without the shim (not macOS, old Xcode).
    Unsupported,
    /// Intel Mac, or a Mac that doesn't support Apple Intelligence.
    DeviceNotEligible,
    /// Turned off in System Settings.
    NotEnabled,
    /// Still downloading or preparing the model.
    ModelNotReady,
}

impl Availability {
    /// What to tell the user when it isn't available.
    pub fn problem(self) -> Option<&'static str> {
        Some(match self {
            Availability::Available => return None,
            Availability::Unsupported => "Apple Intelligence needs macOS 26 or later",
            Availability::DeviceNotEligible => "This Mac doesn't support Apple Intelligence",
            Availability::NotEnabled => {
                "Turn on Apple Intelligence in System Settings → Apple Intelligence & Siri"
            }
            Availability::ModelNotReady => {
                "Apple Intelligence is still getting ready. Try again once its download finishes"
            }
        })
    }
}

#[cfg(apple_intelligence)]
mod ffi {
    use std::ffi::{c_char, c_int};

    unsafe extern "C" {
        pub fn quarter_apple_ai_availability() -> c_int;
        pub fn quarter_apple_ai_complete(
            instructions: *const c_char,
            prompt: *const c_char,
            schema: *const c_char,
            out: *mut *mut c_char,
        ) -> c_int;
        pub fn quarter_apple_ai_free(text: *mut c_char);
    }
}

pub fn availability() -> Availability {
    #[cfg(apple_intelligence)]
    {
        // SAFETY: takes no arguments; reads the framework's state.
        match unsafe { ffi::quarter_apple_ai_availability() } {
            0 => Availability::Available,
            2 => Availability::DeviceNotEligible,
            3 => Availability::NotEnabled,
            4 => Availability::ModelNotReady,
            _ => Availability::Unsupported,
        }
    }
    #[cfg(not(apple_intelligence))]
    Availability::Unsupported
}

pub struct AppleProvider;

/// The conversation as one prompt: the on-device session API takes a single
/// prompt per turn, so earlier turns are quoted ahead of the last message.
fn prompt(request: &Request) -> String {
    match request.messages.as_slice() {
        [] => String::new(),
        [only] => only.text.clone(),
        [earlier @ .., last] => {
            let mut text = String::from("Conversation so far:\n");
            for m in earlier {
                let who = if m.role == Role::User { "User" } else { "Assistant" };
                text.push_str(&format!("{who}: {}\n", m.text));
            }
            text.push_str(&format!("\nReply to the user's latest message:\n{}", last.text));
            text
        }
    }
}

impl AiProvider for AppleProvider {
    fn label(&self) -> String {
        "Apple Intelligence".into()
    }

    #[cfg(apple_intelligence)]
    fn complete(&self, request: &Request) -> AiResult<Answer> {
        use std::ffi::{CStr, CString};

        if let Some(problem) = availability().problem() {
            return Err(AiError::NotEligible(problem.into()));
        }
        // Interior NULs can't cross the C boundary; they carry no meaning here.
        let c = |s: &str| CString::new(s.replace('\0', "")).expect("NULs removed");
        let instructions = c(&request.instructions);
        let prompt = c(&prompt(request));
        let schema = request.schema.as_ref().map(|s| c(&s.schema.to_string()));
        let mut out = std::ptr::null_mut();
        // SAFETY: valid NUL-terminated strings that outlive the call; `out` is
        // set to a malloc'd string that we copy, then free with the shim.
        let (status, text) = unsafe {
            let status = ffi::quarter_apple_ai_complete(
                instructions.as_ptr(),
                prompt.as_ptr(),
                schema.as_ref().map_or(std::ptr::null(), |s| s.as_ptr()),
                &mut out,
            );
            let text = if out.is_null() {
                String::new()
            } else {
                CStr::from_ptr(out).to_string_lossy().into_owned()
            };
            ffi::quarter_apple_ai_free(out);
            (status, text)
        };
        match status {
            0 => Ok(Answer { text, via: self.label() }),
            // `test_ai` reads "(text JSON)" as "schema not enforced".
            5 => Ok(Answer { text, via: format!("{} (text JSON)", self.label()) }),
            1 => Err(AiError::NotEligible(text)),
            2 => Err(AiError::Rejected(text)),
            3 => Err(AiError::Network(text)),
            _ => Err(AiError::Server(text)),
        }
    }

    #[cfg(not(apple_intelligence))]
    fn complete(&self, _request: &Request) -> AiResult<Answer> {
        let _ = prompt;
        Err(AiError::NotEligible(Availability::Unsupported.problem().unwrap_or_default().into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Message;

    #[test]
    fn earlier_turns_are_quoted_before_the_last_message() {
        let req = |messages| Request { instructions: String::new(), messages, schema: None };
        assert_eq!(prompt(&req(vec![Message::user("hi")])), "hi");
        let p = prompt(&req(vec![
            Message::user("move lunch"),
            Message::assistant("to when?"),
            Message::user("2pm"),
        ]));
        assert!(p.contains("User: move lunch\nAssistant: to when?\n"));
        assert!(p.ends_with("latest message:\n2pm"));
    }

    #[test]
    fn availability_links_and_answers() {
        // Any answer is fine; this checks the shim links and runs.
        let _ = availability();
    }

    /// Runs the real on-device model: `cargo test -p quarter-ai -- --ignored`.
    #[test]
    #[ignore = "needs Apple Intelligence on this Mac"]
    fn live_structured_answer() {
        let request = Request {
            instructions: "You are a connectivity check. Answer with ok=true and a two-word reply."
                .into(),
            messages: vec![Message::user("Ping")],
            schema: Some(crate::Schema {
                name: "ping",
                schema: serde_json::json!({
                    "type": "object", "additionalProperties": false,
                    "required": ["ok", "reply", "note"],
                    "properties": {
                        "ok": { "type": "boolean" },
                        "reply": { "type": "string" },
                        "note": { "type": ["string", "null"] },
                        "mood": { "type": "string", "enum": ["happy", "sad"] }
                    }
                }),
            }),
        };
        let (v, via) = crate::complete_json(&AppleProvider, &request).unwrap();
        eprintln!("{via}: {v}");
        assert_eq!(v["ok"], true);
    }
}
