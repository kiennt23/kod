//! A ChatGPT plan as the model endpoint, through OpenAI's "Sign in with
//! ChatGPT" for open-source and locally hosted apps
//! (<https://developers.openai.com/siwc/token-sharing-open-source>).
//!
//! The agent still speaks the Anthropic Messages API to the gateway. For a
//! plan endpoint the gateway translates each checked request to the
//! Responses API (`POST /v1/responses`, always `store: false` and
//! `stream: true`, as that route requires), reads the whole event stream,
//! and answers with one Messages API response built from
//! `response.completed`. Everything before the upstream call (the shape
//! allowlist, routing, budget reservation, prompt capture) is the same as
//! for an API key endpoint, and the translated response passes through the
//! same metering and output capture.
//!
//! The sign-in itself (`kod-host chatgpt login`) writes a credential record;
//! the gateway owns it from then on. The access token lasts an hour and is
//! refreshed here shortly before it expires. The refresh token rotates on
//! every refresh, so refreshes are serialized and each new record is saved
//! before it is used.
use anyhow::{Context, Result, bail};
use serde_json::{Map, Value, json};
use std::{
    io::Write,
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub const ISSUER: &str = "https://auth.openai.com";
pub const AUTHORIZE_URL: &str = "https://auth.openai.com/api/accounts/authorize";
pub const TOKEN_URL: &str = "https://auth.openai.com/api/accounts/oauth/token";
/// The only upstream a plan token is for, and the OAuth `resource`.
pub const UPSTREAM: &str = "https://api.openai.com";
pub const RESOURCE: &str = "https://api.openai.com/v1";
/// Identity plus ChatGPT plan usage.
pub const SCOPES: &str =
    "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct";
/// The scope that lets requests draw on the plan.
pub const PLAN_SCOPE: &str = "chatgpt.tokens.use.direct";
/// First-time registration's client id; the callback returns the real one.
pub const REGISTRATION_CLIENT: &str = "dynamic_agent_client";
/// The callback's fixed host and path; only the port may vary.
pub const CALLBACK_PATH: &str = "/auth/callback";
pub const CALLBACK_PORT: u16 = 1455;

/// Refresh this long before the access token expires.
const REFRESH_MARGIN: u64 = 300;
/// Bytes of an upstream event stream read before it is cut off as too long.
pub const MAX_STREAM: usize = 32 << 20;

/// A saved sign-in: what `kod-host chatgpt login` writes and the gateway
/// refreshes. One record per account and issued client id.
#[derive(Clone, Debug, PartialEq)]
pub struct Credentials {
    pub client_id: String,
    pub ext_agent_host_id: String,
    pub email: Option<String>,
    pub id_token: Option<String>,
    pub access_token: String,
    pub refresh_token: String,
    /// Unix seconds.
    pub expires_at: u64,
    pub scopes: String,
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

impl Credentials {
    pub fn parse(text: &str) -> Result<Credentials> {
        let v: Value =
            serde_json::from_str(text).context("the ChatGPT sign-in file is not JSON")?;
        let s = |k: &str| -> Result<String> {
            v[k].as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .with_context(|| format!("the ChatGPT sign-in file has no {k}"))
        };
        let opt = |k: &str| v[k].as_str().map(str::to_owned);
        if v["issuer"] != ISSUER {
            bail!("the ChatGPT sign-in file is not from {ISSUER}");
        }
        Ok(Credentials {
            client_id: s("client_id")?,
            ext_agent_host_id: s("ext_agent_host_id")?,
            email: opt("email"),
            id_token: opt("id_token"),
            access_token: s("access_token")?,
            refresh_token: s("refresh_token")?,
            expires_at: v["expires_at"]
                .as_u64()
                .context("the ChatGPT sign-in file has no expires_at")?,
            scopes: s("scopes")?,
        })
    }

    pub fn to_json(&self) -> Value {
        json!({
            "issuer": ISSUER,
            "client_id": self.client_id,
            "ext_agent_host_id": self.ext_agent_host_id,
            "email": self.email,
            "id_token": self.id_token,
            "access_token": self.access_token,
            "refresh_token": self.refresh_token,
            "expires_at": self.expires_at,
            "scopes": self.scopes,
        })
    }

    /// Writes the record owner-only, through a temporary file and a rename,
    /// so a crash never leaves half a record.
    pub fn save(&self, path: &Path) -> Result<()> {
        let dir = path.parent().unwrap_or(Path::new("."));
        let tmp = dir.join(format!(
            ".{}.tmp",
            path.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("chatgpt")
        ));
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&tmp)
            .with_context(|| format!("writing {}", tmp.display()))?;
        f.write_all(serde_json::to_string_pretty(&self.to_json())?.as_bytes())?;
        f.sync_all()?;
        std::fs::rename(&tmp, path).with_context(|| format!("writing {}", path.display()))?;
        Ok(())
    }

    /// Applies a token endpoint response. The refresh token is replaced when
    /// a new one came back.
    pub fn apply(&mut self, token: &Value) -> Result<()> {
        let access = token["access_token"]
            .as_str()
            .filter(|s| !s.is_empty())
            .context("the token response has no access_token")?;
        self.access_token = access.to_owned();
        if let Some(r) = token["refresh_token"].as_str().filter(|s| !s.is_empty()) {
            self.refresh_token = r.to_owned();
        }
        if let Some(id) = token["id_token"].as_str() {
            self.id_token = Some(id.to_owned());
        }
        if let Some(s) = token["scope"].as_str() {
            self.scopes = s.to_owned();
        }
        self.expires_at = now().saturating_add(token["expires_in"].as_u64().unwrap_or(3600));
        Ok(())
    }

    pub fn has_plan_scope(&self) -> bool {
        self.scopes.split_whitespace().any(|s| s == PLAN_SCOPE)
    }
}

/// `application/x-www-form-urlencoded` for a token request.
pub fn form(pairs: &[(&str, &str)]) -> String {
    fn enc(s: &str) -> String {
        s.bytes()
            .map(|b| match b {
                b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                    (b as char).to_string()
                }
                b' ' => "+".into(),
                _ => format!("%{b:02X}"),
            })
            .collect()
    }
    pairs
        .iter()
        .map(|(k, v)| format!("{}={}", enc(k), enc(v)))
        .collect::<Vec<_>>()
        .join("&")
}

/// Token endpoint errors that mean the sign-in is gone and only a new
/// `kod-host chatgpt login` brings it back.
const SIGN_IN_AGAIN: [&str; 6] = [
    "invalid_grant",
    "invalid_refresh_token",
    "token_expired",
    "refresh_token_expired",
    "refresh_token_invalidated",
    "refresh_token_reused",
];

/// The gateway's hold on a sign-in.
pub struct PlanLogin {
    path: PathBuf,
    token_url: String,
    http: reqwest::Client,
    creds: tokio::sync::Mutex<Credentials>,
}

impl PlanLogin {
    /// Reads the record `kod-host chatgpt login` wrote.
    pub fn load(path: &Path) -> Result<PlanLogin> {
        let text =
            std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))?;
        let creds = Credentials::parse(&text)?;
        if !creds.has_plan_scope() {
            bail!("the ChatGPT sign-in was not granted plan usage ({PLAN_SCOPE}); sign in again");
        }
        Ok(PlanLogin {
            path: path.to_owned(),
            token_url: TOKEN_URL.into(),
            http: reqwest::Client::builder()
                .redirect(reqwest::redirect::Policy::none())
                .connect_timeout(Duration::from_secs(10))
                .timeout(Duration::from_secs(30))
                .build()?,
            creds: tokio::sync::Mutex::new(creds),
        })
    }

    /// Points refreshes at another token endpoint; tests use a local one.
    pub fn with_token_url(mut self, url: &str) -> PlanLogin {
        self.token_url = url.into();
        self
    }

    /// A current access token, refreshed first when it is close to expiry.
    /// The error is a reason fit for the audit log; it never holds a token.
    pub async fn bearer(&self) -> std::result::Result<String, String> {
        let mut creds = self.creds.lock().await;
        if creds.expires_at > now().saturating_add(REFRESH_MARGIN) {
            return Ok(creds.access_token.clone());
        }
        let body = form(&[
            ("grant_type", "refresh_token"),
            ("client_id", &creds.client_id),
            ("refresh_token", &creds.refresh_token),
            ("resource", RESOURCE),
        ]);
        let r = self
            .http
            .post(&self.token_url)
            .header("content-type", "application/x-www-form-urlencoded")
            .header("accept", "application/json")
            .body(body)
            .send()
            .await
            .map_err(|_| {
                "the ChatGPT token refresh could not reach the token endpoint".to_owned()
            })?;
        let status = r.status();
        let v: Value = r
            .bytes()
            .await
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or(Value::Null);
        if !status.is_success() {
            let code = v["error"]
                .as_str()
                .or(v["error"]["code"].as_str())
                .unwrap_or("");
            if SIGN_IN_AGAIN.contains(&code) {
                return Err(format!(
                    "the ChatGPT sign-in has ended ({code}); run kod-host chatgpt login again"
                ));
            }
            return Err(format!(
                "the ChatGPT token refresh failed with {status} {code}"
            ));
        }
        let mut next = creds.clone();
        next.apply(&v).map_err(|e| e.to_string())?;
        // Saved before use: the old refresh token is already spent.
        let path = self.path.clone();
        let saved = next.clone();
        tokio::task::spawn_blocking(move || saved.save(&path))
            .await
            .map_err(|e| e.to_string())?
            .map_err(|e| format!("the refreshed ChatGPT sign-in was not saved: {e}"))?;
        *creds = next;
        Ok(creds.access_token.clone())
    }

    /// After the upstream refused the token: refresh before the next request.
    pub async fn expire(&self) {
        self.creds.lock().await.expires_at = 0;
    }
}

/// The checked Messages API request as a Responses API request. Sampling
/// fields the route doesn't take (temperature, top_p, top_k, metadata) and
/// prompt-cache markers are dropped; `max_tokens` can't be passed on because
/// the route has no output cap, so the reservation stays the bound and a
/// response past it halts the run as usual. Thinking blocks from earlier
/// turns are dropped: they can't be replayed to another provider.
pub fn to_responses(req: &Value) -> std::result::Result<Value, String> {
    if req["stream"] == true {
        return Err("streaming is not available with a ChatGPT plan endpoint".into());
    }
    if req.get("stop_sequences").is_some_and(|s| s != &json!([])) {
        return Err("stop_sequences is not available with a ChatGPT plan endpoint".into());
    }
    let mut out = Map::new();
    out.insert("model".into(), req["model"].clone());
    out.insert("store".into(), json!(false));
    out.insert("stream".into(), json!(true));
    if let Some(system) = req.get("system") {
        let text = match system {
            Value::String(s) => s.clone(),
            Value::Array(blocks) => texts(blocks)?.join("\n\n"),
            _ => return Err("system must be text or a list of blocks".into()),
        };
        if !text.is_empty() {
            out.insert("instructions".into(), json!(text));
        }
    }
    let mut input = vec![];
    for m in req["messages"].as_array().into_iter().flatten() {
        let role = m["role"].as_str().unwrap_or_default();
        if role != "user" && role != "assistant" {
            return Err(format!("message role {role:?} is not allowed"));
        }
        message(role, &m["content"], &mut input)?;
    }
    out.insert("input".into(), json!(input));
    if let Some(tools) = req.get("tools").and_then(Value::as_array) {
        let tools: Vec<Value> = tools
            .iter()
            .map(|t| {
                json!({
                    "type": "function",
                    "name": t["name"],
                    "description": t.get("description").cloned().unwrap_or(json!("")),
                    "parameters": t["input_schema"],
                    "strict": false,
                })
            })
            .collect();
        if !tools.is_empty() {
            out.insert("tools".into(), json!(tools));
        }
    }
    if let Some(choice) = req.get("tool_choice") {
        let mapped = match choice["type"].as_str() {
            Some("auto") => json!("auto"),
            Some("any") => json!("required"),
            Some("none") => json!("none"),
            Some("tool") => json!({"type": "function", "name": choice["name"]}),
            _ => return Err("tool_choice type is not allowed".into()),
        };
        out.insert("tool_choice".into(), mapped);
        if choice["disable_parallel_tool_use"] == true {
            out.insert("parallel_tool_calls".into(), json!(false));
        }
    }
    Ok(Value::Object(out))
}

/// The text of text and plain-text document blocks.
fn texts(blocks: &[Value]) -> std::result::Result<Vec<String>, String> {
    blocks
        .iter()
        .map(|b| match b["type"].as_str() {
            Some("text") => Ok(b["text"].as_str().unwrap_or_default().to_owned()),
            Some("document") => Ok(b["source"]["data"].as_str().unwrap_or_default().to_owned()),
            t => Err(format!(
                "a {t:?} block can't be sent to a ChatGPT plan endpoint here"
            )),
        })
        .collect()
}

fn image(b: &Value) -> Value {
    let s = &b["source"];
    json!({
        "type": "input_image",
        "image_url": format!(
            "data:{};base64,{}",
            s["media_type"].as_str().unwrap_or("image/png"),
            s["data"].as_str().unwrap_or_default()
        ),
        "detail": "auto",
    })
}

/// One Messages API message as Responses input items, in block order.
/// Consecutive text and image blocks share one message item; tool calls and
/// their results are items of their own.
fn message(role: &str, content: &Value, input: &mut Vec<Value>) -> std::result::Result<(), String> {
    let (text_type, blocks) = match content {
        Value::String(s) => {
            let t = if role == "user" {
                "input_text"
            } else {
                "output_text"
            };
            input.push(
                json!({"type": "message", "role": role, "content": [{"type": t, "text": s}]}),
            );
            return Ok(());
        }
        Value::Array(b) => (
            if role == "user" {
                "input_text"
            } else {
                "output_text"
            },
            b,
        ),
        _ => return Err("content must be text or a list of blocks".into()),
    };
    let mut parts: Vec<Value> = vec![];
    let flush = |parts: &mut Vec<Value>, input: &mut Vec<Value>| {
        if !parts.is_empty() {
            input.push(json!({"type": "message", "role": role, "content": std::mem::take(parts)}));
        }
    };
    for b in blocks {
        match (role, b["type"].as_str().unwrap_or_default()) {
            (_, "text") => parts.push(json!({"type": text_type, "text": b["text"]})),
            ("user", "document") => {
                parts.push(json!({"type": "input_text", "text": b["source"]["data"]}));
            }
            ("user", "image") => parts.push(image(b)),
            (_, "thinking" | "redacted_thinking") => {}
            ("assistant", "tool_use") => {
                flush(&mut parts, input);
                input.push(json!({
                    "type": "function_call",
                    "call_id": b["id"],
                    "name": b["name"],
                    "arguments": serde_json::to_string(&b["input"]).unwrap_or_else(|_| "{}".into()),
                }));
            }
            ("user", "tool_result") => {
                flush(&mut parts, input);
                let (mut text, mut images) = (String::new(), vec![]);
                match &b["content"] {
                    Value::String(s) => text = s.clone(),
                    Value::Array(inner) => {
                        let mut t = vec![];
                        for i in inner {
                            match i["type"].as_str() {
                                Some("image") => images.push(image(i)),
                                _ => t.extend(texts(std::slice::from_ref(i))?),
                            }
                        }
                        text = t.join("\n");
                    }
                    _ => {}
                }
                if b["is_error"] == true {
                    text = format!("Error: {text}");
                }
                input.push(json!({
                    "type": "function_call_output",
                    "call_id": b["tool_use_id"],
                    "output": text,
                }));
                if !images.is_empty() {
                    input.push(json!({"type": "message", "role": "user", "content": images}));
                }
            }
            (r, t) => return Err(format!("a {t:?} block is not allowed in a {r} message")),
        }
    }
    flush(&mut parts, input);
    Ok(())
}

/// An error in the Messages API's shape, so the agent's client reads it the
/// way it reads Anthropic's own errors.
fn error(status: u16, code: &str, message: &str) -> (u16, Value) {
    let kind = match status {
        429 => "rate_limit_error",
        401 => "authentication_error",
        403 => "permission_error",
        400 => "invalid_request_error",
        503 | 529 => "overloaded_error",
        _ => "api_error",
    };
    let message = if code.is_empty() {
        message.to_owned()
    } else {
        format!("{code}: {message}")
    };
    (
        status,
        json!({"type": "error", "error": {"type": kind, "message": message}}),
    )
}

/// The status for a plan error code; `fallback` when the code is not one of
/// the plan's own.
fn plan_status(code: &str, fallback: u16) -> u16 {
    match code {
        "subscription_sharing_usage_limit_exceeded" => 429,
        "subscription_sharing_usage_unavailable" | "subscription_sharing_user_unavailable" => 503,
        "subscription_sharing_user_not_eligible"
        | "subscription_sharing_route_not_supported"
        | "chatpass_v2_scope_not_authorized"
        | "chatpass_v2_invalid_authorization_context" => 403,
        "subscription_sharing_invalid_user" => 401,
        "subscription_sharing_unsupported_capability" => 400,
        _ => fallback,
    }
}

/// A refusal the upstream sent before any stream: `{"detail": ...}` or
/// `{"error": {"code", "message", "param"}}`.
pub fn from_error(status: u16, body: &[u8]) -> (u16, Value) {
    let v: Value = serde_json::from_slice(body).unwrap_or(Value::Null);
    let e = &v["error"];
    let code = e["code"].as_str().unwrap_or_default();
    let mut message = e["message"]
        .as_str()
        .or(v["detail"].as_str())
        .unwrap_or("the ChatGPT plan endpoint refused the request")
        .to_owned();
    if let Some(p) = e["param"].as_str() {
        message = format!("{message} (param {p})");
    }
    error(plan_status(code, status), code, &message)
}

/// The Messages API response for a Responses event stream: the message from
/// `response.completed` (or `response.incomplete`), or the error a
/// `response.failed` or `error` event carried. A stream that ends without
/// any of these is a 502, and its cost is unknown.
pub fn from_stream(body: &[u8]) -> (u16, Value) {
    let mut last: Option<Value> = None;
    for line in body.split(|&b| b == b'\n') {
        let Some(data) = line.strip_prefix(b"data:") else {
            continue;
        };
        let Ok(v) = serde_json::from_slice::<Value>(data.trim_ascii()) else {
            continue;
        };
        if matches!(
            v["type"].as_str(),
            Some("response.completed" | "response.incomplete" | "response.failed" | "error")
        ) {
            last = Some(v);
        }
    }
    let Some(v) = last else {
        return error(
            502,
            "",
            "the ChatGPT plan stream ended before the response was complete",
        );
    };
    match v["type"].as_str() {
        Some("response.failed") => {
            let e = &v["response"]["error"];
            let code = e["code"].as_str().unwrap_or_default();
            error(
                plan_status(code, 502),
                code,
                e["message"].as_str().unwrap_or("the response failed"),
            )
        }
        Some("error") => {
            let code = v["code"]
                .as_str()
                .or(v["error"]["code"].as_str())
                .unwrap_or_default();
            let message = v["message"]
                .as_str()
                .or(v["error"]["message"].as_str())
                .unwrap_or("the response failed");
            error(plan_status(code, 502), code, message)
        }
        _ => to_message(&v["response"]),
    }
}

/// A finished Responses object as a Messages API message.
fn to_message(r: &Value) -> (u16, Value) {
    let mut content = vec![];
    let mut called = false;
    for item in r["output"].as_array().into_iter().flatten() {
        match item["type"].as_str() {
            Some("message") => {
                for part in item["content"].as_array().into_iter().flatten() {
                    match part["type"].as_str() {
                        Some("output_text") => {
                            content.push(json!({"type": "text", "text": part["text"]}));
                        }
                        Some("refusal") => {
                            content.push(json!({"type": "text", "text": part["refusal"]}));
                        }
                        _ => {}
                    }
                }
            }
            Some("function_call") => {
                let args = item["arguments"].as_str().unwrap_or("{}");
                let Ok(input @ Value::Object(_)) = serde_json::from_str::<Value>(args) else {
                    return error(
                        502,
                        "",
                        "the model's tool call arguments are not a JSON object",
                    );
                };
                called = true;
                content.push(json!({
                    "type": "tool_use",
                    "id": item["call_id"],
                    "name": item["name"],
                    "input": input,
                }));
            }
            _ => {}
        }
    }
    let reason = r["incomplete_details"]["reason"].as_str();
    let stop = match (r["status"].as_str(), reason) {
        (Some("incomplete"), Some("max_output_tokens")) => "max_tokens",
        (Some("incomplete"), Some("content_filter")) => "refusal",
        _ if called => "tool_use",
        _ => "end_turn",
    };
    let mut msg = json!({
        "id": r["id"],
        "type": "message",
        "role": "assistant",
        "model": r["model"],
        "content": content,
        "stop_reason": stop,
        "stop_sequence": null,
    });
    let u = &r["usage"];
    if let (Some(input), Some(output)) = (u["input_tokens"].as_u64(), u["output_tokens"].as_u64()) {
        let cached = u["input_tokens_details"]["cached_tokens"]
            .as_u64()
            .unwrap_or(0);
        msg["usage"] = json!({
            "input_tokens": input.saturating_sub(cached),
            "output_tokens": output,
            "cache_creation_input_tokens": 0,
            "cache_read_input_tokens": cached.min(input),
        });
    }
    (200, msg)
}
