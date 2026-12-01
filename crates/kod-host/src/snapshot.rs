//! `kod-host snapshot stage`: writes a staged approved-documents snapshot from files the owner
//! has signed off, so nobody hand-writes the manifest or computes hashes. The tool never invents
//! an approval: the person names the recorded sign-off (`--approval-ref`) and who gave it.
use crate::artifacts::{Artifact, Artifacts, Manifest};
use crate::config::FsConfig;
use anyhow::{Context, Result, bail, ensure};
use sha2::{Digest, Sha256};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
/// One approved document: the workflow link it fills (`design`, `requirements`, ...) and its file.
pub struct Doc {
    pub link: String,
    pub file: PathBuf,
}

impl std::str::FromStr for Doc {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        let (link, file) = s
            .split_once('=')
            .context("expected LINK=FILE, for example design=docs/design.md")?;
        let plain = |l: &str| {
            !l.is_empty()
                && l.len() <= 64
                && l.bytes()
                    .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_')
        };
        match link.strip_prefix("domain/") {
            Some("context-map") => {}
            Some(context) => kod_domain::context_id(context)
                .context("a domain link is domain/context-map or domain/<context>")?,
            None => ensure!(
                plain(link),
                "a link is lowercase letters, digits, - and _, or domain/<context>"
            ),
        }
        ensure!(!file.is_empty(), "missing file after {link}=");
        Ok(Doc {
            link: link.into(),
            file: file.into(),
        })
    }
}

/// Who approved the staged documents, and where that approval is recorded.
pub struct Approval {
    pub reference: String,
    /// `None` is the policy owner (`people.json`).
    pub by: Option<String>,
    /// `None` is the policy's only data class; required when it has several.
    pub class: Option<String>,
    /// RFC 3339, UTC.
    pub at: String,
    /// Escalate: record no older domain revision as compatible, whatever the diff says.
    pub breaking: bool,
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("writing {}", path.display()))?;
    f.write_all(bytes)?;
    f.sync_all()?;
    Ok(())
}

/// Stages the active documents, with `docs` added or replaced, into the new directory `out`.
/// A document whose bytes are unchanged keeps its revision and approval. Returns the manifest
/// path for `snapshot activate`.
pub fn stage(config: &FsConfig, out: &Path, docs: &[Doc], approval: &Approval) -> Result<PathBuf> {
    ensure!(!docs.is_empty(), "name at least one document with --doc");
    ensure!(
        !approval.reference.trim().is_empty(),
        "--approval-ref must name the recorded sign-off"
    );
    let active = &config.paths.approval_manifest;
    let artifacts = Artifacts::new_or_first(active.clone(), &config.paths.policy_dir)?;
    let current = if active.exists() {
        artifacts.current_manifest()?.artifacts
    } else {
        Vec::new()
    };
    let by = match &approval.by {
        Some(by) => by.clone(),
        None => crate::config::strict_json::<serde_json::Value>(&crate::config::read_local(
            &config.paths.policy_dir.join("people.json"),
        )?)?["owner"]
            .as_str()
            .map(String::from)
            .context("the policy names no owner")?,
    };
    ensure!(
        artifacts.approvers().contains(&by),
        "{by} is not an approver in the policy (people.json owner or backup)"
    );
    let class = match &approval.class {
        Some(class) => class.clone(),
        None => {
            let classes = artifacts.classes();
            if classes.len() != 1 {
                bail!(
                    "the policy has several data classes ({}): choose one with --class",
                    classes.iter().cloned().collect::<Vec<_>>().join(", ")
                );
            }
            classes.iter().next().cloned().context("no data class")?
        }
    };
    ensure!(
        artifacts.classes().contains(&class),
        "unknown data class {class}"
    );
    match std::fs::read_dir(out) {
        Ok(mut entries) => ensure!(
            entries.next().is_none(),
            "{} already has files: stage into a new directory",
            out.display()
        ),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => std::fs::create_dir_all(out)?,
        Err(e) => return Err(e.into()),
    }
    std::fs::set_permissions(out, std::fs::Permissions::from_mode(0o700))?;

    let mut links = std::collections::BTreeSet::new();
    let mut staged = Vec::new();
    for doc in docs {
        ensure!(links.insert(&doc.link), "{} is named twice", doc.link);
        let bytes =
            std::fs::read(&doc.file).with_context(|| format!("reading {}", doc.file.display()))?;
        ensure!(!bytes.is_empty(), "{} is empty", doc.file.display());
        std::str::from_utf8(&bytes)
            .with_context(|| format!("{} is not UTF-8 text", doc.file.display()))?;
        let sha256 = format!("{:x}", Sha256::digest(&bytes));
        if let Some(same) = current
            .iter()
            .find(|a| a.link == doc.link && a.sha256 == sha256 && a.class == class)
        {
            staged.push((same.clone(), bytes));
            continue;
        }
        let revision = format!("{}-{}", doc.link.replace('/', "-"), &sha256[..12]);
        let ext = doc
            .file
            .extension()
            .and_then(|e| e.to_str())
            .filter(|e| e.bytes().all(|b| b.is_ascii_alphanumeric()))
            .map(|e| format!(".{e}"))
            .unwrap_or_default();
        staged.push((
            Artifact {
                link: doc.link.clone(),
                revision: revision.clone(),
                sha256,
                class: class.clone(),
                path: PathBuf::from(format!("{revision}{ext}")),
                approved_by: by.clone(),
                approved_at: approval.at.clone(),
                approval_ref: approval.reference.trim().to_string(),
                compatible_with: Default::default(),
            },
            bytes,
        ));
    }
    let root = active.parent().context("no active directory")?;
    for kept in current.iter().filter(|a| !links.contains(&a.link)).cloned() {
        let bytes = crate::config::read_private(&root.join(&kept.path))?;
        staged.push((kept, bytes));
    }
    if let Some(new_domain) = check_domain(&staged)? {
        let mut old = Vec::new();
        for a in current.iter().filter(|a| a.link.starts_with("domain/")) {
            old.push((a.clone(), crate::config::read_private(&root.join(&a.path))?));
        }
        // An active set that no longer forms a domain can't be compared: nothing is compatible.
        if let Ok(Some(old_domain)) = check_domain(&old) {
            let report = kod_domain::diff::compare(&old_domain, &new_domain);
            // No approval, `--breaking` included, accepts a refused change.
            if !report.refused.is_empty() {
                bail!(
                    "the domain model makes changes no approval can accept:\n{}",
                    report
                        .refused
                        .iter()
                        .map(|r| format!("- {}", r.reason))
                        .collect::<Vec<_>>()
                        .join("\n")
                );
            }
            if !approval.breaking {
                record_compatibility(&mut staged, &current, &report.breaking_contexts);
            }
        }
    }
    for (artifact, bytes) in &staged {
        let path = out.join(&artifact.path);
        if let Some(dir) = path.parent().filter(|d| *d != out) {
            std::fs::create_dir_all(dir)?;
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
        }
        write_private(&path, bytes)?;
    }
    let manifest = Manifest {
        version: 1,
        artifacts: staged.into_iter().map(|(a, _)| a).collect(),
    };
    let path = out.join("manifest.json");
    write_private(&path, &serde_json::to_vec_pretty(&manifest)?)?;
    artifacts
        .validate(&path)
        .context("the staged snapshot is not valid")?;
    Ok(path)
}

/// Each domain document with a new revision records which older revisions of its link stay
/// acceptable, and for which contexts they don't: those the model diff finds broken. A model
/// whose own context is broken keeps none, since only that context's work pins it.
fn record_compatibility(
    staged: &mut [(Artifact, Vec<u8>)],
    active: &[Artifact],
    broken: &std::collections::BTreeSet<String>,
) {
    for (artifact, _) in staged.iter_mut() {
        let Some(rest) = artifact.link.strip_prefix("domain/") else {
            continue;
        };
        let Some(previous) = active
            .iter()
            .find(|a| a.link == artifact.link && a.revision != artifact.revision)
        else {
            continue;
        };
        artifact.compatible_with.clear();
        if rest != "context-map" && broken.contains(rest) {
            continue;
        }
        let with = |older: &[String]| -> Vec<String> {
            older
                .iter()
                .cloned()
                .chain(broken.iter().cloned())
                .collect::<std::collections::BTreeSet<_>>()
                .into_iter()
                .collect()
        };
        for (older, contexts) in &previous.compatible_with {
            artifact
                .compatible_with
                .insert(older.clone(), with(contexts));
        }
        artifact
            .compatible_with
            .insert(previous.revision.clone(), with(&[]));
    }
}

/// When the snapshot holds domain documents, they must be one valid domain: the context map and
/// a model for each context it lists, each staged under its own `domain/<context>` link.
fn check_domain(staged: &[(Artifact, Vec<u8>)]) -> Result<Option<kod_domain::Domain>> {
    let domain: Vec<_> = staged
        .iter()
        .filter_map(|(a, bytes)| a.link.strip_prefix("domain/").map(|rest| (a, rest, bytes)))
        .collect();
    if domain.is_empty() {
        return Ok(None);
    }
    let text = |bytes: &[u8]| String::from_utf8(bytes.to_vec()).context("not UTF-8");
    let mut map = None;
    let mut models = Vec::new();
    for (artifact, rest, bytes) in domain {
        if rest == "context-map" {
            map = Some(kod_domain::parse_map(&artifact.link, &text(bytes)?)?);
        } else {
            let model = kod_domain::parse_model(&artifact.link, &text(bytes)?)?;
            ensure!(
                model.context == rest,
                "{} holds the model of context {}",
                artifact.link,
                model.context
            );
            models.push(model);
        }
    }
    let map =
        map.context("domain models need the context map: add --doc domain/context-map=FILE")?;
    Ok(Some(
        kod_domain::Domain::new(map, models)
            .context("the domain documents are not one valid model")?,
    ))
}
