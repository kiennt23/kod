//! The live acceptance driver end to end, against the loopback GitHub/model fixture: the real
//! `kod-host serve` child, real Docker sandbox runs, labels and `/kod cancel` comments made
//! through the fixture API and delivered back as signed webhooks, a real SIGKILL crash and signed
//! kill/resume. A fixture run is never live evidence, so its report must not be exportable.
#[path = "common/connected.rs"]
mod connected;

use kod_host::acceptance::{
    Mode, Outcome,
    live::{Target, host::Launch},
};
use serde_json::{Value, json};
use std::{sync::atomic::Ordering, time::Duration};

fn enabled() -> bool {
    if std::env::var("KOD_DOCKER_TESTS").as_deref() == Ok("1") {
        return true;
    }
    println!("SKIPPED docker disabled");
    false
}

fn outcome(report: &kod_host::acceptance::Report, name: &str) -> Outcome {
    report
        .scenarios
        .iter()
        .find(|s| s.name == name)
        .map(|s| s.outcome)
        .unwrap_or_else(|| panic!("{name} missing"))
}

#[tokio::test(flavor = "multi_thread")]
async fn live_driver_drives_the_real_host_through_webhooks() {
    if !enabled() {
        return;
    }
    let h = connected::ConnectedFixture::docker();
    let root = h.dir.path().canonicalize().unwrap();
    // A fixed ingress port, so the fixture knows where to deliver webhooks.
    let port = {
        let l = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        l.local_addr().unwrap().port()
    };
    let mut cfg: Value = serde_json::from_slice(&std::fs::read(&h.config).unwrap()).unwrap();
    cfg["networking"]["ingress_listen"] = json!(format!("127.0.0.1:{port}"));
    let p = |s: &str| root.join(s);
    connected::put(&p("secrets/operator"), "fixture-operator-token");
    connected::put(&p("secrets/sentinel"), "PLANTED_CONNECTED_SECRET_9152");
    connected::put(
        &p("story.md"),
        kod_host::acceptance::docker::provider::issue("http://unused")["body"]
            .as_str()
            .unwrap(),
    );
    cfg["acceptance"] = json!({"disposable_repo":"acme/app","authorization_ref":p("authorization.json"),
        "expires_at":"2099-01-01T00:00:00Z","max_requests":20,"max_tokens":100000,
        "max_cost_micro_usd":100000,"scenario_deadline_secs":60,
        "live":{"operator_token_file":p("secrets/operator"),"operator_login":"kiennt23",
            "story_body_file":p("story.md"),"sentinel_file":p("secrets/sentinel"),
            "sentinel_revision":"planted-secret","approved_revision":"design-v1"}});
    connected::put(&h.config, cfg.to_string());
    connected::put(
        &p("authorization.json"),
        json!({"authorized_by":"kiennt23","recorded_at":"2020-01-01T00:00:00Z",
            "expires_at":"2099-01-01T00:00:00Z","repo":"acme/app","endpoint":"placeholder",
            "model":"fixture-model","max_requests":20,"max_tokens":100000,"max_cost_micro_usd":100000,
            "actions":["issue","draft_pr","checks","comment","cancel","restart","kill","cleanup"]})
        .to_string(),
    );
    let config = kod_host::config::FsConfig::parse(&h.config).unwrap();
    let provider =
        kod_host::acceptance::docker::provider::Provider::start(config.paths.mirror.clone())
            .await
            .unwrap();
    provider.state.lock().unwrap().webhook = Some(format!("http://127.0.0.1:{port}"));
    // After the first run publishes, hold every later model request so the lifecycle scenarios
    // find their runs executing (a real model streams; the fixture answers at once otherwise).
    let (blocked, db) = (
        provider.state.lock().unwrap().model_blocked.clone(),
        config.paths.dispatcher_db.clone(),
    );
    let watcher = tokio::spawn(async move {
        loop {
            // Read-only and only once the host made it: never create the database early.
            let done = rusqlite::Connection::open_with_flags(
                &db,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )
            .ok()
            .and_then(|c| {
                c.query_row("SELECT count(*) FROM runs WHERE state = 'done'", [], |r| {
                    r.get::<_, i64>(0)
                })
                .ok()
            });
            if done.is_some_and(|n| n > 0) {
                blocked.store(true, Ordering::SeqCst);
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    });
    let target = Target {
        api: provider.api.clone(),
        launch: Launch {
            exe: env!("CARGO_BIN_EXE_kod-host").into(),
            config: h.config.clone(),
            test_api: Some(provider.api.clone()),
            ready_within: Duration::from_secs(120),
        },
        actual: false,
    };
    let report = kod_host::acceptance::run_with(&config, &p("evidence"), Mode::Live, Some(&target))
        .await
        .unwrap();
    watcher.abort();
    let text = String::from_utf8(report.json().unwrap()).unwrap();
    println!("{text}");
    if let Ok(e) = std::fs::read_to_string(p("evidence").join("live-error.txt")) {
        println!("driver error: {e}");
    }
    for name in [
        "mcp-tool-call",
        "planted-secret-denied-and-audited",
        "draft-pr-story-agent-trailers",
        "cancel-and-container-stop",
        "crash-restart-ended-access",
        "owner-kill-and-explicit-resume",
    ] {
        assert_eq!(outcome(&report, name), Outcome::Pass, "{name}: {text}");
    }
    // The fixture runs no gate host, so the head-bound gates are honestly not observed.
    assert_eq!(
        outcome(&report, "head-bound-gates-and-current-status"),
        Outcome::Fail
    );
    // No staged approval was supplied: blocked, never passed.
    assert_eq!(outcome(&report, "approval-refresh"), Outcome::Blocked);
    assert_ne!(report.exit_code(), 0);
    assert!(report.external_writes > 0);
    assert!(report.model_requests > 0, "{text}");
    assert!(!text.contains("PLANTED_CONNECTED_SECRET_9152"));
    // A fixture run is never curated live evidence.
    assert!(report.curated_live().is_err());
    // Cleanup ran: the story is closed, the PR closed (never merged), and no run container left.
    let state = provider.state.lock().unwrap();
    assert_eq!(state.issue["state"], "closed");
    assert!(state.pulls.iter().all(|p| p["state"] == "closed"));
    assert!(
        state
            .requests
            .iter()
            .all(|(_, path, _)| !path.ends_with("/merge"))
    );
}
