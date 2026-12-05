//! `kod-host init` with no config named: work out from the current folder what the person most
//! likely wants, propose it, and act only on a yes.
//!
//! - A checkout of a GitHub repository that is already a project: update that project.
//! - A checkout of a GitHub repository that isn't: offer to set it up as a project (default yes).
//! - A checkout with no GitHub remote: offer to create a private GitHub repository for it with the
//!   person's own `gh` login (default no).
//! - Not a checkout: offer `git init` and a private GitHub repository (default no), except in the
//!   home directory, the root or a large folder, where nothing is offered.
//!
//! Declining keeps the single-file config at the default path, as init always did.
use super::{Options, Wizard};
use crate::config::project;
use anyhow::{Context, Result, bail};
use std::{
    io::{BufRead, Write},
    path::{Path, PathBuf},
    process::Command,
};

/// Folders with more entries than this are not offered `git init`.
const MAX_FILES: usize = 1000;

/// `kod-host init` run in `cwd` with no config named. `default` is the single-file config path,
/// `dir` kod's config directory, `git` the git binary.
pub fn run<R: BufRead, W: Write>(
    default: &Path,
    cwd: &Path,
    dir: &Path,
    git: &Path,
    input: R,
    out: W,
    options: Options,
) -> Result<bool> {
    let quiet = options.mode == super::Mode::Quick;
    let mut w = Wizard {
        input,
        out,
        quiet,
        options,
        project: None,
        seed: None,
    };
    let Some(repo) = w.propose(default, cwd, dir, git)? else {
        return w.init(default);
    };
    let target = project::project_path_in(dir, &repo)?;
    w.prepare_project(&target, &repo, dir)?;
    w.init(&target)
}

impl<R: BufRead, W: Write> Wizard<R, W> {
    /// The repository to set up as a project, or `None` for the single-file config.
    fn propose(
        &mut self,
        default: &Path,
        cwd: &Path,
        dir: &Path,
        git: &Path,
    ) -> Result<Option<String>> {
        if let Some(repo) = project::folder_repo(git, cwd) {
            let file = project::project_path_in(dir, &repo)?;
            if file.exists() {
                self.say(format!(
                    "This folder is {repo}, a kod project: updating {}.",
                    file.display()
                ))?;
                return Ok(Some(repo));
            }
            if default.exists() && !dir.join("host.json").exists() {
                self.say(format!(
                    "This folder is {repo} on GitHub. Your config {} holds a single project; run\n  kod-host migrate\nfirst so each repository gets a project of its own, then run kod-host init here again.\nTo change that config instead: kod-host init --config {0}",
                    default.display()
                ))?;
                bail!("nothing was written");
            }
            if self.ask_yes(
                &format!("This folder is {repo} on GitHub. Set it up as a kod project?"),
                true,
            )? {
                return Ok(Some(repo));
            }
            return self.declined(default);
        }
        match git_top(git, cwd) {
            Some(top) => {
                self.say(format!(
                    "{} is a git repository with no GitHub remote. kod works through GitHub issues and pull\nrequests, so a project needs a repository on GitHub.",
                    top.display()
                ))?;
                let Some(login) = self.gh_login() else {
                    self.say("The GitHub CLI (gh) is not signed in here, so kod cannot create one for you.")?;
                    return self.declined(default);
                };
                let name = repo_slug(&top);
                if !self.ask_yes(
                    &format!("Create the private GitHub repository {login}/{name} for it with gh, and make it origin?"),
                    false,
                )? {
                    return self.declined(default);
                }
                self.create_repo(git, &top, &name)?;
                Ok(Some(project::repo_name(&format!("{login}/{name}"))?))
            }
            None => {
                let home = std::env::var_os("HOME").map(PathBuf::from);
                let files = count_files(cwd);
                if cwd == Path::new("/") || Some(cwd) == home.as_deref() || files > MAX_FILES {
                    return Ok(None);
                }
                let Some(login) = self.gh_login() else {
                    return Ok(None);
                };
                let name = repo_slug(cwd);
                self.say(format!(
                    "{} ({files} files) is not a git repository.",
                    cwd.display()
                ))?;
                if !self.ask_yes(
                    &format!("Run git init here and create the private GitHub repository {login}/{name} for it, as a kod project?"),
                    false,
                )? {
                    return self.declined(default);
                }
                run_git(git, cwd, &["init", "-q"])?;
                self.create_repo(git, cwd, &name)?;
                Ok(Some(project::repo_name(&format!("{login}/{name}"))?))
            }
        }
    }

    fn declined(&mut self, default: &Path) -> Result<Option<String>> {
        self.say(format!(
            "Then this sets up the single-file config {}.",
            default.display()
        ))?;
        Ok(None)
    }

    /// The login `gh` is signed in as, if it is.
    fn gh_login(&self) -> Option<String> {
        let out = Command::new(&self.options.gh)
            .args(["api", "user", "--jq", ".login"])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;
        let login = String::from_utf8(out.stdout).ok()?.trim().to_string();
        (out.status.success() && !login.is_empty() && !login.contains(char::is_whitespace))
            .then_some(login)
    }

    /// Create a private repository from the checkout at `top` with `gh`, set as `origin`, and push
    /// when there is something to push.
    fn create_repo(&mut self, git: &Path, top: &Path, name: &str) -> Result<()> {
        let has_commits = Command::new(git)
            .arg("-C")
            .arg(top)
            .args(["rev-parse", "--verify", "-q", "HEAD"])
            .stdout(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        let mut command = Command::new(&self.options.gh);
        command
            .args([
                "repo",
                "create",
                name,
                "--private",
                "--remote",
                "origin",
                "--source",
            ])
            .arg(top);
        if has_commits {
            command.arg("--push");
        }
        let shown = format!(
            "gh repo create {name} --private --remote origin --source {}{}",
            top.display(),
            if has_commits { " --push" } else { "" }
        );
        self.say(format!("Running: {shown}"))?;
        let status = command
            .stdin(std::process::Stdio::null())
            .status()
            .with_context(|| format!("could not run {}", self.options.gh.display()))?;
        if !status.success() {
            bail!("{shown} failed; nothing else was changed");
        }
        Ok(())
    }
}

/// The top of the git checkout holding `dir`, if it is in one.
fn git_top(git: &Path, dir: &Path) -> Option<PathBuf> {
    let out = Command::new(git)
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "--show-toplevel"])
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    let top = String::from_utf8(out.stdout).ok()?.trim().to_string();
    (out.status.success() && !top.is_empty()).then(|| PathBuf::from(top))
}

fn run_git(git: &Path, dir: &Path, args: &[&str]) -> Result<()> {
    let status = Command::new(git).arg("-C").arg(dir).args(args).status()?;
    if !status.success() {
        bail!("git {} failed in {}", args.join(" "), dir.display());
    }
    Ok(())
}

/// A GitHub repository name from a folder name: letters, digits, `-`, `_` and `.` kept, anything
/// else turned into `-`.
fn repo_slug(dir: &Path) -> String {
    let name = dir
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let slug: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '-'
            }
        })
        .collect();
    let slug = slug.trim_matches(|c| c == '-' || c == '.').to_string();
    if slug.is_empty() {
        "project".into()
    } else {
        slug
    }
}

/// Files under `dir`, stopping a little past the limit.
fn count_files(dir: &Path) -> usize {
    let mut count = 0;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(d) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in entries.flatten() {
            count += 1;
            if count > MAX_FILES {
                return count;
            }
            if e.file_type().is_ok_and(|t| t.is_dir()) {
                stack.push(e.path());
            }
        }
    }
    count
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn folder_names_become_repository_names() {
        assert_eq!(repo_slug(Path::new("/w/my app")), "my-app");
        assert_eq!(repo_slug(Path::new("/w/kod.rs")), "kod.rs");
        assert_eq!(repo_slug(Path::new("/w/.hidden")), "hidden");
        assert_eq!(repo_slug(Path::new("/")), "project");
    }
}
