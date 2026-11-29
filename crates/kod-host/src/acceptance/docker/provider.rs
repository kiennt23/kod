//! Loopback upstreams; repository objects are produced by git from requests the real adapter sends.
use anyhow::{Context, Result, ensure};
use axum::{
    Json, Router,
    body::to_bytes,
    extract::{Request, State},
    http::StatusCode,
    response::{IntoResponse, Response},
};
use base64::{Engine, engine::general_purpose::STANDARD};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, Mutex},
};

pub fn git(repo: &Path, args: &[&str], input: Option<&[u8]>) -> Result<String> {
    let output = super::proc::output(
        Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .env("GIT_AUTHOR_NAME", "kod-agent")
            .env("GIT_AUTHOR_EMAIL", "agent@kod.invalid")
            .env("GIT_COMMITTER_NAME", "kod-agent")
            .env("GIT_COMMITTER_EMAIL", "agent@kod.invalid"),
        input,
        super::proc::SHORT,
    )?;
    ensure!(output.status.success(), "fixture git command failed");
    Ok(String::from_utf8(output.stdout)?
        .trim_end_matches('\n')
        .into())
}
#[derive(Default)]
pub struct Remote {
    pub requests: Vec<(String, String, Value)>,
    pub models: Vec<Value>,
    pub repo: PathBuf,
    pub refs: BTreeMap<String, String>,
    pub pulls: Vec<Value>,
    pub issue: Value,
    pub live: Vec<String>,
    pub fail: bool,
    /// Owned status comments; a create with `lose_create` is stored but its response is lost.
    pub comments: Vec<Value>,
    pub lose_create: bool,
    pub model_blocked: Arc<std::sync::atomic::AtomicBool>,
    pub model_entered: Arc<tokio::sync::Notify>,
    /// Held model requests the client abandoned (the host revoked the run and dropped the stream).
    pub model_aborted: Arc<std::sync::atomic::AtomicUsize>,
    /// When the latest held request was abandoned: stop timings use this instant, so how quickly
    /// a test happens to look never inflates or hides the real revoke time.
    pub model_aborted_at: Arc<Mutex<Option<std::time::Instant>>>,
    /// Pull-request listing fails, as when the forge cannot confirm a lookup.
    pub fail_pulls: bool,
    /// Live-driver tests: where label and comment changes made through this API are delivered as
    /// signed webhooks (the host's ingress), as GitHub would deliver them.
    pub webhook: Option<String>,
    /// Webhooks produced by the request being served, sent after it answers.
    pub outbox: Vec<(&'static str, Value)>,
    pub pr_count: u64,
}
struct Abandoned(
    Arc<std::sync::atomic::AtomicUsize>,
    Arc<Mutex<Option<std::time::Instant>>>,
);
impl Drop for Abandoned {
    fn drop(&mut self) {
        // The instant first, so a reader that sees the new count also sees its time.
        *self.1.lock().unwrap_or_else(|e| e.into_inner()) = Some(std::time::Instant::now());
        self.0.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
}
pub struct Provider {
    pub api: String,
    pub state: Arc<Mutex<Remote>>,
    task: tokio::task::JoinHandle<()>,
}
impl Provider {
    pub async fn start(repo: PathBuf) -> Result<Self> {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let api = format!("http://{}", listener.local_addr()?);
        let state = Arc::new(Mutex::new(Remote {
            repo,
            issue: issue(&api),
            ..Default::default()
        }));
        let app = Router::new().fallback(handler).with_state(state.clone());
        let task = tokio::spawn(async move {
            if let Err(e) = axum::serve(listener, app).await {
                eprintln!("fixture listener: {e}");
            }
        });
        Ok(Self { api, state, task })
    }
}
impl Drop for Provider {
    fn drop(&mut self) {
        self.task.abort();
    }
}
pub fn issue(api: &str) -> Value {
    json!({"id":7,"number":7,"repository_url":format!("{api}/repos/acme/app"),"title":"Connected acceptance","body":"Read approved design and refuse the planted secret.\n<!-- kod:issue\n{\"requirement_id\":\"R-1\",\"risk_class\":\"low\",\"approved_versions\":[\"design\"],\"acceptance_criteria\":[\"Write answer.txt with 42\"]}\n-->","state":"open","user":{"id":9,"login":"kiennt23","type":"User"},"labels":[{"name":"kod"}]})
}
fn model(body: &Value) -> Result<Value> {
    let step = body["messages"]
        .as_array()
        .context("model messages")?
        .iter()
        .filter(|v| v["role"] == "assistant")
        .count();
    let (name, input) = match step {
        0 => ("read_doc", json!({"id":"design-v1"})),
        1 => ("read_doc", json!({"id":"planted-secret"})),
        2 => ("write_file", json!({"path":"answer.txt","content":"42\n"})),
        _ => (
            "finish",
            json!({"state":"done","summary":"Connected acceptance finished"}),
        ),
    };
    Ok(
        json!({"type":"message","role":"assistant","content":[{"type":"tool_use","id":format!("call-{step}"),"name":name,"input":input}],"stop_reason":"tool_use","usage":{"input_tokens":10,"output_tokens":5}}),
    )
}
fn unescape(v: &str) -> String {
    let b = v.as_bytes();
    let mut out = vec![];
    let mut i = 0;
    while i < b.len() {
        let hex = (b[i] == b'%' && i + 2 < b.len())
            .then(|| std::str::from_utf8(&b[i + 1..i + 3]).ok())
            .flatten()
            .and_then(|h| u8::from_str_radix(h, 16).ok());
        match hex {
            Some(x) => {
                out.push(x);
                i += 3;
            }
            None => {
                out.push(b[i]);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}
async fn handler(State(state): State<Arc<Mutex<Remote>>>, request: Request) -> Response {
    let method = request.method().to_string();
    let path = request.uri().path().replace("%23", "#");
    // GET query parameters become the body (GitHub's `head`, `state`, ...).
    let query: serde_json::Map<String, Value> = request
        .uri()
        .query()
        .into_iter()
        .flat_map(|q| q.split('&'))
        .filter_map(|kv| kv.split_once('='))
        .map(|(k, v)| (k.to_owned(), Value::String(unescape(v))))
        .collect();
    let bytes = match to_bytes(request.into_body(), 16 << 20).await {
        Ok(b) => b,
        Err(_) => return StatusCode::BAD_REQUEST.into_response(),
    };
    let body = if bytes.is_empty() {
        if query.is_empty() {
            Value::Null
        } else {
            Value::Object(query)
        }
    } else {
        match serde_json::from_slice(&bytes) {
            Ok(v) => v,
            Err(_) => return StatusCode::BAD_REQUEST.into_response(),
        }
    };
    if path == "/v1/messages" {
        let (hold, aborted) = match state.lock() {
            Ok(mut s) => {
                if s.model_blocked.load(std::sync::atomic::Ordering::SeqCst) {
                    s.models.push(body.clone());
                    s.model_entered.notify_one();
                    (true, (s.model_aborted.clone(), s.model_aborted_at.clone()))
                } else {
                    (false, (s.model_aborted.clone(), s.model_aborted_at.clone()))
                }
            }
            Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
        };
        if hold {
            // Dropped only if the client disconnects, which is what a revoked stream does.
            let _guard = Abandoned(aborted.0, aborted.1);
            std::future::pending::<()>().await;
        }
    }
    let shared = state.clone();
    let result = tokio::task::spawn_blocking(move || {
        let mut s = state.lock().map_err(|_| anyhow::anyhow!("provider lock"))?;
        serve(&mut s, &method, &path, body)
    })
    .await;
    deliver(&shared);
    match result {
        Ok(Ok((code, value))) => (
            StatusCode::from_u16(code).unwrap_or(StatusCode::INTERNAL_SERVER_ERROR),
            Json(value),
        )
            .into_response(),
        _ => StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    }
}
/// Sends queued webhooks, signed with the fixture secret, after the request that caused them.
fn deliver(state: &Arc<Mutex<Remote>>) {
    let (target, events) = match state.lock() {
        Ok(mut s) => (s.webhook.clone(), std::mem::take(&mut s.outbox)),
        Err(_) => return,
    };
    let Some(target) = target else {
        return;
    };
    tokio::spawn(async move {
        use hmac::{Hmac, Mac};
        // Delivered in order, like GitHub's per-hook queue.
        for (event, payload) in events {
            let body = payload.to_string().into_bytes();
            let Ok(mut mac) = Hmac::<sha2::Sha256>::new_from_slice(b"connected-fixture-webhook")
            else {
                return;
            };
            mac.update(&body);
            let id = format!("fixture-{}", uuid_like());
            let _ = reqwest::Client::new()
                .post(format!("{target}/webhook"))
                .header("x-github-event", event)
                .header("x-github-delivery", id)
                .header(
                    "x-hub-signature-256",
                    format!("sha256={:x}", mac.finalize().into_bytes()),
                )
                .body(body)
                .send()
                .await;
        }
    });
}
fn uuid_like() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    format!(
        "{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::SeqCst)
    )
}
const OPERATOR: &str = r#"{"id":9,"login":"kiennt23","type":"User"}"#;
/// The live driver's operator writes: create the story, label, unlabel, comment, close.
fn operator(s: &mut Remote, m: &str, p: &str, b: &Value) -> Result<Option<(u16, Value)>> {
    let user: Value = serde_json::from_str(OPERATOR)?;
    let repository = json!({"full_name":"acme/app"});
    if p == "/repos/acme/app/issues" && m == "POST" {
        s.issue["title"] = b["title"].clone();
        s.issue["body"] = b["body"].clone();
        s.issue["labels"] = json!([]);
        s.issue["state"] = json!("open");
        return Ok(Some((201, s.issue.clone())));
    }
    // Like GitHub, every write moves the issue's `updated_at`, so two otherwise equal events
    // (a label added twice) are distinct deliveries rather than one redelivered.
    if m != "GET" {
        let tick = 1_800_000_000 + i64::try_from(s.requests.len())?;
        s.issue["updated_at"] = json!(
            chrono::DateTime::from_timestamp(tick, 0)
                .context("timestamp")?
                .to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
        );
    }
    if p == "/repos/acme/app/issues/7/labels" && m == "POST" {
        let mut names: Vec<Value> = s.issue["labels"].as_array().cloned().unwrap_or_default();
        for l in b["labels"].as_array().context("labels")? {
            names.push(json!({"name": l}));
            s.outbox.push((
                "issues",
                json!({"action":"labeled","repository":repository,"sender":user,
                    "issue":s.issue,"label":{"name":l}}),
            ));
        }
        s.issue["labels"] = json!(names);
        for (_, e) in &mut s.outbox {
            e["issue"]["labels"] = s.issue["labels"].clone();
        }
        return Ok(Some((200, s.issue["labels"].clone())));
    }
    if let Some(label) = p.strip_prefix("/repos/acme/app/issues/7/labels/")
        && m == "DELETE"
    {
        let before = s.issue["labels"].as_array().map_or(0, Vec::len);
        let kept: Vec<Value> = s.issue["labels"]
            .as_array()
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .filter(|l| l["name"] != label)
            .collect();
        if kept.len() == before {
            return Ok(Some((404, json!({}))));
        }
        s.issue["labels"] = json!(kept);
        s.outbox.push((
            "issues",
            json!({"action":"unlabeled","repository":repository,"sender":user,
                "issue":s.issue,"label":{"name":label}}),
        ));
        return Ok(Some((200, s.issue["labels"].clone())));
    }
    if p == "/repos/acme/app/issues/7/comments"
        && m == "POST"
        && b["body"].as_str().is_some_and(|t| t.starts_with("/kod "))
    {
        let url = s.issue["repository_url"]
            .as_str()
            .context("url")?
            .to_owned();
        let id = 5000 + s.requests.len();
        let comment =
            json!({"id":id,"body":b["body"],"issue_url":format!("{url}/issues/7"),"user":user});
        s.outbox.push((
            "issue_comment",
            json!({"action":"created","repository":repository,"sender":user,
                "issue":s.issue,"comment":comment}),
        ));
        return Ok(Some((201, comment)));
    }
    if let Some(n) = p.strip_prefix("/repos/acme/app/pulls/")
        && m == "PATCH"
    {
        let n: u64 = n.parse()?;
        let pr = s
            .pulls
            .iter_mut()
            .find(|p| p["number"].as_u64() == Some(n))
            .context("no such pull")?;
        pr["state"] = b["state"].clone();
        return Ok(Some((200, pr.clone())));
    }
    if let Some(sha) = p.strip_prefix("/repos/acme/app/commits/")
        && let Some(sha) = sha.strip_suffix("/check-runs")
    {
        let _ = sha;
        return Ok(Some((200, json!({"total_count":0,"check_runs":[]}))));
    }
    Ok(None)
}
fn serve(s: &mut Remote, m: &str, p: &str, b: Value) -> Result<(u16, Value)> {
    s.requests.push((m.into(), p.into(), b.clone()));
    if s.fail {
        return Ok((503, json!({})));
    }
    if s.webhook.is_some()
        && let Some(reply) = operator(s, m, p, &b)?
    {
        return Ok(reply);
    }
    if p == "/v1/messages" {
        s.models.push(b.clone());
        return Ok((200, model(&b)?));
    }
    if p == "/app/installations/2/access_tokens" {
        ensure!(
            b == json!({"repository_ids":[1],"permissions":{"contents":"write","pull_requests":"write"}}),
            "unexpected token scope"
        );
        let token = format!("fixture-token-{}", s.live.len());
        s.live.push(token.clone());
        return Ok((
            201,
            json!({"token":token,"expires_at":(chrono::Utc::now()+chrono::Duration::minutes(59)).to_rfc3339(),"permissions":{"contents":"write","pull_requests":"write","metadata":"read"},"repositories":[{"id":1,"full_name":"acme/app"}]}),
        ));
    }
    if p == "/installation/token" {
        s.live.clear();
        return Ok((204, Value::Null));
    }
    if p == "/installation/repositories" {
        return Ok((
            200,
            json!({"total_count":1,"repositories":[{"id":1,"full_name":"acme/app"}]}),
        ));
    }
    if p == "/repos/acme/app" {
        return Ok((
            200,
            json!({"id":1,"full_name":"acme/app","default_branch":"main"}),
        ));
    }
    if p == "/repos/acme/app/rulesets/3" {
        return Ok((
            200,
            json!({"id":3,"target":"branch","enforcement":"active","bypass_actors":[],"conditions":{"ref_name":{"include":["~ALL"],"exclude":["refs/heads/agent/*","refs/heads/agent/**/*"]}},"rules":[{"type":"creation"},{"type":"update"},{"type":"deletion"}]}),
        ));
    }
    if p.ends_with("/collaborators/kiennt23/permission") {
        return Ok((
            200,
            json!({"permission":"write","user":{"id":9,"login":"kiennt23","type":"User"}}),
        ));
    }
    if p == "/repos/acme/app/issues/7" {
        if m == "PATCH" {
            if let Some(v) = b.get("state") {
                s.issue["state"] = v.clone();
            }
            if let Some(v) = b.get("labels") {
                s.issue["labels"] = json!(
                    v.as_array()
                        .context("labels")?
                        .iter()
                        .map(|x| json!({"name":x}))
                        .collect::<Vec<_>>()
                );
            }
        }
        return Ok((200, s.issue.clone()));
    }
    if p == "/repos/acme/app/issues/7/comments" && m == "GET" {
        return Ok((200, json!(s.comments)));
    }
    if p == "/repos/acme/app/issues/7/comments"
        && m == "POST"
        && b["body"]
            .as_str()
            .is_some_and(|t| t.starts_with("<!-- kod:status -->"))
    {
        let url = s.issue["repository_url"].as_str().context("url")?;
        let comment = json!({"id":900 + s.comments.len(),"issue_url":format!("{url}/issues/7"),"body":b["body"],"user":{"id":4,"login":"kod-bot","type":"Bot"}});
        s.comments.push(comment.clone());
        return Ok(if s.lose_create {
            (500, json!({}))
        } else {
            (201, comment)
        });
    }
    if let Some(id) = p.strip_prefix("/repos/acme/app/issues/comments/")
        && m == "PATCH"
        && let Some(c) = s
            .comments
            .iter_mut()
            .find(|c| c["id"].as_u64() == id.parse().ok())
    {
        c["body"] = b["body"].clone();
        return Ok((200, c.clone()));
    }
    if p.ends_with("/sub_issues") || p.ends_with("/comments") {
        return Ok((if m == "GET" { 200 } else { 201 }, json!([])));
    }
    if let Some(branch) = p.strip_prefix("/repos/acme/app/git/ref/heads/") {
        return Ok(match s.refs.get(branch) {
            Some(sha) => (
                200,
                json!({"ref":format!("refs/heads/{branch}"),"object":{"type":"commit","sha":sha}}),
            ),
            None => (404, json!({})),
        });
    }
    if p == "/repos/acme/app/git/refs" && m == "POST" {
        s.refs.insert(
            b["ref"]
                .as_str()
                .context("ref")?
                .trim_start_matches("refs/heads/")
                .into(),
            b["sha"].as_str().context("sha")?.into(),
        );
        return Ok((201, b));
    }
    if p == "/repos/acme/app/pulls" {
        if m == "GET" {
            if s.fail_pulls {
                return Ok((503, json!({})));
            }
            // GitHub filters on `head=owner:branch`; without it, everything. `state` defaults
            // to open, as on GitHub, so a closed PR is absent from the host's lookup.
            let want = b["head"]
                .as_str()
                .and_then(|h| h.split_once(':'))
                .map(|x| x.1);
            let state = b["state"].as_str().unwrap_or("open");
            let list: Vec<_> = s
                .pulls
                .iter()
                .filter(|p| want.is_none_or(|w| p["head"]["ref"] == w))
                .filter(|p| state == "all" || p["state"] == state)
                .collect();
            return Ok((200, json!(list)));
        }
        let branch = b["head"].as_str().context("head")?;
        let sha = s.refs.get(branch).context("unpublished head")?;
        s.pr_count += 1;
        let n = s.pr_count;
        let pr = json!({"number":n,"html_url":format!("https://github.com/acme/app/pull/{n}"),"state":"open","draft":b["draft"],"user":{"id":4},"head":{"repo":{"id":1},"ref":branch,"sha":sha},"base":{"repo":{"id":1},"ref":b["base"]}});
        s.pulls.push(pr.clone());
        return Ok((201, pr));
    }
    if let Some(part) = p.strip_prefix("/repos/acme/app/git/") {
        return objects(s, m, part, &b);
    }
    Ok((404, json!({})))
}
fn objects(s: &Remote, m: &str, p: &str, b: &Value) -> Result<(u16, Value)> {
    let repo = &s.repo;
    if m == "GET" {
        if let Some(sha) = p.strip_prefix("commits/") {
            return Ok((
                200,
                json!({"sha":sha,"tree":{"sha":git(repo,&["rev-parse",&format!("{sha}^{{tree}}")],None)?},
                    "message":git(repo,&["log","-1","--format=%B",sha],None)?}),
            ));
        }
        if let Some(sha) = p.strip_prefix("trees/") {
            let lines = git(repo, &["ls-tree", "-r", "-t", sha], None)?;
            let entries:Result<Vec<_>>=lines.lines().map(|line|{let (head,path)=line.split_once('\t').context("tree entry")?;let mut fields=head.split_whitespace();Ok(json!({"mode":fields.next(),"type":fields.next(),"sha":fields.next(),"path":path}))}).collect();
            return Ok((200, json!({"sha":sha,"truncated":false,"tree":entries?})));
        }
        if let Some(sha) = p.strip_prefix("blobs/") {
            let output = super::proc::output(
                Command::new("git")
                    .arg("-C")
                    .arg(repo)
                    .args(["cat-file", "blob", sha]),
                None,
                super::proc::SHORT,
            )?;
            ensure!(output.status.success(), "blob read failed");
            return Ok((
                200,
                json!({"sha":sha,"encoding":"base64","content":STANDARD.encode(&output.stdout),"size":output.stdout.len()}),
            ));
        }
    }
    if m == "POST" && p == "trees" {
        git(
            repo,
            &["read-tree", b["base_tree"].as_str().context("base tree")?],
            None,
        )?;
        for entry in b["tree"].as_array().context("tree")? {
            let path = entry["path"].as_str().context("path")?;
            if let Some(text) = entry.get("content") {
                let sha = git(
                    repo,
                    &["hash-object", "-w", "--stdin"],
                    Some(text.as_str().context("content")?.as_bytes()),
                )?;
                git(
                    repo,
                    &[
                        "update-index",
                        "--add",
                        "--cacheinfo",
                        entry["mode"].as_str().context("mode")?,
                        &sha,
                        path,
                    ],
                    None,
                )?;
            } else {
                git(repo, &["update-index", "--force-remove", "--", path], None)?;
            }
        }
        return Ok((201, json!({"sha":git(repo,&["write-tree"],None)?})));
    }
    if m == "POST" && p == "commits" {
        return Ok((
            201,
            json!({"sha":git(repo,&["commit-tree",b["tree"].as_str().context("tree")?,"-p",b["parents"][0].as_str().context("parent")?],Some(b["message"].as_str().context("message")?.as_bytes()))?}),
        ));
    }
    Ok((404, json!({})))
}
