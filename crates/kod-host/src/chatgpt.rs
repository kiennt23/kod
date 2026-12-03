//! `kod-host chatgpt login`: Sign in with ChatGPT so the gateway can use a
//! ChatGPT plan (see `kod_llm_proxy::chatgpt`).
//!
//! The flow is the one OpenAI documents for open-source and locally hosted
//! apps: an authorization code with PKCE, answered on a loopback callback
//! (`http://127.0.0.1:<port>/auth/callback`). The first sign-in registers kod
//! with `client_id=dynamic_agent_client` and the callback returns the client
//! id issued for this account; later sign-ins reuse it, and the host id.
//! The record is written owner-only; the gateway refreshes it from then on.
use anyhow::{Context, Result, bail};
use base64::Engine;
use kod_llm_proxy::chatgpt::{
    AUTHORIZE_URL, CALLBACK_PATH, CALLBACK_PORT, Credentials, REGISTRATION_CLIENT, RESOURCE,
    SCOPES, TOKEN_URL, UPSTREAM, form,
};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    time::{Duration, Instant},
};

/// The name OpenAI shows the person on the consent screen.
pub const APP_NAME: &str = "kod";

/// Where the sign-in goes; tests point these at local fixtures.
pub struct Endpoints {
    pub authorize: String,
    pub token: String,
    /// The Responses API root, for listing models.
    pub api: String,
    /// The preferred callback port; another is used when it is taken.
    pub port: u16,
    /// How long to wait for the browser to come back.
    pub wait: Duration,
}

impl Default for Endpoints {
    fn default() -> Self {
        Endpoints {
            authorize: AUTHORIZE_URL.into(),
            token: TOKEN_URL.into(),
            api: UPSTREAM.into(),
            port: CALLBACK_PORT,
            wait: Duration::from_secs(600),
        }
    }
}

fn random(n: usize) -> Result<Vec<u8>> {
    let mut b = vec![0; n];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut b)?;
    Ok(b)
}

fn b64(bytes: &[u8]) -> String {
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(bytes)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A random UUID (version 4) as a URN, the host id OpenAI asks for.
fn host_id() -> Result<String> {
    let mut b = random(16)?;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h = hex(&b);
    Ok(format!(
        "urn:uuid:{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    ))
}

fn decode(s: &str) -> String {
    let s = s.replace('+', " ");
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%'
            && i + 2 < b.len()
            && let Ok(v) =
                u8::from_str_radix(std::str::from_utf8(&b[i + 1..i + 3]).unwrap_or(""), 16)
        {
            out.push(v);
            i += 3;
            continue;
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn query(q: &str) -> Vec<(String, String)> {
    q.split('&')
        .filter(|p| !p.is_empty())
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (decode(k), decode(v))
        })
        .collect()
}

/// The email claim of an id token, read without checking its signature:
/// it is only shown to the person and used as the next sign-in's hint.
fn email(id_token: &str) -> Option<String> {
    let payload = id_token.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .decode(payload.trim_end_matches('='))
        .ok()?;
    let v: Value = serde_json::from_slice(&bytes).ok()?;
    v["email"].as_str().map(str::to_owned)
}

fn reply(mut s: &TcpStream, status: &str, text: &str) {
    let body = format!(
        "<!doctype html><meta charset=utf-8><title>kod</title><p style=\"font-family:sans-serif\">{text}</p>"
    );
    let _ = write!(
        s,
        "HTTP/1.1 {status}\r\ncontent-type: text/html; charset=utf-8\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = s.flush();
}

/// Waits for the browser's callback and returns its query parameters.
fn callback(listener: &TcpListener, wait: Duration) -> Result<Vec<(String, String)>> {
    listener.set_nonblocking(true)?;
    let deadline = Instant::now() + wait;
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                stream.set_nonblocking(false)?;
                stream.set_read_timeout(Some(Duration::from_secs(10)))?;
                let mut line = String::new();
                if BufReader::new(&stream).read_line(&mut line).is_err() {
                    continue;
                }
                let target = line.split_whitespace().nth(1).unwrap_or_default();
                let (path, q) = target.split_once('?').unwrap_or((target, ""));
                if path != CALLBACK_PATH {
                    reply(&stream, "404 Not Found", "Not found.");
                    continue;
                }
                let params = query(q);
                let ok = params.iter().any(|(k, _)| k == "code");
                reply(
                    &stream,
                    "200 OK",
                    if ok {
                        "Signed in. You can close this tab and go back to the terminal."
                    } else {
                        "The sign-in did not finish. Go back to the terminal for details."
                    },
                );
                return Ok(params);
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if Instant::now() > deadline {
                    bail!("no sign-in came back within {} seconds", wait.as_secs());
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => return Err(e.into()),
        }
    }
}

/// The sign-in saved at `path`, if there is a readable one.
pub fn saved(path: &Path) -> Option<Credentials> {
    std::fs::read_to_string(path)
        .ok()
        .and_then(|t| Credentials::parse(&t).ok())
}

/// `kod-host chatgpt login`: signs in again (reusing the saved registration)
/// and replaces the record at `path`.
pub fn login_to(path: &Path, ep: &Endpoints, out: &mut dyn Write) -> Result<Credentials> {
    let creds = login(saved(path).as_ref(), ep, out, &mut open_browser)?;
    if let Some(dir) = path.parent() {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(dir)?;
    }
    creds.save(path)?;
    writeln!(
        out,
        "The sign-in is saved to {} (mode 0600). Restart kod-host serve if it is running.",
        path.display()
    )?;
    Ok(creds)
}

/// Signs in and returns the new record. `previous`, a sign-in from this
/// host, keeps its issued client id and host id. `open` gets the sign-in URL
/// (from the command line, to open it in a browser).
pub fn login(
    previous: Option<&Credentials>,
    ep: &Endpoints,
    out: &mut dyn Write,
    open: &mut dyn FnMut(&str),
) -> Result<Credentials> {
    let (client_id, host) = match previous {
        Some(p) => (p.client_id.clone(), p.ext_agent_host_id.clone()),
        None => (REGISTRATION_CLIENT.to_owned(), host_id()?),
    };
    let verifier = b64(&random(32)?);
    let challenge = b64(&Sha256::digest(verifier.as_bytes()));
    let state = hex(&random(16)?);
    let nonce = hex(&random(16)?);
    let listener = TcpListener::bind(("127.0.0.1", ep.port))
        .or_else(|_| TcpListener::bind(("127.0.0.1", 0)))
        .context("opening the sign-in callback on 127.0.0.1")?;
    let port = listener.local_addr()?.port();
    let redirect = format!("http://127.0.0.1:{port}{CALLBACK_PATH}");
    let mut params: Vec<(&str, &str)> = vec![("client_id", &client_id)];
    if previous.is_none() {
        params.push(("agent_name_hint", APP_NAME));
    }
    params.push(("ext_agent_host_id", &host));
    if let Some(e) = previous.and_then(|p| p.email.as_deref()) {
        params.push(("login_hint", e));
    }
    params.extend([
        ("response_type", "code"),
        ("redirect_uri", &redirect),
        ("scope", SCOPES),
        ("resource", RESOURCE),
        ("state", &state),
        ("nonce", &nonce),
        ("code_challenge_method", "S256"),
        ("code_challenge", &challenge),
    ]);
    let url = format!("{}?{}", ep.authorize, form(&params).replace('+', "%20"));
    writeln!(
        out,
        "Sign in with ChatGPT in your browser. If it does not open, visit:\n\n  {url}\n"
    )?;
    out.flush()?;
    open(&url);
    let back = callback(&listener, ep.wait)?;
    let get = |k: &str| back.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    // The state is checked before anything else in the callback is used.
    if get("state").as_deref() != Some(state.as_str()) {
        bail!("the sign-in callback did not match this sign-in (state); nothing was saved");
    }
    if let Some(e) = get("error") {
        bail!("the sign-in was not completed: {e}");
    }
    let code = get("code").context("the sign-in callback had no code")?;
    let issued = match (get("client_id"), previous.is_some()) {
        (Some(id), true) if id != client_id => {
            bail!("the sign-in came back for another registration; nothing was saved")
        }
        (Some(id), _) => id,
        (None, true) => client_id.clone(),
        (None, false) => bail!("the first sign-in came back without a client id"),
    };
    let http = reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(30))
        .build()?;
    let r = http
        .post(&ep.token)
        .header("content-type", "application/x-www-form-urlencoded")
        .header("accept", "application/json")
        .body(form(&[
            ("grant_type", "authorization_code"),
            ("client_id", &issued),
            ("code", &code),
            ("code_verifier", &verifier),
            ("redirect_uri", &redirect),
            ("resource", RESOURCE),
        ]))
        .send()
        .context("reaching the ChatGPT token endpoint")?;
    let status = r.status();
    let token: Value = r.json().unwrap_or(Value::Null);
    if !status.is_success() {
        let e = token["error"]
            .as_str()
            .or(token["error"]["code"].as_str())
            .unwrap_or("");
        bail!("the token exchange failed with {status} {e}");
    }
    if token["refresh_token"].as_str().is_none_or(str::is_empty) {
        bail!("the sign-in gave no refresh token (offline_access was not granted)");
    }
    let mut creds = Credentials {
        client_id: issued,
        ext_agent_host_id: host,
        email: None,
        id_token: None,
        access_token: String::new(),
        refresh_token: String::new(),
        expires_at: 0,
        scopes: String::new(),
    };
    creds.apply(&token)?;
    creds.email = creds.id_token.as_deref().and_then(email);
    if !creds.has_plan_scope() {
        bail!(
            "this ChatGPT account did not grant plan usage; Sign in with ChatGPT plan usage needs a Plus or Pro plan"
        );
    }
    writeln!(
        out,
        "Signed in to ChatGPT{}.",
        creds
            .email
            .as_deref()
            .map(|e| format!(" as {e}"))
            .unwrap_or_default(),
    )?;
    Ok(creds)
}

/// The models this account may use, as the plan's model list shows them.
pub fn models(api: &str, creds: &Credentials) -> Result<Vec<String>> {
    let v: Value = reqwest::blocking::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(30))
        .build()?
        .get(format!("{api}/v1/models"))
        .bearer_auth(&creds.access_token)
        .send()?
        .error_for_status()?
        .json()?;
    let list = v["models"].as_array().or(v["data"].as_array());
    Ok(list
        .into_iter()
        .flatten()
        .filter(|m| m.get("visibility").is_none_or(|s| s == "list"))
        .filter_map(|m| m["slug"].as_str().or(m["id"].as_str()).map(str::to_owned))
        .collect())
}

/// Opens `url` in the default browser, best effort.
pub fn open_browser(url: &str) {
    let cmd = if cfg!(target_os = "macos") {
        "open"
    } else {
        "xdg-open"
    };
    let _ = std::process::Command::new(cmd)
        .arg(url)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn();
}

/// Whether a config's model uses a ChatGPT plan (`model.provider` is "chatgpt").
pub fn uses_chatgpt(config: &Path) -> Result<bool> {
    let text =
        std::fs::read_to_string(config).with_context(|| format!("reading {}", config.display()))?;
    let v: Value = serde_json::from_str(&text).context("the config is not JSON")?;
    Ok(v["model"]["provider"] == "chatgpt")
}

/// The sign-in file a config names: `model.api_key_file`, relative to the
/// config's directory when it is not absolute.
pub fn login_file(config: &Path) -> Result<std::path::PathBuf> {
    let text =
        std::fs::read_to_string(config).with_context(|| format!("reading {}", config.display()))?;
    let v: Value = serde_json::from_str(&text).context("the config is not JSON")?;
    if v["model"]["provider"] != "chatgpt" {
        bail!(
            "model.provider is not \"chatgpt\" in {}; run kod-host chatgpt login in a terminal to switch it",
            config.display()
        );
    }
    let file = v["model"]["api_key_file"]
        .as_str()
        .context("the config has no model.api_key_file")?;
    let file = Path::new(file);
    Ok(if file.is_absolute() {
        file.to_owned()
    } else {
        config.parent().unwrap_or(Path::new(".")).join(file)
    })
}
