//! OpenAI Responses API (`POST /v1/responses`), shared by the API-key and
//! ChatGPT-plan backends: request body, streamed (SSE) and plain response
//! parsing, and error classification.
//!
//! Plan usage requires `store: false` and `stream: true` and rejects several
//! fields (temperature, max_output_tokens, metadata, …), so the body sticks
//! to the common subset: model, instructions, input, text.format.

use std::io::{BufRead, BufReader, Read};

use serde_json::{Value, json};

use crate::{AiError, AiResult, Request, Role};

pub const RESPONSES_URL: &str = "https://api.openai.com/v1/responses";

/// Whether the request asked for an enforced JSON schema.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Format {
    Schema,
    /// Plain text; the schema is described in the instructions instead.
    Text,
}

pub fn body(model: &str, req: &Request, stream: bool, format: Format) -> Value {
    let input: Vec<Value> = req
        .messages
        .iter()
        .map(|m| match m.role {
            Role::User => json!({
                "type": "message", "role": "user",
                "content": [{ "type": "input_text", "text": m.text }],
            }),
            Role::Assistant => json!({
                "type": "message", "role": "assistant",
                "content": [{ "type": "output_text", "text": m.text }],
            }),
        })
        .collect();
    let mut instructions = req.instructions.clone();
    let mut body = json!({
        "model": model,
        "input": input,
        "store": false,
        "stream": stream,
    });
    if let Some(schema) = &req.schema {
        match format {
            Format::Schema => {
                body["text"] = json!({ "format": {
                    "type": "json_schema", "name": schema.name, "strict": true,
                    "schema": schema.schema,
                }});
            }
            Format::Text => {
                instructions.push_str(
                    "\n\nReply with a single JSON object only (no prose, no code fence) \
                     that matches this JSON schema:\n",
                );
                instructions.push_str(&schema.schema.to_string());
            }
        }
    }
    body["instructions"] = Value::String(instructions);
    body
}

/// Text of a completed response object (`output[].content[].text`).
pub fn output_text(response: &Value) -> Option<String> {
    if let Some(t) = response.get("output_text").and_then(Value::as_str) {
        return Some(t.to_string());
    }
    let mut out = String::new();
    for item in response.get("output")?.as_array()? {
        if item.get("type").and_then(Value::as_str) != Some("message") {
            continue;
        }
        for part in item.get("content").and_then(Value::as_array).into_iter().flatten() {
            if part.get("type").and_then(Value::as_str) == Some("output_text") {
                out.push_str(part.get("text").and_then(Value::as_str).unwrap_or(""));
            }
        }
    }
    Some(out)
}

/// Reads a Server-Sent Events stream until `response.completed`. A stream can
/// start fine and still end in `response.failed`; only completion counts.
pub fn read_stream(reader: impl Read) -> AiResult<String> {
    let mut deltas = String::new();
    let mut data = String::new();
    for line in BufReader::new(reader).lines() {
        let line = line.map_err(|e| AiError::Network(format!("stream interrupted: {e}")))?;
        if let Some(d) = line.strip_prefix("data:") {
            data.push_str(d.trim_start());
            continue;
        }
        if !line.is_empty() || data.is_empty() {
            continue; // `event:` lines and comments; the type is in the data too
        }
        let event: Value = serde_json::from_str(&std::mem::take(&mut data)).unwrap_or(Value::Null);
        match event.get("type").and_then(Value::as_str).unwrap_or("") {
            "response.output_text.delta" => {
                deltas.push_str(event.get("delta").and_then(Value::as_str).unwrap_or(""));
            }
            "response.completed" => {
                let text = event.get("response").and_then(output_text).unwrap_or_default();
                return Ok(if text.is_empty() { deltas } else { text });
            }
            "response.failed" | "response.incomplete" | "error" => {
                let err = event
                    .pointer("/response/error")
                    .or_else(|| event.get("error"))
                    .cloned()
                    .unwrap_or_else(|| event.clone());
                return Err(classify_error(400, &json!({ "error": err })));
            }
            _ => {}
        }
    }
    Err(AiError::Network("the response ended before it completed".into()))
}

/// Maps an HTTP status and error body to an [`AiError`]. Handles the
/// documented plan-usage codes (`subscription_sharing_*`) and the
/// `{"detail": …}` bodies of the admission stage.
pub fn classify_error(status: u16, body: &Value) -> AiError {
    let code = body.pointer("/error/code").and_then(Value::as_str).unwrap_or("");
    let message = body
        .pointer("/error/message")
        .or_else(|| body.get("detail"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    let msg =
        |fallback: &str| if message.is_empty() { fallback.to_string() } else { message.clone() };
    match code {
        "subscription_sharing_usage_limit_exceeded" => AiError::UsageLimit,
        "subscription_sharing_user_not_eligible" => AiError::NotEligible(
            "This ChatGPT account can't use its plan in Quarter (Plus or Pro is required)".into(),
        ),
        "chatpass_v2_scope_not_authorized" => AiError::NotEligible(
            "Plan usage wasn't allowed when signing in. Sign in again and allow it".into(),
        ),
        "subscription_sharing_invalid_user" | "chatpass_v2_invalid_authorization_context" => {
            AiError::SignIn("ChatGPT sign-in is no longer valid. Sign in again".into())
        }
        "subscription_sharing_usage_unavailable" | "subscription_sharing_user_unavailable" => {
            AiError::Network(msg("ChatGPT plan usage is temporarily unavailable"))
        }
        "subscription_sharing_unsupported_capability" => {
            let param = body.pointer("/error/param").and_then(Value::as_str).unwrap_or("");
            AiError::Rejected(format!("unsupported option {param}: {}", msg("")))
        }
        _ => match status {
            401 => AiError::SignIn(msg("the AI credentials were rejected")),
            429 => AiError::Network(msg("rate limited. Try again shortly")),
            400..=499 => AiError::Rejected(msg(&format!("HTTP {status}"))),
            _ => AiError::Server(msg(&format!("HTTP {status}"))),
        },
    }
}

/// Whether a rejection means "this route can't enforce a JSON schema", so the
/// request should be retried as plain text.
pub fn schema_unsupported(e: &AiError) -> bool {
    matches!(e, AiError::Rejected(m) if m.contains("text.format") || m.contains("json_schema"))
}

/// Sends a request and returns the answer text. `stream` selects SSE.
pub fn send(agent: &ureq::Agent, bearer: &str, body: &Value, stream: bool) -> AiResult<String> {
    let result = agent
        .post(RESPONSES_URL)
        .header("Authorization", &format!("Bearer {bearer}"))
        .header("Content-Type", "application/json")
        .header("Accept", if stream { "text/event-stream" } else { "application/json" })
        .send(body.to_string());
    let mut resp = result.map_err(|e| AiError::Network(e.to_string()))?;
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        let text = resp.body_mut().read_to_string().unwrap_or_default();
        return Err(classify_error(status, &serde_json::from_str(&text).unwrap_or(Value::Null)));
    }
    if stream {
        read_stream(resp.body_mut().as_reader())
    } else {
        let text = resp
            .body_mut()
            .with_config()
            .limit(8 * 1024 * 1024)
            .read_to_string()
            .map_err(|e| AiError::Network(e.to_string()))?;
        read_plain(status, &text)
    }
}

/// The answer text of a non-streamed response, or the classified error.
pub fn read_plain(status: u16, text: &str) -> AiResult<String> {
    if !(200..300).contains(&status) {
        return Err(classify_error(status, &serde_json::from_str(text).unwrap_or(Value::Null)));
    }
    let v: Value = serde_json::from_str(text)
        .map_err(|e| AiError::Server(format!("unreadable response: {e}")))?;
    output_text(&v).ok_or_else(|| AiError::Server("the response had no text".into()))
}

/// The web build's [`send`]: a non-streamed request through `fetch`.
#[cfg(target_family = "wasm")]
pub async fn send_web(bearer: &str, mut body: Value) -> AiResult<String> {
    body["stream"] = Value::Bool(false);
    let (status, text) = crate::web::post_json(RESPONSES_URL, bearer, &body.to_string()).await?;
    read_plain(status, &text)
}

pub fn agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(std::time::Duration::from_secs(120)))
        .http_status_as_error(false)
        .user_agent(concat!("Quarter/", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Message, Schema};

    #[test]
    fn body_uses_instructions_and_no_unsupported_fields() {
        let req = Request {
            instructions: "Be brief.".into(),
            messages: vec![Message::user("hi"), Message::assistant("{}")],
            schema: Some(Schema { name: "x", schema: json!({"type":"object"}) }),
        };
        let b = body("m", &req, true, Format::Schema);
        assert_eq!((b["store"].as_bool(), b["stream"].as_bool()), (Some(false), Some(true)));
        assert_eq!(b["text"]["format"]["type"], "json_schema");
        assert_eq!(b["input"][1]["content"][0]["type"], "output_text");
        for banned in ["temperature", "max_output_tokens", "metadata", "user", "top_p"] {
            assert!(b.get(banned).is_none());
        }
        let t = body("m", &req, true, Format::Text);
        assert!(t.get("text").is_none());
        assert!(t["instructions"].as_str().unwrap().contains("JSON schema"));
    }

    #[test]
    fn stream_completes_only_on_response_completed() {
        let sse = "event: response.output_text.delta\n\
                   data: {\"type\":\"response.output_text.delta\",\"delta\":\"{\\\"a\\\"\"}\n\n\
                   data: {\"type\":\"response.output_text.delta\",\"delta\":\":1}\"}\n\n\
                   data: {\"type\":\"response.completed\",\"response\":{\"output\":[]}}\n\n";
        assert_eq!(read_stream(sse.as_bytes()).unwrap(), "{\"a\":1}");
        let failed = "data: {\"type\":\"response.failed\",\"response\":{\"error\":\
                      {\"code\":\"subscription_sharing_usage_limit_exceeded\"}}}\n\n";
        assert_eq!(read_stream(failed.as_bytes()), Err(AiError::UsageLimit));
        assert!(matches!(read_stream("data: {}\n\n".as_bytes()), Err(AiError::Network(_))));
    }

    #[test]
    fn plain_responses_give_text_or_classified_errors() {
        let ok =
            r#"{"output":[{"type":"message","content":[{"type":"output_text","text":"hi"}]}]}"#;
        assert_eq!(read_plain(200, ok).unwrap(), "hi");
        let bad_key = r#"{"error":{"message":"Incorrect API key"}}"#;
        assert!(
            matches!(read_plain(401, bad_key), Err(AiError::SignIn(m)) if m.contains("API key"))
        );
        assert!(matches!(read_plain(200, "<html>"), Err(AiError::Server(_))));
        assert!(matches!(read_plain(500, ""), Err(AiError::Server(m)) if m == "HTTP 500"));
    }

    #[test]
    fn classifies_documented_errors() {
        let e = |status, code: &str| {
            classify_error(
                status,
                &json!({"error": {"code": code, "message": "m", "param": "text.format"}}),
            )
        };
        assert_eq!(e(429, "subscription_sharing_usage_limit_exceeded"), AiError::UsageLimit);
        assert!(matches!(
            e(403, "subscription_sharing_user_not_eligible"),
            AiError::NotEligible(_)
        ));
        assert!(matches!(e(401, "subscription_sharing_invalid_user"), AiError::SignIn(_)));
        assert!(matches!(e(503, "subscription_sharing_usage_unavailable"), AiError::Network(_)));
        assert!(schema_unsupported(&e(400, "subscription_sharing_unsupported_capability")));
        let detail = classify_error(403, &json!({"detail": "nope"}));
        assert!(matches!(detail, AiError::Rejected(m) if m == "nope"));
    }
}
