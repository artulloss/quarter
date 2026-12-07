//! HTTP for the web build: the browser's `fetch`. api.openai.com allows
//! requests from other sites (CORS), so the API-key backend works from the
//! website's demo. The ChatGPT plan route does not, and is native-only.

use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen_futures::JsFuture;
use web_sys::{AbortSignal, Headers, Request, RequestInit, Response};

use crate::{AiError, AiResult};

/// Same limit as the native agent's global timeout.
const TIMEOUT_MS: u32 = 120_000;

/// POSTs a JSON body with a bearer token. Returns the status and body text;
/// only a failure to get any response at all is an error.
pub async fn post_json(url: &str, bearer: &str, body: &str) -> AiResult<(u16, String)> {
    let headers = Headers::new().map_err(network)?;
    headers.set("Authorization", &format!("Bearer {bearer}")).map_err(network)?;
    headers.set("Content-Type", "application/json").map_err(network)?;
    headers.set("Accept", "application/json").map_err(network)?;
    let init = RequestInit::new();
    init.set_method("POST");
    init.set_headers(&headers);
    init.set_body(&JsValue::from_str(body));
    init.set_signal(Some(&AbortSignal::timeout_with_u32(TIMEOUT_MS)));
    let request = Request::new_with_str_and_init(url, &init).map_err(network)?;
    let window = web_sys::window().ok_or_else(|| AiError::Network("no browser window".into()))?;
    let response: Response = JsFuture::from(window.fetch_with_request(&request))
        .await
        .map_err(network)?
        .dyn_into()
        .map_err(network)?;
    let text = JsFuture::from(response.text().map_err(network)?).await.map_err(network)?;
    Ok((response.status(), text.as_string().unwrap_or_default()))
}

/// `fetch` rejects only when there is no readable response. OpenAI sends
/// its 401 (bad key) without CORS headers, so the browser reports a wrong
/// key exactly like being offline: say both.
fn network(e: JsValue) -> AiError {
    let get = |k: &str| js_sys::Reflect::get(&e, &k.into()).ok().and_then(|v| v.as_string());
    AiError::Network(match get("name").as_deref() {
        Some("TypeError") => "check the API key and your connection".into(),
        Some("TimeoutError") => "OpenAI took too long to answer".into(),
        _ => get("message").or_else(|| e.as_string()).unwrap_or_else(|| "request failed".into()),
    })
}
