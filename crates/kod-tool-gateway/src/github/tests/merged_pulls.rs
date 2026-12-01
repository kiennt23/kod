use super::*;
use serde_json::json;
fn merged(n: u64, branch: &str, user: u64, merged: bool) -> serde_json::Value {
    json!({"number":n,"html_url":format!("https://github.com/acme/app/pull/{n}"),"state":"closed",
        "user":{"id":user},"head":{"repo":{"id":1},"ref":branch,"sha":"e".repeat(40)},"base":{"repo":{"id":1},"ref":"main"},
        "merged_at":if merged {json!("2026-12-01T10:00:00Z")} else {json!(null)},
        "merge_commit_sha":if merged {json!("d".repeat(40))} else {json!(null)}})
}
#[test]
fn merged_pulls_lists_our_merged_runs_with_approvers_and_files() {
    let f = fixture::Fixture::start();
    let a = f.adapter();
    {
        let mut r = f.remote.lock().unwrap();
        r.closed = vec![
            merged(5, "agent/acme/app#7-run-1", 4, true),
            merged(6, "agent/acme/app#8-run-1", 4, false),
            merged(7, "feature/human", 8, true),
            merged(8, "agent/acme/app#9-run-1", 9, true),
        ];
        r.reviews.insert(
            5,
            json!([
                {"user":{"login":"Owner","type":"User"},"state":"APPROVED"},
                {"user":{"login":"backup","type":"User"},"state":"APPROVED"},
                {"user":{"login":"backup","type":"User"},"state":"CHANGES_REQUESTED"},
                {"user":{"login":"kod[bot]","type":"Bot"},"state":"APPROVED"},
                {"user":{"login":"other","type":"User"},"state":"COMMENTED"}
            ]),
        );
        r.files.insert(
            5,
            json!([{"filename":"docs/brief.md"},{"filename":"docs/domain/context-map.yaml"}]),
        );
    }
    let pulls = a.merged_pulls().unwrap();
    assert_eq!(pulls.len(), 1);
    let p = &pulls[0];
    assert_eq!(
        (p.number, p.branch.as_str(), p.merge_sha.as_str()),
        (5, "agent/acme/app#7-run-1", "d".repeat(40).as_str())
    );
    assert_eq!(p.approvers, vec!["Owner".to_string()]);
    assert_eq!(
        p.paths,
        vec!["docs/brief.md", "docs/domain/context-map.yaml"]
    );
    assert_eq!(f.live(), 0, "the read token is revoked");
}
#[test]
fn read_file_returns_bytes_at_a_commit_or_none() {
    let f = fixture::Fixture::start();
    let a = f.adapter();
    let sha = "d".repeat(40);
    f.remote
        .lock()
        .unwrap()
        .contents
        .insert(format!("{sha}:docs/brief.md"), "# Brief\n".into());
    assert_eq!(
        a.read_file(&sha, "docs/brief.md").unwrap(),
        Some(b"# Brief\n".to_vec())
    );
    assert_eq!(a.read_file(&sha, "docs/design.md").unwrap(), None);
    assert!(a.read_file(&sha, "docs/../x").is_err());
    assert!(a.read_file("main", "docs/brief.md").is_err());
    assert_eq!(f.live(), 0);
}
