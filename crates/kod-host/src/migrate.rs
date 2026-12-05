//! `kod-host migrate`: split a single-file config into the shared host file and a project file.
//!
//! No data moves: the project file keeps every path of the old config, so the databases, the
//! audit chain, the active manifest, the mirror and the secrets stay where they are. The old file
//! is renamed `<name>.migrated`; renaming it back undoes the migration.
use crate::config::{FsConfig, project, strict_json};
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    io::{BufRead, Write},
    path::{Path, PathBuf},
};

/// What a migration writes.
pub struct Plan {
    pub repo: String,
    pub host_file: PathBuf,
    /// The host file's content when it is new; `None` when it exists and is kept as it is.
    pub new_host: Option<Value>,
    pub project_file: PathBuf,
    pub project: Value,
    pub old: PathBuf,
}

/// Work out the migration of the single-file config at `old` into `dir` (kod's config
/// directory). Nothing is written.
pub fn plan(old: &Path, dir: &Path) -> Result<Plan> {
    let old = std::path::absolute(old)?;
    let bytes = std::fs::read(&old).with_context(|| format!("reading {}", old.display()))?;
    let config: Value =
        strict_json(&bytes).with_context(|| format!("{} is not valid JSON", old.display()))?;
    ensure!(
        project::host_of(&config)?.is_none(),
        "{} is already a project file; there is nothing to migrate",
        old.display()
    );
    strict_json::<FsConfig>(&bytes).with_context(|| {
        format!(
            "{} is not a complete config; finish it with kod-host init first",
            old.display()
        )
    })?;
    let repo = config
        .pointer("/github/product/repo")
        .and_then(Value::as_str)
        .context("the config names no repository")?;
    let repo = project::repo_name(repo).with_context(|| {
        format!(
            "connect a repository first: kod-host repo add --config {}",
            old.display()
        )
    })?;
    check_dispatcher(&config, &repo)?;
    let project_file = project::project_path_in(dir, &repo)?;
    ensure!(
        !project_file.exists(),
        "{repo} already has a project file, {}; nothing was changed",
        project_file.display()
    );
    let host_file = dir.join("host.json");
    let (host_part, project_part) = project::split(&config);
    let (new_host, own) = if host_file.exists() {
        let existing: Value = strict_json(
            &std::fs::read(&host_file)
                .with_context(|| format!("reading {}", host_file.display()))?,
        )
        .with_context(|| format!("{} is not valid JSON", host_file.display()))?;
        let extra = project::inherited(&existing, &host_part);
        if !extra.is_empty() {
            bail!(
                "{} sets {} which {} does not; the project would change by inheriting {}. Add them to {} as they should be for {repo}, then migrate again",
                host_file.display(),
                extra.join(", "),
                old.display(),
                if extra.len() == 1 { "it" } else { "them" },
                old.display()
            );
        }
        let over = project::overrides(&existing, &host_part);
        (None, project::merge(project_part, over))
    } else {
        (Some(host_part), project_part)
    };
    let mut project = json!({ project::HOST_KEY: host_file });
    project = project::merge(project, own);
    Ok(Plan {
        repo,
        host_file,
        new_host,
        project_file,
        project,
        old,
    })
}

/// The dispatcher config must name the same repository: a typo there is what per-project
/// config is meant to end.
fn check_dispatcher(config: &Value, repo: &str) -> Result<()> {
    let Some(path) = config.pointer("/dispatcher_config").and_then(Value::as_str) else {
        return Ok(());
    };
    let Ok(text) = std::fs::read_to_string(path) else {
        return Ok(());
    };
    let dispatcher = kod_dispatcher::config::Config::parse(&text)
        .with_context(|| format!("{path} is not a valid dispatcher config"))?;
    ensure!(
        dispatcher.repo == repo,
        "{path} names repository {} but the config names {repo}; fix whichever is wrong, then migrate again",
        dispatcher.repo
    );
    Ok(())
}

/// Write a planned migration and rename the old file. Returns the renamed old file.
pub fn apply(plan: &Plan) -> Result<PathBuf> {
    let pretty = |v: &Value| -> Result<Vec<u8>> {
        Ok((serde_json::to_string_pretty(v)? + "\n").into_bytes())
    };
    let project_dir = plan
        .project_file
        .parent()
        .context("project file has no directory")?;
    crate::init::create_private_dirs(project_dir)?;
    if let Some(host) = &plan.new_host {
        crate::init::create_private_file(&plan.host_file, &pretty(host)?)?;
    }
    crate::init::create_private_file(&plan.project_file, &pretty(&plan.project)?)?;
    let name = plan
        .old
        .file_name()
        .context("the old config has no file name")?
        .to_string_lossy();
    let moved = plan.old.with_file_name(format!("{name}.migrated"));
    ensure!(
        !moved.exists(),
        "{} already exists; move it aside, then migrate again",
        moved.display()
    );
    std::fs::rename(&plan.old, &moved)?;
    Ok(moved)
}

/// `kod-host migrate`: show the plan, ask, write, check. Returns whether the project passes
/// `kod-host check`.
pub fn run<R: BufRead, W: Write>(
    old: &Path,
    dir: &Path,
    yes: bool,
    mut input: R,
    mut out: W,
) -> Result<bool> {
    let plan = plan(old, dir)?;
    writeln!(out, "kod-host migrate: split {} into", plan.old.display())?;
    match &plan.new_host {
        Some(_) => writeln!(
            out,
            "  {}  (new) the model, sandbox, GitHub App, owner key and agent identity",
            plan.host_file.display()
        )?,
        None => writeln!(out, "  {}  (kept as it is)", plan.host_file.display())?,
    }
    writeln!(
        out,
        "  {}  (new) project {}: its repository, tracker, paths and listeners",
        plan.project_file.display(),
        plan.repo
    )?;
    writeln!(
        out,
        "No data moves: databases, snapshots, the mirror and secrets stay where the old config points.\nThe old file is renamed {}.migrated; renaming it back undoes this.",
        plan.old.file_name().unwrap_or_default().to_string_lossy()
    )?;
    if !yes {
        write!(out, "Migrate? [y/N] ")?;
        out.flush()?;
        let mut answer = String::new();
        input.read_line(&mut answer)?;
        if !matches!(answer.trim(), "y" | "Y" | "yes" | "Yes") {
            writeln!(out, "Nothing was changed.")?;
            return Ok(false);
        }
    }
    let moved = apply(&plan)?;
    writeln!(
        out,
        "Wrote {} and moved the old file to {}.",
        plan.project_file.display(),
        moved.display()
    )?;
    if std::env::var_os("KOD_CONFIG").is_some() {
        writeln!(
            out,
            "KOD_CONFIG is set in this shell. Remove its export from your shell profile: with it gone, kod-host finds {} from the repository's folder, or with --project {}.",
            plan.repo, plan.repo
        )?;
    }
    writeln!(out, "\n== kod-host check ==")?;
    match FsConfig::load(&plan.project_file) {
        Ok(_) => {
            writeln!(out, "configuration valid")?;
            Ok(true)
        }
        Err(e) => {
            writeln!(
                out,
                "not valid yet: {e:#}\nFix that, then run kod-host check --project {}.",
                plan.repo
            )?;
            Ok(false)
        }
    }
}
