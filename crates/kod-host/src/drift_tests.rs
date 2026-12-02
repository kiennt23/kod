use super::*;
use kod_tracker::github::Noticed;
use std::sync::Mutex;

const REPO: &str = "acme/app";
const GUARD: u64 = 33;
const GATE_APP: u64 = 4242;

fn guard_ruleset() -> Value {
    let mut g = crate::init::guard_ruleset();
    g["id"] = json!(GUARD);
    g
}

/// The gates ruleset as GitHub returns it after `kod-gates ruleset` was installed: GitHub adds
/// defaults kod doesn't set.
fn gates_ruleset() -> Value {
    let mut r = kod_gates::ruleset(GATE_APP).unwrap();
    r["id"] = json!(7);
    r["enforcement"] = json!("active");
    for rule in r["rules"].as_array_mut().unwrap() {
        if rule["type"] == "required_status_checks" {
            rule["parameters"]["do_not_enforce_on_create"] = json!(false);
        }
    }
    r
}

fn observed(rulesets: Vec<Value>) -> Observed {
    Observed {
        rulesets,
        repository: json!({"id": 11, "allow_auto_merge": false}),
    }
}

fn expected(enforce: Option<&[String]>) -> Expected<'_> {
    Expected {
        repo: REPO,
        guard: GUARD,
        enforce,
    }
}

fn drop_check(r: &mut Value, name: &str) {
    for rule in r["rules"].as_array_mut().unwrap() {
        if let Some(checks) = rule["parameters"]["required_status_checks"].as_array_mut() {
            checks.retain(|c| c["context"] != name);
        }
    }
}

fn required(body: &Value) -> Vec<(String, u64)> {
    body["rules"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["type"] == "required_status_checks")
        .unwrap()["parameters"]["required_status_checks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|c| {
            (
                c["context"].as_str().unwrap().to_string(),
                c["integration_id"].as_u64().unwrap(),
            )
        })
        .collect()
}

#[test]
fn current_settings_have_no_drift() {
    let o = observed(vec![guard_ruleset(), gates_ruleset()]);
    assert_eq!(detect(&expected(Some(&[])), &o), vec![]);
    // Without the gates ruleset there is nothing to compare it with, and auto-merge is fine.
    let mut o = observed(vec![guard_ruleset()]);
    o.repository["allow_auto_merge"] = json!(true);
    assert_eq!(detect(&expected(None), &o), vec![]);
}

#[test]
fn a_gates_ruleset_from_before_domain_contract_is_drift_with_a_put_that_adds_it() {
    let mut old = gates_ruleset();
    drop_check(&mut old, "domain-contract");
    // A rule someone added by hand is kept.
    old["rules"]
        .as_array_mut()
        .unwrap()
        .push(json!({"type": "required_signatures"}));
    let found = detect(&expected(Some(&[])), &observed(vec![guard_ruleset(), old]));
    assert_eq!(found.len(), 1, "{found:?}");
    let f = &found[0];
    assert_eq!(f.subject, "the kod-gates ruleset (id 7)");
    assert_eq!(
        f.problems,
        vec![
            "the required check `domain-contract` is missing, so a pull request can merge without it"
        ]
    );
    let Fix::Api { method, path, body } = &f.fix else {
        panic!("{:?}", f.fix)
    };
    assert_eq!(
        (*method, path.as_str()),
        ("PUT", "repos/acme/app/rulesets/7")
    );
    assert_eq!(
        required(body),
        kod_gates::CHECKS
            .iter()
            .map(|c| (c.to_string(), GATE_APP))
            .collect::<Vec<_>>()
    );
    assert_eq!(
        body["enforcement"], "active",
        "activation stays a person's call"
    );
    assert!(
        body["rules"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["type"] == "required_signatures")
    );
    // Applying the fix leaves nothing drifted.
    let mut fixed = body.clone();
    fixed["id"] = json!(7);
    assert_eq!(
        detect(
            &expected(Some(&[])),
            &observed(vec![guard_ruleset(), fixed])
        ),
        vec![]
    );
}

#[test]
fn enforced_advisory_checks_must_be_required_and_stale_checks_are_reported() {
    let mut r = gates_ruleset();
    for rule in r["rules"].as_array_mut().unwrap() {
        if let Some(checks) = rule["parameters"]["required_status_checks"].as_array_mut() {
            checks.push(json!({"context": "retired-check", "integration_id": GATE_APP}));
            checks.push(json!({"context": "context-scope", "integration_id": GATE_APP}));
        }
    }
    let enforce = vec!["domain-terms".to_string()];
    let found = detect(
        &expected(Some(&enforce)),
        &observed(vec![guard_ruleset(), r.clone()]),
    );
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].problems.len(), 2, "{:?}", found[0].problems);
    assert!(found[0].problems[0].contains("enforces `domain-terms`"));
    assert!(found[0].problems[1].contains("`retired-check`, which kod no longer reports"));
    let Fix::Api { body, .. } = &found[0].fix else {
        panic!()
    };
    let names: Vec<String> = required(body).into_iter().map(|(c, _)| c).collect();
    assert!(names.contains(&"domain-terms".into()));
    assert!(
        names.contains(&"context-scope".into()),
        "a required advisory check stays"
    );
    assert!(!names.contains(&"retired-check".into()));
    // An unreadable gates configuration requires no advisory check but still drops stale ones.
    let found = detect(&expected(None), &observed(vec![guard_ruleset(), r]));
    assert_eq!(found[0].problems.len(), 1);
}

#[test]
fn changed_rule_parameters_and_bypasses_are_drift() {
    let mut r = gates_ruleset();
    for rule in r["rules"].as_array_mut().unwrap() {
        if rule["type"] == "pull_request" {
            rule["parameters"]["require_code_owner_review"] = json!(false);
        }
    }
    r["rules"]
        .as_array_mut()
        .unwrap()
        .retain(|rule| rule["type"] != "merge_queue");
    r["bypass_actors"] =
        json!([{"actor_id": 1, "actor_type": "RepositoryRole", "bypass_mode": "always"}]);
    let found = detect(&expected(Some(&[])), &observed(vec![guard_ruleset(), r]));
    assert_eq!(
        found[0].problems,
        vec![
            "its pull_request rule has require_code_owner_review = false, kod needs true",
            "it lost its merge_queue rule",
            "it lets someone bypass the gates",
        ]
    );
    let Fix::Api { body, .. } = &found[0].fix else {
        panic!()
    };
    assert_eq!(body["bypass_actors"], json!([]));
}

#[test]
fn checks_not_bound_to_one_app_need_a_person() {
    let mut r = gates_ruleset();
    for rule in r["rules"].as_array_mut().unwrap() {
        if let Some(checks) = rule["parameters"]["required_status_checks"].as_array_mut() {
            checks[0]["integration_id"] = json!(1);
        }
    }
    let found = detect(&expected(None), &observed(vec![guard_ruleset(), r]));
    assert!(matches!(&found[0].fix, Fix::Manual(t) if t.contains("kod-gates ruleset --app-id")));
}

#[test]
fn two_gates_rulesets_need_a_person() {
    let mut second = gates_ruleset();
    second["id"] = json!(8);
    let found = detect(
        &expected(None),
        &observed(vec![guard_ruleset(), gates_ruleset(), second]),
    );
    assert_eq!(found.len(), 1);
    assert!(matches!(found[0].fix, Fix::Manual(_)));
}

#[test]
fn auto_merge_is_drift_once_the_gates_are_installed() {
    let mut o = observed(vec![guard_ruleset(), gates_ruleset()]);
    o.repository["allow_auto_merge"] = json!(true);
    let found = detect(&expected(None), &o);
    assert_eq!(
        found[0].fix,
        Fix::Api {
            method: "PATCH",
            path: "repos/acme/app".into(),
            body: json!({"allow_auto_merge": false})
        }
    );
}

#[test]
fn a_loosened_guard_is_put_back_keeping_team_bypasses_and_other_rules() {
    let mut g = guard_ruleset();
    g["name"] = json!("my guard");
    g["enforcement"] = json!("evaluate");
    g["bypass_actors"] = json!([
        {"actor_id": 9, "actor_type": "Team", "bypass_mode": "always"},
        {"actor_id": 5, "actor_type": "Integration", "bypass_mode": "always"}
    ]);
    g["rules"] = json!([{"type": "creation"}, {"type": "non_fast_forward"}]);
    let found = detect(&expected(None), &observed(vec![g]));
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].subject, "the guard ruleset (id 33)");
    assert_eq!(found[0].problems.len(), 4, "{:?}", found[0].problems);
    let Fix::Api { method, path, body } = &found[0].fix else {
        panic!()
    };
    assert_eq!(
        (*method, path.as_str()),
        ("PUT", "repos/acme/app/rulesets/33")
    );
    assert_eq!(body["name"], "my guard");
    assert_eq!(body["enforcement"], "active");
    assert_eq!(
        body["bypass_actors"],
        json!([{"actor_id": 9, "actor_type": "Team", "bypass_mode": "always"}])
    );
    assert_eq!(
        body["rules"],
        json!([{"type": "non_fast_forward"}, {"type": "creation"}, {"type": "update"}, {"type": "deletion"}])
    );
    let mut fixed = body.clone();
    fixed["id"] = json!(GUARD);
    assert_eq!(detect(&expected(None), &observed(vec![fixed])), vec![]);
}

#[test]
fn a_deleted_guard_needs_repo_add() {
    let found = detect(&expected(None), &observed(vec![]));
    assert!(matches!(&found[0].fix, Fix::Manual(t) if t.contains("kod-host repo add")));
}

#[test]
fn the_notice_names_the_one_step_fix_and_each_command() {
    assert_eq!(notice(REPO, &[]), None);
    let mut old = gates_ruleset();
    drop_check(&mut old, "domain-contract");
    let found = detect(&expected(None), &observed(vec![guard_ruleset(), old]));
    let body = notice(REPO, &found).unwrap();
    assert!(body.contains("kod-host drift --config <host config> --fix"));
    assert!(body.contains("### The kod-gates ruleset (id 7)"));
    assert!(body.contains("- The required check `domain-contract` is missing"));
    assert!(body.contains("gh api -X PUT repos/acme/app/rulesets/7 --input - <<'EOF'"));
}

#[derive(Default)]
struct FakeNotices(Mutex<Vec<Option<String>>>);
impl Notices for FakeNotices {
    fn notice(&self, body: Option<&str>) -> Result<Noticed> {
        let mut seen = self.0.lock().unwrap();
        let changed = seen.last().map(Option::as_deref) != Some(body);
        seen.push(body.map(String::from));
        Ok(match (changed, body) {
            (false, _) => Noticed::Unchanged,
            (true, Some(_)) => Noticed::Opened("acme/app#5".into()),
            (true, None) if seen.len() == 1 => Noticed::Unchanged,
            (true, None) => Noticed::Closed("acme/app#5".into()),
        })
    }
}

#[test]
fn a_pass_keeps_the_notice_in_step_and_audits_only_changes() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("audit.db");
    let notices = FakeNotices::default();
    let mut old = gates_ruleset();
    drop_check(&mut old, "domain-contract");
    let drifted = observed(vec![guard_ruleset(), old]);
    let current = observed(vec![guard_ruleset(), gates_ruleset()]);
    let pass =
        |o: &Observed| step(REPO, &db, &|| Ok(detect(&expected(None), o)), &notices).unwrap();
    assert_eq!(pass(&current), None);
    assert_eq!(pass(&drifted).as_deref(), Some("opened acme/app#5"));
    assert_eq!(pass(&drifted), None);
    assert_eq!(pass(&current).as_deref(), Some("closed acme/app#5"));
    let audited: Vec<String> = rusqlite::Connection::open(&db)
        .unwrap()
        .prepare("SELECT payload FROM audit WHERE payload LIKE '%config_drift%' ORDER BY seq")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    assert_eq!(audited.len(), 2);
    assert!(audited[0].contains("\"opened\"") && audited[0].contains("kod-gates ruleset (id 7)"));
    assert!(audited[1].contains("\"closed\""));
    // A failed read changes nothing.
    assert!(step(REPO, &db, &|| anyhow::bail!("offline"), &notices).is_err());
}
