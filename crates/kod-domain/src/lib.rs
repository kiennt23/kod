//! The domain model a repo keeps under `docs/domain/`: one context map and one model per
//! bounded context. Files are small and strict (unknown fields and duplicate keys refused, IDs
//! namespaced by context) so that two versions can be compared entry by entry by a program, not
//! by the agent or the approver. See "Domain-driven design" in `docs/kod-harness-design.md`.
pub mod diff;

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// The only file format version this crate reads.
pub const VERSION: u32 = 1;
/// The context map's file name, under the domain directory.
pub const CONTEXT_MAP: &str = "context-map.yaml";
/// A context model's file name, under `<domain>/<context>/`.
pub const MODEL: &str = "model.yaml";
/// Working material that is not part of the model (`storming/<story>.md`).
pub const STORMING: &str = "storming";

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Subdomain {
    Core,
    Supporting,
    Generic,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum RelationshipKind {
    CustomerSupplier,
    Conformist,
    AntiCorruptionLayer,
    SharedKernel,
    PublishedLanguage,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MapContext {
    pub id: String,
    pub subdomain: Subdomain,
    /// Login of the product owner for this context.
    pub owner: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Relationship {
    /// The supplier, publisher or kernel side.
    pub upstream: String,
    pub downstream: String,
    pub kind: RelationshipKind,
}

/// `docs/domain/context-map.yaml`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ContextMap {
    pub version: u32,
    pub contexts: Vec<MapContext>,
    #[serde(default)]
    pub relationships: Vec<Relationship>,
    /// Paths any context's PR may change (lockfiles, docs).
    #[serde(default)]
    pub shared_paths: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Term {
    pub id: String,
    pub term: String,
    pub means: String,
    #[serde(default)]
    pub example: Option<String>,
    #[serde(default)]
    pub avoid: Vec<String>,
    #[serde(default)]
    pub requirements: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Invariant {
    pub id: String,
    pub rule: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Aggregate {
    pub id: String,
    /// The root entity's type name.
    pub root: String,
    /// The repository type that loads and saves whole aggregates, if the code has one.
    #[serde(default)]
    pub repository: Option<String>,
    /// Entities inside the aggregate, reached only through the root.
    #[serde(default)]
    pub entities: Vec<String>,
    /// Immutable values compared by value, not identity.
    #[serde(default)]
    pub value_objects: Vec<String>,
    #[serde(default)]
    pub invariants: Vec<Invariant>,
    #[serde(default)]
    pub commands: Vec<String>,
    #[serde(default)]
    pub events: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Event {
    /// `<context>.<EventName>`, where an aggregate of the context emits `EventName`.
    pub id: String,
    /// Contexts that consume it: a contract with each of them. A published event (one that
    /// crosses) never breaks a consumer in place: publish a new version and deprecate this one.
    #[serde(default)]
    pub crosses: Vec<String>,
    /// Deprecated in favour of this newer event of the same context. Only a deprecated event
    /// may later drop a consumer or be removed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub replaced_by: Option<String>,
}

/// `docs/domain/<context>/model.yaml`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Model {
    pub version: u32,
    pub context: String,
    /// Repeated from the context map for reading; must match it.
    pub subdomain: Subdomain,
    /// The code this context owns, as repo-relative globs.
    pub paths: Vec<String>,
    #[serde(default)]
    pub terms: Vec<Term>,
    #[serde(default)]
    pub aggregates: Vec<Aggregate>,
    #[serde(default)]
    pub events: Vec<Event>,
    #[serde(default)]
    pub services: Vec<Service>,
}

/// A domain service: domain logic that belongs to no single aggregate.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Service {
    pub id: String,
    /// Its type name in code.
    pub name: String,
    /// What it does, in the glossary's words.
    pub does: String,
    /// The aggregates of this context it works with, by ID.
    #[serde(default)]
    pub uses: Vec<String>,
}

/// A whole, validated domain directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Domain {
    pub map: ContextMap,
    /// By context ID.
    pub models: BTreeMap<String, Model>,
}

/// Parses a context map and checks it on its own. `at` names the source in errors.
pub fn parse_map(at: &str, text: &str) -> Result<ContextMap> {
    let map: ContextMap = yaml(at, text)?;
    check_map(&map).with_context(|| at.to_string())?;
    Ok(map)
}

/// Parses a context model and checks it on its own. `at` names the source in errors.
pub fn parse_model(at: &str, text: &str) -> Result<Model> {
    let model: Model = yaml(at, text)?;
    check_model(&model).with_context(|| at.to_string())?;
    Ok(model)
}

fn yaml<T: serde::de::DeserializeOwned>(at: &str, text: &str) -> Result<T> {
    serde_saphyr::from_str(text).map_err(|e| anyhow::anyhow!("{at}: {e}"))
}

/// Reads and validates `dir` (a repo's `docs/domain`): the context map, one `model.yaml` per
/// listed context, and nothing else but the `storming/` working directory.
/// Loads a domain through `read`, which returns a file's text by its path relative to the
/// domain directory, or `None` when it is absent: the context map, then each listed context's
/// model. For readers that can't list a directory (a forge at one commit); `None` when the map
/// itself is absent. Unlike `load` it can't see a model directory the map doesn't list.
pub fn load_with(read: &dyn Fn(&str) -> Result<Option<String>>) -> Result<Option<Domain>> {
    let Some(text) = read(CONTEXT_MAP)? else {
        return Ok(None);
    };
    let map = parse_map(CONTEXT_MAP, &text)?;
    let mut models = Vec::new();
    for context in &map.contexts {
        let path = format!("{}/{MODEL}", context.id);
        let text = read(&path)?.with_context(|| format!("{path} is missing"))?;
        models.push(parse_model(&path, &text)?);
    }
    Ok(Some(Domain::new(map, models)?))
}

pub fn load(dir: &Path) -> Result<Domain> {
    let read = |path: &Path| {
        std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))
    };
    let map_path = dir.join(CONTEXT_MAP);
    let map = parse_map(&map_path.display().to_string(), &read(&map_path)?)?;
    let mut models = BTreeMap::new();
    let mut entries: Vec<_> = std::fs::read_dir(dir)
        .with_context(|| format!("reading {}", dir.display()))?
        .collect::<std::io::Result<_>>()?;
    entries.sort_by_key(|e| e.file_name());
    for entry in entries {
        let name = entry.file_name();
        let name = name
            .to_str()
            .with_context(|| format!("{}: a file name is not UTF-8", dir.display()))?;
        let kind = entry.file_type()?;
        if name == CONTEXT_MAP && kind.is_file() {
            continue;
        }
        if name == STORMING && kind.is_dir() {
            continue;
        }
        ensure!(
            kind.is_dir(),
            "{}: unexpected file {name}: only {CONTEXT_MAP}, {STORMING}/ and context directories belong here",
            dir.display()
        );
        let path = entry.path().join(MODEL);
        let model = parse_model(&path.display().to_string(), &read(&path)?)?;
        ensure!(
            model.context == name,
            "{}: context {:?} is in directory {name:?}",
            path.display(),
            model.context
        );
        models.insert(name.to_string(), model);
    }
    let domain = Domain { map, models };
    domain
        .check()
        .with_context(|| format!("{}", dir.display()))?;
    Ok(domain)
}

impl Domain {
    /// Builds and validates a domain from parts, as `load` does from files.
    pub fn new(map: ContextMap, models: impl IntoIterator<Item = Model>) -> Result<Domain> {
        check_map(&map)?;
        let mut by_id = BTreeMap::new();
        for model in models {
            check_model(&model)?;
            ensure!(
                by_id.insert(model.context.clone(), model).is_none(),
                "a context has two models"
            );
        }
        let domain = Domain { map, models: by_id };
        domain.check()?;
        Ok(domain)
    }

    /// Cross-file rules: models and map agree, events cross only along relationships, and no
    /// two contexts claim the same path.
    fn check(&self) -> Result<()> {
        let listed: BTreeMap<&str, &MapContext> = self
            .map
            .contexts
            .iter()
            .map(|c| (c.id.as_str(), c))
            .collect();
        for id in listed.keys() {
            ensure!(
                self.models.contains_key(*id),
                "context {id} is in the context map but has no {id}/{MODEL}"
            );
        }
        let mut owners: BTreeMap<&str, &str> = BTreeMap::new();
        for path in &self.map.shared_paths {
            owners.insert(path, "shared_paths");
        }
        for (id, model) in &self.models {
            let Some(entry) = listed.get(id.as_str()) else {
                bail!("context {id} has a model but is not in the context map");
            };
            ensure!(
                entry.subdomain == model.subdomain,
                "context {id}: subdomain {:?} differs from the context map's {:?}",
                model.subdomain,
                entry.subdomain
            );
            for path in &model.paths {
                if let Some(other) = owners.insert(path, id) {
                    bail!("path {path} is listed by both {other} and {id}");
                }
            }
            for event in &model.events {
                for consumer in &event.crosses {
                    ensure!(
                        listed.contains_key(consumer.as_str()),
                        "event {} crosses into unknown context {consumer}",
                        event.id
                    );
                    ensure!(
                        self.related(id, consumer),
                        "event {} crosses into {consumer}, but the context map has no relationship between {id} and {consumer}",
                        event.id
                    );
                }
            }
        }
        Ok(())
    }

    /// Whether the map joins `a` and `b`, in either direction.
    /// The context whose `paths` match `path`, if any.
    pub fn owner_of(&self, path: &str) -> Option<&str> {
        self.models
            .iter()
            .find(|(_, m)| m.paths.iter().any(|p| matches(p, path)))
            .map(|(id, _)| id.as_str())
    }

    /// Whether `path` is one of the context map's shared paths.
    pub fn shared(&self, path: &str) -> bool {
        self.map.shared_paths.iter().any(|p| matches(p, path))
    }

    pub fn related(&self, a: &str, b: &str) -> bool {
        self.map.relationships.iter().any(|r| {
            (r.upstream == a && r.downstream == b) || (r.upstream == b && r.downstream == a)
        })
    }
}

fn check_map(map: &ContextMap) -> Result<()> {
    ensure!(
        map.version == VERSION,
        "unsupported context map version {}",
        map.version
    );
    ensure!(
        !map.contexts.is_empty(),
        "the context map lists no contexts"
    );
    let mut ids = BTreeSet::new();
    for context in &map.contexts {
        context_id(&context.id)?;
        ensure!(
            ids.insert(context.id.as_str()),
            "context {} is listed twice",
            context.id
        );
        ensure!(
            !context.owner.trim().is_empty(),
            "context {} has no owner",
            context.id
        );
    }
    let mut pairs = BTreeSet::new();
    for r in &map.relationships {
        for end in [&r.upstream, &r.downstream] {
            ensure!(
                ids.contains(end.as_str()),
                "relationship {} -> {}: unknown context {end}",
                r.upstream,
                r.downstream
            );
        }
        ensure!(
            r.upstream != r.downstream,
            "relationship {} -> {}: a context can't relate to itself",
            r.upstream,
            r.downstream
        );
        let pair = pair(&r.upstream, &r.downstream);
        ensure!(
            pairs.insert(pair.clone()),
            "contexts {} and {} have two relationships",
            pair.0,
            pair.1
        );
    }
    let mut shared = BTreeSet::new();
    for path in &map.shared_paths {
        glob(path)?;
        ensure!(shared.insert(path), "shared path {path} is listed twice");
    }
    Ok(())
}

/// The unordered pair `{a, b}`, smaller first.
pub fn pair(a: &str, b: &str) -> (String, String) {
    if a <= b {
        (a.into(), b.into())
    } else {
        (b.into(), a.into())
    }
}

fn check_model(model: &Model) -> Result<()> {
    ensure!(
        model.version == VERSION,
        "unsupported model version {}",
        model.version
    );
    let ctx = &model.context;
    context_id(ctx)?;
    ensure!(!model.paths.is_empty(), "context {ctx} owns no paths");
    let mut paths = BTreeSet::new();
    for path in &model.paths {
        glob(path)?;
        ensure!(paths.insert(path), "path {path} is listed twice");
    }

    let mut ids = BTreeSet::new();
    let mut names = BTreeMap::new();
    for term in &model.terms {
        entry_id(ctx, "term", &term.id)?;
        ensure!(ids.insert(&term.id), "term {} is listed twice", term.id);
        text(&term.id, "term", &term.term)?;
        text(&term.id, "means", &term.means)?;
        if let Some(previous) = names.insert(term.term.to_lowercase(), &term.id) {
            bail!("terms {previous} and {} have the same name", term.id);
        }
        for word in term.avoid.iter().chain(&term.requirements) {
            text(&term.id, "avoid/requirements", word)?;
        }
    }
    for term in &model.terms {
        for word in &term.avoid {
            if let Some(other) = names.get(&word.to_lowercase()) {
                bail!(
                    "term {} says to avoid {word:?}, which is the name of term {other}",
                    term.id
                );
            }
        }
    }

    let mut aggregates = BTreeSet::new();
    let mut invariants = BTreeSet::new();
    // Every type name the model gives the code (roots, entities, value objects, repositories,
    // services) names one thing in this context.
    let mut types: BTreeMap<String, String> = BTreeMap::new();
    let mut claim = |name: &str, what: String| -> Result<()> {
        if let Some(other) = types.insert(name.to_string(), what.clone()) {
            bail!("type name {name} is both {other} and {what}");
        }
        Ok(())
    };
    let mut emitted = BTreeSet::new();
    for aggregate in &model.aggregates {
        entry_id(ctx, "aggregate", &aggregate.id)?;
        ensure!(
            aggregates.insert(&aggregate.id),
            "aggregate {} is listed twice",
            aggregate.id
        );
        name(&aggregate.id, "root", &aggregate.root)?;
        claim(&aggregate.root, format!("the root of {}", aggregate.id))?;
        if let Some(repository) = &aggregate.repository {
            name(&aggregate.id, "repository", repository)?;
            claim(repository, format!("the repository of {}", aggregate.id))?;
        }
        for entity in &aggregate.entities {
            name(&aggregate.id, "entity", entity)?;
            claim(entity, format!("an entity of {}", aggregate.id))?;
        }
        for value in &aggregate.value_objects {
            name(&aggregate.id, "value object", value)?;
            claim(value, format!("a value object of {}", aggregate.id))?;
        }
        for invariant in &aggregate.invariants {
            entry_id(ctx, "invariant", &invariant.id)?;
            ensure!(
                invariants.insert(&invariant.id),
                "invariant {} is listed twice",
                invariant.id
            );
            text(&invariant.id, "rule", &invariant.rule)?;
        }
        let mut commands = BTreeSet::new();
        for command in &aggregate.commands {
            name(&aggregate.id, "command", command)?;
            ensure!(
                commands.insert(command),
                "aggregate {} lists command {command} twice",
                aggregate.id
            );
        }
        for event in &aggregate.events {
            name(&aggregate.id, "event", event)?;
            ensure!(
                emitted.insert(event.as_str()),
                "event {event} is emitted by two aggregates in {ctx}"
            );
        }
    }

    let mut services = BTreeSet::new();
    for service in &model.services {
        entry_id(ctx, "service", &service.id)?;
        ensure!(
            services.insert(&service.id),
            "service {} is listed twice",
            service.id
        );
        name(&service.id, "name", &service.name)?;
        claim(&service.name, format!("service {}", service.id))?;
        text(&service.id, "does", &service.does)?;
        let mut uses = BTreeSet::new();
        for aggregate in &service.uses {
            ensure!(
                aggregates.contains(aggregate),
                "service {} uses {aggregate}, which is not an aggregate of {ctx}: \
                 work across contexts goes through events or the context map",
                service.id
            );
            ensure!(
                uses.insert(aggregate),
                "service {} lists {aggregate} twice",
                service.id
            );
        }
    }

    let mut events = BTreeSet::new();
    for event in &model.events {
        let local = entry_id(ctx, "event", &event.id)?;
        ensure!(
            events.insert(&event.id),
            "event {} is listed twice",
            event.id
        );
        ensure!(
            emitted.contains(local),
            "event {} is not emitted by any aggregate in {ctx}",
            event.id
        );
        if let Some(next) = &event.replaced_by {
            ensure!(
                next != &event.id && model.events.iter().any(|e| &e.id == next),
                "event {} is replaced by {next}, which is not another event of {ctx}",
                event.id
            );
        }
        let mut consumers = BTreeSet::new();
        for consumer in &event.crosses {
            ensure!(
                consumer != ctx,
                "event {} crosses into its own context",
                event.id
            );
            ensure!(
                consumers.insert(consumer),
                "event {} lists {consumer} twice",
                event.id
            );
        }
    }
    Ok(())
}

/// A context ID: lowercase letters, digits and `-`, starting with a letter. It is a directory
/// name and a snapshot link segment, so nothing else is allowed.
pub fn context_id(id: &str) -> Result<()> {
    ensure!(
        !id.is_empty()
            && id.len() <= 48
            && id.starts_with(|c: char| c.is_ascii_lowercase())
            && id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-'),
        "context id {id:?} must be lowercase letters, digits and -, starting with a letter"
    );
    ensure!(
        id != STORMING,
        "{STORMING} is reserved for working material"
    );
    Ok(())
}

/// Checks `<context>.<rest>` and returns `rest`.
fn entry_id<'a>(context: &str, kind: &str, id: &'a str) -> Result<&'a str> {
    let rest = id
        .strip_prefix(context)
        .and_then(|r| r.strip_prefix('.'))
        .with_context(|| format!("{kind} id {id:?} must start with {context}."))?;
    ensure!(
        !rest.is_empty()
            && rest
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
            && !rest.starts_with('.')
            && !rest.ends_with('.')
            && !rest.contains(".."),
        "{kind} id {id:?} must be {context}. followed by letters, digits, -, _ and ."
    );
    Ok(rest)
}

/// A type name in code (root, entity, value object, repository, service, command, event):
/// letters, digits and `_`, starting with a capital letter.
fn name(at: &str, field: &str, value: &str) -> Result<()> {
    ensure!(
        value.starts_with(|c: char| c.is_ascii_uppercase())
            && value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_'),
        "{at}: {field} {value:?} must be letters, digits and _, starting with a capital letter"
    );
    Ok(())
}

fn text(at: &str, field: &str, value: &str) -> Result<()> {
    ensure!(!value.trim().is_empty(), "{at}: {field} is empty");
    Ok(())
}

/// A repo-relative path glob: no leading `/`, no `..`, `.` or empty segment, no backslash.
pub fn glob(path: &str) -> Result<()> {
    ensure!(
        !path.is_empty()
            && !path.starts_with('/')
            && !path.contains('\\')
            && path
                .split('/')
                .all(|s| !s.is_empty() && s != "." && s != ".."),
        "path {path:?} must be repo-relative, with no empty, . or .. segment"
    );
    Ok(())
}

/// Whether a repo-relative `path` matches a `paths` glob: `**` is any number of whole segments,
/// `*` any run of characters within one segment, anything else literal.
pub fn matches(pattern: &str, path: &str) -> bool {
    fn segment(p: &[u8], s: &[u8]) -> bool {
        match (p.first(), s.first()) {
            (None, None) => true,
            (Some(b'*'), _) => segment(&p[1..], s) || (!s.is_empty() && segment(p, &s[1..])),
            (Some(a), Some(b)) if a == b => segment(&p[1..], &s[1..]),
            _ => false,
        }
    }
    fn segments(p: &[&str], s: &[&str]) -> bool {
        match (p.first(), s.first()) {
            (None, None) => true,
            (Some(&"**"), _) => segments(&p[1..], s) || (!s.is_empty() && segments(p, &s[1..])),
            (Some(a), Some(b)) if segment(a.as_bytes(), b.as_bytes()) => segments(&p[1..], &s[1..]),
            _ => false,
        }
    }
    let (p, s): (Vec<_>, Vec<_>) = (pattern.split('/').collect(), path.split('/').collect());
    segments(&p, &s)
}
