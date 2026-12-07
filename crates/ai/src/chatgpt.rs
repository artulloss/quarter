//! "Sign in with ChatGPT": the user's ChatGPT plan pays for AI requests.
//!
//! Follows OpenAI's open-source track (developers.openai.com/siwc, checked
//! 2026-12-03): no client secret and no pre-issued client id.
//!
//! * First sign-in registers this install: `client_id=dynamic_agent_client`
//!   plus `agent_name_hint` and a stable per-host `ext_agent_host_id`; the
//!   callback returns the issued client id, which is saved and used from then
//!   on (token exchange, refresh, re-sign-in, revocation).
//! * Authorization code + PKCE (S256), loopback redirect on `127.0.0.1`
//!   (never `localhost`), listener started before the browser opens.
//! * Scopes: `openid profile email` (identity) and `offline_access
//!   resource.invoke chatgpt.tokens.use.direct` (plan usage), with
//!   `resource=https://api.openai.com/v1`. A user can decline plan usage on
//!   the consent screen; [`Credentials::plan_granted`] tells.
//! * The ID token's signature (JWKS), issuer, audience, expiry and nonce are
//!   verified before the account is trusted.
//! * Access tokens last an hour; refresh tokens rotate (30 days, renewed on
//!   each refresh). Refreshes are serialized and the newest token set is
//!   always the one stored.
//! * Requests go only to `POST /v1/responses` with `store: false` and
//!   `stream: true`.

use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::responses::{self, Format};
use crate::util::{self, b64url_decode, parse_query, query_string, random_token};
use crate::{AiError, AiProvider, AiResult, Answer, Request};

pub const ISSUER: &str = "https://auth.openai.com";
pub const AUTHORIZE_URL: &str = "https://auth.openai.com/api/accounts/authorize";
pub const TOKEN_URL: &str = "https://auth.openai.com/api/accounts/oauth/token";
const DISCOVERY_URL: &str = "https://auth.openai.com/.well-known/openid-configuration";
const JWKS_URL: &str = "https://auth.openai.com/.well-known/jwks.json";
const REVOKE_URL: &str = "https://auth.openai.com/api/accounts/oauth/revoke";
pub const RESOURCE: &str = "https://api.openai.com/v1";
const MODELS_URL: &str = "https://api.openai.com/v1/models";
pub const SCOPES: &str =
    "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
pub const PLAN_SCOPE: &str = "chatgpt.tokens.use.direct";
/// First-time registration entry point; never stored or used for tokens.
const REGISTRATION_CLIENT: &str = "dynamic_agent_client";
/// Our app's name, the same on every install.
pub const AGENT_NAME: &str = "Quarter";
const CALLBACK_PATH: &str = "/auth/callback";
const PREFERRED_PORT: u16 = 1455;
const SIGN_IN_TIMEOUT: Duration = Duration::from_secs(5 * 60);
/// Refresh this long before the access token expires.
const REFRESH_MARGIN_MS: i64 = 2 * 60 * 1000;

/// One signed-in account. Stored as JSON in the Keychain only.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Credentials {
    /// The client id issued to this install at first sign-in.
    pub client_id: String,
    pub access_token: String,
    pub refresh_token: String,
    pub id_token: String,
    /// Access-token expiry, epoch ms.
    pub expires_at: i64,
    pub scope: String,
    /// Stable account key (ID token `sub`).
    pub account: String,
    pub email: String,
}

impl Credentials {
    pub fn plan_granted(&self) -> bool {
        self.scope.split_whitespace().any(|s| s == PLAN_SCOPE)
    }

    pub fn to_json(&self) -> String {
        json!({
            "client_id": self.client_id, "access_token": self.access_token,
            "refresh_token": self.refresh_token, "id_token": self.id_token,
            "expires_at": self.expires_at, "scope": self.scope,
            "account": self.account, "email": self.email,
        })
        .to_string()
    }

    pub fn from_json(s: &str) -> Option<Self> {
        let v: Value = serde_json::from_str(s).ok()?;
        let s = |k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
        let c = Credentials {
            client_id: s("client_id"),
            access_token: s("access_token"),
            refresh_token: s("refresh_token"),
            id_token: s("id_token"),
            expires_at: v.get("expires_at").and_then(Value::as_i64).unwrap_or(0),
            scope: s("scope"),
            account: s("account"),
            email: s("email"),
        };
        (!c.client_id.is_empty() && !c.refresh_token.is_empty()).then_some(c)
    }
}

pub struct SignIn<'a> {
    /// Persistent, random, one per Mac (`ext_agent_host_id`).
    pub host_id: &'a str,
    /// Client id issued by an earlier sign-in on this Mac, if any.
    pub client_id: Option<&'a str>,
    /// Show the consent screen again (e.g. to allow plan usage after
    /// declining it).
    pub consent: bool,
    pub login_hint: Option<&'a str>,
    /// Opens the authorization URL in the user's browser.
    pub open_browser: &'a dyn Fn(&str) -> Result<(), String>,
    /// Set to abandon a sign-in that is waiting for the browser.
    pub cancel: &'a AtomicBool,
}

/// A new random `ext_agent_host_id` (persist it; one per host): a UUIDv4
/// as `urn:uuid:…`, one of the formats the authorize endpoint accepts.
pub fn new_host_id() -> String {
    let mut b = util::random_bytes::<16>();
    b[6] = (b[6] & 0x0f) | 0x40; // version 4
    b[8] = (b[8] & 0x3f) | 0x80; // RFC 4122 variant
    let hex: String = b.iter().map(|x| format!("{x:02x}")).collect();
    format!(
        "urn:uuid:{}-{}-{}-{}-{}",
        &hex[0..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..32]
    )
}

/// Whether a saved host id is in a format the authorize endpoint accepts
/// (ids from older builds were bare random tokens and are rejected).
pub fn is_valid_host_id(id: &str) -> bool {
    ["urn:uuid:", "urn:ietf:params:oauth:jwk-thumbprint:", "did:key:"]
        .iter()
        .any(|p| id.len() > p.len() && id.starts_with(p))
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Runs the browser sign-in and returns verified credentials. Blocks until
/// the browser comes back, the user cancels, or five minutes pass.
pub fn sign_in(opts: &SignIn<'_>) -> AiResult<Credentials> {
    let net =
        |e: std::io::Error| AiError::Network(format!("could not listen for the sign-in: {e}"));
    // Only the port may vary between sign-ins; prefer the documented one.
    let listener = TcpListener::bind(("127.0.0.1", PREFERRED_PORT))
        .or_else(|_| TcpListener::bind(("127.0.0.1", 0)))
        .map_err(net)?;
    let port = listener.local_addr().map_err(net)?.port();
    let redirect_uri = format!("http://127.0.0.1:{port}{CALLBACK_PATH}");
    let verifier = random_token::<32>();
    let challenge = util::pkce_challenge(&verifier);
    let state = random_token::<16>();
    let nonce = random_token::<16>();
    let client = opts.client_id.filter(|c| !c.is_empty());

    let mut params = vec![
        ("client_id", client.unwrap_or(REGISTRATION_CLIENT)),
        ("ext_agent_host_id", opts.host_id),
        ("response_type", "code"),
        ("redirect_uri", &redirect_uri),
        ("scope", SCOPES),
        ("resource", RESOURCE),
        ("state", &state),
        ("nonce", &nonce),
        ("code_challenge_method", "S256"),
        ("code_challenge", &challenge),
    ];
    if client.is_none() {
        params.push(("agent_name_hint", AGENT_NAME));
    }
    if opts.consent {
        params.push(("prompt", "consent"));
    }
    if let Some(hint) = opts.login_hint.filter(|h| !h.is_empty()) {
        params.push(("login_hint", hint));
    }
    let url = format!("{AUTHORIZE_URL}?{}", query_string(&params));
    (opts.open_browser)(&url).map_err(AiError::Network)?;

    let callback = wait_for_callback(&listener, opts.cancel)?;
    let get = |k: &str| callback.iter().find(|(key, _)| key == k).map(|(_, v)| v.as_str());
    if get("state") != Some(state.as_str()) {
        return Err(AiError::SignIn(
            "sign-in failed: the response did not match the request".into(),
        ));
    }
    if let Some(err) = get("error") {
        let detail = get("error_description").unwrap_or(err);
        return Err(AiError::SignIn(format!("sign-in was not completed: {detail}")));
    }
    let code = get("code").ok_or_else(|| AiError::SignIn("sign-in returned no code".into()))?;
    let client_id = match (get("client_id").filter(|c| !c.is_empty()), client) {
        (Some(issued), _) => issued.to_string(),
        (None, Some(saved)) => saved.to_string(),
        (None, None) => {
            return Err(AiError::SignIn(
                "ChatGPT did not finish registering Quarter. Please try again".into(),
            ));
        }
    };

    let agent = http_agent();
    let token = post_form(
        &agent,
        TOKEN_URL,
        &[
            ("grant_type", "authorization_code"),
            ("client_id", &client_id),
            ("code", code),
            ("code_verifier", &verifier),
            ("redirect_uri", &redirect_uri),
            ("resource", RESOURCE),
        ],
    )?;
    let id_token = token.get("id_token").and_then(Value::as_str).unwrap_or("").to_string();
    let claims = verify_id_token(&agent, &id_token, &client_id, Some(&nonce))?;
    credentials_from(&token, client_id, &claims, None)
}

fn credentials_from(
    token: &Value,
    client_id: String,
    claims: &Value,
    previous: Option<&Credentials>,
) -> AiResult<Credentials> {
    let s = |k: &str| token.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    let keep = |new: String, old: Option<&String>| {
        if new.is_empty() { old.cloned().unwrap_or_default() } else { new }
    };
    let access_token = s("access_token");
    if access_token.is_empty() {
        return Err(AiError::Server("sign-in returned no access token".into()));
    }
    let claim = |k: &str| claims.get(k).and_then(Value::as_str).map(str::to_string);
    let expires_in = token.get("expires_in").and_then(Value::as_i64).unwrap_or(3600);
    Ok(Credentials {
        client_id,
        access_token,
        refresh_token: keep(s("refresh_token"), previous.map(|p| &p.refresh_token)),
        id_token: keep(s("id_token"), previous.map(|p| &p.id_token)),
        expires_at: now_ms() + expires_in * 1000,
        scope: keep(s("scope"), previous.map(|p| &p.scope)),
        account: claim("sub").or_else(|| previous.map(|p| p.account.clone())).unwrap_or_default(),
        email: claim("email").or_else(|| previous.map(|p| p.email.clone())).unwrap_or_default(),
    })
}

/// Accepts connections until the OAuth callback arrives. Other requests (a
/// browser asking for `/favicon.ico`) get a 404.
fn wait_for_callback(
    listener: &TcpListener,
    cancel: &AtomicBool,
) -> AiResult<Vec<(String, String)>> {
    listener
        .set_nonblocking(true)
        .map_err(|e| AiError::Network(format!("sign-in listener: {e}")))?;
    let deadline = Instant::now() + SIGN_IN_TIMEOUT;
    loop {
        if cancel.load(Ordering::Relaxed) {
            return Err(AiError::SignIn("sign-in cancelled".into()));
        }
        if Instant::now() > deadline {
            return Err(AiError::SignIn("sign-in timed out. Try again".into()));
        }
        match listener.accept() {
            Ok((stream, _)) => {
                if let Some(query) = handle_connection(stream) {
                    return Ok(parse_query(&query));
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => return Err(AiError::Network(format!("sign-in listener: {e}"))),
        }
    }
}

/// Reads one HTTP request; returns the callback's query string, if it was one.
fn handle_connection(mut stream: TcpStream) -> Option<String> {
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut buf = Vec::new();
    let mut chunk = [0u8; 2048];
    while !buf.windows(4).any(|w| w == b"\r\n\r\n") && buf.len() < 16 * 1024 {
        match stream.read(&mut chunk) {
            Ok(0) | Err(_) => break,
            Ok(n) => buf.extend_from_slice(&chunk[..n]),
        }
    }
    let head = String::from_utf8_lossy(&buf);
    let target = head.lines().next()?.split_whitespace().nth(1)?.to_string();
    let (path, query) = target.split_once('?').unwrap_or((&target, ""));
    if path != CALLBACK_PATH {
        let _ = stream
            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
        return None;
    }
    let ok = !query.contains("error=");
    let body = format!(
        "<!doctype html><meta charset=utf-8><title>Quarter</title>\
         <body style=\"font:15px -apple-system,sans-serif;margin:15vh auto;max-width:28em;\
         text-align:center\"><h2>{}</h2><p>You can close this tab and return to Quarter.</p>\
         </body>",
        if ok { "Signed in to Quarter" } else { "Sign-in was not completed" }
    );
    let _ = write!(
        stream,
        "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\
         Cache-Control: no-store\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    Some(query.to_string())
}

fn http_agent() -> ureq::Agent {
    ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(30)))
        .http_status_as_error(false)
        .user_agent(concat!("Quarter/", env!("CARGO_PKG_VERSION")))
        .build()
        .into()
}

/// POSTs a form to the auth server; maps OAuth errors.
fn post_form(agent: &ureq::Agent, url: &str, form: &[(&str, &str)]) -> AiResult<Value> {
    let mut resp = agent
        .post(url)
        .header("Accept", "application/json")
        .send_form(form.iter().copied())
        .map_err(|e| AiError::Network(e.to_string()))?;
    let status = resp.status().as_u16();
    let text = resp.body_mut().read_to_string().unwrap_or_default();
    let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    if (200..300).contains(&status) {
        return Ok(v);
    }
    let code = v.get("error").and_then(Value::as_str).unwrap_or("");
    let detail = v.get("error_description").and_then(Value::as_str).unwrap_or(code);
    Err(match code {
        "invalid_grant"
        | "invalid_refresh_token"
        | "token_expired"
        | "refresh_token_expired"
        | "refresh_token_invalidated"
        | "refresh_token_reused" => {
            AiError::SignIn("ChatGPT sign-in expired. Sign in again in Settings".into())
        }
        "invalid_client" => {
            AiError::Rejected(format!("ChatGPT sign-in is misconfigured: {detail}"))
        }
        _ if status >= 500 => AiError::Server(format!("ChatGPT sign-in failed (HTTP {status})")),
        _ => AiError::SignIn(format!("ChatGPT sign-in failed: {detail}")),
    })
}

/// Uses the refresh token. Errors meaning "the grant is gone" come back as
/// [`AiError::SignIn`]; the caller should then forget the credentials.
pub fn refresh(creds: &Credentials) -> AiResult<Credentials> {
    let agent = http_agent();
    let token = post_form(
        &agent,
        TOKEN_URL,
        &[
            ("grant_type", "refresh_token"),
            ("client_id", &creds.client_id),
            ("refresh_token", &creds.refresh_token),
            ("resource", RESOURCE),
        ],
    )?;
    // A refreshed ID token (if any) is verified like the first one.
    let claims = match token.get("id_token").and_then(Value::as_str) {
        Some(id) if !id.is_empty() => verify_id_token(&agent, id, &creds.client_id, None)?,
        _ => Value::Null,
    };
    credentials_from(&token, creds.client_id.clone(), &claims, Some(creds))
}

/// Revokes the refresh token (sign out). Best effort: the local copy is
/// deleted by the caller either way.
pub fn revoke(creds: &Credentials) -> AiResult<()> {
    let agent = http_agent();
    let endpoint = agent
        .get(DISCOVERY_URL)
        .call()
        .ok()
        .and_then(|mut r| r.body_mut().read_to_string().ok())
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .and_then(|v| v.get("revocation_endpoint").and_then(Value::as_str).map(str::to_string))
        .unwrap_or_else(|| REVOKE_URL.to_string());
    post_form(
        &agent,
        &endpoint,
        &[
            ("token", &creds.refresh_token),
            ("token_type_hint", "refresh_token"),
            ("client_id", &creds.client_id),
        ],
    )
    .map(|_| ())
}

/// Models the signed-in account may use: `(slug, display name)`, in the
/// order the server lists them.
pub fn list_models(access_token: &str) -> AiResult<Vec<(String, String)>> {
    let mut resp = http_agent()
        .get(MODELS_URL)
        .header("Authorization", &format!("Bearer {access_token}"))
        .call()
        .map_err(|e| AiError::Network(e.to_string()))?;
    let status = resp.status().as_u16();
    let text = resp.body_mut().read_to_string().unwrap_or_default();
    let v: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
    if !(200..300).contains(&status) {
        return Err(responses::classify_error(status, &v));
    }
    Ok(parse_models(&v))
}

fn parse_models(v: &Value) -> Vec<(String, String)> {
    let list = v.get("data").or_else(|| v.get("models")).and_then(Value::as_array);
    list.into_iter()
        .flatten()
        .filter(|m| m.get("visibility").and_then(Value::as_str).is_none_or(|vis| vis == "list"))
        .filter_map(|m| {
            let slug = m.get("slug").or_else(|| m.get("id")).and_then(Value::as_str)?;
            let name = m.get("display_name").and_then(Value::as_str).unwrap_or(slug);
            Some((slug.to_string(), name.to_string()))
        })
        .collect()
}

// ---- ID token -------------------------------------------------------------------

/// Verifies an RS256 ID token against the issuer's JWKS and checks `iss`,
/// `aud`, `exp` and (on sign-in) `nonce`. Returns its claims.
fn verify_id_token(
    agent: &ureq::Agent,
    token: &str,
    client_id: &str,
    nonce: Option<&str>,
) -> AiResult<Value> {
    let bad = |why: &str| AiError::SignIn(format!("sign-in could not be verified ({why})"));
    let mut parts = token.split('.');
    let (Some(h), Some(p), Some(s), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(bad("malformed ID token"));
    };
    let json_part = |part: &str| -> Option<Value> {
        b64url_decode(part).and_then(|b| serde_json::from_slice(&b).ok())
    };
    let header = json_part(h).ok_or_else(|| bad("header"))?;
    let claims = json_part(p).ok_or_else(|| bad("claims"))?;
    let signature = b64url_decode(s).ok_or_else(|| bad("signature"))?;
    if header.get("alg").and_then(Value::as_str) != Some("RS256") {
        return Err(bad("unexpected algorithm"));
    }
    let kid = header.get("kid").and_then(Value::as_str).unwrap_or("");
    let jwks: Value = agent
        .get(JWKS_URL)
        .call()
        .map_err(|e| AiError::Network(e.to_string()))?
        .body_mut()
        .read_to_string()
        .ok()
        .and_then(|t| serde_json::from_str(&t).ok())
        .ok_or_else(|| AiError::Network("could not load OpenAI's signing keys".into()))?;
    let key = jwks
        .get("keys")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .find(|k| kid.is_empty() || k.get("kid").and_then(Value::as_str) == Some(kid))
        .ok_or_else(|| bad("unknown signing key"))?;
    let component = |name: &str| key.get(name).and_then(Value::as_str).and_then(b64url_decode);
    let (n, e) =
        (component("n").ok_or_else(|| bad("key"))?, component("e").ok_or_else(|| bad("key"))?);
    let signed = &token[..h.len() + 1 + p.len()];
    ring::signature::RsaPublicKeyComponents { n: &n, e: &e }
        .verify(&ring::signature::RSA_PKCS1_2048_8192_SHA256, signed.as_bytes(), &signature)
        .map_err(|_| bad("bad signature"))?;
    check_claims(&claims, client_id, nonce, now_ms() / 1000).map_err(|w| bad(&w))?;
    Ok(claims)
}

fn check_claims(
    c: &Value,
    client_id: &str,
    nonce: Option<&str>,
    now_secs: i64,
) -> Result<(), String> {
    if c.get("iss").and_then(Value::as_str).map(|i| i.trim_end_matches('/')) != Some(ISSUER) {
        return Err("issuer".into());
    }
    let aud_ok = match c.get("aud") {
        Some(Value::String(a)) => a == client_id,
        Some(Value::Array(a)) => a.iter().any(|x| x.as_str() == Some(client_id)),
        _ => false,
    };
    if !aud_ok {
        return Err("audience".into());
    }
    // A minute of leeway for clock skew.
    if c.get("exp").and_then(Value::as_i64).is_none_or(|exp| exp + 60 < now_secs) {
        return Err("expired".into());
    }
    if let Some(n) = nonce
        && c.get("nonce").and_then(Value::as_str) != Some(n)
    {
        return Err("nonce".into());
    }
    if c.get("sub").and_then(Value::as_str).is_none_or(str::is_empty) {
        return Err("no account id".into());
    }
    Ok(())
}

// ---- Provider -------------------------------------------------------------------

pub struct ChatGptProvider {
    creds: Mutex<Credentials>,
    /// Persists a refreshed token set (Keychain). Called with the lock held,
    /// so the stored copy is always the newest.
    save: Box<dyn Fn(&Credentials) + Send + Sync>,
    /// Configured model, or the first listed one once looked up.
    model: Mutex<Option<String>>,
    agent: ureq::Agent,
}

impl ChatGptProvider {
    pub fn new(
        creds: Credentials,
        model: &str,
        save: Box<dyn Fn(&Credentials) + Send + Sync>,
    ) -> Self {
        let model = Some(model.trim().to_string()).filter(|m| !m.is_empty());
        Self { creds: Mutex::new(creds), save, model: Mutex::new(model), agent: responses::agent() }
    }

    pub fn email(&self) -> String {
        self.creds.lock().unwrap().email.clone()
    }

    /// A valid access token, refreshing it first if it is about to expire.
    fn access_token(&self, force: bool) -> AiResult<String> {
        let mut creds = self.creds.lock().unwrap();
        if force || creds.expires_at - now_ms() < REFRESH_MARGIN_MS {
            let fresh = refresh(&creds)?;
            (self.save)(&fresh);
            *creds = fresh;
        }
        if !creds.plan_granted() {
            return Err(AiError::NotEligible(
                "Plan usage wasn't allowed when signing in. Sign in again and allow it".into(),
            ));
        }
        Ok(creds.access_token.clone())
    }

    fn model(&self, token: &str) -> AiResult<String> {
        if let Some(m) = self.model.lock().unwrap().clone() {
            return Ok(m);
        }
        let first =
            list_models(token)?.into_iter().next().map(|(slug, _)| slug).ok_or_else(|| {
                AiError::NotEligible("no models are available to this account".into())
            })?;
        *self.model.lock().unwrap() = Some(first.clone());
        Ok(first)
    }
}

impl AiProvider for ChatGptProvider {
    fn label(&self) -> String {
        "ChatGPT plan".into()
    }

    fn uses_chatgpt_plan(&self) -> bool {
        true
    }

    fn complete(&self, request: &Request) -> AiResult<Answer> {
        let mut token = self.access_token(false)?;
        let model = self.model(&token)?;
        let send = |token: &str, format| {
            let body = responses::body(&model, request, true, format);
            responses::send(&self.agent, token, &body, true)
        };
        let mut format = Format::Schema;
        let mut refreshed = false;
        loop {
            match send(&token, format) {
                Err(e)
                    if format == Format::Schema
                        && request.schema.is_some()
                        && responses::schema_unsupported(&e) =>
                {
                    format = Format::Text;
                }
                // The access token may have been revoked or expired early.
                Err(AiError::SignIn(_)) if !refreshed => {
                    refreshed = true;
                    token = self.access_token(true)?;
                }
                result => {
                    let via = match format {
                        Format::Schema => self.label(),
                        Format::Text => format!("{} (text JSON)", self.label()),
                    };
                    return result.map(|text| Answer { text, via });
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn host_id_is_urn_uuid_v4() {
        let id = super::new_host_id();
        let uuid = id.strip_prefix("urn:uuid:").unwrap();
        let parts: Vec<_> = uuid.split('-').map(str::len).collect();
        assert_eq!(parts, [8, 4, 4, 4, 12]);
        assert_eq!(&uuid[14..15], "4");
        assert!(matches!(&uuid[19..20], "8" | "9" | "a" | "b"));
        assert!(super::is_valid_host_id(&id));
        assert!(!super::is_valid_host_id("Zm9vYmFyYmF6cXV4"));
        assert_ne!(id, super::new_host_id());
    }

    use super::*;

    #[test]
    fn credentials_round_trip_and_scope_check() {
        let c = Credentials {
            client_id: "oaiapp_1".into(),
            access_token: "a".into(),
            refresh_token: "r".into(),
            id_token: "i".into(),
            expires_at: 5,
            scope: "openid offline_access chatgpt.tokens.use.direct".into(),
            account: "user-1".into(),
            email: "me@example.com".into(),
        };
        assert_eq!(Credentials::from_json(&c.to_json()), Some(c.clone()));
        assert!(c.plan_granted());
        let declined = Credentials { scope: "openid profile email".into(), ..c };
        assert!(!declined.plan_granted());
        assert_eq!(Credentials::from_json("{}"), None);
    }

    #[test]
    fn claims_are_checked() {
        let good = json!({"iss": ISSUER, "aud": "oaiapp_1", "exp": 2000, "nonce": "n", "sub": "u"});
        assert_eq!(check_claims(&good, "oaiapp_1", Some("n"), 1000), Ok(()));
        let arr = json!({"iss": "https://auth.openai.com/", "aud": ["x", "oaiapp_1"],
                         "exp": 2000, "sub": "u"});
        assert_eq!(check_claims(&arr, "oaiapp_1", None, 1000), Ok(()));
        assert_eq!(check_claims(&good, "other", Some("n"), 1000), Err("audience".into()));
        assert_eq!(check_claims(&good, "oaiapp_1", Some("x"), 1000), Err("nonce".into()));
        assert_eq!(check_claims(&good, "oaiapp_1", Some("n"), 9000), Err("expired".into()));
        let evil = json!({"iss": "https://evil", "aud": "oaiapp_1", "exp": 2000, "sub": "u"});
        assert_eq!(check_claims(&evil, "oaiapp_1", None, 1000), Err("issuer".into()));
    }

    #[test]
    fn models_keep_listed_entries_in_order() {
        let v = json!({"data": [
            {"slug": "gpt-a", "display_name": "A", "visibility": "list"},
            {"slug": "gpt-hidden", "visibility": "hidden"},
            {"id": "gpt-b"},
        ]});
        assert_eq!(
            parse_models(&v),
            vec![("gpt-a".into(), "A".into()), ("gpt-b".into(), "gpt-b".into())]
        );
    }

    #[test]
    fn callback_listener_answers_and_returns_the_query() {
        let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let client = std::thread::spawn(move || {
            let get = |path: &str| {
                let mut s = TcpStream::connect(("127.0.0.1", port)).unwrap();
                write!(s, "GET {path} HTTP/1.1\r\nHost: x\r\n\r\n").unwrap();
                let mut out = String::new();
                let _ = s.read_to_string(&mut out);
                out
            };
            (get("/favicon.ico"), get("/auth/callback?code=abc&state=s%201&client_id=oaiapp_9"))
        });
        let q = wait_for_callback(&listener, &AtomicBool::new(false)).unwrap();
        let (fav, ok) = client.join().unwrap();
        assert!(fav.starts_with("HTTP/1.1 404"));
        assert!(ok.contains("Signed in to Quarter"));
        assert!(q.contains(&("state".into(), "s 1".into())));
        assert!(q.contains(&("client_id".into(), "oaiapp_9".into())));
    }
}
