//! Entry-by-entry comparison of two domain versions. The verdict is deterministic: additions
//! are compatible, and any change that can invalidate existing code or work is breaking for the
//! contexts it touches. An approver may escalate a compatible version to breaking elsewhere;
//! nothing here or downstream can turn a breaking change into a compatible one.
//!
//! Some changes are refused outright: a published event (one that crosses into another
//! context) never breaks a consumer in place. It is versioned instead: a new event is added and
//! the old one names it in `replaced_by`. Only a deprecated event may then drop a consumer or be
//! removed, and only in a version that also changes that consumer's model or the context map,
//! so the consumer's own pinned documents change and its open work goes stale.
use crate::{Aggregate, Domain, Event, Model, Term, pair};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Entry {
    Context,
    Term,
    Aggregate,
    Invariant,
    Event,
    Service,
    Relationship,
    SharedPaths,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    Added,
    Changed,
    Removed,
}

/// One difference between the versions.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct Change {
    pub entry: Entry,
    /// The entry's ID; a relationship is `a<->b`, shared paths are `*`.
    pub id: String,
    pub action: Action,
    /// What changed, for people.
    pub detail: String,
    pub breaking: bool,
    /// The contexts whose pinned work goes stale; empty when compatible.
    pub contexts: BTreeSet<String>,
}

/// A change no approval can accept.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
pub struct Refusal {
    pub id: String,
    pub reason: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Report {
    pub compatible: bool,
    /// Changes the new version may not make; a version with any is not approvable.
    pub refused: Vec<Refusal>,
    /// Union of the breaking changes' contexts.
    pub breaking_contexts: BTreeSet<String>,
    pub changes: Vec<Change>,
}

/// Compares `old` with `new`, by ID, ignoring list order.
pub fn compare(old: &Domain, new: &Domain) -> Report {
    let mut out = Out::default();
    contexts(&mut out, old, new);
    relationships(&mut out, old, new);
    let before: BTreeSet<_> = old.map.shared_paths.iter().collect();
    let after: BTreeSet<_> = new.map.shared_paths.iter().collect();
    if before != after {
        let every = old
            .models
            .keys()
            .chain(new.models.keys())
            .cloned()
            .collect();
        out.push(
            Entry::SharedPaths,
            "*",
            Action::Changed,
            "shared paths changed".into(),
            Some(every),
        );
    }
    let mut changes = out.0;
    changes.sort();
    let mut refused = out.1;
    refused.sort();
    let breaking_contexts: BTreeSet<String> = changes
        .iter()
        .filter(|c| c.breaking)
        .flat_map(|c| c.contexts.iter().cloned())
        .collect();
    Report {
        compatible: changes.iter().all(|c| !c.breaking),
        refused,
        breaking_contexts,
        changes,
    }
}

#[derive(Default)]
struct Out(Vec<Change>, Vec<Refusal>);

impl Out {
    /// `breaking` is the set of contexts it stales, or `None` when compatible.
    fn push(
        &mut self,
        entry: Entry,
        id: &str,
        action: Action,
        detail: String,
        breaking: Option<BTreeSet<String>>,
    ) {
        self.0.push(Change {
            entry,
            id: id.into(),
            action,
            detail,
            breaking: breaking.is_some(),
            contexts: breaking.unwrap_or_default(),
        });
    }
}

impl Out {
    fn refuse(&mut self, id: &str, reason: String) {
        self.1.push(Refusal {
            id: id.into(),
            reason,
        });
    }
}

fn one(context: &str) -> Option<BTreeSet<String>> {
    Some(BTreeSet::from([context.to_string()]))
}

fn contexts(out: &mut Out, old: &Domain, new: &Domain) {
    let owners = |d: &Domain| -> BTreeMap<String, String> {
        d.map
            .contexts
            .iter()
            .map(|c| (c.id.clone(), c.owner.clone()))
            .collect()
    };
    let (old_owner, new_owner) = (owners(old), owners(new));
    for (id, before) in &old.models {
        let Some(after) = new.models.get(id) else {
            out.push(
                Entry::Context,
                id,
                Action::Removed,
                "context removed".into(),
                one(id),
            );
            continue;
        };
        if old_owner.get(id) != new_owner.get(id) {
            out.push(
                Entry::Context,
                id,
                Action::Changed,
                "owner changed".into(),
                None,
            );
        }
        if before.subdomain != after.subdomain {
            out.push(
                Entry::Context,
                id,
                Action::Changed,
                format!("subdomain {:?} -> {:?}", before.subdomain, after.subdomain),
                one(id),
            );
        }
        let paths = |m: &Model| m.paths.iter().cloned().collect::<BTreeSet<_>>();
        if paths(before) != paths(after) {
            out.push(
                Entry::Context,
                id,
                Action::Changed,
                "paths changed".into(),
                one(id),
            );
        }
        terms(out, id, before, after);
        aggregates(out, id, before, after);
        // A consumer's own documents change when its model or the context map does.
        let carried = |consumer: &str| {
            old.map != new.map || old.models.get(consumer) != new.models.get(consumer)
        };
        events(out, id, before, after, &carried);
        services(out, id, before, after);
    }
    for id in new.models.keys().filter(|id| !old.models.contains_key(*id)) {
        out.push(
            Entry::Context,
            id,
            Action::Added,
            "new context".into(),
            None,
        );
    }
}

/// Pairs up the entries of two lists by ID: (removed, added, both).
fn by_id<'a, T>(
    before: &'a [T],
    after: &'a [T],
    id: impl Fn(&T) -> &str,
) -> (Vec<&'a T>, Vec<&'a T>, Vec<(&'a T, &'a T)>) {
    let index =
        |list: &'a [T]| -> BTreeMap<&'a str, &'a T> { list.iter().map(|x| (id(x), x)).collect() };
    let (b, a) = (index(before), index(after));
    let removed = b
        .iter()
        .filter(|(k, _)| !a.contains_key(*k))
        .map(|(_, v)| *v)
        .collect();
    let added = a
        .iter()
        .filter(|(k, _)| !b.contains_key(*k))
        .map(|(_, v)| *v)
        .collect();
    let both = b
        .iter()
        .filter_map(|(k, v)| a.get(k).map(|w| (*v, *w)))
        .collect();
    (removed, added, both)
}

fn set(list: &[String]) -> BTreeSet<&str> {
    list.iter().map(String::as_str).collect()
}

fn terms(out: &mut Out, ctx: &str, before: &Model, after: &Model) {
    let (removed, added, both) = by_id(&before.terms, &after.terms, |t: &Term| &t.id);
    for t in removed {
        out.push(
            Entry::Term,
            &t.id,
            Action::Removed,
            "term removed".into(),
            one(ctx),
        );
    }
    for t in added {
        out.push(Entry::Term, &t.id, Action::Added, "new term".into(), None);
    }
    for (b, a) in both {
        let mut breaking = Vec::new();
        let mut compatible = Vec::new();
        if b.term != a.term {
            breaking.push(format!("name {:?} -> {:?}", b.term, a.term));
        }
        if b.means != a.means {
            breaking.push("meaning changed".to_string());
        }
        let (avoid_b, avoid_a) = (set(&b.avoid), set(&a.avoid));
        let new_avoid: Vec<_> = avoid_a.difference(&avoid_b).collect();
        if !new_avoid.is_empty() {
            breaking.push(format!("new words to avoid: {new_avoid:?}"));
        }
        if avoid_b.difference(&avoid_a).next().is_some() {
            compatible.push("fewer words to avoid".to_string());
        }
        if b.example != a.example {
            compatible.push("example changed".to_string());
        }
        if set(&b.requirements) != set(&a.requirements) {
            compatible.push("requirements changed".to_string());
        }
        changed(out, Entry::Term, &a.id, ctx, breaking, compatible);
    }
}

/// Reports one `Changed` entry: breaking when any breaking detail is present.
fn changed(
    out: &mut Out,
    entry: Entry,
    id: &str,
    ctx: &str,
    breaking: Vec<String>,
    compatible: Vec<String>,
) {
    if !breaking.is_empty() {
        let detail = breaking
            .into_iter()
            .chain(compatible)
            .collect::<Vec<_>>()
            .join("; ");
        out.push(entry, id, Action::Changed, detail, one(ctx));
    } else if !compatible.is_empty() {
        out.push(entry, id, Action::Changed, compatible.join("; "), None);
    }
}

fn aggregates(out: &mut Out, ctx: &str, before: &Model, after: &Model) {
    let (removed, added, both) =
        by_id(&before.aggregates, &after.aggregates, |a: &Aggregate| &a.id);
    for a in removed {
        out.push(
            Entry::Aggregate,
            &a.id,
            Action::Removed,
            "aggregate removed".into(),
            one(ctx),
        );
    }
    for a in added {
        out.push(
            Entry::Aggregate,
            &a.id,
            Action::Added,
            "new aggregate".into(),
            None,
        );
    }
    for (b, a) in both {
        let mut breaking = Vec::new();
        let mut compatible = Vec::new();
        if b.root != a.root {
            breaking.push(format!("root {} -> {}", b.root, a.root));
        }
        match (&b.repository, &a.repository) {
            (Some(x), Some(y)) if x != y => breaking.push(format!("repository {x} -> {y}")),
            (Some(x), None) => breaking.push(format!("repository {x} removed")),
            (None, Some(y)) => compatible.push(format!("new repository {y}")),
            _ => {}
        }
        for (what, before, after) in [
            ("commands", &b.commands, &a.commands),
            ("events", &b.events, &a.events),
            ("entities", &b.entities, &a.entities),
            ("value objects", &b.value_objects, &a.value_objects),
        ] {
            let (before, after) = (set(before), set(after));
            let gone: Vec<_> = before.difference(&after).collect();
            let new: Vec<_> = after.difference(&before).collect();
            if !gone.is_empty() {
                breaking.push(format!("{what} removed: {gone:?}"));
            }
            if !new.is_empty() {
                compatible.push(format!("new {what}: {new:?}"));
            }
        }
        changed(out, Entry::Aggregate, &a.id, ctx, breaking, compatible);

        let (gone, new, both) = by_id(&b.invariants, &a.invariants, |i| &i.id);
        for i in gone {
            out.push(
                Entry::Invariant,
                &i.id,
                Action::Removed,
                "invariant removed".into(),
                one(ctx),
            );
        }
        for i in new {
            out.push(
                Entry::Invariant,
                &i.id,
                Action::Added,
                format!("new invariant on existing aggregate {}", a.id),
                one(ctx),
            );
        }
        for (x, y) in both {
            if x.rule != y.rule {
                out.push(
                    Entry::Invariant,
                    &y.id,
                    Action::Changed,
                    "rule changed".into(),
                    one(ctx),
                );
            }
        }
    }
}

fn events(out: &mut Out, ctx: &str, before: &Model, after: &Model, carried: &dyn Fn(&str) -> bool) {
    // Dropping `gone` consumers of `e` is allowed only once `e` is deprecated, and only for a
    // consumer whose own pinned documents change in this version.
    let dropped = |out: &mut Out, e: &Event, gone: &BTreeSet<&str>| {
        if gone.is_empty() {
            return;
        }
        if e.replaced_by.is_none() {
            out.refuse(
                &e.id,
                format!(
                    "event {} is consumed by {:?}: add a new event version and deprecate this one \
                     with replaced_by, instead of breaking it in place",
                    e.id,
                    gone.iter().collect::<Vec<_>>()
                ),
            );
            return;
        }
        for consumer in gone.iter().filter(|c| !carried(c)) {
            out.refuse(
                &e.id,
                format!(
                    "deprecated event {} drops consumer {consumer}: change {consumer}'s model or \
                     the context map in the same version, so {consumer}'s open work goes stale",
                    e.id
                ),
            );
        }
    };
    let (removed, added, both) = by_id(&before.events, &after.events, |e: &Event| &e.id);
    for e in removed {
        dropped(out, e, &set(&e.crosses));
        let mut stale = one(ctx).unwrap_or_default();
        stale.extend(e.crosses.iter().cloned());
        out.push(
            Entry::Event,
            &e.id,
            Action::Removed,
            "event removed".into(),
            Some(stale),
        );
    }
    for e in added {
        out.push(Entry::Event, &e.id, Action::Added, "new event".into(), None);
    }
    for (b, a) in both {
        let (before, after) = (set(&b.crosses), set(&a.crosses));
        let gone: BTreeSet<&str> = before.difference(&after).copied().collect();
        let new: Vec<_> = after.difference(&before).collect();
        dropped(out, b, &gone);
        let mut compatible = Vec::new();
        if !new.is_empty() {
            compatible.push(format!("new consumers: {new:?}"));
        }
        if b.replaced_by != a.replaced_by {
            compatible.push(match &a.replaced_by {
                Some(next) => format!("deprecated, replaced by {next}"),
                None => "no longer deprecated".into(),
            });
        }
        if gone.is_empty() {
            if !compatible.is_empty() {
                out.push(
                    Entry::Event,
                    &a.id,
                    Action::Changed,
                    compatible.join("; "),
                    None,
                );
            }
            continue;
        }
        let mut stale = one(ctx).unwrap_or_default();
        stale.extend(gone.iter().map(|c| c.to_string()));
        let detail = std::iter::once(format!(
            "consumers removed: {:?}",
            gone.iter().collect::<Vec<_>>()
        ))
        .chain(compatible)
        .collect::<Vec<_>>()
        .join("; ");
        out.push(Entry::Event, &a.id, Action::Changed, detail, Some(stale));
    }
}

fn relationships(out: &mut Out, old: &Domain, new: &Domain) {
    let (before, after) = (relationship_index(old), relationship_index(new));
    let both = |(a, b): &(String, String)| Some(BTreeSet::from([a.clone(), b.clone()]));
    for (key, r) in &before {
        let id = format!("{}<->{}", key.0, key.1);
        match after.get(key) {
            None => out.push(
                Entry::Relationship,
                &id,
                Action::Removed,
                "relationship removed".into(),
                both(key),
            ),
            Some(s) if s != r => out.push(
                Entry::Relationship,
                &id,
                Action::Changed,
                format!(
                    "{} -> {} {:?} became {} -> {} {:?}",
                    r.upstream, r.downstream, r.kind, s.upstream, s.downstream, s.kind
                ),
                both(key),
            ),
            Some(_) => {}
        }
    }
    for key in after.keys().filter(|k| !before.contains_key(*k)) {
        out.push(
            Entry::Relationship,
            &format!("{}<->{}", key.0, key.1),
            Action::Added,
            "new relationship".into(),
            both(key),
        );
    }
}

fn relationship_index(d: &Domain) -> BTreeMap<(String, String), &crate::Relationship> {
    d.map
        .relationships
        .iter()
        .map(|r| (pair(&r.upstream, &r.downstream), r))
        .collect()
}

fn services(out: &mut Out, ctx: &str, before: &Model, after: &Model) {
    let (removed, added, both) = by_id(&before.services, &after.services, |s| &s.id);
    for s in removed {
        out.push(
            Entry::Service,
            &s.id,
            Action::Removed,
            "service removed".into(),
            one(ctx),
        );
    }
    for s in added {
        out.push(
            Entry::Service,
            &s.id,
            Action::Added,
            "new service".into(),
            None,
        );
    }
    for (b, a) in both {
        let mut breaking = Vec::new();
        if b.name != a.name {
            breaking.push(format!("name {} -> {}", b.name, a.name));
        }
        if b.does != a.does {
            breaking.push("what it does changed".to_string());
        }
        if set(&b.uses) != set(&a.uses) {
            breaking.push("aggregates it uses changed".to_string());
        }
        changed(out, Entry::Service, &a.id, ctx, breaking, Vec::new());
    }
}
