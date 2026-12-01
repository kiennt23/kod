mod common;
use kod_host::records::{self, Open, PullIdentity};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{cell::Cell, os::unix::fs::PermissionsExt, path::Path};

fn entry(link: &str, revision: &str, text: &str) -> Value {
    json!({"link": link, "revision": revision, "sha256": format!("{:x}", Sha256::digest(text)),
        "class": "placeholder", "path": format!("{revision}.txt"),
        "approved_by": "kiennt23", "approved_at": "2026-10-24T00:00:00Z", "approval_ref": "SIGNOFF-1"})
}
fn put(dir: &Path, name: &str, text: &str) {
    let path = dir.join(name);
    std::fs::write(&path, text).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
}
fn stage(dir: &Path, revision: &str, text: &str) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    put(dir, &format!("{revision}.txt"), text);
    put(
        dir,
        "manifest.json",
        &json!({"version": 1, "artifacts": [entry("design", revision, text)]}).to_string(),
    );
}
struct World {
    _dir: tempfile::TempDir,
    root: std::path::PathBuf,
    config: kod_host::config::FsConfig,
}
fn world() -> World {
    let dir = tempfile::tempdir_in(std::fs::canonicalize(std::env::temp_dir()).unwrap()).unwrap();
    let root = dir.path().to_path_buf();
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700)).unwrap();
    let mut config = (*common::config(&root, &root.join("dispatcher.db"))).clone();
    config.paths.policy_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../policy")
        .canonicalize()
        .unwrap();
    config.paths.approval_manifest = root.join("active/manifest.json");
    stage(&root.join("active"), "design-v3", "v3 text");
    World {
        _dir: dir,
        root,
        config,
    }
}
fn open() -> Vec<Open> {
    vec![Open {
        story: "S-1".into(),
        head: "a".repeat(40),
    }]
}
fn active_text(w: &World) -> String {
    std::fs::read_to_string(&w.config.paths.approval_manifest).unwrap()
}

#[test]
fn checks_are_invalidated_before_the_manifest_is_replaced() {
    let w = world();
    stage(&w.root.join("staged"), "design-v4", "v4 text");
    let seen = Cell::new(None);
    records::activate(
        &w.config,
        &w.root.join("staged/manifest.json"),
        &open(),
        &|head| {
            assert_eq!(head, "a".repeat(40));
            seen.set(Some(active_text(&w).contains("design-v3")));
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(
        seen.get(),
        Some(true),
        "invalidated while v3 was still active"
    );
    assert!(active_text(&w).contains("design-v4"));
    assert!(
        w.root.join("active/design-v3.txt").exists(),
        "old revision stays readable"
    );
}

#[test]
fn a_failed_invalidation_or_bad_candidate_leaves_the_active_manifest() {
    let w = world();
    let before = active_text(&w);
    stage(&w.root.join("staged"), "design-v4", "v4 text");
    let err = records::activate(
        &w.config,
        &w.root.join("staged/manifest.json"),
        &open(),
        &|_| anyhow::bail!("github down"),
    );
    assert!(err.is_err());
    assert_eq!(active_text(&w), before);
    assert!(!w.root.join("active/design-v4.txt").exists());
    // Same revision, different content: refused before any invalidation.
    stage(&w.root.join("bad"), "design-v3", "other text");
    let called = Cell::new(false);
    let err = records::activate(
        &w.config,
        &w.root.join("bad/manifest.json"),
        &open(),
        &|_| {
            called.set(true);
            Ok(())
        },
    );
    assert!(format!("{:#}", err.unwrap_err()).contains("immutable artifact revision changed"));
    assert!(!called.get());
    assert_eq!(active_text(&w), before);
}

fn bind(db: &Path, run: &str, repo: &str) {
    let b = common::admitted(
        Path::new("/r"),
        &kod_dispatcher::RunStart {
            id: run.into(),
            ticket: "T-1".into(),
            revision: "rev".into(),
            repo: repo.into(),
        },
    )
    .binding;
    let mut c = kod_dispatcher::store::open(db).unwrap();
    let tx = c.transaction().unwrap();
    tx.execute(
        "INSERT INTO runs(ticket,revision,state) VALUES('T-1','rev','running')",
        [],
    )
    .unwrap();
    kod_dispatcher::store::bind_once(&tx, run, &serde_json::to_value(&b).unwrap()).unwrap();
    tx.commit().unwrap();
}

#[test]
fn evidence_comes_from_the_binding_and_the_returned_pull_identity() {
    let w = world();
    let db = w.root.join("dispatcher.db");
    let pr = |repo: &str| PullIdentity {
        repo: repo.into(),
        pr: 7,
        head: "b".repeat(40),
    };
    let ev =
        |run: &str, p: &PullIdentity| records::evidence(&db, run, "S-1", "team", "p1", "r1", p);
    assert!(
        ev("run-1", &pr("acme/app")).is_err(),
        "no binding leaves gates unverified"
    );
    bind(&db, "run-1", "acme/app");
    let e = ev("run-1", &pr("acme/app")).unwrap();
    assert_eq!(
        (e.pr, e.head.as_str(), e.pins.as_slice()),
        (
            7,
            "b".repeat(40).as_str(),
            ["design-v1".to_string()].as_slice()
        )
    );
    assert!(ev("run-1", &pr("acme/other")).is_err());
    assert!(
        ev(
            "run-1",
            &PullIdentity {
                repo: "acme/app".into(),
                pr: 7,
                head: "x".into()
            }
        )
        .is_err()
    );
}

fn tracker() -> kod_tracker::fake::FakeTracker {
    use kod_tracker::fake::{FAKE_MAPPING, FakeIssue, FakeTracker};
    let t = FakeTracker::new(
        kod_tracker::mapping::Mapping::parse("m", FAKE_MAPPING).unwrap(),
        "s",
    );
    let issue = |reporter: &str, links: &[&str]| FakeIssue {
        title: "t".into(),
        body: "b".into(),
        acceptance_criteria: vec![],
        reporter: reporter.into(),
        workflow_state: "Backlog".into(),
        fields: Default::default(),
        approved_versions: vec!["design".into()],
        links: links.iter().map(|l| l.to_string()).collect(),
        labels: vec![],
    };
    t.add_member("ann");
    t.add_issue("S-1", issue("ann", &["T-1", "T-2"]));
    t.add_issue("T-1", issue("ann", &[]));
    t.add_issue("T-2", issue("mallory", &[]));
    t.add_issue("S-2", issue("mallory", &[]));
    t
}
fn snap(
    w: &World,
    t: &dyn kod_tracker::Tracker,
    story: &str,
) -> anyhow::Result<kod_status::records::Snapshot> {
    let artifacts = kod_host::artifacts::Artifacts::new(
        w.config.paths.approval_manifest.clone(),
        &w.config.paths.policy_dir,
    )?;
    records::snapshot(
        t,
        &artifacts,
        story,
        &|_| kod_status::Stage::Design,
        vec![],
        vec![],
    )
}

#[test]
fn status_snapshot_pins_current_revisions_and_fails_on_source_errors() {
    let w = world();
    let t = tracker();
    let s = snap(&w, &t, "S-1").unwrap();
    assert_eq!(s.artifacts[0].approved.as_deref(), Some("design-v3"));
    let out = w.root.join("records.json");
    records::write_atomic(&out, &serde_json::to_vec(&s).unwrap()).unwrap();
    assert_eq!(
        std::fs::metadata(&out).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(snap(&w, &t, "S-3").is_err(), "unknown story");
    // A linked ticket the tracker cannot read fails the whole snapshot.
    let mut broken = t.issue("S-1").unwrap();
    broken.links.push("T-404".into());
    t.add_issue("S-1", broken);
    assert!(snap(&w, &t, "S-1").is_err());
    // An approved link missing from the manifest fails closed.
    let mut unknown = t.issue("S-1").unwrap();
    unknown.links.pop();
    unknown.approved_versions = vec!["removed".into()];
    t.add_issue("S-1", unknown);
    assert!(snap(&w, &t, "S-1").is_err());
}

#[test]
fn the_status_snapshot_respects_the_tracker_audience() {
    let w = world();
    let t = tracker();
    let s = snap(&w, &t, "S-1").unwrap();
    let keys: Vec<_> = s.tickets.iter().map(|i| i.key.as_str()).collect();
    assert_eq!(keys, ["T-1"], "a ticket from outside the team is left out");
    assert!(
        snap(&w, &t, "S-2").is_err(),
        "a story from outside the team is refused"
    );
}

#[test]
fn a_conflicting_artifact_path_fails_before_any_invalidation_or_copy() {
    let w = world();
    let before = active_text(&w);
    // The staged v4 file collides with different content already in the active directory.
    put(&w.root.join("active"), "design-v4.txt", "squatter");
    stage(&w.root.join("staged"), "design-v4", "v4 text");
    let called = Cell::new(false);
    let err = records::activate(
        &w.config,
        &w.root.join("staged/manifest.json"),
        &open(),
        &|_| {
            called.set(true);
            Ok(())
        },
    );
    assert!(format!("{:#}", err.unwrap_err()).contains("already holds other content"));
    assert!(!called.get(), "nothing was invalidated");
    assert_eq!(active_text(&w), before);
    assert_eq!(
        std::fs::read_to_string(w.root.join("active/design-v4.txt")).unwrap(),
        "squatter"
    );
}

#[test]
fn a_source_error_refuses_publishes_nothing_and_invalidates_nothing() {
    let w = world();
    let before = active_text(&w);
    stage(&w.root.join("staged"), "design-v4", "v4 text");
    let invalidated = Cell::new(0);
    let err = records::activate_from(
        &w.config,
        &w.root.join("staged/manifest.json"),
        &|| Err(anyhow::anyhow!("GitHub provider status 502")),
        &|_| {
            invalidated.set(invalidated.get() + 1);
            Ok(())
        },
    );
    assert!(format!("{:#}", err.unwrap_err()).contains("open pull source failed"));
    assert_eq!((invalidated.get(), active_text(&w)), (0, before));
    assert!(!w.root.join("active/design-v4.txt").exists());
}

#[test]
fn the_live_source_heads_are_invalidated_then_published() {
    let w = world();
    stage(&w.root.join("staged"), "design-v4", "v4 text");
    let seen = std::cell::RefCell::new(vec![]);
    records::activate_from(
        &w.config,
        &w.root.join("staged/manifest.json"),
        &|| Ok(open()),
        &|head| {
            seen.borrow_mut()
                .push((head.to_owned(), active_text(&w).contains("design-v3")));
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(*seen.borrow(), [("a".repeat(40), true)]);
    assert!(active_text(&w).contains("design-v4"));
}

#[test]
fn run_branches_name_their_story_and_anything_else_is_refused() {
    assert_eq!(
        records::story_of_branch("agent/acme/app#7-run-3").unwrap(),
        "acme/app#7"
    );
    for bad in ["feature/x", "agent/acme/app#7", "agent/-run-1"] {
        assert!(records::story_of_branch(bad).is_err(), "{bad}");
    }
}

#[test]
fn an_open_head_without_a_gates_config_or_token_refuses_and_publishes_nothing() {
    let w = world();
    let before = active_text(&w);
    stage(&w.root.join("staged"), "design-v4", "v4 text");
    let err = records::activate_with(&w.config, &w.root.join("staged/manifest.json"), &|| {
        Ok(open())
    });
    let err = format!("{:#}", err.unwrap_err());
    assert!(
        err.contains("needs its checks invalidated") && err.contains("reading gates configuration"),
        "{err}"
    );
    assert_eq!(active_text(&w), before);
    assert!(!w.root.join("active/design-v4.txt").exists());
    // A bad candidate is refused on its own merits first.
    stage(&w.root.join("bad"), "design-v3", "other text");
    let err = records::activate_cli(&w.config, &w.root.join("bad/manifest.json"));
    assert!(format!("{:#}", err.unwrap_err()).contains("immutable artifact revision changed"));
}

#[test]
fn a_rework_ticket_is_shown_once_as_rework_never_also_as_an_ordinary_ticket() {
    use kod_status::{Stage, records::ReworkRecord};
    use kod_tracker::State;
    let w = world();
    let t = tracker();
    let artifacts = kod_host::artifacts::Artifacts::new(
        w.config.paths.approval_manifest.clone(),
        &w.config.paths.policy_dir,
    )
    .unwrap();
    let rework = vec![ReworkRecord {
        key: "T-1".into(),
        kind: kod_tracker::ReworkKind::Amendment,
        target: Stage::Design,
        state: State::Ready,
    }];
    let s = records::snapshot(&t, &artifacts, "S-1", &|_| Stage::Design, vec![], rework).unwrap();
    assert!(
        s.tickets.is_empty(),
        "T-1 is rework, so it is not also a ticket"
    );
    assert_eq!(s.rework.len(), 1);
}

#[test]
fn with_no_open_head_the_gate_app_is_not_needed() {
    let w = world();
    stage(&w.root.join("staged"), "design-v4", "v4 text");
    records::activate_with(&w.config, &w.root.join("staged/manifest.json"), &|| {
        Ok(vec![])
    })
    .unwrap();
    assert!(active_text(&w).contains("design-v4"));
    assert_eq!(
        std::fs::read_to_string(w.root.join("active/design-v4.txt")).unwrap(),
        "v4 text"
    );
}

#[test]
fn the_first_snapshot_activates_with_no_active_manifest() {
    let w = world();
    w.config
        .paths
        .approval_manifest
        .parent()
        .map(std::fs::remove_dir_all);
    let mut config = w.config.clone();
    config.paths.approval_manifest = w.root.join("first/manifest.json");
    stage(&w.root.join("staged"), "design-v1", "v1 text");
    // The host itself still refuses to run with no active manifest.
    assert!(
        kod_host::artifacts::Artifacts::new(
            config.paths.approval_manifest.clone(),
            &config.paths.policy_dir
        )
        .is_err()
    );
    records::activate_with(&config, &w.root.join("staged/manifest.json"), &|| {
        Ok(vec![])
    })
    .unwrap();
    let dir = w.root.join("first");
    assert_eq!(
        std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777,
        0o700
    );
    kod_host::artifacts::Artifacts::new(
        config.paths.approval_manifest.clone(),
        &config.paths.policy_dir,
    )
    .unwrap();
    assert_eq!(
        std::fs::read_to_string(dir.join("design-v1.txt")).unwrap(),
        "v1 text"
    );
}

fn approval(reference: &str) -> kod_host::snapshot::Approval {
    kod_host::snapshot::Approval {
        reference: reference.into(),
        by: None,
        class: None,
        at: "2026-11-29T00:00:00Z".into(),
        breaking: false,
    }
}

#[test]
fn stage_writes_a_snapshot_that_activates_and_keeps_unchanged_documents() {
    let w = world();
    let src = w.root.join("src");
    std::fs::create_dir_all(&src).unwrap();
    std::fs::write(src.join("req.md"), "the requirements\n").unwrap();
    std::fs::write(src.join("design.txt"), "v3 text").unwrap();
    let docs: Vec<kod_host::snapshot::Doc> = ["requirements=SRC/req.md", "design=SRC/design.txt"]
        .iter()
        .map(|d| d.replace("SRC", src.to_str().unwrap()).parse().unwrap())
        .collect();
    let out = w.root.join("stage-1");
    let manifest =
        kod_host::snapshot::stage(&w.config, &out, &docs, &approval("issue #7")).unwrap();
    let staged: Value = serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
    let by_link = |link: &str| {
        staged["artifacts"]
            .as_array()
            .unwrap()
            .iter()
            .find(|a| a["link"] == link)
            .unwrap()
            .clone()
    };
    // Same bytes: the active revision and its recorded approval stay.
    assert_eq!(by_link("design")["revision"], "design-v3");
    assert_eq!(by_link("design")["approval_ref"], "SIGNOFF-1");
    let req = by_link("requirements");
    assert_eq!(req["approved_by"], "kiennt23");
    assert_eq!(req["approval_ref"], "issue #7");
    assert_eq!(req["class"], "placeholder");
    let revision = req["revision"].as_str().unwrap();
    assert!(revision.starts_with("requirements-") && req["path"] == format!("{revision}.md"));
    for f in [&out, &manifest] {
        let mode = std::fs::metadata(f).unwrap().permissions().mode() & 0o777;
        assert!(mode == 0o700 || mode == 0o600, "{f:?} {mode:o}");
    }
    records::activate_with(&w.config, &manifest, &|| Ok(vec![])).unwrap();
    assert!(active_text(&w).contains(revision));
    // The output directory must be new.
    let err = kod_host::snapshot::stage(&w.config, &out, &docs, &approval("issue #7"));
    assert!(format!("{:#}", err.unwrap_err()).contains("already has files"));
}

#[test]
fn stage_refuses_a_missing_sign_off_or_an_unknown_approver() {
    let w = world();
    let file = w.root.join("d.md");
    std::fs::write(&file, "doc").unwrap();
    let docs = vec![format!("design={}", file.display()).parse().unwrap()];
    let err = kod_host::snapshot::stage(&w.config, &w.root.join("a"), &docs, &approval(" "));
    assert!(format!("{:#}", err.unwrap_err()).contains("--approval-ref"));
    let mut other = approval("ref");
    other.by = Some("someone-else".into());
    let err = kod_host::snapshot::stage(&w.config, &w.root.join("b"), &docs, &other);
    assert!(format!("{:#}", err.unwrap_err()).contains("not an approver"));
    assert!("Design=x".parse::<kod_host::snapshot::Doc>().is_err());
    assert!("design".parse::<kod_host::snapshot::Doc>().is_err());
}

#[test]
fn the_first_snapshot_can_be_staged_and_activated() {
    let w = world();
    let mut config = w.config.clone();
    config.paths.approval_manifest = w.root.join("first/manifest.json");
    let file = w.root.join("design.md");
    std::fs::write(&file, "first design\n").unwrap();
    let docs = vec![format!("design={}", file.display()).parse().unwrap()];
    let manifest =
        kod_host::snapshot::stage(&config, &w.root.join("stage"), &docs, &approval("ref")).unwrap();
    records::activate_with(&config, &manifest, &|| Ok(vec![])).unwrap();
    kod_host::artifacts::Artifacts::new(
        config.paths.approval_manifest.clone(),
        &config.paths.policy_dir,
    )
    .unwrap();
}

const MAP: &str =
    "version: 1\ncontexts:\n  - id: billing\n    subdomain: core\n    owner: kiennt23\n";
const BILLING: &str = "version: 1\ncontext: billing\nsubdomain: core\npaths: [\"crates/billing/**\"]\nterms:\n  - id: billing.invoice\n    term: Invoice\n    means: A request for payment.\n";

fn domain_docs(w: &World, files: &[(&str, &str, &str)]) -> Vec<kod_host::snapshot::Doc> {
    let src = w.root.join("domain-src");
    std::fs::create_dir_all(&src).unwrap();
    files
        .iter()
        .map(|(link, name, text)| {
            std::fs::write(src.join(name), text).unwrap();
            format!("{link}={}", src.join(name).display())
                .parse()
                .unwrap()
        })
        .collect()
}

#[test]
fn stage_takes_domain_links_and_admission_reads_their_contexts() {
    let w = world();
    let docs = domain_docs(
        &w,
        &[
            ("domain/context-map", "context-map.yaml", MAP),
            ("domain/billing", "model.yaml", BILLING),
        ],
    );
    let manifest =
        kod_host::snapshot::stage(&w.config, &w.root.join("d1"), &docs, &approval("PR #9"))
            .unwrap();
    let staged: Value = serde_json::from_slice(&std::fs::read(&manifest).unwrap()).unwrap();
    let billing = staged["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["link"] == "domain/billing")
        .unwrap()
        .clone();
    let revision = billing["revision"].as_str().unwrap();
    assert!(revision.starts_with("domain-billing-"), "{revision}");
    assert_eq!(billing["path"], format!("{revision}.yaml"));
    records::activate_with(&w.config, &manifest, &|| Ok(vec![])).unwrap();
    let artifacts = kod_host::artifacts::Artifacts::new(
        w.config.paths.approval_manifest.clone(),
        &w.config.paths.policy_dir,
    )
    .unwrap();
    assert_eq!(
        artifacts.known_contexts().unwrap(),
        ["billing".to_string()].into()
    );
    // A ticket in billing pins its model and the map next to its linked documents.
    let issue = kod_tracker::Issue {
        key: "S-1".into(),
        title: String::new(),
        body: String::new(),
        acceptance_criteria: vec![],
        requirement_id: None,
        risk_class: None,
        reporter: "po".into(),
        approved_versions: vec!["design".into()],
        contexts: vec!["billing".into()],
        kind: kod_tracker::Kind::Code,
        links: vec![],
        state: kod_tracker::State::Ready,
    };
    let (pins, _) = artifacts.pins(&issue.required_links()).unwrap();
    assert_eq!(
        pins.keys().map(String::as_str).collect::<Vec<_>>(),
        ["design", "domain/billing", "domain/context-map"]
    );
}

#[test]
fn stage_refuses_domain_documents_that_are_not_one_valid_model() {
    let w = world();
    let refused = |files: &[(&str, &str, &str)], expect: &str, out: &str| {
        let docs = domain_docs(&w, files);
        let err = kod_host::snapshot::stage(&w.config, &w.root.join(out), &docs, &approval("PR"))
            .unwrap_err();
        assert!(format!("{err:#}").contains(expect), "{err:#}");
    };
    refused(
        &[("domain/billing", "m.yaml", BILLING)],
        "need the context map",
        "a",
    );
    refused(
        &[("domain/context-map", "c.yaml", MAP)],
        "context billing is in the context map but has no billing/model.yaml",
        "b",
    );
    refused(
        &[
            ("domain/context-map", "c.yaml", MAP),
            ("domain/billing", "m.yaml", BILLING),
            ("domain/ledger", "l.yaml", BILLING),
        ],
        "domain/ledger holds the model of context billing",
        "c",
    );
    refused(
        &[("domain/context-map", "c.yaml", "version: 1\ncontexts: []\n")],
        "lists no contexts",
        "d",
    );
    for bad in ["domain/Billing=x", "domain/=x", "domain/a/b=x", "other/x=x"] {
        assert!(bad.parse::<kod_host::snapshot::Doc>().is_err(), "{bad}");
    }
    assert!(
        "domain/context-map=x"
            .parse::<kod_host::snapshot::Doc>()
            .is_ok()
    );
}

const MAP2: &str = "version: 1\ncontexts:\n  - id: billing\n    subdomain: core\n    owner: kiennt23\n  - id: notify\n    subdomain: generic\n    owner: kiennt23\n";
const NOTIFY: &str = "version: 1\ncontext: notify\nsubdomain: generic\npaths: [\"crates/notify/**\"]\nterms:\n  - id: notify.alert\n    term: Alert\n    means: A message to a person.\n";

/// Stages `files` (with `breaking` as given), activates them, and returns the registry.
fn approve(
    w: &World,
    out: &str,
    files: &[(&str, &str, &str)],
    breaking: bool,
) -> kod_host::artifacts::Artifacts {
    let mut a = approval(out);
    a.breaking = breaking;
    let manifest =
        kod_host::snapshot::stage(&w.config, &w.root.join(out), &domain_docs(w, files), &a)
            .unwrap();
    records::activate_with(&w.config, &manifest, &|| Ok(vec![])).unwrap();
    kod_host::artifacts::Artifacts::new(
        w.config.paths.approval_manifest.clone(),
        &w.config.paths.policy_dir,
    )
    .unwrap()
}

fn domain_pins(a: &kod_host::artifacts::Artifacts, context: &str) -> Vec<String> {
    let links = [format!("domain/{context}"), "domain/context-map".into()];
    a.pins(&links).unwrap().0.into_values().collect()
}

fn current(pins: &[String], context: &str, a: &kod_host::artifacts::Artifacts) -> bool {
    kod_gates::check_pins(
        pins,
        &[format!("domain/{context}"), "domain/context-map".into()],
        &[context.into()],
        a,
    )
    .is_ok()
}

#[test]
fn a_compatible_model_version_stales_nothing_and_a_breaking_one_only_its_context() {
    let w = world();
    let a = approve(
        &w,
        "v1",
        &[
            ("domain/context-map", "map.yaml", MAP2),
            ("domain/billing", "billing.yaml", BILLING),
            ("domain/notify", "notify.yaml", NOTIFY),
        ],
        false,
    );
    let (billing_v1, notify_v1) = (domain_pins(&a, "billing"), domain_pins(&a, "notify"));

    // A new term is compatible: work pinned to the old billing model is still current.
    let added =
        format!("{BILLING}  - id: billing.refund\n    term: Refund\n    means: Money returned.\n");
    let a = approve(
        &w,
        "v2",
        &[("domain/billing", "billing.yaml", &added)],
        false,
    );
    assert!(current(&billing_v1, "billing", &a));
    assert!(current(&domain_pins(&a, "billing"), "billing", &a));
    // Pinning both the old and the new revision is not one input.
    let mut both = billing_v1.clone();
    both.extend(domain_pins(&a, "billing"));
    both.sort();
    both.dedup();
    assert!(!current(&both, "billing", &a));

    // A changed meaning breaks billing: every older billing pin is stale, notify is untouched.
    let changed = added.replace("A request for payment.", "A bill sent monthly.");
    let a = approve(
        &w,
        "v3",
        &[("domain/billing", "billing.yaml", &changed)],
        false,
    );
    assert!(!current(&billing_v1, "billing", &a));
    assert!(current(&notify_v1, "notify", &a));
    let billing_v3 = domain_pins(&a, "billing");
    assert!(current(&billing_v3, "billing", &a));

    // A new relationship is breaking for its two ends only, through the context map.
    let map = format!(
        "{MAP2}relationships:\n  - upstream: billing\n    downstream: notify\n    kind: customer-supplier\n"
    );
    let a = approve(&w, "v4", &[("domain/context-map", "map.yaml", &map)], false);
    assert!(!current(&billing_v3, "billing", &a));
    assert!(!current(&notify_v1, "notify", &a));

    // An owner change is compatible for everyone, and older map revisions stay acceptable for
    // contexts no change between them broke.
    let notify_v4 = domain_pins(&a, "notify");
    let a = approve(
        &w,
        "v5",
        &[(
            "domain/context-map",
            "map.yaml",
            &map.replacen(
                "owner: kiennt23\n  - id: notify",
                "owner: someone-else\n  - id: notify",
                1,
            ),
        )],
        false,
    );
    assert!(current(&notify_v4, "notify", &a));
    assert!(!current(&notify_v1, "notify", &a));
    // Work that names no context accepts no older domain revision.
    assert!(
        kod_gates::check_pins(
            &notify_v4,
            &["domain/notify".into(), "domain/context-map".into()],
            &[],
            &a
        )
        .is_err()
    );
}

#[test]
fn breaking_escalates_a_compatible_model_change() {
    let w = world();
    let files = [
        ("domain/context-map", "map.yaml", MAP2),
        ("domain/billing", "billing.yaml", BILLING),
        ("domain/notify", "notify.yaml", NOTIFY),
    ];
    let a = approve(&w, "v1", &files, false);
    let notify_v1 = domain_pins(&a, "notify");
    let added = format!(
        "{NOTIFY}  - id: notify.digest\n    term: Digest\n    means: Alerts in one message.\n"
    );
    let a = approve(&w, "v2", &[("domain/notify", "notify.yaml", &added)], true);
    assert!(!current(&notify_v1, "notify", &a));
    let staged: Value =
        serde_json::from_slice(&std::fs::read(w.root.join("v2/manifest.json")).unwrap()).unwrap();
    assert!(
        staged["artifacts"]
            .as_array()
            .unwrap()
            .iter()
            .all(|a| a.get("compatible_with").is_none())
    );
}

#[test]
fn a_compatible_record_on_a_plain_document_or_naming_its_own_revision_is_refused() {
    let w = world();
    let dir = w.root.join("bad");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700)).unwrap();
    put(&dir, "design-v4.txt", "v4 text");
    let artifacts = kod_host::artifacts::Artifacts::new(
        w.config.paths.approval_manifest.clone(),
        &w.config.paths.policy_dir,
    )
    .unwrap();
    for record in [json!({"design-v3": []}), json!({"design-v4": []})] {
        let mut e = entry("design", "design-v4", "v4 text");
        e["compatible_with"] = record;
        put(
            &dir,
            "manifest.json",
            &json!({"version": 1, "artifacts": [e]}).to_string(),
        );
        assert!(artifacts.validate(&dir.join("manifest.json")).is_err());
    }
}

#[test]
fn stage_refuses_breaking_a_published_event_even_with_breaking() {
    let w = world();
    let map = format!(
        "{MAP2}relationships:\n  - upstream: billing\n    downstream: notify\n    kind: customer-supplier\n"
    );
    let billing = format!(
        "{BILLING}aggregates:\n  - id: billing.invoice\n    root: Invoice\n    events: [InvoiceIssued]\nevents:\n  - id: billing.InvoiceIssued\n    crosses: [notify]\n"
    );
    approve(
        &w,
        "v1",
        &[
            ("domain/context-map", "map.yaml", &map),
            ("domain/billing", "billing.yaml", &billing),
            ("domain/notify", "notify.yaml", NOTIFY),
        ],
        false,
    );
    let dropped = billing.replace("    crosses: [notify]\n", "");
    for breaking in [false, true] {
        let mut a = approval("v2");
        a.breaking = breaking;
        let out = w.root.join(format!("v2-{breaking}"));
        let docs = domain_docs(&w, &[("domain/billing", "billing.yaml", &dropped)]);
        let err = kod_host::snapshot::stage(&w.config, &out, &docs, &a).unwrap_err();
        assert!(
            format!("{err:#}").contains("add a new event version"),
            "{err:#}"
        );
    }
}
