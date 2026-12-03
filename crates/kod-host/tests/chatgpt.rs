//! `kod-host chatgpt login` and the ChatGPT plan choice in `kod-host init`,
//! against a stand-in for auth.openai.com and api.openai.com.
use base64::Engine;
use kod_host::chatgpt::{Endpoints, login};
use kod_host::init::{Mode, Options};
use kod_llm_proxy::chatgpt::Credentials;
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    os::unix::fs::PermissionsExt,
    sync::{Arc, Mutex},
    time::Duration,
};

fn id_token(email: &str) -> String {
    let b = |v: &Value| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(v.to_string());
    format!(
        "{}.{}.sig",
        b(&json!({"alg": "none"})),
        b(&json!({"email": email}))
    )
}

/// Answers POST /token (recording each form) and GET /v1/models.
fn openai() -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let forms = Arc::new(Mutex::new(Vec::new()));
    let log = forms.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request = String::new();
            reader.read_line(&mut request).unwrap();
            let mut length = 0;
            loop {
                let mut header = String::new();
                reader.read_line(&mut header).unwrap();
                if header.trim().is_empty() {
                    break;
                }
                if let Some(v) = header.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = v.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let line: Vec<&str> = request.split_whitespace().take(2).collect();
            let reply = match line[..] {
                ["POST", "/token"] => {
                    log.lock()
                        .unwrap()
                        .push(String::from_utf8_lossy(&body).into_owned());
                    json!({"access_token": "access-1", "refresh_token": "refresh-1", "expires_in": 3600,
                        "token_type": "Bearer", "id_token": id_token("dev@example.com"),
                        "scope": "chatgpt.tokens.use.direct email offline_access openid profile resource.invoke"})
                }
                ["GET", "/v1/models"] => json!({"models": [
                    {"slug": "gpt-plan-1", "display_name": "Plan 1", "visibility": "list"},
                    {"slug": "gpt-hidden", "display_name": "Hidden", "visibility": "hide"},
                    {"slug": "gpt-plan-2", "display_name": "Plan 2", "visibility": "list"},
                ]}),
                _ => json!({}),
            };
            let text = reply.to_string();
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                text.len()
            );
        }
    });
    (base, forms)
}

fn endpoints(base: &str) -> Endpoints {
    Endpoints {
        authorize: "https://auth.example/authorize".into(),
        token: format!("{base}/token"),
        api: base.into(),
        port: 0,
        wait: Duration::from_secs(20),
    }
}

fn param(url: &str, key: &str) -> Option<String> {
    let q = url.split_once('?')?.1;
    q.split('&').find_map(|p| {
        let (k, v) = p.split_once('=')?;
        (k == key).then(|| {
            v.replace("%3A", ":")
                .replace("%2F", "/")
                .replace("%20", " ")
        })
    })
}

/// What the person's browser does after they approve: OpenAI redirects to
/// the callback with the code, the state and the issued client id.
fn approve(url: &str, state: Option<&str>) {
    let redirect = param(url, "redirect_uri").unwrap();
    let state = state
        .map(str::to_owned)
        .unwrap_or_else(|| param(url, "state").unwrap());
    let target = format!(
        "{redirect}?code=code-1&scope=openid+chatgpt.tokens.use.direct&state={state}&client_id=issued-1"
    );
    std::thread::spawn(move || {
        let _ = reqwest::blocking::get(target);
    });
}

#[test]
fn the_first_sign_in_registers_and_exchanges_the_code_with_pkce() {
    let (base, forms) = openai();
    let mut url = String::new();
    let mut out = Vec::new();
    let creds = login(None, &endpoints(&base), &mut out, &mut |u| {
        url = u.to_owned();
        approve(u, None);
    })
    .unwrap();
    for (k, v) in [
        ("client_id", "dynamic_agent_client"),
        ("agent_name_hint", "kod"),
        ("response_type", "code"),
        ("code_challenge_method", "S256"),
        ("resource", "https://api.openai.com/v1"),
        (
            "scope",
            "openid profile email offline_access resource.invoke chatgpt.tokens.use.direct",
        ),
    ] {
        assert_eq!(param(&url, k).as_deref(), Some(v), "{k} in {url}");
    }
    assert!(
        param(&url, "redirect_uri")
            .unwrap()
            .starts_with("http://127.0.0.1:")
    );
    assert!(
        param(&url, "ext_agent_host_id")
            .unwrap()
            .starts_with("urn:uuid:")
    );
    let form = forms.lock().unwrap()[0].clone();
    for part in [
        "grant_type=authorization_code",
        "client_id=issued-1",
        "code=code-1",
        "code_verifier=",
    ] {
        assert!(form.contains(part), "{form}");
    }
    assert_eq!(creds.client_id, "issued-1");
    assert_eq!(creds.email.as_deref(), Some("dev@example.com"));
    assert_eq!(
        (creds.access_token.as_str(), creds.refresh_token.as_str()),
        ("access-1", "refresh-1")
    );
    assert!(creds.has_plan_scope());

    // Signing in again keeps the registration: the issued id, no name hint.
    let mut again = String::new();
    let next = login(Some(&creds), &endpoints(&base), &mut out, &mut |u| {
        again = u.to_owned();
        approve(u, None);
    })
    .unwrap();
    assert_eq!(param(&again, "client_id").as_deref(), Some("issued-1"));
    assert_eq!(param(&again, "agent_name_hint"), None);
    assert_eq!(
        param(&again, "ext_agent_host_id"),
        param(&url, "ext_agent_host_id")
    );
    assert_eq!(next.ext_agent_host_id, creds.ext_agent_host_id);
}

#[test]
fn a_callback_for_another_sign_in_is_refused() {
    let (base, forms) = openai();
    let mut out = Vec::new();
    let err = login(None, &endpoints(&base), &mut out, &mut |u| {
        approve(u, Some("forged"))
    })
    .unwrap_err();
    assert!(err.to_string().contains("state"), "{err}");
    assert!(forms.lock().unwrap().is_empty(), "no code was exchanged");
}

fn browser(url: &str) {
    approve(url, None);
}

#[test]
fn init_can_choose_a_chatgpt_plan_and_sign_in() {
    let (base, _) = openai();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    fs::create_dir(root.join("kod")).unwrap();
    fs::set_permissions(root.join("kod"), fs::Permissions::from_mode(0o700)).unwrap();
    let target = root.join("kod/connected.json");
    let image = format!("kod-sandbox@sha256:{}", "a".repeat(64));
    // Provider 3 (ChatGPT plan), sign in now, the second listed model, the
    // image, no repository yet, write.
    let answers = ["3", "", "2", &image, "n", ""].join("\n") + "\n";
    let mut out = Vec::new();
    let options = Options {
        docker: "/nonexistent/docker".into(),
        chatgpt: endpoints(&base),
        browser,
        ..Options::new(Mode::Quick)
    };
    let result = kod_host::init::run(&target, answers.as_bytes(), &mut out, options);
    let out = String::from_utf8(out).unwrap();
    assert!(
        !result.map_err(|e| format!("{e}\n{out}")).unwrap(),
        "no repository yet:\n{out}"
    );
    assert!(!out.contains("API key"), "{out}");

    let c: Value = serde_json::from_slice(&fs::read(&target).unwrap()).unwrap();
    let m = &c["model"];
    assert_eq!(m["provider"], "chatgpt");
    assert_eq!(m["upstream"], "https://api.openai.com");
    assert_eq!(m["allowed_paths"], "/v1/messages");
    assert_eq!(m["models"], json!(["gpt-plan-2"]));
    assert_eq!(m["selected_model"], "gpt-plan-2");
    let base = root.join("kod");
    let saved = base.join("secrets/model");
    let creds = Credentials::parse(&fs::read_to_string(&saved).unwrap()).unwrap();
    assert_eq!(creds.client_id, "issued-1");
    assert_eq!(
        fs::metadata(&saved).unwrap().permissions().mode() & 0o777,
        0o600
    );
    let prices: Value =
        serde_json::from_slice(&fs::read(base.join("prices.json")).unwrap()).unwrap();
    assert_eq!(
        prices["gpt-plan-2"],
        json!({"input": 0, "output": 0, "cache_write": 0, "cache_read": 0})
    );
    // The written config parses, and the plan settings pass validation's
    // provider checks (the repository is still missing).
    let config = kod_host::config::FsConfig::parse(&target).unwrap();
    assert_eq!(config.model.provider, kod_host::config::Provider::Chatgpt);
}

#[test]
fn the_login_file_comes_from_a_chatgpt_config() {
    let dir = tempfile::tempdir().unwrap();
    let cfg = dir.path().join("c.json");
    fs::write(
        &cfg,
        r#"{"model": {"provider": "chatgpt", "api_key_file": "secrets/model"}}"#,
    )
    .unwrap();
    assert_eq!(
        kod_host::chatgpt::login_file(&cfg).unwrap(),
        dir.path().join("secrets/model")
    );
    fs::write(&cfg, r#"{"model": {"api_key_file": "/x"}}"#).unwrap();
    assert!(kod_host::chatgpt::login_file(&cfg).is_err());
}

#[test]
fn login_switches_a_config_from_another_provider() {
    let (base, _) = openai();
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    fs::create_dir(root.join("kod")).unwrap();
    fs::set_permissions(root.join("kod"), fs::Permissions::from_mode(0o700)).unwrap();
    let target = root.join("kod/connected.json");
    let image = format!("kod-sandbox@sha256:{}", "a".repeat(64));
    let options = || Options {
        docker: "/nonexistent/docker".into(),
        chatgpt: endpoints(&base),
        browser,
        ..Options::new(Mode::Quick)
    };
    // An Anthropic host first: provider 1, the first model, an API key, the image, no repo, write.
    let answers = ["1", "1", "sk-ant-key", &image, "n", ""].join("\n") + "\n";
    let mut out = Vec::new();
    let result = kod_host::init::run(&target, answers.as_bytes(), &mut out, options());
    let out = String::from_utf8(out).unwrap();
    result.map_err(|e| format!("{e}\n{out}")).unwrap();
    let kod = root.join("kod");
    let old_key = fs::read(kod.join("secrets/model")).unwrap();
    let old_prices = fs::read(kod.join("prices.json")).unwrap();

    // Switch, sign in now, the second listed model, write.
    let answers = ["", "", "2", ""].join("\n") + "\n";
    let mut out = Vec::new();
    let result = kod_host::init::chatgpt_switch(&target, answers.as_bytes(), &mut out, options());
    let out = String::from_utf8(out).unwrap();
    result.map_err(|e| format!("{e}\n{out}")).unwrap();

    let c: Value = serde_json::from_slice(&fs::read(&target).unwrap()).unwrap();
    let m = &c["model"];
    assert_eq!(m["provider"], "chatgpt", "{out}");
    assert_eq!(m["upstream"], "https://api.openai.com");
    assert_eq!(m["allowed_paths"], "/v1/messages");
    assert_eq!(m["selected_model"], "gpt-plan-2");
    let saved = kod.join("secrets/chatgpt.json");
    assert_eq!(m["api_key_file"], saved.display().to_string());
    let creds = Credentials::parse(&fs::read_to_string(&saved).unwrap()).unwrap();
    assert_eq!(creds.client_id, "issued-1");
    let prices: Value =
        serde_json::from_slice(&fs::read(kod.join("chatgpt-prices.json")).unwrap()).unwrap();
    assert_eq!(
        prices["gpt-plan-2"],
        json!({"input": 0, "output": 0, "cache_write": 0, "cache_read": 0})
    );
    // The Anthropic key and prices are left as they were, for switching back.
    assert_eq!(fs::read(kod.join("secrets/model")).unwrap(), old_key);
    assert_eq!(fs::read(kod.join("prices.json")).unwrap(), old_prices);
    kod_host::config::FsConfig::parse(&target).unwrap();
    assert!(kod_host::chatgpt::uses_chatgpt(&target).unwrap());
}
