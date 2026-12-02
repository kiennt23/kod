use super::*;
use crate::contract::{Sandbox, check};
use axum::{
    Router,
    body::Bytes,
    extract::{Path, Query, State as AppState},
    http::HeaderMap as AxumHeaders,
    routing::any,
};
use std::{
    collections::{BTreeMap, HashMap},
    sync::Arc,
};

const REPO: &str = "acme/app";
const MAPPING: &str = include_str!("../../../registry/trackers/github.json");

fn issue(number: u64) -> Value {
    json!({"id": 1000 + number, "number": number, "repository_url": "https://api.github.com/repos/acme/app", "title": "Export invoices", "body": format!("A CSV export\n\n{META_START}{}{}", json!({"requirement_id": "REQ-7", "risk_class": "low", "acceptance_criteria": ["Downloads CSV"], "approved_versions": ["https://docs.example/design?rev=3"], "links": []}), META_END), "state": "open", "user": {"id": 1, "login": "po", "type": "User"}, "labels": [{"name": "product"}]})
}

#[derive(Default)]
struct Store {
    issues: BTreeMap<u64, Value>,
    children: BTreeMap<u64, Vec<u64>>,
    comments: BTreeMap<u64, Vec<Value>>,
    calls: Vec<(Method, String, Value)>,
    lose_create: bool,
    hidden_comments: bool,
    fail_link: bool,
    reject_create: Option<StatusCode>,
    malformed_create: bool,
    events: BTreeMap<u64, Vec<Value>>,
}

const OLD: &str = "2026-01-01T00:00:00Z";

fn at(v: &Value, key: &str) -> String {
    v[key].as_str().unwrap_or(OLD).to_owned()
}

/// Rows at or after `since`, sorted by `key` as the query asks.
fn window(mut rows: Vec<Value>, key: &str, query: &HashMap<String, String>) -> Vec<Value> {
    if let Some(since) = query.get("since") {
        rows.retain(|v| at(v, key) >= *since);
    }
    rows.sort_by_key(|v| at(v, key));
    if query.get("direction").map(String::as_str) == Some("desc") {
        rows.reverse();
    }
    rows
}

type Shared = Arc<Mutex<Store>>;

fn api_identity(value: &mut Value, api: &str) {
    match value {
        Value::Object(object) => {
            for (key, value) in object {
                if matches!(key.as_str(), "repository_url" | "issue_url") {
                    if let Some(url) = value
                        .as_str()
                        .and_then(|s| s.strip_prefix("https://api.github.com"))
                    {
                        *value = format!("{api}{url}").into();
                    }
                } else {
                    api_identity(value, api);
                }
            }
        }
        Value::Array(values) => values.iter_mut().for_each(|v| api_identity(v, api)),
        _ => {}
    }
}

async fn api(
    AppState(state): AppState<Shared>,
    Path(path): Path<String>,
    Query(query): Query<HashMap<String, String>>,
    method: Method,
    headers: AxumHeaders,
    bytes: Bytes,
) -> (StatusCode, axum::Json<Value>) {
    assert_eq!(headers["authorization"], "Bearer test-token");
    assert_eq!(headers["x-github-api-version"], "2026-03-10");
    let body: Value = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    let mut s = state.lock().unwrap();
    s.calls.push((method.clone(), path.clone(), body.clone()));
    let ok = |mut v| {
        api_identity(
            &mut v,
            &format!("http://{}", headers["host"].to_str().unwrap()),
        );
        (StatusCode::OK, axum::Json(v))
    };
    let missing = || {
        (
            StatusCode::NOT_FOUND,
            axum::Json(json!({"message": "not found"})),
        )
    };
    let parts: Vec<_> = path.split('/').collect();
    if parts.first() == Some(&"collaborators") {
        return match parts.get(1).copied() {
            Some("dev") => ok(
                json!({"permission": "write", "user": {"id": 2, "login": "dev", "type": "User"}}),
            ),
            Some("reader") => ok(
                json!({"permission": "read", "user": {"id": 3, "login": "reader", "type": "User"}}),
            ),
            Some("outage") => (StatusCode::FORBIDDEN, axum::Json(Value::Null)),
            _ => missing(),
        };
    }
    if path == "issues" && method == Method::GET {
        let per_page: usize = query["per_page"].parse().unwrap();
        let rows = window(s.issues.values().cloned().collect(), "updated_at", &query);
        return ok(Value::Array(rows.into_iter().take(per_page).collect()));
    }
    if path == "issues/comments" && method == Method::GET {
        let rows = s.comments.values().flatten().cloned().collect();
        return ok(page(window(rows, "updated_at", &query), &query));
    }
    if path == "issues" && method == Method::POST {
        if let Some(status) = s.reject_create.take() {
            return (status, axum::Json(Value::Null));
        }
        let n = s.issues.keys().last().copied().unwrap_or(0) + 1;
        let mut v = issue(n);
        v["title"] = body["title"].clone();
        v["body"] = body["body"].clone();
        if let Some(labels) = body["labels"].as_array() {
            v["labels"] = labels.iter().map(|l| json!({"name": l})).collect();
        }
        s.issues.insert(n, v.clone());
        return (StatusCode::CREATED, ok(v).1);
    }
    if parts.get(1) == Some(&"comments") && method == Method::PATCH {
        let id = parts.get(2).unwrap().parse::<u64>().unwrap();
        for comments in s.comments.values_mut() {
            if let Some(c) = comments.iter_mut().find(|c| c["id"] == id) {
                c["body"] = body["body"].clone();
                return ok(c.clone());
            }
        }
        return missing();
    }
    let Some(n) = parts.get(1).and_then(|n| n.parse::<u64>().ok()) else {
        return missing();
    };
    if !s.issues.contains_key(&n) {
        return missing();
    }
    if parts.len() == 2 {
        if method == Method::PATCH {
            let issue = s.issues.get_mut(&n).unwrap();
            for key in ["state", "body"] {
                if !body[key].is_null() {
                    issue[key] = body[key].clone();
                }
            }
        }
        return ok(s.issues[&n].clone());
    }
    if parts[2] == "events" {
        return ok(page(s.events.get(&n).cloned().unwrap_or_default(), &query));
    }
    if parts[2] == "sub_issues" {
        if method == Method::POST {
            if s.fail_link {
                return (StatusCode::SERVICE_UNAVAILABLE, axum::Json(Value::Null));
            }
            let id = body["sub_issue_id"].as_u64().unwrap();
            let child = s.issues.values().find(|v| v["id"] == id).unwrap()["number"]
                .as_u64()
                .unwrap();
            s.children.entry(n).or_default().push(child);
            return (StatusCode::CREATED, axum::Json(s.issues[&child].clone()));
        }
        let children: Vec<_> = s
            .children
            .get(&n)
            .into_iter()
            .flatten()
            .map(|n| s.issues[n].clone())
            .collect();
        return ok(page(children, &query));
    }
    if parts[2] == "labels" {
        let labels = s.issues.get_mut(&n).unwrap()["labels"]
            .as_array_mut()
            .unwrap();
        if method == Method::POST {
            for name in body["labels"].as_array().unwrap() {
                if !labels.iter().any(|v| v["name"] == *name) {
                    labels.push(json!({"name": name}));
                }
            }
        }
        if method == Method::DELETE {
            labels.retain(|v| v["name"] != parts[3]);
        }
        return ok(Value::Array(labels.clone()));
    }
    if parts[2] == "comments" {
        if method == Method::POST {
            if let Some(status) = s.reject_create.take() {
                return (status, axum::Json(Value::Null));
            }
            let id = u64::try_from(s.comments.values().map(Vec::len).sum::<usize>()).unwrap() + 1;
            let comment = json!({"id": id, "body": body["body"], "issue_url": format!("https://api.github.com/repos/{REPO}/issues/{n}"), "user": {"id": 99, "login": "kod[bot]", "type": "Bot"}});
            s.comments.entry(n).or_default().push(comment.clone());
            if s.malformed_create {
                s.malformed_create = false;
                return (StatusCode::CREATED, axum::Json(Value::Null));
            }
            if s.lose_create {
                s.lose_create = false;
                return (StatusCode::SERVICE_UNAVAILABLE, axum::Json(Value::Null));
            }
            return (StatusCode::CREATED, ok(comment).1);
        }
        return ok(page(
            if s.hidden_comments {
                vec![]
            } else {
                s.comments.get(&n).cloned().unwrap_or_default()
            },
            &query,
        ));
    }
    missing()
}

fn page(values: Vec<Value>, query: &HashMap<String, String>) -> Value {
    let page = query.get("page").unwrap().parse::<usize>().unwrap();
    Value::Array(
        values
            .into_iter()
            .skip((page - 1) * 100)
            .take(100)
            .collect(),
    )
}

struct Harness {
    github: GitHub,
    store: Shared,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Harness {
    fn new() -> Self {
        let store = Arc::new(Mutex::new(Store::default()));
        store.lock().unwrap().issues.insert(1, issue(1));
        let (port_tx, port_rx) = std::sync::mpsc::channel();
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let state = store.clone();
        let thread = std::thread::spawn(move || {
            tokio::runtime::Runtime::new()
                .unwrap()
                .block_on(async move {
                    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
                    port_tx.send(listener.local_addr().unwrap().port()).unwrap();
                    let app = Router::new()
                        .route("/repos/acme/app/{*path}", any(api))
                        .with_state(state);
                    axum::serve(listener, app)
                        .with_graceful_shutdown(async {
                            stopped.await.unwrap();
                        })
                        .await
                        .unwrap();
                });
        });
        let api = format!("http://127.0.0.1:{}", port_rx.recv().unwrap());
        let github = GitHub::with_api(
            Config {
                repo: REPO.into(),
                comment_author_id: 99,
            },
            Mapping::parse("fixture", MAPPING).unwrap(),
            fixed("test-token"),
            "webhook-secret",
            &api,
        )
        .unwrap();
        Self {
            github,
            store,
            stop: Some(stop),
            thread: Some(thread),
        }
    }

    fn webhook(&self, value: &Value) -> Webhook {
        let mut value = value.clone();
        if value["repository"]["full_name"]
            .as_str()
            .is_some_and(|r| r.eq_ignore_ascii_case(REPO))
        {
            api_identity(&mut value, &self.github.api);
        }
        let body = serde_json::to_vec(&value).unwrap();
        let signature = crate::signature::hex(&hmac_sha256(b"webhook-secret", &body));
        Webhook {
            headers: vec![
                ("X-Hub-Signature-256".into(), format!("sha256={signature}")),
                ("X-GitHub-Event".into(), "ignored-by-design".into()),
            ],
            body,
        }
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            assert!(stop.send(()).is_ok());
        }
        if let Some(thread) = self.thread.take() {
            thread.join().unwrap();
        }
    }
}

fn payload(action: &str) -> Value {
    let mut value = recorded(action);
    value["repository"]["full_name"] = REPO.into();
    value["issue"]["repository_url"] = format!("https://api.github.com/repos/{REPO}").into();
    value["sender"] = json!({"id": 2, "login": "dev", "type": "User"});
    if let Some(label) = value.get_mut("label") {
        label["name"] = "kod".into();
    }
    if let Some(comment) = value.get_mut("comment") {
        comment["issue_url"] = format!("https://api.github.com/repos/{REPO}/issues/1").into();
    }
    value
}

fn recorded(action: &str) -> Value {
    serde_json::from_str(match action {
        "labeled" => include_str!("../tests/fixtures/github/labeled.json"),
        "unlabeled" => include_str!("../tests/fixtures/github/unlabeled.json"),
        "edited" => include_str!("../tests/fixtures/github/edited.json"),
        "created" => include_str!("../tests/fixtures/github/comment.json"),
        _ => panic!("unknown recorded event"),
    })
    .unwrap()
}

#[test]
fn recorded_github_payloads_parse_without_changing_their_identity() {
    let h = Harness::new();
    let mut mapping: Value = serde_json::from_str(MAPPING).unwrap();
    mapping["trigger_label"] = "bug".into();
    let github = GitHub::new(
        Config {
            repo: "Codertocat/Hello-World".into(),
            comment_author_id: 99,
        },
        Mapping::parse("recorded examples", &mapping.to_string()).unwrap(),
        "test-token",
        "webhook-secret",
    )
    .unwrap();
    for (action, expected) in [
        ("labeled", "labeled"),
        ("unlabeled", "unlabeled"),
        ("edited", "edited"),
        ("created", "commented"),
    ] {
        let event = github
            .parse_webhook(&h.webhook(&recorded(action)))
            .unwrap()
            .unwrap();
        match (expected, event.event) {
            ("labeled", TaskEvent::Labeled { issue, by })
            | ("unlabeled", TaskEvent::Unlabeled { issue, by }) => {
                assert_eq!(issue, "Codertocat/Hello-World#1");
                assert_eq!(by, "Codertocat");
            }
            ("edited", TaskEvent::Edited { issue }) => {
                assert_eq!(issue, "Codertocat/Hello-World#1")
            }
            ("commented", TaskEvent::Commented { issue, author, .. }) => {
                assert_eq!(issue, "Codertocat/Hello-World#1");
                assert_eq!(author, "Codertocat");
            }
            other => panic!("unexpected recorded event: {other:?}"),
        }
    }
}

#[test]
fn github_passes_the_shared_contract_over_http() {
    let h = Harness::new();
    let labeled = payload("labeled");
    let mut commented = payload("created");
    commented["comment"] = json!({"id": 7, "body": "@kod use v2", "issue_url": "https://api.github.com/repos/acme/app/issues/1", "user": {"id": 2, "login": "dev", "type": "User"}});
    let trigger = h.webhook(&labeled);
    let comment = h.webhook(&commented);
    let untrigger = h.webhook(&payload("unlabeled"));
    let edited = h.webhook(&payload("edited"));
    let mut tampered = trigger.clone();
    tampered.body.push(b' ');
    let mut wrong_signature = trigger.clone();
    wrong_signature.headers[0].1.replace_range(7..8, "z");
    let mut unsigned = trigger.clone();
    unsigned.headers.clear();
    let mut unidentified = labeled.clone();
    unidentified["issue"].as_object_mut().unwrap().remove("id");
    let mut ignored = labeled.clone();
    ignored["label"]["name"] = "other".into();
    let mut other_unlabel = payload("unlabeled");
    other_unlabel["label"]["name"] = "other".into();
    let sandbox = Sandbox {
        issue: h.github.get_issue("acme/app#1").unwrap(),
        transitions: vec![
            State::Ready,
            State::InProgress,
            State::Blocked,
            State::InProgress,
            State::InReview,
            State::Done,
        ],
        missing: "acme/app#404".into(),
        member: "dev".into(),
        outsider: "outsider".into(),
        trigger_event: h.github.parse_webhook(&trigger).unwrap().unwrap(),
        trigger,
        tampered,
        wrong_signature,
        unsigned,
        unidentified: h.webhook(&unidentified),
        comment_event: h.github.parse_webhook(&comment).unwrap().unwrap(),
        comment,
        ignored: h.webhook(&ignored),
        untrigger_event: h.github.parse_webhook(&untrigger).unwrap().unwrap(),
        untrigger,
        other_unlabel: h.webhook(&other_unlabel),
        edited_event: h.github.parse_webhook(&edited).unwrap().unwrap(),
        edited,
    };
    check(&h.github, &sandbox);
    let store = h.store.lock().unwrap();
    assert!(
        store.issues[&1]["labels"]
            .as_array()
            .unwrap()
            .iter()
            .any(|l| l["name"] == "product")
    );
    assert_eq!(store.children[&1], vec![2]);
}

#[test]
fn webhook_identity_is_bound_to_the_body_not_unsigned_headers() {
    let h = Harness::new();
    let mut w = h.webhook(&payload("labeled"));
    let first = h.github.parse_webhook(&w).unwrap().unwrap();
    assert_eq!(
        first.event,
        TaskEvent::Labeled {
            issue: "acme/app#1".into(),
            by: "dev".into()
        }
    );
    w.headers
        .push(("X-GitHub-Delivery".into(), "forged-delivery".into()));
    w.headers[1].1 = "issue_comment".into();
    assert_eq!(h.github.parse_webhook(&w).unwrap(), Some(first));
    let mut value = payload("unlabeled");
    value.as_object_mut().unwrap().remove("sender");
    assert!(h.github.parse_webhook(&h.webhook(&value)).is_err());
    value = payload("labeled");
    value["repository"]["full_name"] = "other/repo".into();
    assert!(h.github.parse_webhook(&h.webhook(&value)).is_err());
    value = payload("labeled");
    value["issue"]["pull_request"] = json!({"url": "https://example.test"});
    assert!(
        h.github
            .parse_webhook(&h.webhook(&value))
            .unwrap()
            .is_none()
    );
}

#[test]
fn metadata_and_workflow_conflicts_fail_closed() {
    let h = Harness::new();
    h.store.lock().unwrap().issues.get_mut(&1).unwrap()["body"] = Value::Null;
    let issue = h.github.get_issue("acme/app#1").unwrap();
    assert_eq!((issue.requirement_id, issue.risk_class), (None, None));
    for text in [
        format!("{META_START}{{\"risk_class\":\"low\",\"risk_class\":\"high\"}}{META_END}"),
        format!("{META_START}{{\"links\":[\"other/repo#1\"]}}{META_END}"),
        format!("{META_START}{{\"unknown\":true}}{META_END}"),
        "<!-- kod:issue invalid -->".into(),
    ] {
        h.store.lock().unwrap().issues.get_mut(&1).unwrap()["body"] = text.into();
        assert!(h.github.get_issue("acme/app#1").is_err());
    }
    h.store.lock().unwrap().issues.get_mut(&1).unwrap()["body"] = Value::Null;
    h.store.lock().unwrap().issues.get_mut(&1).unwrap()["labels"] =
        json!([{"name":"kod:blocked"}, {"name":"kod:in-review"}]);
    assert!(h.github.get_issue("acme/app#1").is_err());
    h.store.lock().unwrap().issues.get_mut(&1).unwrap()["labels"] = json!([{"name":"kod:paused"}]);
    assert!(h.github.get_issue("acme/app#1").is_err());
    for key in ["acme/app#01", "other/repo#1", "acme/app#0", "acme/app#../1"] {
        assert!(h.github.get_issue(key).is_err());
    }
    assert!(!h.github.is_team_member("reader").unwrap());
    assert!(!h.github.is_team_member("kod[bot]").unwrap());
    assert!(h.github.is_team_member("outage").is_err());
}

#[test]
fn bounded_contexts_come_from_the_mapped_metadata_field() {
    let h = Harness::new();
    assert!(
        h.github
            .get_issue("acme/app#1")
            .unwrap()
            .contexts
            .is_empty()
    );
    let body = |contexts: Value| {
        format!(
            "{META_START}{}{META_END}",
            json!({"requirement_id": "REQ-7", "approved_versions": ["scope"], "bounded_context": contexts})
        )
    };
    h.store.lock().unwrap().issues.get_mut(&1).unwrap()["body"] =
        body(json!(["billing", "notifications"])).into();
    let issue = h.github.get_issue("acme/app#1").unwrap();
    assert_eq!(issue.contexts, ["billing", "notifications"]);
    assert_eq!(
        issue.required_links(),
        [
            "scope",
            "domain/billing",
            "domain/notifications",
            "domain/context-map"
        ]
    );
    for bad in [
        json!(["Billing"]),
        json!("billing"),
        json!([""]),
        json!(["../x"]),
    ] {
        h.store.lock().unwrap().issues.get_mut(&1).unwrap()["body"] = body(bad.clone()).into();
        assert!(h.github.get_issue("acme/app#1").is_err(), "{bad}");
    }
}

#[test]
fn ticket_kind_comes_from_its_kind_label() {
    let h = Harness::new();
    let set = |labels: Value| {
        h.store.lock().unwrap().issues.get_mut(&1).unwrap()["labels"] = labels;
    };
    assert_eq!(
        h.github.get_issue("acme/app#1").unwrap().kind,
        crate::Kind::Code
    );
    set(json!([{"name": "product"}, {"name": "kod:domain"}]));
    let domain = h.github.get_issue("acme/app#1").unwrap();
    assert_eq!(domain.kind, crate::Kind::Domain);
    set(json!([{"name": "kod:bootstrap"}]));
    let bootstrap = h.github.get_issue("acme/app#1").unwrap();
    assert_eq!(bootstrap.kind, crate::Kind::Bootstrap);
    assert_ne!(
        crate::Kind::from_labels(["kod:domain"]).unwrap(),
        crate::Kind::from_labels(["kod:bootstrap"]).unwrap()
    );
    set(json!([{"name": "kod:domain"}, {"name": "kod:bootstrap"}]));
    assert!(h.github.get_issue("acme/app#1").is_err());
}

#[test]
fn filed_tickets_carry_their_fields_and_kind_label() {
    let h = Harness::new();
    let ticket = crate::NewTicket {
        title: "Bootstrap: technical design".into(),
        body: "Draft the design.".into(),
        acceptance_criteria: vec!["docs/design.md exists".into()],
        requirement_id: "KOD-BOOTSTRAP-G3".into(),
        risk_class: "low".into(),
        approved_versions: vec!["scope".into(), "brief".into()],
        kind: crate::Kind::Bootstrap,
    };
    let key = h.github.create_ticket(&ticket).unwrap();
    let issue = h.github.get_issue(&key).unwrap();
    assert_eq!(issue.title, ticket.title);
    assert_eq!(issue.requirement_id.as_deref(), Some("KOD-BOOTSTRAP-G3"));
    assert_eq!(issue.risk_class.as_deref(), Some("low"));
    assert_eq!(issue.acceptance_criteria, ticket.acceptance_criteria);
    assert_eq!(issue.approved_versions, ticket.approved_versions);
    assert_eq!(issue.kind, crate::Kind::Bootstrap);
    let mut forged = ticket.clone();
    forged.body = "<!-- kod:issue {} -->".into();
    assert!(h.github.create_ticket(&forged).is_err());
    h.store.lock().unwrap().reject_create = Some(StatusCode::UNPROCESSABLE_ENTITY);
    let error = h.github.create_ticket(&ticket).unwrap_err();
    assert_eq!(write_outcome(&error), WriteOutcome::NotApplied);
}

#[test]
fn a_notice_is_kept_in_step_and_a_persons_close_is_respected() {
    let h = Harness::new();
    let notice = |body: Option<&str>| {
        h.github
            .notice("kod:drift", "Settings drifted", body, "Fixed now.")
            .unwrap()
    };
    let issues = |n: u64| h.store.lock().unwrap().issues[&n].clone();
    // Nothing to report and nothing open: no writes.
    assert_eq!(notice(None), Noticed::Unchanged);
    let key = match notice(Some("ruleset is old")) {
        Noticed::Opened(key) => key,
        other => panic!("{other:?}"),
    };
    assert_eq!(key, "acme/app#2");
    assert_eq!(issues(2)["labels"], json!([{"name": "kod:drift"}]));
    assert!(
        issues(2)["body"]
            .as_str()
            .unwrap()
            .starts_with("ruleset is old")
    );
    // The same report again changes nothing; a new one edits the open notice.
    assert_eq!(notice(Some("ruleset is old")), Noticed::Unchanged);
    assert_eq!(
        notice(Some("ruleset is older")),
        Noticed::Updated(key.clone())
    );
    // A person closes it: the same report stays quiet, a new one opens a new notice.
    h.store.lock().unwrap().issues.get_mut(&2).unwrap()["state"] = json!("closed");
    assert_eq!(notice(Some("ruleset is older")), Noticed::Unchanged);
    assert_eq!(
        notice(Some("auto-merge is on")),
        Noticed::Opened("acme/app#3".into())
    );
    // Fixed: the host closes it with a comment, and the same problem coming back reopens.
    assert_eq!(notice(None), Noticed::Closed("acme/app#3".into()));
    assert_eq!(issues(3)["state"], "closed");
    assert_eq!(
        h.store.lock().unwrap().comments[&3][0]["body"],
        "Fixed now."
    );
    assert_eq!(notice(None), Noticed::Unchanged);
    assert_eq!(
        notice(Some("auto-merge is on")),
        Noticed::Opened("acme/app#4".into())
    );
    // An issue a person labels by hand is not the host's notice, and markers are reserved.
    let mut forged = issue(9);
    forged["labels"] = json!([{"name": "kod:drift"}]);
    h.store.lock().unwrap().issues.insert(9, forged);
    assert_eq!(notice(Some("auto-merge is on")), Noticed::Unchanged);
    assert!(
        h.github
            .notice("kod:drift", "t", Some("<!-- kod:issue -->"), "")
            .is_err()
    );
    assert!(h.github.notice("drift", "t", None, "").is_err());
}

#[test]
fn normal_github_data_preserves_metadata_labels_and_local_links() {
    let h = Harness::new();
    {
        let mut s = h.store.lock().unwrap();
        let parent = s.issues.get_mut(&1).unwrap();
        parent["body"] = parent["body"]
            .as_str()
            .unwrap()
            .replace('\n', "\r\n")
            .into();
        parent["repository_url"] = "https://api.github.com/repos/Acme/App".into();
        parent["labels"] = json!([{"name":"open"}, {"name":"closed"}]);
        let mut foreign = issue(2);
        foreign["repository_url"] = "https://api.github.com/repos/other/repo".into();
        s.issues.insert(2, foreign);
        s.children.insert(1, vec![2]);
    }
    let issue = h.github.get_issue("Acme/App#1").unwrap();
    assert_eq!(issue.requirement_id.as_deref(), Some("REQ-7"));
    assert_eq!(issue.state, State::Ready);
    assert!(issue.links.is_empty());
    h.github.transition("acme/app#1", State::Blocked).unwrap();
    let s = h.store.lock().unwrap();
    for label in ["open", "closed"] {
        assert!(
            s.issues[&1]["labels"]
                .as_array()
                .unwrap()
                .iter()
                .any(|v| v["name"] == label)
        );
    }
}

#[test]
fn transition_verifies_state_without_reading_metadata_or_children() {
    let h = Harness::new();
    h.store.lock().unwrap().issues.get_mut(&1).unwrap()["body"] =
        "<!-- kod:issue invalid -->".into();
    h.github
        .transition("acme/app#1", State::InProgress)
        .unwrap();
    assert!(
        !h.store
            .lock()
            .unwrap()
            .calls
            .iter()
            .any(|(_, p, _)| p.ends_with("sub_issues"))
    );
}

#[test]
fn rejected_creates_allow_retry_and_do_not_claim_uncertain_outcomes() {
    let h = Harness::new();
    for status in [StatusCode::FORBIDDEN, StatusCode::UNPROCESSABLE_ENTITY] {
        h.store.lock().unwrap().reject_create = Some(status);
        let error = h.github.status_comment("acme/app#1", "first").unwrap_err();
        assert!(!format!("{error:#}").contains("unknown"));
        assert_eq!(write_outcome(&error), WriteOutcome::NotApplied);
        h.github.status_comment("acme/app#1", "retry").unwrap();
        h.store.lock().unwrap().comments.clear();
    }
    h.store.lock().unwrap().reject_create = Some(StatusCode::GONE);
    let error = h
        .github
        .create_linked(
            "acme/app#1",
            ReworkKind::Question,
            &Rework {
                stage: "build".into(),
                artifact: "design".into(),
                version: "v1".into(),
                text: "Clarify limit".into(),
                evidence: vec![],
            },
        )
        .unwrap_err();
    assert!(!format!("{error:#}").contains("unknown"));
}

#[test]
fn malformed_successful_create_stays_uncertain_until_reconciled() {
    let h = Harness::new();
    h.store.lock().unwrap().malformed_create = true;
    let error = h.github.status_comment("acme/app#1", "first").unwrap_err();
    assert!(format!("{error:#}").contains("outcome unknown"));
    assert_eq!(write_outcome(&error), WriteOutcome::Uncertain);
    h.store.lock().unwrap().hidden_comments = true;
    assert!(h.github.status_comment("acme/app#1", "retry").is_err());
    h.store.lock().unwrap().hidden_comments = false;
    h.github.status_comment("acme/app#1", "reconciled").unwrap();
    assert_eq!(h.store.lock().unwrap().comments[&1].len(), 1);
}

#[test]
fn transport_errors_keep_redacted_causes_and_only_writes_are_uncertain() {
    let mut h = Harness::new();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    drop(listener);
    h.github.api = format!("http://{address}");
    for method in [Method::GET, Method::POST] {
        let error = h
            .github
            .call(method.clone(), "issues/1?secret=do-not-log", None)
            .unwrap_err();
        let text = format!("{error:#}");
        assert_eq!(text.contains("outcome unknown"), method == Method::POST);
        assert!(error.chain().count() >= 3, "transport cause must survive");
        assert!(!text.contains("do-not-log"));
        assert!(!text.contains(&address.to_string()));
    }
}

#[test]
fn workflow_label_paths_encode_spaces_and_percent_signs() {
    let mut h = Harness::new();
    let label = "kod:blocked %";
    let mut mapping: Value = serde_json::from_str(MAPPING).unwrap();
    mapping["states"]["blocked"] = json!([label]);
    h.github.mapping = Mapping::parse("encoded label", &mapping.to_string()).unwrap();
    h.store.lock().unwrap().issues.get_mut(&1).unwrap()["labels"] = json!([{"name":label}]);
    h.github.transition("acme/app#1", State::Ready).unwrap();
    assert_eq!(h.store.lock().unwrap().issues[&1]["labels"], json!([]));
}

#[test]
fn workflow_label_events_and_mixed_case_repository_identities_are_recognized() {
    let h = Harness::new();
    for action in ["labeled", "unlabeled"] {
        let mut value = payload(action);
        value["repository"]["full_name"] = "Acme/App".into();
        value["issue"]["repository_url"] = "https://api.github.com/repos/Acme/App".into();
        value["label"]["name"] = "kod:blocked".into();
        assert_eq!(
            h.github
                .parse_webhook(&h.webhook(&value))
                .unwrap()
                .unwrap()
                .event,
            TaskEvent::Edited {
                issue: "acme/app#1".into()
            }
        );
    }
}

#[test]
fn status_comment_paginates_and_preserves_human_comments() {
    let h = Harness::new();
    let human = json!({"id": 1, "body": STATUS, "issue_url": h.github.issue_url(1), "user": {"id": 1, "login":"po", "type":"User"}});
    h.store.lock().unwrap().comments.insert(1, vec![human; 100]);
    h.github
        .status_comment("acme/app#1", "first ``` @all https://evil.example")
        .unwrap();
    assert!(
        h.store.lock().unwrap().comments[&1][100]["body"]
            .as_str()
            .unwrap()
            .contains("````text\n")
    );
    h.github.status_comment("acme/app#1", "second").unwrap();
    let s = h.store.lock().unwrap();
    assert_eq!(s.comments[&1].len(), 101);
    assert_eq!(s.comments[&1][0]["body"], STATUS);
    assert!(
        s.comments[&1][100]["body"]
            .as_str()
            .unwrap()
            .contains("second")
    );
    assert_eq!(
        s.calls
            .iter()
            .filter(|(m, p, _)| *m == Method::POST && p.ends_with("/comments"))
            .count(),
        1
    );
}

#[test]
fn uncertain_status_creates_are_reconciled_instead_of_duplicated() {
    let h = Harness::new();
    h.store.lock().unwrap().lose_create = true;
    assert!(h.github.status_comment("acme/app#1", "first").is_err());
    h.store.lock().unwrap().hidden_comments = true;
    assert!(h.github.status_comment("acme/app#1", "second").is_err());
    assert_eq!(h.store.lock().unwrap().comments[&1].len(), 1);
    h.store.lock().unwrap().hidden_comments = false;
    h.github.status_comment("acme/app#1", "third").unwrap();
    assert_eq!(h.store.lock().unwrap().comments[&1].len(), 1);
}

#[test]
fn partial_rework_failure_reports_the_created_key() {
    let h = Harness::new();
    h.store.lock().unwrap().fail_link = true;
    let fields = Rework {
        stage: "build".into(),
        artifact: "design".into(),
        version: "v3".into(),
        text: "Clarify limit".into(),
        evidence: vec!["run-1".into()],
    };
    let error = h
        .github
        .create_linked("acme/app#1", ReworkKind::Question, &fields)
        .unwrap_err();
    assert!(format!("{error:#}").contains("created acme/app#2 but linking failed"));
    assert!(
        h.github
            .link_pr("acme/app#1", "https://evil.example/other/repo/pull/1")
            .is_err()
    );
}

#[test]
fn ordinary_comments_cannot_forge_the_owned_status_namespace() {
    let h = Harness::new();
    assert!(h.github.comment("acme/app#1", STATUS).is_err());
    assert!(h.store.lock().unwrap().calls.is_empty());
    h.github
        .link_pr("acme/app#1", "https://github.com/other/repo/pull/1")
        .unwrap();
}

#[test]
fn bot_events_duplicate_signatures_and_invalid_json_are_not_instructions() {
    let h = Harness::new();
    assert!(
        h.github
            .parse_webhook(&h.webhook(&json!({"zen": "Keep it logically awesome.", "hook_id": 1})))
            .unwrap()
            .is_none()
    );
    let mut value = payload("created");
    value["comment"]["user"] = json!({"id": 99, "login": "kod[bot]", "type": "Bot"});
    assert!(
        h.github
            .parse_webhook(&h.webhook(&value))
            .unwrap()
            .is_none()
    );
    let mut w = h.webhook(&payload("labeled"));
    w.headers.push(w.headers[0].clone());
    assert!(h.github.parse_webhook(&w).is_err());
    assert!(h.github.parse_webhook(&h.webhook(&Value::Null)).is_err());
    let mut value = payload("labeled");
    value["sender"] = json!({"id": 99, "login": "kod[bot]", "type": "Bot"});
    assert!(
        h.github
            .parse_webhook(&h.webhook(&value))
            .unwrap()
            .is_none()
    );
}

fn label_event(id: u64, event: &str, label: &str, actor: Value, at: &str) -> Value {
    json!({"id": id, "event": event, "label": {"name": label, "color": "ededed"}, "actor": actor, "created_at": at})
}

fn ids(polled: &Polled) -> Vec<&str> {
    polled.deliveries.iter().map(|d| d.id.as_str()).collect()
}

#[test]
fn polling_reads_new_label_and_comment_events_once_without_a_webhook() {
    const T1: &str = "2026-01-01T00:00:05Z";
    const T2: &str = "2026-01-01T00:00:06Z";
    let h = Harness::new();
    let dev = json!({"id": 2, "login": "dev", "type": "User"});
    let bot = json!({"id": 99, "login": "kod[bot]", "type": "Bot"});
    let issue_url = |n: u64| format!("https://api.github.com/repos/{REPO}/issues/{n}");
    {
        let mut s = h.store.lock().unwrap();
        s.issues.get_mut(&1).unwrap()["updated_at"] = OLD.into();
        // Labelled before Kod started: never replayed.
        s.events
            .insert(1, vec![label_event(10, "labeled", "kod", dev.clone(), OLD)]);
    }
    let start = h.github.poll(None).unwrap();
    assert!(start.deliveries.is_empty());
    let quiet = h.github.poll(Some(&start.cursor)).unwrap();
    assert!(quiet.deliveries.is_empty(), "{:?}", ids(&quiet));
    assert_eq!(quiet.cursor, start.cursor);
    {
        let mut s = h.store.lock().unwrap();
        let events = s.events.get_mut(&1).unwrap();
        events.push(label_event(11, "labeled", "kod", dev.clone(), T1));
        events.push(label_event(
            12,
            "labeled",
            "kod:in-progress",
            bot.clone(),
            T1,
        ));
        events.push(label_event(13, "labeled", "product", dev.clone(), T1));
        events.push(label_event(14, "unlabeled", "kod:blocked", dev.clone(), T1));
        events.push(json!({"id": 15, "event": "assigned", "actor": dev, "created_at": T1}));
        s.issues.get_mut(&1).unwrap()["updated_at"] = T2.into();
        let mut pr = issue(2);
        pr["pull_request"] = json!({"url": "https://api.github.com/repos/acme/app/pulls/2"});
        pr["updated_at"] = T2.into();
        s.issues.insert(2, pr);
        let comment = |id: u64, n: u64, user: &Value, body: &str| json!({"id": id, "issue_url": issue_url(n), "body": body, "user": user, "created_at": T2, "updated_at": T2});
        s.comments.insert(
            1,
            vec![
                comment(20, 1, &dev, "@kod address review"),
                comment(21, 1, &bot, "status"),
            ],
        );
        s.comments
            .insert(2, vec![comment(22, 2, &dev, "on a pull request")]);
        s.events
            .insert(2, vec![label_event(16, "labeled", "kod", dev.clone(), T1)]);
    }
    let first = h.github.poll(Some(&quiet.cursor)).unwrap();
    let key = format!("{REPO}#1");
    assert_eq!(
        first.deliveries,
        vec![
            Delivery {
                id: "event:11".into(),
                event: TaskEvent::Labeled {
                    issue: key.clone(),
                    by: "dev".into()
                },
            },
            Delivery {
                id: "event:14".into(),
                event: TaskEvent::Edited { issue: key.clone() },
            },
            Delivery {
                id: "comment:20".into(),
                event: TaskEvent::Commented {
                    issue: key.clone(),
                    author: "dev".into(),
                    body: "@kod address review".into(),
                },
            },
            Delivery {
                id: format!("updated:1:{T2}"),
                event: TaskEvent::Edited { issue: key },
            },
        ]
    );
    // The window's edge is read again; only IDs already returned come back.
    let again = h.github.poll(Some(&first.cursor)).unwrap();
    assert!(!again.deliveries.is_empty());
    assert!(
        ids(&again).iter().all(|id| ids(&first).contains(id)),
        "{:?}",
        ids(&again)
    );
    assert!(h.github.poll(Some("not a cursor")).is_err());
    assert!(
        h.github
            .poll(Some(r#"{"since":"yesterday","strict":false}"#))
            .is_err()
    );
}
