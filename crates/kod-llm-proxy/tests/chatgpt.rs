//! A ChatGPT plan endpoint: the Messages API request becomes a Responses
//! API request with the plan's bearer token, the event stream becomes one
//! Messages API response, and the sign-in is refreshed and saved when it is
//! about to expire.
mod common;

use axum::{
    Router,
    body::Bytes,
    http::{HeaderMap, StatusCode},
    response::IntoResponse,
    routing::post,
};
use common::{MODEL, Setup, entries, gateway, post_msg, serve};
use kod_llm_proxy::{
    Auth,
    chatgpt::{Credentials, PlanLogin, from_error, from_stream, to_responses},
};
use serde_json::{Value, json};
use std::{
    path::Path,
    sync::{Arc, Mutex},
};

fn creds(expires_at: u64) -> Credentials {
    Credentials {
        client_id: "issued-client".into(),
        ext_agent_host_id: "urn:uuid:00000000-0000-4000-8000-000000000000".into(),
        email: Some("dev@example.com".into()),
        id_token: None,
        access_token: "old-access".into(),
        refresh_token: "old-refresh".into(),
        expires_at,
        scopes: "openid offline_access resource.invoke chatgpt.tokens.use.direct".into(),
    }
}

fn sse(events: &[Value]) -> String {
    events
        .iter()
        .map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap()))
        .collect()
}

fn completed(output: Value) -> Value {
    json!({"type": "response.completed", "response": {
        "id": "resp_1", "model": MODEL, "status": "completed", "output": output,
        "usage": {"input_tokens": 120, "output_tokens": 30, "input_tokens_details": {"cached_tokens": 100}},
    }})
}

#[test]
fn a_kod_loop_request_becomes_a_responses_request() {
    let req = json!({
        "model": MODEL,
        "max_tokens": 8192,
        "temperature": 0.2,
        "system": [{"type": "text", "text": "Be brief.", "cache_control": {"type": "ephemeral"}}],
        "tools": [{"name": "run", "description": "Run it", "input_schema": {"type": "object"}}],
        "tool_choice": {"type": "any", "disable_parallel_tool_use": true},
        "messages": [
            {"role": "user", "content": "Fix the test."},
            {"role": "assistant", "content": [
                {"type": "thinking", "thinking": "hmm", "signature": "x"},
                {"type": "text", "text": "Running it."},
                {"type": "tool_use", "id": "call_1", "name": "run", "input": {"command": "ls"}},
            ]},
            {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "call_1", "content": [{"type": "text", "text": "boom"}], "is_error": true},
                {"type": "image", "source": {"type": "base64", "media_type": "image/png", "data": "AAAA"}},
                {"type": "text", "text": "Go on.", "cache_control": {"type": "ephemeral"}},
            ]},
        ],
    });
    let r = to_responses(&req).unwrap();
    assert_eq!(
        r,
        json!({
            "model": MODEL,
            "store": false,
            "stream": true,
            "instructions": "Be brief.",
            "tools": [{"type": "function", "name": "run", "description": "Run it", "parameters": {"type": "object"}, "strict": false}],
            "tool_choice": "required",
            "parallel_tool_calls": false,
            "input": [
                {"type": "message", "role": "user", "content": [{"type": "input_text", "text": "Fix the test."}]},
                {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "Running it."}]},
                {"type": "function_call", "call_id": "call_1", "name": "run", "arguments": "{\"command\":\"ls\"}"},
                {"type": "function_call_output", "call_id": "call_1", "output": "Error: boom"},
                {"type": "message", "role": "user", "content": [
                    {"type": "input_image", "image_url": "data:image/png;base64,AAAA", "detail": "auto"},
                    {"type": "input_text", "text": "Go on."},
                ]},
            ],
        })
    );
}

#[test]
fn what_the_plan_route_cannot_do_is_refused() {
    for (field, v) in [("stream", json!(true)), ("stop_sequences", json!(["END"]))] {
        let mut req = json!({"model": MODEL, "max_tokens": 10, "messages": []});
        req[field] = v;
        assert!(to_responses(&req).is_err(), "{field}");
    }
}

#[test]
fn a_completed_stream_becomes_a_message() {
    let body = sse(&[
        json!({"type": "response.created", "response": {"id": "resp_1"}}),
        json!({"type": "response.output_text.delta", "delta": "Do"}),
        completed(json!([
            {"type": "reasoning", "summary": []},
            {"type": "message", "role": "assistant", "content": [{"type": "output_text", "text": "Done."}]},
            {"type": "function_call", "call_id": "call_9", "name": "finish", "arguments": "{\"state\":\"done\"}"},
        ])),
    ]);
    let (status, m) = from_stream(body.as_bytes());
    assert_eq!(status, 200);
    assert_eq!(
        m,
        json!({
            "id": "resp_1", "type": "message", "role": "assistant", "model": MODEL,
            "content": [
                {"type": "text", "text": "Done."},
                {"type": "tool_use", "id": "call_9", "name": "finish", "input": {"state": "done"}},
            ],
            "stop_reason": "tool_use", "stop_sequence": null,
            "usage": {"input_tokens": 20, "output_tokens": 30, "cache_creation_input_tokens": 0, "cache_read_input_tokens": 100},
        })
    );
}

#[test]
fn plan_errors_keep_their_meaning() {
    let failed = sse(&[json!({"type": "response.failed", "response": {"error": {
        "code": "subscription_sharing_usage_limit_exceeded", "message": "limit reached"}}})]);
    let (status, m) = from_stream(failed.as_bytes());
    assert_eq!(status, 429);
    assert_eq!(m["type"], "error");
    assert_eq!(m["error"]["type"], "rate_limit_error");
    // A stream cut before the end is an unknown outcome, not a success.
    let (status, _) =
        from_stream(b"event: response.created\ndata: {\"type\":\"response.created\"}\n\n");
    assert_eq!(status, 502);
    let (status, m) = from_error(403, br#"{"detail":"region not permitted"}"#);
    assert_eq!(status, 403);
    assert_eq!(m["error"]["message"], "region not permitted");
}

/// A fake OpenAI: a token endpoint that rotates the refresh token, and a
/// Responses endpoint that records what it was sent.
async fn openai(
    seen: Arc<Mutex<Vec<(HeaderMap, Value)>>>,
    forms: Arc<Mutex<Vec<String>>>,
) -> String {
    let app = Router::new()
        .route(
            "/token",
            post(move |body: Bytes| {
                let forms = forms.clone();
                async move {
                    forms.lock().unwrap().push(String::from_utf8_lossy(&body).into_owned());
                    axum::Json(json!({"access_token": "new-access", "refresh_token": "new-refresh",
                        "expires_in": 3600, "token_type": "Bearer",
                        "scope": "openid offline_access resource.invoke chatgpt.tokens.use.direct"}))
                }
            }),
        )
        .route(
            "/v1/responses",
            post(move |h: HeaderMap, body: Bytes| {
                let seen = seen.clone();
                async move {
                    let v: Value = serde_json::from_slice(&body).unwrap();
                    seen.lock().unwrap().push((h, v));
                    (
                        [("content-type", "text/event-stream")],
                        sse(&[completed(json!([{"type": "message", "role": "assistant",
                            "content": [{"type": "output_text", "text": "hi"}]}]))]),
                    )
                        .into_response()
                }
            }),
        )
        .fallback(|| async { StatusCode::NOT_FOUND });
    serve(app).await
}

fn login(dir: &Path, upstream: &str, expires_at: u64) -> (Arc<PlanLogin>, std::path::PathBuf) {
    let file = dir.join("chatgpt.json");
    creds(expires_at).save(&file).unwrap();
    let login = PlanLogin::load(&file)
        .unwrap()
        .with_token_url(&format!("{upstream}/token"));
    (Arc::new(login), file)
}

#[tokio::test]
async fn the_gateway_serves_a_plan_and_refreshes_its_sign_in() {
    let (seen, forms) = (Arc::default(), Arc::default());
    let upstream = openai(Arc::clone(&seen), Arc::clone(&forms)).await;
    let dir = tempfile::tempdir().unwrap();
    // Expired: the first request refreshes it.
    let (plan, file) = login(dir.path(), &upstream, 0);
    let g = gateway(
        &upstream,
        Setup {
            auth: Some(Auth::Plan(plan)),
            ..Setup::default()
        },
    )
    .await;
    let res = reqwest::Client::new()
        .post(format!("{}/v1/messages", g.url))
        .header("x-api-key", "dummy")
        .body(json!({"model": MODEL, "max_tokens": 100, "messages": [{"role": "user", "content": "hello"}]}).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 200);
    let m: Value = serde_json::from_str(&res.text().await.unwrap()).unwrap();
    assert_eq!(m["type"], "message");
    assert_eq!(m["content"], json!([{"type": "text", "text": "hi"}]));
    assert_eq!(m["stop_reason"], "end_turn");

    let (h, body) = seen.lock().unwrap()[0].clone();
    assert_eq!(h["authorization"], "Bearer new-access");
    assert!(!h.contains_key("x-api-key"));
    assert_eq!(body["store"], false);
    assert_eq!(body["stream"], true);
    assert!(body.get("max_tokens").is_none());

    let form = forms.lock().unwrap()[0].clone();
    for part in [
        "grant_type=refresh_token",
        "client_id=issued-client",
        "refresh_token=old-refresh",
        "resource=https%3A%2F%2Fapi.openai.com%2Fv1",
    ] {
        assert!(form.contains(part), "{form}");
    }
    // The rotated refresh token was saved, owner-only.
    let saved = Credentials::parse(&std::fs::read_to_string(&file).unwrap()).unwrap();
    assert_eq!(
        (saved.access_token.as_str(), saved.refresh_token.as_str()),
        ("new-access", "new-refresh")
    );
    use std::os::unix::fs::PermissionsExt;
    assert_eq!(
        std::fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );

    // The second request reuses the fresh token.
    let res = post_msg(
        &g.url,
        json!({"model": MODEL, "max_tokens": 100, "messages": []}).to_string(),
    )
    .await;
    assert_eq!(res.status(), 200);
    assert_eq!(forms.lock().unwrap().len(), 1);

    // The routing policy allowed the plan (the audit log redacts the
    // auth_mode value), and the output capture is the translated message
    // with its usage.
    tokio::time::sleep(std::time::Duration::from_millis(200)).await;
    let log = entries(&g.db);
    assert!(
        log.iter()
            .any(|(_, p)| p["kind"] == "policy_decision" && p["decision"]["allow"] == true),
        "{log:?}"
    );
    let out = log.iter().find(|(t, _)| t == "model_outputs").unwrap();
    assert_eq!(out.1["usage"]["cache_read_input_tokens"], 100);
    assert!(!format!("{log:?}").contains("new-access"));
}

#[tokio::test]
async fn a_plan_endpoint_serves_only_messages() {
    let (seen, forms) = (Arc::default(), Arc::default());
    let upstream = openai(seen, forms).await;
    let dir = tempfile::tempdir().unwrap();
    let (plan, _) = login(dir.path(), &upstream, u64::MAX / 2);
    let g = gateway(
        &upstream,
        Setup {
            auth: Some(Auth::Plan(plan)),
            ..Setup::default()
        },
    )
    .await;
    let res = reqwest::Client::new()
        .post(format!("{}/v1/messages/count_tokens", g.url))
        .body(json!({"model": MODEL, "messages": []}).to_string())
        .send()
        .await
        .unwrap();
    assert_eq!(res.status(), 403);
    let res = post_msg(
        &g.url,
        json!({"model": MODEL, "max_tokens": 10, "stream": true, "messages": []}).to_string(),
    )
    .await;
    assert_eq!(res.status(), 400);
}

#[tokio::test]
async fn an_ended_sign_in_is_refused_with_a_reason() {
    let app = Router::new().route(
        "/token",
        post(|| async {
            (
                StatusCode::BAD_REQUEST,
                axum::Json(json!({"error": "refresh_token_reused"})),
            )
        }),
    );
    let upstream = serve(app).await;
    let dir = tempfile::tempdir().unwrap();
    let (plan, _) = login(dir.path(), &upstream, 0);
    let g = gateway(
        &upstream,
        Setup {
            auth: Some(Auth::Plan(plan)),
            ..Setup::default()
        },
    )
    .await;
    let res = post_msg(
        &g.url,
        json!({"model": MODEL, "max_tokens": 10, "messages": []}).to_string(),
    )
    .await;
    assert_eq!(res.status(), 503);
    let log = entries(&g.db);
    assert!(
        log.iter().any(|(_, p)| p["reason"]
            .as_str()
            .is_some_and(|r| r.contains("kod-host chatgpt login"))),
        "{log:?}"
    );
}
