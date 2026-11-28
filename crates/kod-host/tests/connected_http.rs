//! Loopback HTTP checks of the real ingress and gateway; no Docker is used.
#[path = "common/connected.rs"]
mod connected;

use kod_host::acceptance::docker::fixture::Fixture;
use kod_host::config::FsConfig;
use kod_tool_gateway::Run;

async fn start() -> (connected::ConnectedFixture, Fixture) {
    let h = connected::ConnectedFixture::local();
    let config = FsConfig::load(&h.config).unwrap();
    let mut f = Fixture::new(&config).await.unwrap();
    f.start().await.unwrap();
    (h, f)
}

fn runs(f: &Fixture) -> i64 {
    kod_dispatcher::store::open(&f.config.paths.dispatcher_db)
        .unwrap()
        .query_row("SELECT count(*) FROM runs", [], |r| r.get(0))
        .unwrap()
}

fn deliveries(f: &Fixture) -> (i64, i64) {
    kod_dispatcher::store::open(&f.config.paths.dispatcher_db)
        .unwrap()
        .query_row(
            "SELECT count(*), coalesce(sum(done), 0) FROM deliveries",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn invalid_signature_is_rejected_and_doubled_delivery_is_idempotent() {
    let (_h, mut f) = start().await;
    // A well-formed payload from an authorized actor, so a delivery really starts a run.
    let body = f.payload("labeled", "kiennt23").unwrap();
    // With a bad signature it is refused for its signature and records nothing.
    assert!(!f.webhook("bad", &body, false).await.unwrap().is_success());
    assert_eq!(deliveries(&f).0, 0, "a badly signed delivery was stored");
    assert!(f.webhook("good", &body, true).await.unwrap().is_success());
    // The same delivery id again is accepted without effect.
    let again = f.webhook("good", &body, true).await.unwrap();
    assert!(again.is_success(), "{again}");
    // Wait until the dispatcher has handled everything it stored, then a little longer so a
    // second run, if dedupe were broken, would have had time to appear.
    let end = std::time::Instant::now() + std::time::Duration::from_secs(20);
    loop {
        let (total, done) = deliveries(&f);
        if total > 0 && total == done && runs(&f) > 0 {
            break;
        }
        assert!(
            std::time::Instant::now() < end,
            "deliveries never handled: {total} stored, {done} done, {} runs",
            runs(&f)
        );
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    tokio::time::sleep(std::time::Duration::from_secs(1)).await;
    assert_eq!(deliveries(&f).0, 1, "the redelivery was stored twice");
    assert_eq!(
        runs(&f),
        1,
        "an authorized delivery delivered twice must start exactly one run"
    );
    f.shutdown().await.unwrap();
}

fn mcp(addr: std::net::SocketAddr, token: &str, host: &str) -> u16 {
    reqwest::blocking::Client::new()
        .post(format!("http://{addr}/r/{token}/mcp"))
        .header("host", host)
        .body("{}")
        .send()
        .unwrap()
        .status()
        .as_u16()
}

#[tokio::test(flavor = "multi_thread")]
async fn wrong_ended_tokens_and_unlisted_hosts_are_refused() {
    let (_h, mut f) = start().await;
    let (gateway, addr) = {
        let s = f.service.as_ref().unwrap();
        (s.runtime.tool().clone(), s.gateway)
    };
    let live = "a".repeat(64);
    let listed = format!("127.0.0.1:{}", addr.port());
    let result = tokio::task::spawn_blocking(move || {
        gateway
            .start_run(
                &live,
                Run {
                    id: "run-1".into(),
                    ticket: "acme/app#7".into(),
                    repo: "acme/app".into(),
                    base: "0".repeat(40),
                    data_classes: vec!["placeholder".into()],
                    pins: Default::default(),
                    linked_tickets: vec![],
                    started_at: 0,
                },
            )
            .unwrap();
        let known = mcp(addr, &live, &listed);
        let unlisted = mcp(addr, &live, "evil.example");
        let wrong = mcp(addr, &"b".repeat(64), &listed);
        gateway.end_run("run-1").unwrap();
        let ended = mcp(addr, &live, &listed);
        (known, unlisted, wrong, ended)
    })
    .await
    .unwrap();
    assert_ne!(result.0, 404, "a live token is routed");
    assert_ne!(result.1, result.0, "an unlisted host is refused");
    assert!(result.1 >= 400);
    assert_eq!((result.2, result.3), (404, 404));
    f.shutdown().await.unwrap();
}
