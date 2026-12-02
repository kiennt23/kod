//! Config drift: the product repository's protection settings, next to what this version of kod
//! needs. A setting drifts when it was right once and kod moved on (a new required check after
//! an upgrade, as `domain-contract` was in 10d) or when someone changed it by hand.
//!
//! What is compared:
//! - the guard ruleset (`github.product.guard_ruleset_id`), against `init::guard_ruleset`, the
//!   same rules the tool gateway checks before every token;
//! - the gates ruleset (the one named `kod-gates`, if installed), against `kod-gates ruleset`
//!   for the App its checks are bound to, plus the advisory checks the gates configuration
//!   enforces. Its enforcement is left alone: activating it is a person's decision;
//! - with the gates ruleset installed, the repository's auto-merge setting
//!   (`gates/repository-settings.json`).
//!
//! kod never changes these itself. They need admin rights, and an agent's App that can rewrite
//! its own guard is no guard; so kod's App only reads them. `serve` keeps one `kod:drift`
//! issue in the tracker saying what drifted and the exact fix, and closes it once the settings
//! match again. `kod-host drift --fix` applies the fix with the person's own `gh` login, after
//! showing each change.
use crate::config::FsConfig;
use anyhow::{Context, Result};
use serde_json::{Value, json};
use std::collections::BTreeSet;
use std::io::{BufRead, Write};
use std::path::PathBuf;

/// The name `kod-gates ruleset` gives the gates ruleset.
pub const GATES_RULESET: &str = "kod-gates";
/// The tracker label of the host's drift notice.
pub const LABEL: &str = "kod:drift";
const TITLE: &str = "kod: repository protection settings need updating";
const GUARD_RULES: [&str; 3] = ["creation", "update", "deletion"];

/// What GitHub says: the full guard and `kod-gates` rulesets, and the repository.
#[derive(Clone, Debug, Default)]
pub struct Observed {
    pub rulesets: Vec<Value>,
    pub repository: Value,
}

/// What the settings must be.
pub struct Expected<'a> {
    pub repo: &'a str,
    pub guard: u64,
    /// The advisory checks the gates configuration enforces; `None` when it can't be read, in
    /// which case advisory checks are neither required nor reported stale.
    pub enforce: Option<&'a [String]>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Fix {
    /// One `gh api` call that makes the setting match.
    Api {
        method: &'static str,
        path: String,
        body: Value,
    },
    /// Something only a person can work out.
    Manual(String),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Finding {
    /// What drifted, for a person: "the kod-gates ruleset (id 7)".
    pub subject: String,
    /// Each difference, as one sentence.
    pub problems: Vec<String>,
    pub fix: Fix,
}

/// Every drifted setting, guard first.
pub fn detect(expected: &Expected, observed: &Observed) -> Vec<Finding> {
    let mut out = vec![];
    out.extend(guard(expected, observed));
    out.extend(gates(expected, observed));
    out
}

fn names(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|s| s.as_str().map(String::from))
        .collect()
}

fn rules(r: &Value) -> Vec<Value> {
    r["rules"].as_array().cloned().unwrap_or_default()
}

fn guard(e: &Expected, o: &Observed) -> Option<Finding> {
    let subject = format!("the guard ruleset (id {})", e.guard);
    let Some(installed) = o
        .rulesets
        .iter()
        .find(|r| r["id"].as_u64() == Some(e.guard))
    else {
        return Some(Finding {
            subject,
            problems: vec!["it no longer exists, so kod refuses to start any run".into()],
            fix: Fix::Manual(
                "Run `kod-host repo add --config <host config>`: it offers to create a new guard \
                 ruleset and records its id."
                    .into(),
            ),
        });
    };
    let want = crate::init::guard_ruleset();
    let mut problems = vec![];
    if installed["target"] != "branch" {
        problems.push(format!(
            "it targets {}, not branches",
            installed["target"].as_str().unwrap_or("nothing")
        ));
    }
    if installed["enforcement"] != "active" {
        problems.push(format!(
            "its enforcement is {}; it must be active or kod refuses to start any run",
            installed["enforcement"].as_str().unwrap_or("missing")
        ));
    }
    let scope = &installed["conditions"]["ref_name"];
    if names(&scope["include"]) != names(&want["conditions"]["ref_name"]["include"])
        || names(&scope["exclude"]) != names(&want["conditions"]["ref_name"]["exclude"])
    {
        problems.push(
            "it no longer covers exactly every branch except agent/*, so kod refuses to start any run"
                .into(),
        );
    }
    let valid_bypass = |b: &Value| {
        b["actor_id"].as_u64().is_some_and(|i| i > 0)
            && b["actor_type"] == "Team"
            && b["bypass_mode"] == "always"
    };
    let bypass = installed["bypass_actors"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if bypass.iter().any(|b| !valid_bypass(b)) {
        problems.push("its bypass list has someone other than a team, or a partial bypass".into());
    }
    let have = rules(installed);
    for kind in GUARD_RULES {
        match have.iter().filter(|r| r["type"] == kind).count() {
            1 => {}
            0 => problems.push(format!("it lost its {kind} rule")),
            n => problems.push(format!("it has the {kind} rule {n} times")),
        }
    }
    if problems.is_empty() {
        return None;
    }
    // Keep what is not kod's (its name, team bypasses, other rules); put back what kod needs.
    let mut body = want;
    body["name"] = installed["name"].clone();
    body["bypass_actors"] = Value::Array(bypass.into_iter().filter(valid_bypass).collect());
    let mut kept: Vec<Value> = have
        .into_iter()
        .filter(|r| !GUARD_RULES.iter().any(|k| r["type"] == *k))
        .collect();
    kept.extend(GUARD_RULES.iter().map(|k| json!({"type": k})));
    body["rules"] = Value::Array(kept);
    Some(Finding {
        subject,
        problems,
        fix: Fix::Api {
            method: "PUT",
            path: format!("repos/{}/rulesets/{}", e.repo, e.guard),
            body,
        },
    })
}

fn gates(e: &Expected, o: &Observed) -> Vec<Finding> {
    let installed: Vec<&Value> = o
        .rulesets
        .iter()
        .filter(|r| r["name"] == GATES_RULESET)
        .collect();
    let gates = match installed.as_slice() {
        // Not installed yet: putting it in is part of activating the gates, a later step.
        [] => return vec![],
        [one] => *one,
        many => {
            return vec![Finding {
                subject: format!("the {GATES_RULESET} rulesets"),
                problems: vec![format!(
                    "there are {} rulesets named {GATES_RULESET}; kod can't tell which is current",
                    many.len()
                )],
                fix: Fix::Manual(format!(
                    "Delete all but one in the repository's Settings > Rules > Rulesets, then \
                     wait for kod to check again (gh api -X DELETE repos/{}/rulesets/<id>).",
                    e.repo
                )),
            }];
        }
    };
    let mut out = vec![];
    out.extend(gates_ruleset(e, gates));
    if o.repository["allow_auto_merge"] == true {
        out.push(Finding {
            subject: "the repository settings".into(),
            problems: vec![
                "auto-merge is on; with kod's gates every merge must go through the merge queue"
                    .into(),
            ],
            fix: Fix::Api {
                method: "PATCH",
                path: format!("repos/{}", e.repo),
                body: json!({"allow_auto_merge": false}),
            },
        });
    }
    out
}

fn checks(rule: &Value) -> Vec<(String, Option<u64>)> {
    rule["parameters"]["required_status_checks"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|c| {
            Some((
                c["context"].as_str()?.to_string(),
                c["integration_id"].as_u64(),
            ))
        })
        .collect()
}

fn gates_ruleset(e: &Expected, installed: &Value) -> Option<Finding> {
    let id = installed["id"].as_u64().unwrap_or(0);
    let subject = format!("the {GATES_RULESET} ruleset (id {id})");
    let have = rules(installed);
    let status = have.iter().find(|r| r["type"] == "required_status_checks");
    let bound: BTreeSet<Option<u64>> = status
        .map(checks)
        .unwrap_or_default()
        .into_iter()
        .map(|(_, app)| app)
        .collect();
    let app = match bound.into_iter().collect::<Vec<_>>().as_slice() {
        [Some(app)] if *app > 0 => *app,
        _ => {
            return Some(Finding {
                subject,
                problems: vec![
                    "its required checks are not all bound to one GitHub App, so kod can't tell \
                     which gate App it belongs to"
                        .into(),
                ],
                fix: Fix::Manual(format!(
                    "Regenerate it for the gate App and replace it:\n\n```sh\nkod-gates ruleset \
                     --app-id <gate App id> > ruleset.json\ngh api -X PUT repos/{}/rulesets/{id} \
                     --input ruleset.json\n```",
                    e.repo
                )),
            });
        }
    };
    let Ok(mut want) = kod_gates::ruleset(app) else {
        return None;
    };
    let advisory = kod_gates::advisory::ADVISORY;
    let reported: BTreeSet<&str> = kod_gates::CHECKS.into_iter().chain(advisory).collect();
    let installed_checks = status.map(checks).unwrap_or_default();
    let present: BTreeSet<&str> = installed_checks.iter().map(|(c, _)| c.as_str()).collect();
    let mut required: Vec<String> = kod_gates::CHECKS.iter().map(|c| c.to_string()).collect();
    required.extend(e.enforce.unwrap_or_default().iter().cloned());
    // Advisory checks already required stay: they pass when not enforced.
    for c in &present {
        if advisory.contains(c) && !required.iter().any(|r| r == c) {
            required.push(c.to_string());
        }
    }
    let mut problems = vec![];
    for c in &required {
        if !present.contains(c.as_str()) {
            problems.push(if advisory.contains(&c.as_str()) {
                format!(
                    "the gates configuration enforces `{c}`, but it is not a required check, so \
                     a pull request can merge while it fails"
                )
            } else {
                format!(
                    "the required check `{c}` is missing, so a pull request can merge without it"
                )
            });
        }
    }
    for c in &present {
        if !reported.contains(c) {
            problems.push(format!(
                "it requires `{c}`, which kod no longer reports, so every merge would wait for it"
            ));
        }
    }
    let status_rule = json!({"type": "required_status_checks", "parameters": {
        "strict_required_status_checks_policy": true,
        "required_status_checks": required.iter()
            .map(|c| json!({"context": c, "integration_id": app})).collect::<Vec<_>>()}});
    for rule in want["rules"].as_array_mut().into_iter().flatten() {
        if rule["type"] == "required_status_checks" {
            *rule = status_rule.clone();
        }
    }
    let want_rules = rules(&want);
    for rule in &want_rules {
        let kind = rule["type"].as_str().unwrap_or_default();
        let Some(got) = have.iter().find(|r| r["type"] == kind) else {
            problems.push(format!("it lost its {kind} rule"));
            continue;
        };
        for (key, value) in rule["parameters"].as_object().into_iter().flatten() {
            if key != "required_status_checks" && got["parameters"][key] != *value {
                problems.push(format!(
                    "its {kind} rule has {key} = {}, kod needs {value}",
                    got["parameters"][key]
                ));
            }
        }
    }
    let scope = &installed["conditions"]["ref_name"];
    if installed["target"] != "branch"
        || names(&scope["include"]) != names(&want["conditions"]["ref_name"]["include"])
        || names(&scope["exclude"]) != names(&want["conditions"]["ref_name"]["exclude"])
    {
        problems.push("it no longer applies to exactly the default branch".into());
    }
    if installed["bypass_actors"]
        .as_array()
        .is_some_and(|b| !b.is_empty())
    {
        problems.push("it lets someone bypass the gates".into());
    }
    if problems.is_empty() {
        return None;
    }
    // Rules kod doesn't generate stay; kod's own are replaced; the enforcement is kept.
    let mut merged: Vec<Value> = have
        .iter()
        .map(|r| {
            want_rules
                .iter()
                .find(|w| w["type"] == r["type"])
                .unwrap_or(r)
                .clone()
        })
        .collect();
    for w in &want_rules {
        if !have.iter().any(|r| r["type"] == w["type"]) {
            merged.push(w.clone());
        }
    }
    want["rules"] = Value::Array(merged);
    want["enforcement"] = installed["enforcement"].clone();
    Some(Finding {
        subject,
        problems,
        fix: Fix::Api {
            method: "PUT",
            path: format!("repos/{}/rulesets/{id}", e.repo),
            body: want,
        },
    })
}

/// The fix as a command a person can paste.
pub fn command(fix: &Fix) -> String {
    match fix {
        Fix::Api { method, path, body } => format!(
            "gh api -X {method} {path} --input - <<'EOF'\n{}\nEOF",
            serde_json::to_string_pretty(body).unwrap_or_default()
        ),
        Fix::Manual(text) => text.clone(),
    }
}

/// The tracker notice for `findings`; `None` when nothing drifted.
pub fn notice(repo: &str, findings: &[Finding]) -> Option<String> {
    if findings.is_empty() {
        return None;
    }
    let mut body = format!(
        "kod found protection settings on {repo} that no longer match what this version of kod \
         needs. kod can't change them itself: they need admin rights, which kod's App \
         deliberately doesn't have.\n\n**To fix them in one step**, run this on the kod host, \
         signed in to the GitHub CLI (`gh`) as a repository admin. It shows each change and asks \
         before making it:\n\n```sh\nkod-host drift --config <host config> --fix\n```\n\nOr run \
         the commands below yourself. kod checks again every few minutes and closes this issue \
         once the settings match.\n"
    );
    for f in findings {
        body.push_str(&format!("\n### {}\n\n", capitalize(&f.subject)));
        for p in &f.problems {
            body.push_str(&format!("- {}\n", capitalize(p)));
        }
        match &f.fix {
            Fix::Api { .. } => body.push_str(&format!("\n```sh\n{}\n```\n", command(&f.fix))),
            Fix::Manual(text) => body.push_str(&format!("\n{text}\n")),
        }
    }
    Some(body)
}

fn capitalize(s: &str) -> String {
    let mut c = s.chars();
    c.next()
        .map(|f| f.to_uppercase().chain(c).collect())
        .unwrap_or_default()
}

/// The advisory checks the gates configuration enforces, or `None` when it can't be read.
pub fn enforced(config: &FsConfig) -> Option<Vec<String>> {
    let bytes = std::fs::read(&config.paths.gates_config).ok()?;
    let gates: kod_gates::Config = serde_json::from_slice(&bytes).ok()?;
    Some(gates.enforce)
}

/// Reads the settings and compares them.
pub fn check(config: &FsConfig, api: &str) -> Result<Vec<Finding>> {
    let p = &config.github.product;
    let observed = crate::init::lookup::protection(
        api,
        config.github.app.app_id,
        &config.github.app.private_key,
        &p.repo,
        p.installation_id,
        p.guard_ruleset_id,
    )?;
    let enforce = enforced(config);
    Ok(detect(
        &Expected {
            repo: &p.repo,
            guard: p.guard_ruleset_id,
            enforce: enforce.as_deref(),
        },
        &observed,
    ))
}

/// Where the host posts its drift notice. Implemented by the GitHub tracker.
pub trait Notices: Send + Sync {
    fn notice(&self, body: Option<&str>) -> Result<kod_tracker::github::Noticed>;
}

impl Notices for kod_tracker::github::GitHub {
    fn notice(&self, body: Option<&str>) -> Result<kod_tracker::github::Noticed> {
        kod_tracker::github::GitHub::notice(
            self,
            LABEL,
            TITLE,
            body,
            "The protection settings match what kod needs again. Closing.",
        )
    }
}

/// One `serve` pass: read, compare, bring the notice in step, and audit any change to it.
pub fn step(
    repo: &str,
    audit_db: &std::path::Path,
    read: &dyn Fn() -> Result<Vec<Finding>>,
    notices: &dyn Notices,
) -> Result<Option<String>> {
    let findings = read()?;
    let body = notice(repo, &findings);
    let outcome = notices.notice(body.as_deref())?;
    use kod_tracker::github::Noticed;
    let (event, key) = match &outcome {
        Noticed::Unchanged => return Ok(None),
        Noticed::Opened(k) => ("opened", k),
        Noticed::Updated(k) => ("updated", k),
        Noticed::Closed(k) => ("closed", k),
    };
    let audit = kod_audit::AuditLog::open(audit_db)?;
    audit.append(
        kod_audit::RUN_AUDIT,
        &json!({"kind": "config_drift", "event": event, "notice": key, "repo": repo,
                "drifted": findings.iter().map(|f| &f.subject).collect::<Vec<_>>()}),
    )?;
    Ok(Some(format!("{event} {key}")))
}

/// Runs `step` every `interval` on its own thread until stopped. Errors go to stderr and the
/// next pass retries; nothing here can hold up the service.
pub struct Watcher(std::sync::Arc<std::sync::atomic::AtomicBool>);

impl Watcher {
    pub fn spawn(
        config: std::sync::Arc<FsConfig>,
        api: String,
        notices: std::sync::Arc<dyn Notices>,
        interval: std::time::Duration,
    ) -> Self {
        use std::sync::atomic::Ordering;
        let stop = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let s = stop.clone();
        std::thread::spawn(move || {
            while !s.load(Ordering::SeqCst) {
                match step(
                    &config.github.product.repo,
                    &config.paths.audit_db,
                    &|| check(&config, &api),
                    notices.as_ref(),
                ) {
                    Ok(Some(note)) => eprintln!("drift: {note}"),
                    Ok(None) => {}
                    Err(e) => eprintln!("drift: {}", kod_tool_gateway::scrub(&format!("{e:#}"))),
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

/// How `kod-host drift` reaches GitHub.
pub struct Options {
    pub api: String,
    /// The GitHub CLI, run with the person's own login to apply a fix.
    pub gh: PathBuf,
    /// Offer to apply each fix.
    pub fix: bool,
    /// Apply each fix without asking.
    pub yes: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            api: crate::init::GITHUB_API.into(),
            gh: "gh".into(),
            fix: false,
            yes: false,
        }
    }
}

/// `kod-host drift`: report drift, and with `fix` apply each fix after a yes. `Ok(true)` when
/// nothing has drifted by the end.
pub fn run(
    config: &FsConfig,
    options: &Options,
    mut input: impl BufRead,
    mut out: impl Write,
) -> Result<bool> {
    let repo = &config.github.product.repo;
    let findings = check(config, &options.api)?;
    if findings.is_empty() {
        writeln!(
            out,
            "No drift: {repo}'s protection settings match what kod needs."
        )?;
        return Ok(true);
    }
    for f in &findings {
        writeln!(out, "\n{}:", capitalize(&f.subject))?;
        for p in &f.problems {
            writeln!(out, "  - {p}")?;
        }
    }
    if !options.fix {
        for f in &findings {
            writeln!(out, "\nTo fix {}:\n{}", f.subject, command(&f.fix))?;
        }
        writeln!(
            out,
            "\nOr run this again with --fix to apply them with your own gh login."
        )?;
        return Ok(false);
    }
    let mut applied = 0;
    for f in &findings {
        let Fix::Api { method, path, body } = &f.fix else {
            writeln!(
                out,
                "\n{} needs you: {}",
                capitalize(&f.subject),
                command(&f.fix)
            )?;
            continue;
        };
        writeln!(out, "\nThe fix for {}:\n{}", f.subject, command(&f.fix))?;
        if !options.yes {
            write!(
                out,
                "Apply it now with the GitHub CLI, signed in as you? This changes {repo}'s settings. [y/N] "
            )?;
            out.flush()?;
            let mut answer = String::new();
            input.read_line(&mut answer)?;
            if !matches!(answer.trim(), "y" | "Y" | "yes" | "Yes") {
                writeln!(out, "Skipped.")?;
                continue;
            }
        }
        match gh(&options.gh, method, path, body) {
            Ok(()) => {
                applied += 1;
                writeln!(out, "Done.")?;
            }
            Err(why) => writeln!(
                out,
                "  ! Not changed: {why}\nRun the command above yourself (it needs admin rights on {repo})."
            )?,
        }
    }
    if applied == 0 {
        return Ok(false);
    }
    let left = check(config, &options.api)?;
    if left.is_empty() {
        writeln!(
            out,
            "\nNo drift left. kod closes its drift issue on its next check."
        )?;
        Ok(true)
    } else {
        writeln!(
            out,
            "\nStill drifted: {}.",
            left.iter()
                .map(|f| f.subject.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        )?;
        Ok(false)
    }
}

fn gh(program: &std::path::Path, method: &str, path: &str, body: &Value) -> Result<(), String> {
    let run = (|| -> Result<std::process::Output> {
        let mut child = std::process::Command::new(program)
            .args(["api", "-X", method, path, "--input", "-"])
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .spawn()?;
        child
            .stdin
            .take()
            .context("gh has no input")?
            .write_all(serde_json::to_string(body)?.as_bytes())?;
        Ok(child.wait_with_output()?)
    })();
    match run {
        Ok(o) if o.status.success() => Ok(()),
        Ok(o) => Err(String::from_utf8_lossy(&o.stderr)
            .lines()
            .next()
            .unwrap_or("gh failed")
            .chars()
            .take(200)
            .collect()),
        Err(_) => Err("gh could not be started (install it and run `gh auth login`)".into()),
    }
}

#[cfg(test)]
#[path = "drift_tests.rs"]
mod tests;
