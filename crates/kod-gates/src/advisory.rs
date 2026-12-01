//! The advisory domain checks: `context-scope`, `context-boundaries` and `domain-terms`. They
//! report as `neutral` on a finding and are not in the required set, until the gates
//! configuration names one in `enforce`. Each reads the domain model at the PR head and, for
//! code, the changed files at the head (and base); none sees evidence from the sandbox.
use crate::{DOMAIN_DIR, Forge, PullRequest};
use anyhow::{Result, bail};
use kod_domain::Domain;
use kod_tracker::{Issue, Kind};
use std::collections::{BTreeMap, BTreeSet};

pub const ADVISORY: [&str; 3] = ["context-scope", "context-boundaries", "domain-terms"];

/// What every advisory check reads, loaded once per evaluation.
pub struct Inputs<'a> {
    pub forge: &'a dyn Forge,
    pub pr: &'a PullRequest,
    pub issue: &'a Issue,
    /// `None` when the head has no domain model; then every check passes.
    pub domain: Option<Domain>,
}

impl<'a> Inputs<'a> {
    pub fn load(forge: &'a dyn Forge, pr: &'a PullRequest, issue: &'a Issue) -> Result<Self> {
        let domain =
            kod_domain::load_with(&|rel| forge.read(&pr.head, &format!("{DOMAIN_DIR}/{rel}")))?;
        Ok(Self {
            forge,
            pr,
            issue,
            domain,
        })
    }

    /// The changed Rust files at the head that a context owns, with their owner and text.
    fn rust(&self, domain: &Domain) -> Result<Vec<(String, String, String)>> {
        let mut out = vec![];
        for path in self.pr.paths.iter().filter(|p| p.ends_with(".rs")) {
            let Some(owner) = domain.owner_of(path) else {
                continue;
            };
            // A file the PR deletes or renames away is absent at the head.
            if let Some(text) = self.forge.read(&self.pr.head, path)? {
                out.push((path.clone(), owner.to_string(), text));
            }
        }
        Ok(out)
    }
}

fn findings(list: Vec<String>) -> Result<()> {
    if list.is_empty() {
        return Ok(());
    }
    bail!("{}", list.join("; "))
}

/// A code ticket's PR changes only paths of its own contexts or the map's shared paths.
pub fn context_scope(i: &Inputs) -> Result<()> {
    let Some(domain) = &i.domain else {
        return Ok(());
    };
    if i.issue.kind != Kind::Code || i.issue.contexts.is_empty() {
        return Ok(());
    }
    let mut outside = vec![];
    for path in &i.pr.paths {
        let own = i.issue.contexts.iter().any(|c| {
            domain
                .models
                .get(c)
                .is_some_and(|m| m.paths.iter().any(|p| kod_domain::matches(p, path)))
        });
        if !own && !domain.shared(path) {
            outside.push(match domain.owner_of(path) {
                Some(other) => format!("{path} belongs to context {other}"),
                None => format!("{path} is in no context's paths"),
            });
        }
    }
    findings(outside)
}

/// The Rust crate names of each context: the package name in `<dir>/Cargo.toml` at the head for
/// each `<dir>/**` path glob, else the directory's last segment, `-` read as `_`.
fn crates(i: &Inputs, domain: &Domain) -> Result<BTreeMap<String, String>> {
    let mut names = BTreeMap::new();
    for (context, model) in &domain.models {
        for glob in &model.paths {
            let Some(dir) = glob.strip_suffix("/**") else {
                continue;
            };
            if dir.contains('*') {
                continue;
            }
            let package = i
                .forge
                .read(&i.pr.head, &format!("{dir}/Cargo.toml"))?
                .and_then(|toml| package_name(&toml));
            let name = package.unwrap_or_else(|| dir.rsplit('/').next().unwrap_or(dir).into());
            names.insert(name.replace('-', "_"), context.clone());
        }
    }
    Ok(names)
}

/// `name = "..."` under `[package]`, read by text: enough for a crate name.
fn package_name(toml: &str) -> Option<String> {
    let mut in_package = false;
    for line in toml.lines().map(str::trim) {
        if line.starts_with('[') {
            in_package = line == "[package]";
        } else if in_package && let Some(rest) = line.strip_prefix("name") {
            let value = rest.trim_start().strip_prefix('=')?.trim();
            return Some(value.trim_matches('"').to_string());
        }
    }
    None
}

/// Every identifier directly followed by `::` in Rust source, comments and strings left out.
fn path_roots(source: &str) -> BTreeSet<String> {
    let mut roots = BTreeSet::new();
    for line in source.lines() {
        let code = line.split("//").next().unwrap_or("");
        let mut in_string = false;
        let mut ident = String::new();
        let mut chars = code.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '"' {
                in_string = !in_string;
                ident.clear();
                continue;
            }
            if in_string {
                continue;
            }
            if c.is_ascii_alphanumeric() || c == '_' {
                ident.push(c);
                continue;
            }
            if c == ':' && chars.peek() == Some(&':') && !ident.is_empty() {
                roots.insert(ident.clone());
            }
            ident.clear();
        }
    }
    roots
}

/// Code in one context names another context's crate only where the map relates them.
pub fn context_boundaries(i: &Inputs) -> Result<()> {
    let Some(domain) = &i.domain else {
        return Ok(());
    };
    let files = i.rust(domain)?;
    if files.is_empty() {
        return Ok(());
    }
    let crates = crates(i, domain)?;
    let mut crossings = vec![];
    for (path, owner, text) in files {
        for root in path_roots(&text) {
            let Some(other) = crates.get(&root) else {
                continue;
            };
            if other != &owner && !domain.related(&owner, other) {
                crossings.push(format!(
                    "{path} ({owner}) uses {root} ({other}), but the context map has no relationship between them"
                ));
            }
        }
    }
    findings(crossings)
}

/// `pub` type and module names declared in Rust source.
fn public_names(source: &str) -> BTreeSet<String> {
    let mut names = BTreeSet::new();
    for line in source.lines() {
        let mut words = line.split_whitespace();
        let Some(first) = words.next() else { continue };
        if !first.starts_with("pub") {
            continue;
        }
        let rest: Vec<&str> = words.collect();
        if let Some(at) = rest
            .iter()
            .position(|w| matches!(*w, "struct" | "enum" | "trait" | "type" | "mod" | "union"))
            && let Some(name) = rest.get(at + 1)
        {
            let name: String = name
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '_')
                .collect();
            if !name.is_empty() {
                names.insert(name);
            }
        }
    }
    names
}

fn fold(word: &str) -> String {
    word.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

/// A new public type or module name in a context is not a word its glossary says to avoid.
pub fn domain_terms(i: &Inputs) -> Result<()> {
    let Some(domain) = &i.domain else {
        return Ok(());
    };
    let mut found = vec![];
    for (path, owner, text) in i.rust(domain)? {
        let Some(model) = domain.models.get(&owner) else {
            continue;
        };
        let before = i
            .forge
            .read(&i.pr.base, &path)?
            .map(|t| public_names(&t))
            .unwrap_or_default();
        for name in public_names(&text).difference(&before) {
            for term in &model.terms {
                if term.avoid.iter().any(|w| fold(w) == fold(name)) {
                    found.push(format!(
                        "{path}: {name} is a word {owner}'s glossary avoids; the term is {}",
                        term.term
                    ));
                }
            }
        }
    }
    findings(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_roots_names_and_package_names_by_text() {
        let src = "use billing::Invoice;\n// notify::x\nlet s = \"ledger::y\";\nfn f() { std::mem::drop(audit_log::Entry::new()) }\n";
        assert_eq!(
            path_roots(src),
            ["Entry", "audit_log", "billing", "mem", "std"]
                .map(String::from)
                .into()
        );
        let src = "pub struct Bill {}\npub(crate) enum Statement { A }\nstruct Hidden;\npub mod receipts;\n";
        assert_eq!(
            public_names(src),
            ["Bill", "Statement", "receipts"].map(String::from).into()
        );
        assert_eq!(
            package_name("[workspace]\nname = \"no\"\n[package]\nname = \"billing-core\"\n"),
            Some("billing-core".into())
        );
        assert_eq!(fold("Credit note"), fold("CreditNote"));
    }
}
