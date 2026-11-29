//! Creates kod's GitHub App with GitHub's App-manifest flow, so nobody fills in the App form,
//! downloads a key or copies an App ID.
//!
//! A local page on 127.0.0.1 posts the manifest to GitHub; the person checks the name and clicks
//! "Create GitHub App"; GitHub redirects back to the local page with a one-time code, valid for
//! one hour, which `POST /app-manifests/{code}/conversions` exchanges for the App's id, slug and
//! private key. The manifest asks for the permissions kod needs and no webhook: the host polls.
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::sync::mpsc;

/// What GitHub returned for the new App.
#[derive(Debug)]
pub struct Created {
    pub id: u64,
    pub slug: String,
    pub pem: String,
    pub html_url: String,
}

/// The manifest: the permissions in docs/github-app-setup.md, no events, no active webhook.
pub fn manifest(repo: &str, name: &str, redirect: &str) -> Value {
    json!({
        "name": name,
        "url": format!("https://github.com/{repo}"),
        "description": format!("kod agent for {repo}"),
        "public": false,
        "redirect_url": redirect,
        "hook_attributes": {"url": format!("https://github.com/{repo}"), "active": false},
        "default_events": [],
        "default_permissions": {
            "contents": "write",
            "pull_requests": "write",
            "issues": "write",
            "metadata": "read"
        }
    })
}

/// A local page that starts the flow and catches GitHub's redirect.
pub struct Page {
    pub url: String,
    pub state: String,
    codes: mpsc::Receiver<String>,
}

fn escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('"', "&quot;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn query<'a>(target: &'a str, key: &str) -> Option<&'a str> {
    target
        .split_once('?')?
        .1
        .split('&')
        .find_map(|kv| kv.strip_prefix(key)?.strip_prefix('='))
}

/// The code in what the person pasted: the whole address the browser ended on, or the code alone.
pub fn pasted_code(text: &str, state: &str) -> Option<String> {
    let text = text.trim();
    let code = if text.contains('?') {
        if query(text, "state") != Some(state) {
            return None;
        }
        query(text, "code")?
    } else {
        text
    };
    (!code.is_empty() && code.len() <= 128 && code.bytes().all(|b| b.is_ascii_alphanumeric()))
        .then(|| code.to_string())
}

impl Page {
    /// Serves the start page on 127.0.0.1. `web` is github.com's root; `org` is set when the
    /// repository belongs to an organization, so the App is the organization's.
    pub fn start(web: &str, org: Option<&str>, repo: &str, name: &str) -> Result<Page> {
        let listener = std::net::TcpListener::bind("127.0.0.1:0")
            .context("could not open a local port for GitHub's redirect")?;
        let url = format!("http://{}/", listener.local_addr()?);
        let state = super::random_hex()?;
        let action = match org {
            Some(org) => format!("{web}/organizations/{org}/settings/apps/new?state={state}"),
            None => format!("{web}/settings/apps/new?state={state}"),
        };
        let manifest = manifest(repo, name, &format!("{url}callback")).to_string();
        let start = format!(
            "<!doctype html><meta charset=utf-8><title>Create kod's GitHub App</title>\
             <body onload=\"document.forms[0].submit()\"><form method=post action=\"{}\">\
             <input type=hidden name=manifest value=\"{}\">\
             <p>Sending you to GitHub to create kod's App. <button>Continue</button></p></form>",
            escape(&action),
            escape(&manifest)
        );
        let (tx, codes) = mpsc::channel();
        let expected = state.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut line = String::new();
                if BufReader::new(&stream).read_line(&mut line).is_err() {
                    continue;
                }
                let target = line.split_whitespace().nth(1).unwrap_or("/");
                let body = if target == "/" {
                    start.clone()
                } else if target.starts_with("/callback")
                    && let Some(code) = pasted_code(target, &expected)
                {
                    let _ = tx.send(code);
                    "<!doctype html><meta charset=utf-8><title>kod</title>\
                     <p>kod's App is created. Go back to the terminal."
                        .into()
                } else {
                    "<!doctype html><meta charset=utf-8><title>kod</title>\
                     <p>This is not the page GitHub should have sent you to. Start again from the terminal."
                        .into()
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            }
        });
        Ok(Page { url, state, codes })
    }

    /// The code GitHub's redirect brought back, if it came.
    pub fn code(&self) -> Option<String> {
        self.codes.try_recv().ok()
    }
}

fn client() -> Result<reqwest::blocking::Client> {
    Ok(reqwest::blocking::Client::builder()
        .timeout(std::time::Duration::from_secs(20))
        .build()?)
}

/// Whether `owner` is an organization; anything unclear counts as a personal account.
pub fn is_org(api: &str, owner: &str) -> bool {
    (|| -> Result<bool> {
        let body: Value = client()?
            .get(format!("{}/users/{owner}", api.trim_end_matches('/')))
            .header("Accept", "application/vnd.github+json")
            .header("User-Agent", "kod-host-init")
            .send()?
            .json()?;
        Ok(body["type"] == "Organization")
    })()
    .unwrap_or(false)
}

/// Exchanges the one-time code for the App's id, slug and private key.
pub fn convert(api: &str, code: &str) -> Result<Created> {
    let response = client()?
        .post(format!(
            "{}/app-manifests/{code}/conversions",
            api.trim_end_matches('/')
        ))
        .header("Accept", "application/vnd.github+json")
        .header("X-GitHub-Api-Version", "2022-11-28")
        .header("User-Agent", "kod-host-init")
        .send()
        .context("GitHub could not be reached")?;
    let status = response.status().as_u16();
    if status != 201 {
        bail!(
            "GitHub did not hand over the new App (HTTP {status}); the code works once and for one hour. Start again."
        );
    }
    let body: Value = response
        .json()
        .context("GitHub returned an unreadable App")?;
    let text = |k: &str| body[k].as_str().map(String::from);
    let created = Created {
        id: body["id"].as_u64().context("GitHub returned no App ID")?,
        slug: text("slug").context("GitHub returned no App name")?,
        pem: text("pem").context("GitHub returned no private key")?,
        html_url: text("html_url").context("GitHub returned no App page")?,
    };
    ensure!(
        created.pem.starts_with("-----BEGIN"),
        "GitHub returned a private key in an unexpected format"
    );
    Ok(created)
}
