use kod_tracker::{Issue, Kind, State};

fn issue(kind: Kind, contexts: &[&str]) -> Issue {
    Issue {
        key: "S-1".into(),
        title: "t".into(),
        body: "b".into(),
        acceptance_criteria: vec![],
        requirement_id: None,
        risk_class: None,
        reporter: "po".into(),
        approved_versions: vec!["scope".into()],
        contexts: contexts.iter().map(|c| c.to_string()).collect(),
        kind,
        links: vec![],
        state: State::Ready,
    }
}

#[test]
fn each_ticket_kind_gets_its_brief() {
    use kod_host::production::brief;
    assert_eq!(brief(&issue(Kind::Code, &[])), "");
    let code = brief(&issue(Kind::Code, &["billing", "notify"]));
    assert!(code.contains("`billing`, `notify`") && code.contains("rework request"));
    let domain = brief(&issue(Kind::Domain, &["billing"]));
    assert!(domain.contains("only files under `docs/domain/`"));
    assert!(domain.contains("Event storming") && domain.contains("replaced_by"));
    assert!(brief(&issue(Kind::Bootstrap, &[])).contains("only files under `docs/`"));
}

#[test]
fn a_kind_label_changes_the_ticket_revision_and_its_absence_does_not() {
    let code = issue(Kind::Code, &[]);
    let same = kod_dispatcher::revision(&code);
    assert_eq!(same, kod_dispatcher::revision(&issue(Kind::Code, &[])));
    assert_ne!(same, kod_dispatcher::revision(&issue(Kind::Domain, &[])));
    assert_ne!(
        kod_dispatcher::revision(&issue(Kind::Domain, &[])),
        kod_dispatcher::revision(&issue(Kind::Bootstrap, &[]))
    );
}
