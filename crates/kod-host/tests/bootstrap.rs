mod common;
use anyhow::Result;
use kod_host::bootstrap::{self, G1, G3, Product, State};
use kod_host::records::Open;
use kod_tool_gateway::github::MergedPull;
use kod_tracker::Tracker;
use kod_tracker::fake::{FakeIssue, FakeTracker};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::cell::Cell;
use std::collections::BTreeMap;
use std::os::unix::fs::PermissionsExt;
use std::path::Path;

const MAP: &str =
    "version: 1\ncontexts:\n  - id: billing\n    subdomain: core\n    owner: kiennt23\n";
const BILLING: &str = "version: 1\ncontext: billing\nsubdomain: core\npaths: [\"crates/billing/**\"]\nterms:\n  - id: billing.invoice\n    term: Invoice\n    means: A request for payment.\n";
const SHA: &str = "dddddddddddddddddddddddddddddddddddddddd";

struct World {
    _dir: tempfile::TempDir,
    config: kod_host::config::FsConfig,
}

fn private(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700)).unwrap();
}

/// A host whose only approved document is the scope note.
fn world() -> World {
    let dir = tempfile::tempdir_in(std::fs::canonicalize(std::env::temp_dir()).unwrap()).unwrap();
    let root = dir.path().to_path_buf();
    private(&root);
    let mut config = (*common::config(&root, &root.join("dispatcher.db"))).clone();
    config.paths.policy_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../policy")
        .canonicalize()
        .unwrap();
    config.paths.approval_manifest = root.join("active/manifest.json");
    config.paths.credential_dir = root.join("credentials");
    private(&config.paths.credential_dir);
    private(&root.join("active"));
    let text = "# scope\n";
    let put = |name: &str, bytes: &str| {
        let p = root.join("active").join(name);
        std::fs::write(&p, bytes).unwrap();
        std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o600)).unwrap();
    };
    put("scope-1.md", text);
    put(
        "manifest.json",
        &json!({"version": 1, "artifacts": [{"link": "scope", "revision": "scope-1",
            "sha256": format!("{:x}", Sha256::digest(text)), "class": "placeholder", "path": "scope-1.md",
            "approved_by": "kiennt23", "approved_at": "2026-11-01T00:00:00Z", "approval_ref": "init"}]})
        .to_string(),
    );
    World { _dir: dir, config }
}

fn tracker() -> FakeTracker {
    let (t, _) = kod_tracker::fake::sandbox();
    t
}

fn ticket(t: &FakeTracker, key: &str, labels: &[&str]) {
    t.add_issue(
        key,
        FakeIssue {
            title: "Bootstrap".into(),
            acceptance_criteria: vec!["x".into()],
            reporter: "kod[bot]".into(),
            workflow_state: "Backlog".into(),
            labels: labels.iter().map(|l| l.to_string()).collect(),
            ..Default::default()
        },
    );
}

#[derive(Default)]
struct FakeProduct {
    pulls: Vec<MergedPull>,
    files: BTreeMap<String, String>,
    fail_reads: Cell<bool>,
    reads: Cell<usize>,
}
impl Product for FakeProduct {
    fn merged_pulls(&self) -> Result<Vec<MergedPull>> {
        Ok(self.pulls.clone())
    }
    fn read_file(&self, sha: &str, path: &str) -> Result<Option<Vec<u8>>> {
        self.reads.set(self.reads.get() + 1);
        anyhow::ensure!(!self.fail_reads.get(), "GitHub is down");
        Ok(self
            .files
            .get(&format!("{sha}:{path}"))
            .map(|t| t.as_bytes().to_vec()))
    }
    fn open_heads(&self) -> Result<Vec<Open>> {
        Ok(vec![])
    }
}

fn pull(number: u64, story: &str, approvers: &[&str], paths: &[&str]) -> MergedPull {
    MergedPull {
        number,
        url: format!("https://github.com/acme/app/pull/{number}"),
        branch: format!("agent/{story}-run-1"),
        merge_sha: SHA.into(),
        merged_at: "2099-01-01T00:00:00Z".into(),
        approvers: approvers.iter().map(|a| a.to_string()).collect(),
        paths: paths.iter().map(|p| p.to_string()).collect(),
    }
}

fn product(pulls: Vec<MergedPull>) -> FakeProduct {
    let mut files = BTreeMap::new();
    for (path, text) in [
        ("docs/brief.md", "# Brief\n"),
        ("docs/domain/context-map.yaml", MAP),
        ("docs/domain/billing/model.yaml", BILLING),
    ] {
        files.insert(format!("{SHA}:{path}"), text.to_string());
    }
    FakeProduct {
        pulls,
        files,
        ..Default::default()
    }
}

fn active(w: &World) -> Value {
    serde_json::from_slice(&std::fs::read(&w.config.paths.approval_manifest).unwrap()).unwrap()
}
fn links(w: &World) -> Vec<String> {
    active(w)["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["link"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn the_host_files_both_bootstrap_tickets_once_init_asks_and_never_twice() {
    let w = world();
    let t = tracker();
    let p = product(vec![]);
    assert!(bootstrap::step(&w.config, &t, &p).unwrap().is_empty());
    assert!(
        t.issue("FILED-1").is_none(),
        "nothing filed before init asks"
    );
    bootstrap::request_tickets(&w.config).unwrap();
    let notes = bootstrap::step(&w.config, &t, &p).unwrap();
    assert_eq!(notes.len(), 2, "{notes:?}");
    let g1 = t.issue("FILED-1").unwrap();
    let g3 = t.issue("FILED-2").unwrap();
    assert_eq!(g1.labels, vec!["kod:bootstrap"]);
    assert_eq!(g1.approved_versions, vec!["scope"]);
    assert_eq!(
        g3.approved_versions,
        vec!["scope", "brief", "domain/context-map"]
    );
    let issue = t.get_issue("FILED-2").unwrap();
    assert_eq!(issue.requirement_id.as_deref(), Some(G3));
    assert_eq!(issue.kind, kod_tracker::Kind::Bootstrap);
    assert!(bootstrap::step(&w.config, &t, &p).unwrap().is_empty());
    assert!(t.issue("FILED-3").is_none(), "filed once");
}

#[test]
fn a_filing_of_unknown_outcome_is_never_repeated() {
    let w = world();
    let t = tracker();
    let path = bootstrap::state_path(&w.config);
    let state = State {
        since: "2026-12-01T00:00:00Z".into(),
        file_tickets: true,
        filed: [(G1.to_string(), String::new())].into(),
        ..Default::default()
    };
    std::fs::write(&path, serde_json::to_vec(&state).unwrap()).unwrap();
    let notes = bootstrap::step(&w.config, &t, &product(vec![])).unwrap();
    assert!(notes[0].contains("may have created a ticket"), "{notes:?}");
    let filed = t.issue("FILED-1").unwrap();
    assert_eq!(filed.fields["req"], G3, "only the design ticket is filed");
    assert!(t.issue("FILED-2").is_none());
}

#[test]
fn a_merged_bootstrap_pr_the_owner_approved_is_approved_by_the_host() {
    let w = world();
    let t = tracker();
    ticket(&t, "S-1", &["kod:bootstrap"]);
    let p = product(vec![pull(
        7,
        "S-1",
        &["KienNT23"],
        &[
            "docs/brief.md",
            "docs/domain/context-map.yaml",
            "docs/domain/billing/model.yaml",
            "docs/domain/storming/notes.md",
        ],
    )]);
    let notes = bootstrap::step(&w.config, &t, &p).unwrap();
    assert_eq!(notes.len(), 1, "{notes:?}");
    let mut got = links(&w);
    got.sort();
    assert_eq!(
        got,
        vec!["brief", "domain/billing", "domain/context-map", "scope"]
    );
    let brief = active(&w)["artifacts"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["link"] == "brief")
        .unwrap()
        .clone();
    assert_eq!(brief["approved_by"], "kiennt23");
    assert_eq!(brief["approval_ref"], "https://github.com/acme/app/pull/7");
    assert_eq!(brief["approved_at"], "2099-01-01T00:00:00Z");
    assert!(t.comments("S-1")[0].starts_with("kod approved brief"));
    // Handled once: a second pass reads nothing.
    let reads = p.reads.get();
    assert!(bootstrap::step(&w.config, &t, &p).unwrap().is_empty());
    assert_eq!(p.reads.get(), reads);
}

#[test]
fn without_an_owner_review_the_host_comments_and_approves_nothing() {
    let w = world();
    let t = tracker();
    ticket(&t, "S-1", &["kod:domain"]);
    let before = links(&w);
    let p = product(vec![pull(
        8,
        "S-1",
        &["someone"],
        &["docs/domain/context-map.yaml"],
    )]);
    bootstrap::step(&w.config, &t, &p).unwrap();
    assert_eq!(links(&w), before);
    assert!(
        t.comments("S-1")[0].contains("without an approving review from the policy owner"),
        "{:?}",
        t.comments("S-1")
    );
}

#[test]
fn a_domain_ticket_adopts_only_the_domain_model() {
    let w = world();
    let t = tracker();
    ticket(&t, "S-1", &["kod:domain"]);
    let p = product(vec![pull(
        9,
        "S-1",
        &["kiennt23"],
        &["docs/brief.md", "docs/domain/billing/model.yaml"],
    )]);
    bootstrap::step(&w.config, &t, &p).unwrap();
    assert!(!links(&w).contains(&"brief".to_string()));
    assert!(links(&w).contains(&"domain/billing".to_string()));
}

#[test]
fn code_tickets_and_merges_before_the_host_looked_are_left_alone() {
    let w = world();
    let t = tracker();
    ticket(&t, "S-1", &[]);
    ticket(&t, "S-2", &["kod:bootstrap"]);
    let mut old = pull(11, "S-2", &["kiennt23"], &["docs/brief.md"]);
    old.merged_at = "2020-01-01T00:00:00Z".into();
    let p = product(vec![
        pull(10, "S-1", &["kiennt23"], &["docs/brief.md"]),
        old,
    ]);
    assert!(bootstrap::step(&w.config, &t, &p).unwrap().is_empty());
    assert_eq!(links(&w), vec!["scope"]);
    assert!(t.comments("S-1").is_empty() && t.comments("S-2").is_empty());
}

#[test]
fn a_failed_read_is_retried_on_the_next_pass() {
    let w = world();
    let t = tracker();
    ticket(&t, "S-1", &["kod:bootstrap"]);
    let p = product(vec![pull(12, "S-1", &["kiennt23"], &["docs/brief.md"])]);
    p.fail_reads.set(true);
    assert!(bootstrap::step(&w.config, &t, &p).is_err());
    assert_eq!(links(&w), vec!["scope"]);
    p.fail_reads.set(false);
    bootstrap::step(&w.config, &t, &p).unwrap();
    assert!(links(&w).contains(&"brief".to_string()));
}

#[test]
fn a_refused_domain_change_is_commented_not_retried() {
    let w = world();
    let t = tracker();
    ticket(&t, "S-1", &["kod:bootstrap"]);
    let mut p = product(vec![pull(
        13,
        "S-1",
        &["kiennt23"],
        &["docs/domain/context-map.yaml"],
    )]);
    p.files.insert(
        format!("{SHA}:docs/domain/context-map.yaml"),
        "version: 1\ncontexts: nope\n".into(),
    );
    bootstrap::step(&w.config, &t, &p).unwrap();
    assert!(t.comments("S-1")[0].contains("did not approve"));
    let reads = p.reads.get();
    bootstrap::step(&w.config, &t, &p).unwrap();
    assert_eq!(p.reads.get(), reads, "handled");
}
