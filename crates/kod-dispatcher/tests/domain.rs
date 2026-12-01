mod common;

use common::*;
use kod_audit::AuditLog;
use kod_dispatcher::{Config, Dispatcher};
use kod_policy::Policy;
use kod_tracker::fake::{self, FakeTracker};
use std::{collections::BTreeSet, sync::Arc};

/// A dispatcher on the fake sandbox, with `domain` in its config and these known contexts.
fn with_domain(
    domain: &str,
    known: Option<&[&str]>,
) -> (
    tempfile::TempDir,
    Arc<FakeTracker>,
    Arc<FakeGateway>,
    Dispatcher,
) {
    let dir = tempfile::tempdir().unwrap();
    let (t, _) = fake::sandbox();
    let tracker = Arc::new(t);
    let gw = Arc::new(FakeGateway::default());
    let config = format!(
        r#"{{"repo": "acme/app", "owner": "kiennt23", "backup": null, "domain": "{domain}"}}"#
    );
    let known: Option<BTreeSet<String>> = known.map(|k| k.iter().map(|s| s.to_string()).collect());
    let d = Dispatcher::open(
        Config::parse(&config).unwrap(),
        &dir.path().join("dispatcher.db"),
        Policy::load(&policy_dir()).map(Arc::new),
        Arc::new(AuditLog::open(&dir.path().join("audit.db")).unwrap()),
        tracker.clone(),
        gw.clone(),
    )
    .unwrap()
    .with_known_contexts(Arc::new(move || {
        known
            .clone()
            .ok_or_else(|| anyhow::anyhow!("no approved context map"))
    }));
    (dir, tracker, gw, d)
}

fn set_contexts(t: &FakeTracker, key: &str, contexts: &str) {
    let mut i = t.issue(key).unwrap();
    i.fields.insert("contexts".into(), contexts.into());
    t.add_issue(key, i);
}

fn deliver(t: &FakeTracker, d: &Dispatcher, delivery: &str) {
    d.receive(&label(t, delivery, "FAKE-1", "dev")).unwrap();
    while d.work_once().unwrap() {}
}

fn last_comment(t: &FakeTracker) -> String {
    t.comments("FAKE-1").pop().unwrap_or_default()
}

#[test]
fn a_ticket_naming_an_unknown_context_is_refused_with_the_reason() {
    let (_dir, t, gw, d) = with_domain("optional", Some(&["billing"]));
    set_contexts(&t, "FAKE-1", "billing, ledger");
    deliver(&t, &d, "d-1");
    let c = last_comment(&t);
    assert!(
        c.contains(
            "the ticket names bounded context ledger, which the approved context map does not list"
        ),
        "{c}"
    );
    assert!(!c.contains("context billing"), "{c}");
    assert!(gw.calls().is_empty());
}

#[test]
fn a_ticket_naming_known_contexts_is_admitted_and_pins_their_models() {
    let (_dir, t, gw, d) = with_domain("required", Some(&["billing", "notifications"]));
    set_contexts(&t, "FAKE-1", "notifications,billing");
    deliver(&t, &d, "d-1");
    assert_eq!(gw.calls(), ["start run-1 FAKE-1 acme/app"]);
    let issue = issue(&t, "FAKE-1");
    assert_eq!(
        issue.required_links(),
        [
            "https://docs.example/brief?rev=3",
            "domain/billing",
            "domain/notifications",
            "domain/context-map"
        ]
    );
}

#[test]
fn contexts_with_no_approved_map_are_refused() {
    let (_dir, t, gw, d) = with_domain("optional", None);
    set_contexts(&t, "FAKE-1", "billing");
    deliver(&t, &d, "d-1");
    assert!(
        last_comment(&t)
            .contains("the approved context map can't be read: no approved context map"),
        "{}",
        last_comment(&t)
    );
    assert!(gw.calls().is_empty());
}

#[test]
fn a_required_domain_refuses_a_ticket_without_contexts_and_optional_admits_it() {
    let (_dir, t, gw, d) = with_domain("required", Some(&["billing"]));
    deliver(&t, &d, "d-1");
    assert!(last_comment(&t).contains("the ticket names no bounded context"));
    assert!(gw.calls().is_empty());

    let (_dir, t, gw, d) = with_domain("optional", None);
    deliver(&t, &d, "d-1");
    assert_eq!(gw.calls(), ["start run-1 FAKE-1 acme/app"]);
}

#[test]
fn contexts_change_the_revision_only_when_set() {
    let (t, _) = fake::sandbox();
    let before = kod_dispatcher::revision(&issue(&t, "FAKE-1"));
    let mut without = issue(&t, "FAKE-1");
    without.contexts = vec![];
    assert_eq!(kod_dispatcher::revision(&without), before);
    set_contexts(&t, "FAKE-1", "billing");
    assert_ne!(kod_dispatcher::revision(&issue(&t, "FAKE-1")), before);
}

#[test]
fn an_invalid_context_name_fails_the_read() {
    let (t, _) = fake::sandbox();
    set_contexts(&t, "FAKE-1", "Billing");
    let e = kod_tracker::Tracker::get_issue(&t, "FAKE-1").unwrap_err();
    assert!(
        format!("{e:#}").contains("bounded context \"Billing\""),
        "{e:#}"
    );
}

#[test]
fn a_ticket_needing_a_document_not_yet_approved_is_refused_naming_it() {
    let (_dir, t, gw, d) = with_domain("optional", None);
    let d = d.with_active_links(Arc::new(|| Ok(["scope".to_string()].into())));
    let mut i = t.issue("FAKE-1").unwrap();
    i.approved_versions = vec!["scope".into(), "brief".into()];
    t.add_issue("FAKE-1", i);
    deliver(&t, &d, "d-1");
    let c = last_comment(&t);
    assert!(
        c.contains("the ticket needs the approved document brief, which is not approved yet"),
        "{c}"
    );
    assert!(!c.contains("document scope"), "{c}");
    assert!(gw.calls().is_empty());

    let (_dir, t, gw, d) = with_domain("optional", None);
    let d = d.with_active_links(Arc::new(|| {
        Ok(["scope".to_string(), "brief".to_string()].into())
    }));
    let mut i = t.issue("FAKE-1").unwrap();
    i.approved_versions = vec!["scope".into(), "brief".into()];
    t.add_issue("FAKE-1", i);
    deliver(&t, &d, "d-1");
    assert_eq!(gw.calls(), ["start run-1 FAKE-1 acme/app"]);
}
