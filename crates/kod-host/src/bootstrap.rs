//! The bootstrap steps the host takes itself, so the person runs no command between them:
//! filing the two bootstrap tickets once `kod-host init` asks for them, and approving the
//! documents a merged bootstrap or domain pull request carries. A person still starts each run
//! (the trigger label) and still approves each document (an approving review on the pull
//! request by the policy owner or backup, then the merge); the host only records what they did.
//!
//! State lives next to the audit database (`<audit_db>.bootstrap.json`): which tickets were
//! filed, which pull requests were handled, and the time before which merges are not looked at,
//! so an upgrade never re-approves documents merged before it.
use crate::config::FsConfig;
use crate::records::Open;
use crate::snapshot::{Approval, Doc};
use anyhow::{Context, Result};
use kod_tool_gateway::github::MergedPull;
use kod_tracker::{Kind, NewTicket, Tracker};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

/// The requirement IDs of the two bootstrap tickets: G1 drafts the brief and domain model, G3
/// the technical design (G2, approving them, is the person's review and merge).
pub const G1: &str = "KOD-BOOTSTRAP-G1";
pub const G3: &str = "KOD-BOOTSTRAP-G3";

/// The repository reads adoption needs. Implemented by the product GitHub adapter.
pub trait Product {
    fn merged_pulls(&self) -> Result<Vec<MergedPull>>;
    fn read_file(&self, sha: &str, path: &str) -> Result<Option<Vec<u8>>>;
    fn open_heads(&self) -> Result<Vec<Open>>;
}

impl Product for kod_tool_gateway::github::GitHub {
    fn merged_pulls(&self) -> Result<Vec<MergedPull>> {
        kod_tool_gateway::github::GitHub::merged_pulls(self)
    }
    fn read_file(&self, sha: &str, path: &str) -> Result<Option<Vec<u8>>> {
        kod_tool_gateway::github::GitHub::read_file(self, sha, path)
    }
    fn open_heads(&self) -> Result<Vec<Open>> {
        crate::records::open_from(self)
    }
}

#[derive(Serialize, Deserialize, Default, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct State {
    /// RFC 3339: merges before this are not adopted.
    pub since: String,
    /// Set by `kod-host init`: file the bootstrap tickets.
    #[serde(default)]
    pub file_tickets: bool,
    /// Requirement ID to ticket key; an empty key is a filing whose outcome is unknown.
    #[serde(default)]
    pub filed: BTreeMap<String, String>,
    /// Pull request numbers already handled, adopted or not.
    #[serde(default)]
    pub handled: BTreeSet<u64>,
}

pub fn state_path(config: &FsConfig) -> PathBuf {
    let mut p = config.paths.audit_db.clone().into_os_string();
    p.push(".bootstrap.json");
    p.into()
}

fn now() -> String {
    chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

pub fn load(path: &Path) -> Result<Option<State>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(
            serde_json::from_slice(&bytes).context("invalid bootstrap state")?,
        )),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn save(path: &Path, state: &State) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    crate::records::write_atomic(path, &serde_json::to_vec_pretty(state)?)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(())
}

/// `kod-host init`: ask the host to file the bootstrap tickets. Keeps whatever was filed.
pub fn request_tickets(config: &FsConfig) -> Result<()> {
    let path = state_path(config);
    let mut state = load(&path)?.unwrap_or_else(|| State {
        since: now(),
        ..Default::default()
    });
    state.file_tickets = true;
    save(&path, &state)
}

fn tickets() -> [NewTicket; 2] {
    [
        NewTicket {
            title: "Bootstrap: requirements and domain model".into(),
            body: "Draft the brief (`docs/brief.md`) and the first domain model (`docs/domain/`: \
                   subdomains, bounded contexts, a glossary for each, and an event storming) from \
                   the approved scope note.\n\nAdd the trigger label to start it. When the owner or \
                   backup approves the pull request and it merges, kod approves the brief and the \
                   domain model it carries."
                .into(),
            acceptance_criteria: vec![
                "docs/brief.md states the users, the problem, the first goal and what is out of scope, from the scope note".into(),
                "docs/domain/context-map.yaml names the subdomains and bounded contexts, with a model and glossary for each".into(),
                "kod-domain check passes on docs/domain".into(),
            ],
            requirement_id: G1.into(),
            risk_class: "low".into(),
            approved_versions: vec!["scope".into()],
            kind: Kind::Bootstrap,
        },
        NewTicket {
            title: "Bootstrap: technical design".into(),
            body: "Draft the technical design (`docs/design.md`) and complete the domain model: \
                   the context map's relationships and each context's aggregates, events and \
                   services, from the approved brief and domain model. Don't change a glossary: \
                   a missing term goes into a comment here.\n\nkod refuses to start this until the \
                   brief and the domain model are approved."
                .into(),
            acceptance_criteria: vec![
                "docs/design.md covers the architecture, the data, the interfaces and the risks, for the approved brief".into(),
                "the context map relates every pair of contexts the design connects".into(),
                "kod-domain check passes on docs/domain".into(),
            ],
            requirement_id: G3.into(),
            risk_class: "low".into(),
            approved_versions: vec!["scope".into(), "brief".into(), "domain/context-map".into()],
            kind: Kind::Bootstrap,
        },
    ]
}

/// One pass: file what init asked for, then adopt merged documents. Returns what it did, for the
/// log. An error leaves the state at the last completed step; the next pass retries.
pub fn step(
    config: &FsConfig,
    tracker: &dyn Tracker,
    product: &dyn Product,
) -> Result<Vec<String>> {
    let path = state_path(config);
    let mut state = match load(&path)? {
        Some(s) => s,
        None => {
            let s = State {
                since: now(),
                ..Default::default()
            };
            save(&path, &s)?;
            s
        }
    };
    let mut notes = vec![];
    file(config, tracker, &path, &mut state, &mut notes)?;
    adopt(config, tracker, product, &path, &mut state, &mut notes)?;
    Ok(notes)
}

fn file(
    config: &FsConfig,
    tracker: &dyn Tracker,
    path: &Path,
    state: &mut State,
    notes: &mut Vec<String>,
) -> Result<()> {
    if !state.file_tickets {
        return Ok(());
    }
    let active = crate::artifacts::Artifacts::new_or_first(
        config.paths.approval_manifest.clone(),
        &config.paths.policy_dir,
    )?
    .active_links()?;
    if !active.contains("scope") {
        return Ok(());
    }
    for ticket in tickets() {
        match state.filed.get(&ticket.requirement_id) {
            Some(key) if key.is_empty() => {
                notes.push(format!(
                    "filing {} may have created a ticket already; check the tracker, then remove it from {}",
                    ticket.requirement_id,
                    path.display()
                ));
                continue;
            }
            Some(_) => continue,
            None => {}
        }
        // The intent is durable before the write, so an unknown outcome never files twice.
        state
            .filed
            .insert(ticket.requirement_id.clone(), String::new());
        save(path, state)?;
        match tracker.create_ticket(&ticket) {
            Ok(key) => {
                notes.push(format!("filed {key}: {}", ticket.title));
                state.filed.insert(ticket.requirement_id.clone(), key);
                save(path, state)?;
            }
            Err(e) => {
                if kod_tracker::github::write_outcome(&e)
                    == kod_tracker::github::WriteOutcome::NotApplied
                {
                    state.filed.remove(&ticket.requirement_id);
                    save(path, state)?;
                }
                return Err(e.context(format!("filing {}", ticket.requirement_id)));
            }
        }
    }
    Ok(())
}

/// The approved-document links a merged pull request of `kind` carries, with each file's path.
/// An error is `Staging::Retry` when a read failed and `Staging::Refused` when the merged
/// domain model is not one valid model.
fn documents(
    kind: Kind,
    pull: &MergedPull,
    product: &dyn Product,
) -> std::result::Result<Vec<(String, String)>, Staging> {
    let changed = |p: &str| pull.paths.iter().any(|c| c == p);
    let mut out = vec![];
    if kind == Kind::Bootstrap {
        for (link, file) in [("brief", "docs/brief.md"), ("design", "docs/design.md")] {
            if changed(file) {
                out.push((link.to_string(), file.to_string()));
            }
        }
    }
    let domain = pull.paths.iter().any(|p| {
        p.starts_with("docs/domain/")
            && !p.starts_with(&format!("docs/domain/{}/", kod_domain::STORMING))
    });
    if domain {
        let failed = std::cell::RefCell::new(None);
        let read = |rel: &str| -> Result<Option<String>> {
            let bytes = product
                .read_file(&pull.merge_sha, &format!("docs/domain/{rel}"))
                .inspect_err(|e| *failed.borrow_mut() = Some(anyhow::anyhow!("{e:#}")))?;
            bytes
                .map(|b| String::from_utf8(b).context("not UTF-8"))
                .transpose()
        };
        let model = kod_domain::load_with(&read);
        if let Some(e) = failed.take() {
            return Err(Staging::Retry(e));
        }
        let model = model
            .map_err(|e| Staging::Refused(format!("{e:#}")))?
            .ok_or_else(|| {
                Staging::Refused("the merged commit has no docs/domain/context-map.yaml".into())
            })?;
        out.push((
            "domain/context-map".into(),
            format!("docs/domain/{}", kod_domain::CONTEXT_MAP),
        ));
        for context in model.models.keys() {
            out.push((
                kod_tracker::domain_link(context),
                format!("docs/domain/{context}/{}", kod_domain::MODEL),
            ));
        }
    }
    Ok(out)
}

fn adopt(
    config: &FsConfig,
    tracker: &dyn Tracker,
    product: &dyn Product,
    path: &Path,
    state: &mut State,
    notes: &mut Vec<String>,
) -> Result<()> {
    let since = chrono::DateTime::parse_from_rfc3339(&state.since)
        .context("invalid bootstrap state time")?;
    let mut pulls: Vec<MergedPull> = product
        .merged_pulls()?
        .into_iter()
        .filter(|p| !state.handled.contains(&p.number))
        .filter(|p| chrono::DateTime::parse_from_rfc3339(&p.merged_at).is_ok_and(|t| t >= since))
        .collect();
    pulls.sort_by(|a, b| a.merged_at.cmp(&b.merged_at));
    for pull in pulls {
        if let Some(note) = adopt_one(config, tracker, product, &pull)? {
            notes.push(note);
        }
        state.handled.insert(pull.number);
        save(path, state)?;
    }
    Ok(())
}

/// `Ok(None)` when the pull request carries no documents to approve. A refusal the person must
/// act on is commented on the ticket and handled; an error to retry (a read, the activation) is
/// returned and the pull request stays unhandled.
fn adopt_one(
    config: &FsConfig,
    tracker: &dyn Tracker,
    product: &dyn Product,
    pull: &MergedPull,
) -> Result<Option<String>> {
    let Ok(story) = crate::records::story_of_branch(&pull.branch) else {
        return Ok(None);
    };
    let issue = tracker.get_issue(&story)?;
    if issue.kind == Kind::Code {
        return Ok(None);
    }
    let docs = documents(issue.kind, pull, product);
    let refuse = |why: String| -> Result<Option<String>> {
        tracker.comment(
            &story,
            &format!(
                "kod did not approve the documents merged in {}: {why}\n\nApprove them by hand with `kod-host snapshot stage` and `kod-host snapshot activate` (docs/kod-host-runbook.md).",
                pull.url
            ),
        )?;
        Ok(Some(format!("{}: not approved: {why}", pull.url)))
    };
    let docs = match docs {
        Ok(d) if d.is_empty() => return Ok(None),
        Ok(d) => d,
        Err(Staging::Refused(why)) => return refuse(why),
        Err(Staging::Retry(e)) => return Err(e),
    };
    let artifacts = crate::artifacts::Artifacts::new_or_first(
        config.paths.approval_manifest.clone(),
        &config.paths.policy_dir,
    )?;
    let Some(by) = artifacts
        .approvers()
        .iter()
        .find(|a| pull.approvers.iter().any(|p| p.eq_ignore_ascii_case(a)))
    else {
        return refuse(format!(
            "it merged without an approving review from the policy owner or backup ({})",
            artifacts
                .approvers()
                .iter()
                .cloned()
                .collect::<Vec<_>>()
                .join(", ")
        ));
    };
    // Each pass stages into its own new directory; it is removed once activated or refused.
    let work = config.paths.credential_dir.join("bootstrap").join(format!(
        "pr-{}-{}",
        pull.number,
        now().replace([':', '-'], "")
    ));
    let result = stage_and_activate(config, product, pull, by, &docs, &work);
    let _ = std::fs::remove_dir_all(&work);
    match result {
        Ok(()) => {
            let links: Vec<&str> = docs.iter().map(|(l, _)| l.as_str()).collect();
            tracker.comment(
                &story,
                &format!(
                    "kod approved {} from {}, on {by}'s review. Runs from now on read these versions.",
                    links.join(", "),
                    pull.url
                ),
            )?;
            Ok(Some(format!("{}: approved {}", pull.url, links.join(", "))))
        }
        Err(Staging::Refused(why)) => refuse(why),
        Err(Staging::Retry(e)) => Err(e),
    }
}

enum Staging {
    /// The documents can't be approved as they are; retrying won't help.
    Refused(String),
    Retry(anyhow::Error),
}

fn stage_and_activate(
    config: &FsConfig,
    product: &dyn Product,
    pull: &MergedPull,
    by: &str,
    docs: &[(String, String)],
    work: &Path,
) -> std::result::Result<(), Staging> {
    use std::os::unix::fs::PermissionsExt;
    let retry = Staging::Retry;
    let files = work.join("files");
    std::fs::create_dir_all(&files).map_err(|e| retry(e.into()))?;
    for dir in [work.parent().unwrap_or(work), work, &files] {
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| retry(e.into()))?;
    }
    let mut staged = vec![];
    for (link, repo_path) in docs {
        let bytes = product
            .read_file(&pull.merge_sha, repo_path)
            .map_err(retry)?
            .ok_or_else(|| Staging::Refused(format!("{repo_path} is not in the merged commit")))?;
        let name = Path::new(repo_path)
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| format!("{}.{e}", link.replace('/', "-")))
            .unwrap_or_else(|| link.replace('/', "-"));
        let file = files.join(name);
        std::fs::write(&file, bytes).map_err(|e| retry(e.into()))?;
        staged.push(Doc {
            link: link.clone(),
            file,
        });
    }
    let manifest = crate::snapshot::stage(
        config,
        &work.join("staged"),
        &staged,
        &Approval {
            reference: pull.url.clone(),
            by: Some(by.to_string()),
            class: None,
            at: pull.merged_at.clone(),
            breaking: false,
        },
    )
    .map_err(|e| Staging::Refused(format!("{e:#}")))?;
    crate::records::activate_with(config, &manifest, &|| product.open_heads()).map_err(retry)
}

/// Runs `step` every `interval` on its own thread until stopped. Errors go to stderr and the
/// next pass retries; nothing here can hold up the service.
pub struct Adopter(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl Adopter {
    pub fn spawn(
        config: std::sync::Arc<FsConfig>,
        tracker: std::sync::Arc<dyn Tracker>,
        product: std::sync::Arc<dyn Product + Send + Sync>,
        interval: std::time::Duration,
    ) -> Self {
        use std::sync::atomic::Ordering;
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let s = stop.clone();
        std::thread::spawn(move || {
            while !s.load(Ordering::SeqCst) {
                match step(&config, tracker.as_ref(), product.as_ref()) {
                    Ok(notes) => notes.iter().for_each(|n| eprintln!("bootstrap: {n}")),
                    Err(e) => {
                        eprintln!("bootstrap: {}", kod_tool_gateway::scrub(&format!("{e:#}")))
                    }
                }
                let until = std::time::Instant::now() + interval;
                while !s.load(Ordering::SeqCst) && std::time::Instant::now() < until {
                    std::thread::sleep(std::time::Duration::from_millis(200));
                }
            }
        });
        Self(stop)
    }
    pub fn stop(&self) {
        self.0.store(true, std::sync::atomic::Ordering::SeqCst);
    }
}
