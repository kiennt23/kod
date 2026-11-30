use anyhow::Result;
use kod_gates::{Artifacts, check_pins};
use std::collections::BTreeSet;

/// `domain/billing` is at b3; b2 is acceptable except for notify work, b1 for nobody.
struct Registry;
impl Artifacts for Registry {
    fn current(&self, link: &str) -> Result<String> {
        Ok(match link {
            "domain/billing" => "b3",
            "domain/context-map" => "m1",
            _ => anyhow::bail!("unknown approved artifact"),
        }
        .into())
    }
    fn compatible(&self, link: &str, contexts: &[String]) -> Result<BTreeSet<String>> {
        Ok(
            if link == "domain/billing" && !contexts.contains(&"notify".into()) {
                BTreeSet::from(["b2".into()])
            } else {
                BTreeSet::new()
            },
        )
    }
}

fn ok(pins: &[&str], contexts: &[&str]) -> bool {
    let pins: Vec<String> = pins.iter().map(|p| p.to_string()).collect();
    let contexts: Vec<String> = contexts.iter().map(|c| c.to_string()).collect();
    check_pins(
        &pins,
        &["domain/billing".into(), "domain/context-map".into()],
        &contexts,
        &Registry,
    )
    .is_ok()
}

#[test]
fn an_older_revision_passes_only_where_the_registry_accepts_it_for_the_contexts() {
    assert!(ok(&["b3", "m1"], &["billing"]));
    assert!(ok(&["b2", "m1"], &["billing"]));
    assert!(!ok(&["b2", "m1"], &["billing", "notify"]));
    assert!(!ok(&["b1", "m1"], &["billing"]));
    // One pin per link: the old and the current revision together, or a stray pin, fail.
    assert!(!ok(&["b2", "b3", "m1"], &["billing"]));
    assert!(!ok(&["b3", "m1", "x9"], &["billing"]));
    assert!(!ok(&["b3"], &["billing"]));
    assert!(!ok(&["b3", "m1", "m1"], &["billing"]));
}

/// A registry that records no compatibility keeps the exact-revision rule.
#[test]
fn without_a_record_only_the_current_revision_passes() {
    struct Plain;
    impl Artifacts for Plain {
        fn current(&self, _: &str) -> Result<String> {
            Ok("design-v2".into())
        }
    }
    let pass = |pin: &str| check_pins(&[pin.into()], &["design".into()], &[], &Plain).is_ok();
    assert!(pass("design-v2"));
    assert!(!pass("design-v1"));
}
