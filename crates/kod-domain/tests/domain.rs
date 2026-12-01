use kod_domain::diff::{Action, Entry, Report, compare};
use kod_domain::{
    Domain, Event, Invariant, Model, RelationshipKind, Subdomain, Term, parse_map, parse_model,
};
use std::collections::BTreeSet;
use std::path::Path;

const MAP: &str = r#"
version: 1
contexts:
  - id: billing
    subdomain: core
    owner: alice
  - id: notifications
    subdomain: generic
    owner: bob
  - id: reporting
    subdomain: supporting
    owner: carol
relationships:
  - upstream: billing
    downstream: notifications
    kind: customer-supplier
shared_paths: [Cargo.lock, "docs/**"]
"#;

const BILLING: &str = r#"
version: 1
context: billing
subdomain: core
paths: ["crates/billing/**"]
terms:
  - id: billing.invoice
    term: Invoice
    means: A request for payment for one billing period, issued once and never edited.
    example: "Invoice INV-2026-0042 for October"
    avoid: [bill, statement]
    requirements: [REQ-142]
aggregates:
  - id: billing.invoice
    root: Invoice
    repository: Invoices
    entities: [InvoiceLine]
    value_objects: [Money, BillingPeriod]
    invariants:
      - id: billing.invoice.total-matches-lines
        rule: The total equals the sum of its lines, in the invoice currency.
    commands: [IssueInvoice, VoidInvoice]
    events: [InvoiceIssued, InvoiceVoided]
events:
  - id: billing.InvoiceIssued
    crosses: [notifications]
services:
  - id: billing.pricing
    name: PricingService
    does: Prices one billing period with the customer's plan.
    uses: [billing.invoice]
"#;

const NOTIFICATIONS: &str = r#"
version: 1
context: notifications
subdomain: generic
paths: ["crates/notify/**"]
terms:
  - id: notifications.notice
    term: Notice
    means: A message sent to a customer.
"#;

const REPORTING: &str = r#"
version: 1
context: reporting
subdomain: supporting
paths: ["crates/reports/**"]
"#;

fn write(dir: &Path, files: &[(&str, &str)]) {
    for (path, text) in files {
        let path = dir.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
}

fn base_files() -> Vec<(&'static str, &'static str)> {
    vec![
        ("context-map.yaml", MAP),
        ("billing/model.yaml", BILLING),
        ("notifications/model.yaml", NOTIFICATIONS),
        ("reporting/model.yaml", REPORTING),
    ]
}

fn base() -> Domain {
    Domain::new(
        parse_map("map", MAP).unwrap(),
        [BILLING, NOTIFICATIONS, REPORTING].map(|m| parse_model("model", m).unwrap()),
    )
    .unwrap()
}

/// Applies `edit` to a copy of the base and validates the result.
fn edited(edit: impl FnOnce(&mut Domain)) -> Domain {
    let mut d = base();
    edit(&mut d);
    Domain::new(d.map, d.models.into_values()).unwrap()
}

fn billing(d: &mut Domain) -> &mut Model {
    d.models.get_mut("billing").unwrap()
}

fn set(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|s| s.to_string()).collect()
}

fn only(report: &Report) -> &kod_domain::diff::Change {
    assert_eq!(report.changes.len(), 1, "{:#?}", report.changes);
    &report.changes[0]
}

fn load_err(files: &[(&str, &str)]) -> String {
    let dir = tempfile::tempdir().unwrap();
    write(dir.path(), files);
    format!("{:#}", kod_domain::load(dir.path()).unwrap_err())
}

fn with(replace: (&str, &str, &str)) -> Vec<(String, String)> {
    base_files()
        .into_iter()
        .map(|(p, t)| {
            let t = if p == replace.0 {
                assert!(t.contains(replace.1), "{p} lacks {:?}", replace.1);
                t.replacen(replace.1, replace.2, 1)
            } else {
                t.to_string()
            };
            (p.to_string(), t)
        })
        .collect()
}

fn refused(replace: (&str, &str, &str), expect: &str) {
    let files = with(replace);
    let files: Vec<_> = files
        .iter()
        .map(|(p, t)| (p.as_str(), t.as_str()))
        .collect();
    let err = load_err(&files);
    assert!(err.contains(expect), "expected {expect:?} in: {err}");
}

#[test]
fn loads_a_valid_directory_with_working_material() {
    let dir = tempfile::tempdir().unwrap();
    let mut files = base_files();
    files.push(("storming/STORY-1.md", "# Timeline\n"));
    write(dir.path(), &files);
    let domain = kod_domain::load(dir.path()).unwrap();
    assert_eq!(domain, base());
    assert!(domain.related("notifications", "billing"));
    assert!(!domain.related("billing", "reporting"));
}

#[test]
fn refuses_unknown_fields_duplicate_keys_and_other_versions() {
    refused(
        (
            "billing/model.yaml",
            "context: billing",
            "context: billing\nowner: x",
        ),
        "owner",
    );
    refused(
        (
            "billing/model.yaml",
            "context: billing",
            "context: billing\ncontext: billing",
        ),
        "uplicate",
    );
    refused(
        ("context-map.yaml", "version: 1", "version: 2"),
        "unsupported context map version",
    );
    refused(
        ("reporting/model.yaml", "version: 1", "version: 2"),
        "unsupported model version",
    );
    refused(
        (
            "context-map.yaml",
            "kind: customer-supplier",
            "kind: partners",
        ),
        "partners",
    );
}

#[test]
fn refuses_ids_outside_their_context() {
    refused(
        (
            "billing/model.yaml",
            "id: billing.invoice\n    term",
            "id: invoice\n    term",
        ),
        "must start with billing.",
    );
    refused(
        (
            "billing/model.yaml",
            "id: billing.invoice.total",
            "id: notifications.total",
        ),
        "must start with billing.",
    );
    refused(
        (
            "billing/model.yaml",
            "id: billing.InvoiceIssued",
            "id: billing.",
        ),
        "must be billing. followed by",
    );
}

#[test]
fn model_and_map_must_agree() {
    let mut files = base_files();
    files.retain(|(p, _)| *p != "reporting/model.yaml");
    assert!(
        load_err(&files)
            .contains("context reporting is in the context map but has no reporting/model.yaml")
    );

    let mut files = base_files();
    files.push((
        "audit/model.yaml",
        "version: 1\ncontext: audit\nsubdomain: generic\npaths: [x/**]\n",
    ));
    assert!(load_err(&files).contains("context audit has a model but is not in the context map"));

    let mut files = base_files();
    files.push(("audit/model.yaml", REPORTING));
    assert!(load_err(&files).contains("context \"reporting\" is in directory \"audit\""));

    refused(
        (
            "reporting/model.yaml",
            "subdomain: supporting",
            "subdomain: core",
        ),
        "differs from the context map",
    );

    let mut files = base_files();
    files.push(("README.md", "notes"));
    assert!(load_err(&files).contains("unexpected file README.md"));
}

#[test]
fn events_must_be_emitted_and_cross_only_along_relationships() {
    refused(
        (
            "billing/model.yaml",
            "id: billing.InvoiceIssued",
            "id: billing.InvoicePaid",
        ),
        "is not emitted by any aggregate",
    );
    refused(
        (
            "billing/model.yaml",
            "crosses: [notifications]",
            "crosses: [reporting]",
        ),
        "no relationship between billing and reporting",
    );
    refused(
        (
            "billing/model.yaml",
            "crosses: [notifications]",
            "crosses: [ledger]",
        ),
        "unknown context ledger",
    );
    refused(
        (
            "billing/model.yaml",
            "crosses: [notifications]",
            "crosses: [billing]",
        ),
        "crosses into its own context",
    );
}

#[test]
fn relationships_must_join_two_known_contexts_once() {
    refused(
        (
            "context-map.yaml",
            "downstream: notifications",
            "downstream: billing",
        ),
        "can't relate to itself",
    );
    refused(
        (
            "context-map.yaml",
            "downstream: notifications",
            "downstream: ledger",
        ),
        "unknown context ledger",
    );
    refused(
        (
            "context-map.yaml",
            "shared_paths",
            "  - upstream: notifications\n    downstream: billing\n    kind: conformist\nshared_paths",
        ),
        "have two relationships",
    );
}

#[test]
fn paths_are_relative_and_owned_once() {
    refused(
        (
            "reporting/model.yaml",
            "crates/reports/**",
            "crates/billing/**",
        ),
        "listed by both billing and reporting",
    );
    refused(
        ("reporting/model.yaml", "crates/reports/**", "Cargo.lock"),
        "listed by both shared_paths and reporting",
    );
    refused(
        ("reporting/model.yaml", "crates/reports/**", "../x/**"),
        "repo-relative",
    );
    refused(
        ("reporting/model.yaml", "crates/reports/**", "/etc/**"),
        "repo-relative",
    );
    refused(
        (
            "reporting/model.yaml",
            "paths: [\"crates/reports/**\"]",
            "paths: []",
        ),
        "owns no paths",
    );
}

#[test]
fn avoid_words_are_not_other_terms() {
    refused(
        (
            "billing/model.yaml",
            "avoid: [bill, statement]",
            "avoid: [bill, statement]\n  - id: billing.statement\n    term: Statement\n    means: A monthly summary.",
        ),
        "says to avoid \"statement\", which is the name of term billing.statement",
    );
}

#[test]
fn identical_or_reordered_versions_have_no_changes() {
    assert_eq!(compare(&base(), &base()).changes, vec![]);
    let reordered = edited(|d| {
        d.map.contexts.reverse();
        d.map.shared_paths.reverse();
        let b = billing(d);
        b.aggregates[0].commands.reverse();
        b.terms[0].avoid.reverse();
    });
    let report = compare(&base(), &reordered);
    assert!(report.compatible);
    assert_eq!(report.changes, vec![]);
}

#[test]
fn additions_are_compatible() {
    let new = edited(|d| {
        let b = billing(d);
        b.terms.push(Term {
            id: "billing.credit-note".into(),
            term: "Credit note".into(),
            means: "A negative invoice.".into(),
            example: None,
            avoid: vec![],
            requirements: vec![],
        });
        b.aggregates[0].commands.push("ResendInvoice".into());
        b.aggregates[0].events.push("InvoiceResent".into());
        b.events.push(Event {
            id: "billing.InvoiceResent".into(),
            crosses: vec![],
            replaced_by: None,
        });
        d.map.contexts.push(kod_domain::MapContext {
            id: "audit".into(),
            subdomain: Subdomain::Generic,
            owner: "dan".into(),
        });
        d.models.insert(
            "audit".into(),
            parse_model(
                "audit",
                "version: 1\ncontext: audit\nsubdomain: generic\npaths: [crates/audit/**]\n",
            )
            .unwrap(),
        );
    });
    let report = compare(&base(), &new);
    assert!(report.compatible, "{report:#?}");
    assert!(report.breaking_contexts.is_empty());
    let added: Vec<_> = report.changes.iter().map(|c| (c.entry, c.action)).collect();
    assert!(added.contains(&(Entry::Term, Action::Added)));
    assert!(added.contains(&(Entry::Event, Action::Added)));
    assert!(added.contains(&(Entry::Context, Action::Added)));
    assert!(added.contains(&(Entry::Aggregate, Action::Changed)));
}

#[test]
fn a_term_meaning_name_or_new_avoid_word_is_breaking_for_its_context() {
    for edit in [
        (|t: &mut Term| t.means = "A bill.".into()) as fn(&mut Term),
        |t| t.term = "Bill of sale".into(),
        |t| t.avoid.push("receipt".into()),
    ] {
        let report = compare(&base(), &edited(|d| edit(&mut billing(d).terms[0])));
        let change = only(&report);
        assert_eq!(
            (change.entry, change.action),
            (Entry::Term, Action::Changed)
        );
        assert!(!report.compatible);
        assert_eq!(report.breaking_contexts, set(&["billing"]));
    }
}

#[test]
fn a_term_example_requirements_or_fewer_avoid_words_is_compatible() {
    for edit in [
        (|t: &mut Term| t.example = Some("INV-1".into())) as fn(&mut Term),
        |t| t.requirements.push("REQ-7".into()),
        |t| {
            t.avoid.pop();
        },
    ] {
        let report = compare(&base(), &edited(|d| edit(&mut billing(d).terms[0])));
        assert!(!only(&report).breaking);
        assert!(report.compatible);
    }
}

#[test]
fn removals_are_breaking() {
    let report = compare(
        &base(),
        &edited(|d| {
            billing(d).terms.clear();
        }),
    );
    assert_eq!(
        (only(&report).entry, only(&report).action),
        (Entry::Term, Action::Removed)
    );
    assert_eq!(report.breaking_contexts, set(&["billing"]));

    let report = compare(
        &base(),
        &edited(|d| {
            billing(d).aggregates[0]
                .commands
                .retain(|c| c != "VoidInvoice")
        }),
    );
    assert!(only(&report).breaking);

    // A published event can't just be removed: that is refused, not merely breaking.
    let report = compare(
        &base(),
        &edited(|d| {
            billing(d).events.clear();
        }),
    );
    assert_eq!(report.breaking_contexts, set(&["billing", "notifications"]));
    assert_eq!(report.refused[0].id, "billing.InvoiceIssued");
}

#[test]
fn an_aggregate_root_change_is_breaking() {
    let report = compare(
        &base(),
        &edited(|d| billing(d).aggregates[0].root = "Bill".into()),
    );
    assert!(only(&report).breaking);
    assert_eq!(report.breaking_contexts, set(&["billing"]));
}

#[test]
fn a_new_or_changed_invariant_on_an_existing_aggregate_is_breaking() {
    let report = compare(
        &base(),
        &edited(|d| {
            billing(d).aggregates[0].invariants.push(Invariant {
                id: "billing.invoice.positive".into(),
                rule: "The total is positive.".into(),
            })
        }),
    );
    let change = only(&report);
    assert_eq!(
        (change.entry, change.action, change.breaking),
        (Entry::Invariant, Action::Added, true)
    );

    let report = compare(
        &base(),
        &edited(|d| billing(d).aggregates[0].invariants[0].rule = "Totals round half up.".into()),
    );
    assert_eq!(
        (only(&report).entry, only(&report).action),
        (Entry::Invariant, Action::Changed)
    );
    assert!(!report.compatible);
}

#[test]
fn a_new_consumer_of_an_existing_event_is_compatible_and_its_relationship_breaking() {
    let new = edited(|d| {
        d.map.relationships.push(kod_domain::Relationship {
            upstream: "billing".into(),
            downstream: "reporting".into(),
            kind: RelationshipKind::PublishedLanguage,
        });
        billing(d).events[0].crosses.push("reporting".into());
    });
    let report = compare(&base(), &new);
    let event = report
        .changes
        .iter()
        .find(|c| c.entry == Entry::Event)
        .unwrap();
    assert!(!event.breaking, "{event:?}");
    // The new relationship in the map is what stales the two ends.
    assert_eq!(report.breaking_contexts, set(&["billing", "reporting"]));
    assert!(report.refused.is_empty());
    assert!(!report.breaking_contexts.contains("notifications"));
}

#[test]
fn context_paths_subdomain_or_removal_is_breaking_and_owner_is_not() {
    let report = compare(
        &base(),
        &edited(|d| billing(d).paths.push("crates/tax/**".into())),
    );
    assert_eq!(report.breaking_contexts, set(&["billing"]));

    let report = compare(
        &base(),
        &edited(|d| {
            d.map.contexts[2].subdomain = Subdomain::Core;
            d.models.get_mut("reporting").unwrap().subdomain = Subdomain::Core;
        }),
    );
    assert_eq!(report.breaking_contexts, set(&["reporting"]));

    let report = compare(
        &base(),
        &edited(|d| {
            d.map.contexts.retain(|c| c.id != "reporting");
            d.models.remove("reporting");
        }),
    );
    assert_eq!(
        (only(&report).action, report.breaking_contexts.clone()),
        (Action::Removed, set(&["reporting"]))
    );

    let report = compare(
        &base(),
        &edited(|d| d.map.contexts[0].owner = "erin".into()),
    );
    assert!(report.compatible);
    assert_eq!(only(&report).entry, Entry::Context);
}

#[test]
fn a_relationship_change_is_breaking_for_the_two_contexts_it_joins() {
    let report = compare(
        &base(),
        &edited(|d| d.map.relationships[0].kind = RelationshipKind::Conformist),
    );
    assert_eq!(
        (only(&report).entry, only(&report).action),
        (Entry::Relationship, Action::Changed)
    );
    assert_eq!(report.breaking_contexts, set(&["billing", "notifications"]));

    let report = compare(
        &base(),
        &edited(|d| {
            d.map.relationships.push(kod_domain::Relationship {
                upstream: "reporting".into(),
                downstream: "notifications".into(),
                kind: RelationshipKind::AntiCorruptionLayer,
            })
        }),
    );
    assert_eq!(only(&report).action, Action::Added);
    assert_eq!(
        report.breaking_contexts,
        set(&["notifications", "reporting"])
    );

    // Swapping direction is a change even with the same kind.
    let report = compare(
        &base(),
        &edited(|d| {
            let r = &mut d.map.relationships[0];
            std::mem::swap(&mut r.upstream, &mut r.downstream);
        }),
    );
    assert!(only(&report).breaking);
}

#[test]
fn shared_paths_change_is_breaking_for_every_context() {
    let report = compare(
        &base(),
        &edited(|d| d.map.shared_paths.push("rust-toolchain.toml".into())),
    );
    assert_eq!(only(&report).entry, Entry::SharedPaths);
    assert_eq!(
        report.breaking_contexts,
        set(&["billing", "notifications", "reporting"])
    );
}

#[test]
fn the_cli_validates_and_exits_2_on_a_breaking_diff() {
    let bin = env!("CARGO_BIN_EXE_kod-domain");
    let (old, new) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    write(old.path(), &base_files());
    let files = with(("billing/model.yaml", "root: Invoice", "root: Bill"));
    let files: Vec<_> = files
        .iter()
        .map(|(p, t)| (p.as_str(), t.as_str()))
        .collect();
    write(new.path(), &files);

    let out = std::process::Command::new(bin)
        .arg("validate")
        .arg(old.path())
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );

    let out = std::process::Command::new(bin)
        .args([
            "diff".as_ref(),
            old.path().as_os_str(),
            new.path().as_os_str(),
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    let report: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(report["compatible"], false);
    assert_eq!(report["breaking_contexts"], serde_json::json!(["billing"]));
    assert_eq!(report["changes"][0]["entry"], "aggregate");

    let out = std::process::Command::new(bin)
        .args([
            "diff".as_ref(),
            old.path().as_os_str(),
            old.path().as_os_str(),
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(0));

    let out = std::process::Command::new(bin)
        .arg("validate")
        .arg(old.path().join("missing"))
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1));
}

#[test]
fn tactical_type_names_name_one_thing_and_services_stay_in_their_context() {
    refused(
        (
            "billing/model.yaml",
            "entities: [InvoiceLine]",
            "entities: [Money]",
        ),
        "type name Money is both an entity of billing.invoice and a value object of billing.invoice",
    );
    refused(
        (
            "billing/model.yaml",
            "name: PricingService",
            "name: Invoices",
        ),
        "type name Invoices is both the repository of billing.invoice and service billing.pricing",
    );
    refused(
        (
            "billing/model.yaml",
            "uses: [billing.invoice]",
            "uses: [notifications.notice]",
        ),
        "which is not an aggregate of billing",
    );
    refused(
        (
            "billing/model.yaml",
            "value_objects: [Money, BillingPeriod]",
            "value_objects: [money]",
        ),
        "must be letters, digits and _, starting with a capital letter",
    );
    refused(
        ("billing/model.yaml", "id: billing.pricing", "id: pricing"),
        "service id \"pricing\" must start with billing.",
    );
}

#[test]
fn tactical_additions_are_compatible_and_removals_or_renames_breaking() {
    let compatible = [
        (|d: &mut Domain| billing(d).aggregates[0].entities.push("Adjustment".into()))
            as fn(&mut Domain),
        |d| {
            billing(d).aggregates[0]
                .value_objects
                .push("Currency".into())
        },
        |d| {
            billing(d).services.push(kod_domain::Service {
                id: "billing.dunning".into(),
                name: "Dunning".into(),
                does: "Chases unpaid invoices.".into(),
                uses: vec!["billing.invoice".into()],
            })
        },
    ];
    for edit in compatible {
        let report = compare(&base(), &edited(edit));
        assert!(report.compatible, "{report:#?}");
        assert_eq!(report.changes.len(), 1);
    }
    let breaking = [
        (|d: &mut Domain| billing(d).aggregates[0].entities.clear()) as fn(&mut Domain),
        |d| {
            billing(d).aggregates[0]
                .value_objects
                .retain(|v| v != "Money")
        },
        |d| billing(d).aggregates[0].repository = Some("InvoiceStore".into()),
        |d| billing(d).aggregates[0].repository = None,
        |d| billing(d).services[0].name = "Pricer".into(),
        |d| billing(d).services[0].does = "Prices everything.".into(),
        |d| billing(d).services[0].uses.clear(),
        |d| {
            billing(d).services.clear();
        },
    ];
    for edit in breaking {
        let report = compare(&base(), &edited(edit));
        assert!(only(&report).breaking, "{report:#?}");
        assert_eq!(report.breaking_contexts, set(&["billing"]));
    }

    let without = edited(|d| billing(d).aggregates[0].repository = None);
    let report = compare(&without, &base());
    assert!(report.compatible);
    assert_eq!(only(&report).detail, "new repository Invoices");
}

/// billing.InvoiceIssued gets a second version, and the first one names it.
fn versioned(d: &mut Domain) {
    let b = billing(d);
    b.aggregates[0].events.push("InvoiceIssuedV2".into());
    b.events.push(Event {
        id: "billing.InvoiceIssuedV2".into(),
        crosses: vec!["notifications".into()],
        replaced_by: None,
    });
    b.events[0].replaced_by = Some("billing.InvoiceIssuedV2".into());
}

#[test]
fn a_published_event_is_versioned_not_broken_in_place() {
    // Dropping a consumer of a live event is refused, whatever else changes.
    let report = compare(
        &base(),
        &edited(|d| {
            billing(d).events[0].crosses.clear();
            d.models.get_mut("notifications").unwrap().terms[0].example = Some("x".into());
        }),
    );
    assert_eq!(report.refused.len(), 1, "{report:#?}");
    assert!(report.refused[0].reason.contains("new event version"));

    // A new version with the old one deprecated is compatible.
    let v2 = edited(versioned);
    let report = compare(&base(), &v2);
    assert!(
        report.compatible && report.refused.is_empty(),
        "{report:#?}"
    );

    // Later, the deprecated event may go, but only together with a change to the consumer's
    // own model or the map, so the consumer's open work goes stale with it.
    let gone = |touch: bool| {
        let mut d = v2.clone();
        let b = billing(&mut d);
        b.events.retain(|e| e.id != "billing.InvoiceIssued");
        b.aggregates[0].events.retain(|e| e != "InvoiceIssued");
        if touch {
            d.models.get_mut("notifications").unwrap().terms[0].example =
                Some("Notice for INV-2026-0042".into());
        }
        d
    };
    let report = compare(&v2, &gone(false));
    assert!(
        report.refused[0]
            .reason
            .contains("change notifications's model")
    );
    let report = compare(&v2, &gone(true));
    assert!(report.refused.is_empty(), "{report:#?}");
    assert_eq!(report.breaking_contexts, set(&["billing", "notifications"]));
}

#[test]
fn replaced_by_names_another_event_of_the_same_context() {
    refused(
        (
            "billing/model.yaml",
            "    crosses: [notifications]",
            "    crosses: [notifications]\n    replaced_by: billing.InvoiceVoided",
        ),
        "not another event of billing",
    );
    refused(
        (
            "billing/model.yaml",
            "    crosses: [notifications]",
            "    crosses: [notifications]\n    replaced_by: billing.InvoiceIssued",
        ),
        "not another event of billing",
    );
}

#[test]
fn the_cli_exits_3_on_a_refused_change() {
    let bin = env!("CARGO_BIN_EXE_kod-domain");
    let (old, new) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    write(old.path(), &base_files());
    let files = with(("billing/model.yaml", "    crosses: [notifications]\n", ""));
    let files: Vec<_> = files
        .iter()
        .map(|(p, t)| (p.as_str(), t.as_str()))
        .collect();
    write(new.path(), &files);
    let out = std::process::Command::new(bin)
        .args([
            "diff".as_ref(),
            old.path().as_os_str(),
            new.path().as_os_str(),
        ])
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));
    assert!(String::from_utf8_lossy(&out.stderr).contains("refused: billing.InvoiceIssued"));
}

#[test]
fn path_globs_match_whole_segments() {
    use kod_domain::matches;
    assert!(matches("crates/billing/**", "crates/billing/src/lib.rs"));
    assert!(matches("crates/billing/**", "crates/billing"));
    assert!(!matches(
        "crates/billing/**",
        "crates/billing-api/src/lib.rs"
    ));
    assert!(matches("docs/**", "docs/domain/context-map.yaml"));
    assert!(matches("Cargo.lock", "Cargo.lock"));
    assert!(!matches("Cargo.lock", "crates/x/Cargo.lock"));
    assert!(matches("crates/*/Cargo.toml", "crates/billing/Cargo.toml"));
    assert!(!matches(
        "crates/*/Cargo.toml",
        "crates/billing/src/Cargo.toml"
    ));
    let d = base();
    assert_eq!(d.owner_of("crates/billing/src/lib.rs"), Some("billing"));
    assert_eq!(d.owner_of("crates/other/x.rs"), None);
    assert!(d.shared("docs/brief.md") && d.shared("Cargo.lock"));
}
