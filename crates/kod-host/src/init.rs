//! `kod-host init` and `kod-host repo add`: set up the connected host configuration.
//!
//! The quick path (the default) asks only what has no safe default: the model, its API key, the
//! sandbox image and, if wanted now, the GitHub repository. Everything else (file locations,
//! limits, listeners, sandbox sizes) gets a working default, and generated files (keys,
//! `dispatcher.json`, `prices.json`, the default policy and mapping) are created. The repository's
//! ids are looked up on GitHub with the App key instead of being typed in. `--advanced` walks
//! through every value with its default shown. Run again on an existing file, init keeps every
//! value and asks only for what is still missing.
use crate::config::{FsConfig, project, strict_json};
use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    io::{BufRead, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Component, Path, PathBuf},
};
pub mod here;
pub mod lookup;
pub mod manifest;

const EXAMPLE: &str = include_str!("../../../config/connected.example.json");
const MAPPING: &str = include_str!("../../../registry/trackers/github.json");
pub const GITHUB_API: &str = "https://api.github.com";
pub const GITHUB_WEB: &str = "https://github.com";
const IMAGE_PLACEHOLDER: &str = "REQUIRED OWNER DIGEST";
/// The repository's default policy, installed when the policy directory is empty.
const POLICY: &[(&str, &str)] = &[
    ("agent.rego", include_str!("../../../policy/agent.rego")),
    (
        "compliance.json",
        include_str!("../../../policy/compliance.json"),
    ),
    (
        "compliance.rego",
        include_str!("../../../policy/compliance.rego"),
    ),
    (
        "delegation.json",
        include_str!("../../../policy/delegation.json"),
    ),
    (
        "delegation.rego",
        include_str!("../../../policy/delegation.rego"),
    ),
    ("humans.rego", include_str!("../../../policy/humans.rego")),
    ("kod.rego", include_str!("../../../policy/kod.rego")),
    ("people.json", include_str!("../../../policy/people.json")),
    ("publish.json", include_str!("../../../policy/publish.json")),
    ("routing.json", include_str!("../../../policy/routing.json")),
    (
        "subscription.json",
        include_str!("../../../policy/subscription.json"),
    ),
    ("teams.json", include_str!("../../../policy/teams.json")),
];

/// The models offered for the Anthropic API, newest first, with prices in micro-USD per million
/// tokens (input, output, cache write, cache read) as listed by Anthropic in November 2026.
const ANTHROPIC_MODELS: &[(&str, &str, [u64; 4])] = &[
    (
        "claude-opus-5-5",
        "Claude Opus 5.5: the default, strongest for coding agents",
        [4_000_000, 20_000_000, 5_000_000, 200_000],
    ),
    (
        "claude-sonnet-5-5",
        "Claude Sonnet 5.5: faster and cheaper",
        [2_000_000, 10_000_000, 2_500_000, 100_000],
    ),
    (
        "claude-haiku-5-5",
        "Claude Haiku 5.5: cheapest, for simple tasks",
        [100_000, 500_000, 125_000, 10_000],
    ),
    (
        "claude-fable-5-2",
        "Claude Fable 5.2: most capable, highest price",
        [8_000_000, 40_000_000, 10_000_000, 200_000],
    ),
];

/// Every file location in the config: JSON pointer, default place under the base directory, and
/// what the file is.
const LOCATIONS: &[(&str, &str, &str)] = &[
    (
        "/paths/dispatcher_db",
        "dispatcher.db",
        "Dispatcher database. serve creates it; its directory must be mode 0700.",
    ),
    (
        "/paths/audit_db",
        "audit.db",
        "Audit database. serve creates it; must differ from dispatcher_db.",
    ),
    (
        "/paths/policy_dir",
        "policy",
        "Policy directory (*.rego, *.json). The wizard installs the default policy.",
    ),
    (
        "/paths/run_root",
        "runs",
        "Per-run working directories (mode 0700).",
    ),
    (
        "/paths/mirror",
        "mirror",
        "Local mirror of the product repository.",
    ),
    (
        "/paths/approval_manifest",
        "snapshots/manifest.json",
        "Active approved-documents manifest (connected runbook, \"Stage and activate\").",
    ),
    (
        "/paths/gates_config",
        "gates.json",
        "Gates configuration, read by snapshot activate (gates runbook).",
    ),
    (
        "/paths/credential_dir",
        "credentials",
        "Where the host keeps its minted tracker token (mode 0700, apart from runs).",
    ),
    (
        "/dispatcher_config",
        "dispatcher.json",
        "Dispatcher config: repository, owner and backup logins. The wizard writes it.",
    ),
    (
        "/github/app/private_key",
        "secrets/app.pem",
        "The GitHub App's private key, mode 0600. The wizard copies it in.",
    ),
    (
        "/github/mapping",
        "github.json",
        "Tracker label mapping. The wizard installs the default one.",
    ),
    (
        "/github/webhook_secret_file",
        "secrets/webhook",
        "Webhook secret, used only with github.trigger \"webhook\". The wizard generates it.",
    ),
    (
        "/github/owner_key_file",
        "secrets/owner",
        "Owner key for signed kill/resume commands. The wizard generates it.",
    ),
    (
        "/model/api_key_file",
        "secrets/model",
        "Model provider API key, alone in the file, mode 0600.",
    ),
    (
        "/model/prices",
        "prices.json",
        "Model prices (micro-USD per million tokens). The wizard writes it.",
    ),
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Mode {
    /// Ask only what has no safe default.
    Quick,
    /// Show every value with its default.
    Advanced,
}

/// How a wizard run talks to the world.
pub struct Options {
    pub mode: Mode,
    /// GitHub's API root; tests point it at a local fixture.
    pub api: String,
    /// GitHub's web root, where the App-manifest form is posted.
    pub web: String,
    /// The GitHub CLI, run with the person's own login to create the guard ruleset.
    pub gh: PathBuf,
    /// Docker, used to find or build the sandbox image.
    pub docker: PathBuf,
    /// The kod source checkout, holding images/sandbox/Dockerfile and evals/VERSIONS.md.
    pub source: PathBuf,
    /// Whether input is a terminal, so pasted keys can be read without echo.
    pub terminal: bool,
    /// Sign in with ChatGPT's endpoints; tests point them at local fixtures.
    pub chatgpt: crate::chatgpt::Endpoints,
    /// Opens the ChatGPT sign-in URL.
    pub browser: fn(&str),
}
impl Options {
    pub fn new(mode: Mode) -> Self {
        Options {
            mode,
            api: GITHUB_API.into(),
            web: GITHUB_WEB.into(),
            gh: "gh".into(),
            docker: "docker".into(),
            source: Path::new(env!("CARGO_MANIFEST_DIR")).join("../.."),
            terminal: false,
            chatgpt: crate::chatgpt::Endpoints::default(),
            browser: crate::chatgpt::open_browser,
        }
    }
}

/// What the wizard creates after the config is written.
#[derive(Default)]
struct Plan {
    dispatcher: Option<Value>,
    prices: Option<Value>,
    /// The downloaded App key, copied to `github.app.private_key`.
    app_key: Option<PathBuf>,
    model_key: Option<Vec<u8>>,
}

struct Wizard<R, W> {
    input: R,
    out: W,
    /// Take a valid default without asking.
    quiet: bool,
    options: Options,
    /// Set when the target is a project file: it is written as its own part laid over this host
    /// file.
    project: Option<ProjectFiles>,
    /// Values a new config starts from, laid over the example.
    seed: Option<Value>,
}

/// A project file's host file.
struct ProjectFiles {
    host_file: PathBuf,
    /// The host file's content, or `None` when this run creates it.
    host: Option<Value>,
}

/// `kod-host init`. Returns whether the written file passed `kod-host check`.
pub fn run<R: BufRead, W: Write>(
    target: &Path,
    input: R,
    out: W,
    options: Options,
) -> Result<bool> {
    let target = std::path::absolute(target)?;
    let quiet = options.mode == Mode::Quick;
    Wizard {
        input,
        out,
        quiet,
        options,
        project: None,
        seed: None,
    }
    .init(&target)
}

/// `kod-host repo add`: connect (or replace) the GitHub repository in an existing config.
pub fn repo_add<R: BufRead, W: Write>(
    target: &Path,
    input: R,
    out: W,
    options: Options,
) -> Result<bool> {
    let target = std::path::absolute(target)?;
    let quiet = options.mode == Mode::Quick;
    Wizard {
        input,
        out,
        quiet,
        options,
        project: None,
        seed: None,
    }
    .repo_add(&target)
}

/// `kod-host chatgpt login` on a config that uses another provider: switch its model to the
/// ChatGPT plan. The old key and prices files are left as they are; the sign-in and the plan's
/// zero prices go to new files beside them, so switching back is a matter of editing the config.
pub fn chatgpt_switch<R: BufRead, W: Write>(
    target: &Path,
    input: R,
    out: W,
    options: Options,
) -> Result<bool> {
    let target = std::path::absolute(target)?;
    let quiet = options.mode == Mode::Quick;
    Wizard {
        input,
        out,
        quiet,
        options,
        project: None,
        seed: None,
    }
    .chatgpt_switch(&target)
}

/// `kod-host init` for the project of GitHub repository `repo`, whose file is `target`. A new
/// project starts from the host file `host_file` (created too when it doesn't exist yet), gets the
/// repository filled in and listeners no other project under `dir` uses.
pub fn project<R: BufRead, W: Write>(
    target: &Path,
    repo: &str,
    dir: &Path,
    input: R,
    out: W,
    options: Options,
) -> Result<bool> {
    let quiet = options.mode == Mode::Quick;
    let mut wizard = Wizard {
        input,
        out,
        quiet,
        options,
        project: None,
        seed: None,
    };
    wizard.prepare_project(target, repo, dir)?;
    wizard.init(target)
}

type Check<T> = Box<dyn Fn(&str) -> std::result::Result<T, String>>;

impl<R: BufRead, W: Write> Wizard<R, W> {
    fn say(&mut self, text: impl AsRef<str>) -> Result<()> {
        writeln!(self.out, "{}", text.as_ref())?;
        Ok(())
    }
    fn section(&mut self, title: &str, intro: &str) -> Result<()> {
        self.say(format!("\n== {title} =="))?;
        if !intro.is_empty() {
            self.say(intro)?;
        }
        Ok(())
    }
    fn line(&mut self) -> Result<String> {
        self.out.flush()?;
        let mut s = String::new();
        if self.input.read_line(&mut s)? == 0 {
            bail!("input ended before the wizard finished; nothing was written");
        }
        Ok(s.trim().to_string())
    }
    fn header(&mut self, key: &str, help: &str) -> Result<()> {
        writeln!(self.out, "\n{key}")?;
        for line in help.lines() {
            writeln!(self.out, "  {line}")?;
        }
        Ok(())
    }
    fn prompt(&mut self, default: Option<&str>) -> Result<()> {
        match default {
            Some(d) if !d.is_empty() => write!(self.out, "  [{d}] > ")?,
            _ => write!(self.out, "  > ")?,
        }
        Ok(())
    }
    /// A required value. Enter takes the default; in quick mode a valid default is taken unasked.
    fn ask<T>(
        &mut self,
        key: &str,
        help: &str,
        default: Option<String>,
        check: Check<T>,
    ) -> Result<T> {
        if let Some(v) = default
            .as_deref()
            .filter(|d| self.quiet && !d.is_empty())
            .and_then(|d| check(d).ok())
        {
            return Ok(v);
        }
        self.header(key, help)?;
        loop {
            self.prompt(default.as_deref())?;
            let mut answer = self.line()?;
            if answer.is_empty() {
                answer = default.clone().unwrap_or_default();
            }
            if answer.is_empty() {
                self.say("  ! A value is required.")?;
                continue;
            }
            match check(&answer) {
                Ok(v) => return Ok(v),
                Err(e) => self.say(format!("  ! {e}"))?,
            }
        }
    }
    /// An optional value: Enter keeps the default, `-` clears it. Quick mode takes the default.
    fn ask_optional<T>(
        &mut self,
        key: &str,
        help: &str,
        default: Option<String>,
        check: Check<T>,
    ) -> Result<Option<T>> {
        if self.quiet {
            return Ok(default.as_deref().and_then(|d| check(d).ok()));
        }
        self.ask_later(key, help, default, check)
    }
    /// Always asks; Enter with nothing shown, or `-`, means "later".
    fn ask_later<T>(
        &mut self,
        key: &str,
        help: &str,
        default: Option<String>,
        check: Check<T>,
    ) -> Result<Option<T>> {
        self.header(
            key,
            &format!("{help}\n(Enter keeps what is shown; - for none or later.)"),
        )?;
        loop {
            self.prompt(default.as_deref())?;
            let mut answer = self.line()?;
            if answer.is_empty() {
                answer = default.clone().unwrap_or_default();
            }
            if answer.is_empty() || answer == "-" {
                return Ok(None);
            }
            match check(&answer) {
                Ok(v) => return Ok(Some(v)),
                Err(e) => self.say(format!("  ! {e}"))?,
            }
        }
    }
    /// A yes/no question. Quick mode takes the default; `ask_yes` always asks.
    fn confirm(&mut self, question: &str, default: bool) -> Result<bool> {
        if self.quiet {
            return Ok(default);
        }
        self.ask_yes(question, default)
    }
    fn ask_yes(&mut self, question: &str, default: bool) -> Result<bool> {
        loop {
            write!(
                self.out,
                "\n{question} [{}] > ",
                if default { "Y/n" } else { "y/N" }
            )?;
            match self.line()?.to_ascii_lowercase().as_str() {
                "" => return Ok(default),
                "y" | "yes" => return Ok(true),
                "n" | "no" => return Ok(false),
                _ => self.say("  ! Answer y or n.")?,
            }
        }
    }
    /// Picks one of `choices` by number; Enter takes the first.
    fn choose(&mut self, key: &str, choices: &[String]) -> Result<usize> {
        writeln!(self.out, "\n{key}")?;
        for (i, c) in choices.iter().enumerate() {
            writeln!(self.out, "  {}) {c}", i + 1)?;
        }
        loop {
            write!(self.out, "  [1] > ")?;
            let answer = self.line()?;
            if answer.is_empty() {
                return Ok(0);
            }
            match answer.parse::<usize>() {
                Ok(n) if (1..=choices.len()).contains(&n) => return Ok(n - 1),
                _ => self.say(format!("  ! Pick a number from 1 to {}.", choices.len()))?,
            }
        }
    }
    /// Reads a pasted secret, without echo on a terminal. Empty means "later".
    fn secret(&mut self, key: &str, help: &str) -> Result<Option<Vec<u8>>> {
        self.header(key, help)?;
        write!(self.out, "  > ")?;
        self.out.flush()?;
        let echo = self.options.terminal.then(echo_off);
        let answer = self.line();
        if let Some(Some(saved)) = echo {
            restore_echo(&saved);
            writeln!(self.out)?;
        }
        let answer = answer?;
        Ok((!answer.is_empty()).then(|| answer.into_bytes()))
    }

    /// The config at `target`, or `None` when there is none yet. A project file comes back laid
    /// over its host file, and the wizard will write it back the same way.
    fn read_existing(&mut self, target: &Path) -> Result<Option<Value>> {
        let value = match std::fs::read(target) {
            Ok(bytes) => strict_json::<Value>(&bytes).with_context(|| {
                format!(
                    "{} is not valid JSON; fix it or move it aside first",
                    target.display()
                )
            })?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e).context(format!("cannot read {}", target.display())),
        };
        let Some(host_file) = project::host_of(&value)? else {
            return Ok(Some(value));
        };
        let host = strict_json::<Value>(
            &std::fs::read(&host_file)
                .with_context(|| format!("cannot read host file {}", host_file.display()))?,
        )
        .with_context(|| format!("host file {} is not valid JSON", host_file.display()))?;
        let combined = project::combine(&host_file, host.clone(), value)?;
        self.project = Some(ProjectFiles {
            host_file,
            host: Some(host),
        });
        Ok(Some(combined))
    }

    /// Set up a run on the project file `target` of `repo`: an existing file is read as usual; a
    /// new one starts from the host file under `dir` with the repository and free listeners.
    fn prepare_project(&mut self, target: &Path, repo: &str, dir: &Path) -> Result<()> {
        if target.exists() {
            return Ok(());
        }
        let host_file = dir.join("host.json");
        let host =
            match std::fs::read(&host_file) {
                Ok(bytes) => Some(strict_json::<Value>(&bytes).with_context(|| {
                    format!("host file {} is not valid JSON", host_file.display())
                })?),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
                Err(e) => return Err(e).context(format!("cannot read {}", host_file.display())),
            };
        let (ingress, gateway) = project::free_ports(dir);
        let example: Value = serde_json::from_str(EXAMPLE)?;
        let gateway_url = text(&example, "/networking/sandbox_gateway_url")
            .unwrap_or_default()
            .replace(":3001", &format!(":{gateway}"));
        let mut seed = host.clone().unwrap_or_else(|| json!({}));
        seed = project::merge(
            seed,
            json!({
                "github": {"product": {"repo": repo}},
                "networking": {
                    "ingress_listen": format!("127.0.0.1:{ingress}"),
                    "gateway_listen": format!("127.0.0.1:{gateway}"),
                    "sandbox_gateway_url": gateway_url,
                }
            }),
        );
        self.seed = Some(seed);
        self.project = Some(ProjectFiles { host_file, host });
        Ok(())
    }

    /// Write the config: whole for a single-file config; for a project, the host file when this
    /// run creates it, and the project file with its own settings and what differs from the host.
    fn write(&mut self, target: &Path, c: &Value) -> Result<()> {
        let pretty = |v: &Value| -> Result<String> { Ok(serde_json::to_string_pretty(v)? + "\n") };
        let Some(files) = &self.project else {
            return write_config(target, pretty(c)?.as_bytes());
        };
        let (host_part, project_part) = project::split(c);
        let host_file = files.host_file.clone();
        let own = match &files.host {
            Some(existing) => {
                let inherited = project::inherited(existing, &host_part);
                if !inherited.is_empty() {
                    bail!(
                        "{} sets {} which this project's config does not; the project would inherit {}. Nothing was written: add them to the project file by hand or remove them from the host file",
                        host_file.display(),
                        inherited.join(", "),
                        if inherited.len() == 1 { "it" } else { "them" }
                    );
                }
                // Filling in what the host file never had (the App, the agent's identity) updates
                // the host file; a value that really differs stays this project's own.
                let (fill, real) =
                    project::fills(existing, &project::overrides(existing, &host_part));
                let filled = project::leaves(&fill);
                if !filled.is_empty() {
                    let updated = project::merge(existing.clone(), fill);
                    write_config(&host_file, pretty(&updated)?.as_bytes())?;
                    self.say(format!(
                        "Updated host file {}: {}.",
                        host_file.display(),
                        filled.join(", ")
                    ))?;
                    self.project = Some(ProjectFiles {
                        host_file: host_file.clone(),
                        host: Some(updated),
                    });
                }
                project::merge(project_part, real)
            }
            None => {
                let parent = host_file.parent().context("host file has no directory")?;
                create_private_dirs(parent)?;
                write_config(&host_file, pretty(&host_part)?.as_bytes())?;
                self.say(format!(
                    "Wrote host file {} (mode 0600): the settings every project shares.",
                    host_file.display()
                ))?;
                self.project = Some(ProjectFiles {
                    host_file: host_file.clone(),
                    host: Some(host_part),
                });
                project_part
            }
        };
        let doc = project::merge(json!({ project::HOST_KEY: host_file }), own);
        write_config(target, pretty(&doc)?.as_bytes())
    }

    fn init(&mut self, target: &Path) -> Result<bool> {
        let existing = self.read_existing(target)?;
        let advanced = self.options.mode == Mode::Advanced;
        self.say("kod-host init: set up this host.")?;
        self.say(format!("Config file: {}", target.display()))?;
        match (&existing, advanced) {
            (Some(_), false) => self.say("The file exists: its values are kept, and only what is still missing is asked.")?,
            (Some(_), true) => self.say("The file exists: its values are the defaults; press Enter to keep each one.")?,
            (None, false) => self.say("Only a few questions; everything else gets a working default you can change later\nwith `kod-host init --advanced`. Nothing is written until you confirm.")?,
            (None, true) => self.say("Every value is shown with its default; press Enter to take it. Nothing is written\nuntil you confirm at the end.")?,
        }
        self.ensure_parent(target)?;
        let editing = existing.is_some();
        let example: Value = serde_json::from_str(EXAMPLE)?;
        let d = match (existing, self.seed.take()) {
            (Some(d), _) => d,
            (None, Some(seed)) => project::merge(example, seed),
            (None, None) => example,
        };
        let mut c = json!({});
        let mut plan = Plan::default();
        self.locations(&d, &mut c, editing, target)?;
        self.model(&d, &mut c, &mut plan)?;
        self.networking(&d, &mut c)?;
        self.sandbox(&d, &mut c)?;
        let connected = number(&d, "/github/product/repository_id").is_some();
        let github_files: Vec<(&str, Value)> = [
            "/github/app/private_key",
            "/github/mapping",
            "/github/webhook_secret_file",
            "/github/owner_key_file",
        ]
        .into_iter()
        .map(|p| (p, c.pointer(p).cloned().unwrap_or(Value::Null)))
        .collect();
        let connect = if connected {
            advanced
        } else {
            self.section(
                "GitHub repository",
                "kod opens pull requests through a GitHub App installed on your repository.",
            )?;
            self.ask_yes(
                "Connect a repository now? (You can also do it later with `kod-host repo add`.)",
                true,
            )?
        };
        if connect {
            self.github(&d, &mut c, &mut plan)?;
        } else {
            // Keep what is there (or the example's placeholders), with this run's file locations.
            put(&mut c, "/github", d["github"].clone());
            for (p, v) in github_files {
                put(&mut c, p, v);
            }
        }
        if advanced {
            let operators = operators(&c, &plan);
            self.acceptance(&d, &mut c, &operators)?;
        } else if d.get("acceptance").is_some_and(|a| !a.is_null()) {
            put(&mut c, "/acceptance", d["acceptance"].clone());
        }
        self.finish(target, &c, &plan)
    }

    fn repo_add(&mut self, target: &Path) -> Result<bool> {
        let Some(d) = self.read_existing(target)? else {
            bail!(
                "{} does not exist yet: run `kod-host init --config {0}` first",
                target.display()
            );
        };
        self.say("kod-host repo add: connect the GitHub repository this host works on.")?;
        if let Some(old) = text(&d, "/github/product/repo")
            .filter(|_| number(&d, "/github/product/repository_id").is_some())
        {
            self.say(format!(
                "This host serves one repository, and {old} is connected now."
            ))?;
            if !self.ask_yes(&format!("Replace {old}?"), false)? {
                self.say("Nothing was changed.")?;
                return Ok(false);
            }
        }
        let mut c = d.clone();
        let mut plan = Plan::default();
        self.github(&d, &mut c, &mut plan)?;
        self.finish(target, &c, &plan)
    }

    fn chatgpt_switch(&mut self, target: &Path) -> Result<bool> {
        let Some(d) = self.read_existing(target)? else {
            bail!(
                "{} does not exist yet: run `kod-host init --config {0}` and pick the ChatGPT plan",
                target.display()
            );
        };
        let provider = d["model"]["upstream"]
            .as_str()
            .unwrap_or("another provider");
        self.say(format!(
            "{} sends model requests to {provider}, not to a ChatGPT plan.",
            target.display()
        ))?;
        if !self.ask_yes("Switch it to your ChatGPT plan?", true)? {
            self.say("Nothing was changed.")?;
            return Ok(false);
        }
        let beside = |pointer: &str, name: &str| -> Result<PathBuf> {
            Ok(path(&d, pointer)
                .with_context(|| format!("the config has no {}", key(pointer)))?
                .with_file_name(name))
        };
        let key_path = beside("/model/api_key_file", "chatgpt.json")?;
        let prices_path = beside("/model/prices", "chatgpt-prices.json")?;
        let policy = path(&d, "/paths/policy_dir").unwrap_or_default();
        let mut c = d.clone();
        put(
            &mut c,
            "/model/api_key_file",
            json!(key_path.display().to_string()),
        );
        put(
            &mut c,
            "/model/prices",
            json!(prices_path.display().to_string()),
        );
        let mut plan = Plan::default();
        self.chatgpt(&mut c, &policy, &key_path, &prices_path, &mut plan)?;
        if prices_path.exists() {
            // A sign-in from an earlier switch: make sure the chosen model is priced.
            let id = c["model"]["selected_model"]
                .as_str()
                .unwrap_or_default()
                .to_string();
            let mut prices: Value = serde_json::from_slice(&std::fs::read(&prices_path)?)
                .with_context(|| format!("{} is not valid JSON", prices_path.display()))?;
            if prices.get(&id).is_none() {
                put(
                    &mut prices,
                    &format!("/{id}"),
                    json!({"input": 0, "output": 0, "cache_write": 0, "cache_read": 0}),
                );
                std::fs::write(&prices_path, serde_json::to_string_pretty(&prices)? + "\n")?;
            }
        }
        self.say(format!(
            "The old key and prices stay in {} and {}.",
            d["model"]["api_key_file"].as_str().unwrap_or_default(),
            d["model"]["prices"].as_str().unwrap_or_default()
        ))?;
        self.finish(target, &c, &plan)
    }

    /// Review, write, create the supporting files, list what is left, then check.
    fn finish(&mut self, target: &Path, c: &Value, plan: &Plan) -> Result<bool> {
        let text = serde_json::to_string_pretty(c)? + "\n";
        strict_json::<FsConfig>(text.as_bytes())
            .context("internal error: wizard built an unparsable config")?;
        self.say("\n== Review ==")?;
        if self.options.mode == Mode::Advanced {
            self.say(&text)?;
        } else {
            self.summary(c, plan)?;
        }
        if !self.ask_yes(&format!("Write this to {}?", target.display()), true)? {
            self.say("Nothing was written.")?;
            return Ok(false);
        }
        self.write(target, c)?;
        self.say(format!("Wrote {} (mode 0600).", target.display()))?;
        if self.project.is_none()
            && let Some(tip) = remember_tip(target)
        {
            self.say(tip)?;
        }
        self.directories(c)?;
        let notes = self.generate(c, plan)?;
        self.first_snapshot(target)?;
        let todo = self.missing(c)?;
        for note in notes {
            self.say(note)?;
        }
        self.say("\n== kod-host check ==")?;
        match FsConfig::load(target) {
            Ok(_) => {
                self.say("configuration valid")?;
                Ok(true)
            }
            Err(e) => {
                let config = target.display();
                if number(c, "/github/product/repository_id").is_none() {
                    self.say(format!("Not ready yet: no repository is connected. Next: kod-host repo add --config {config}"))?;
                } else if !digest_ok(c) {
                    self.say(format!("Not ready yet: the sandbox image is not set. Run kod-host init --config {config} again on a machine with docker, from a kod checkout, and answer yes to build it."))?;
                } else if todo {
                    self.say(format!("Not ready yet ({e:#}). Supply the items above, then run kod-host check --config {config}."))?;
                } else {
                    self.say(format!("not valid yet: {e:#}\nFix it, then run kod-host check --config {config}, or kod-host init --advanced --config {config} to change answers."))?;
                }
                Ok(false)
            }
        }
    }

    fn summary(&mut self, c: &Value, plan: &Plan) -> Result<()> {
        let base = path(c, "/paths/dispatcher_db")
            .and_then(|p| p.parent().map(Path::to_path_buf))
            .unwrap_or_default();
        let key = if plan.model_key.is_some()
            || path(c, "/model/api_key_file").is_some_and(|p| p.exists())
        {
            if c["model"]["provider"] == "chatgpt" {
                "signed in to ChatGPT"
            } else {
                "key saved"
            }
        } else if c["model"]["provider"] == "chatgpt" {
            "ChatGPT sign-in to do later"
        } else {
            "key to add later"
        };
        let image = c["sandbox"]["agent_image"].as_str().unwrap_or_default();
        let repo = if number(c, "/github/product/repository_id").is_some() {
            format!(
                "{} (App {}, installation {})",
                c["github"]["product"]["repo"].as_str().unwrap_or_default(),
                c["github"]["app"]["app_id"],
                c["github"]["product"]["installation_id"]
            )
        } else {
            "not connected yet".into()
        };
        let m = &c["model"];
        let cost = m["run_max_cost_micro_usd"].as_u64().unwrap_or(0) as f64 / 1e6;
        for (label, value) in [
            ("Files", format!("under {}", base.display())),
            (
                "Model",
                format!(
                    "{} at {} ({key})",
                    m["selected_model"].as_str().unwrap_or_default(),
                    m["upstream"].as_str().unwrap_or_default()
                ),
            ),
            (
                "Sandbox image",
                if digest_ok(c) {
                    image.to_string()
                } else {
                    "not set yet".into()
                },
            ),
            ("Repository", repo),
            (
                "Per-run limits",
                format!(
                    "{} model requests, {} tokens, ${cost:.2}",
                    m["max_requests"], m["run_max_tokens"]
                ),
            ),
            (
                "Listeners",
                format!(
                    "{} {}, sandbox gateway {}",
                    if c["github"]["trigger"] == "webhook" {
                        "webhooks and commands"
                    } else {
                        "commands (events are polled)"
                    },
                    c["networking"]["ingress_listen"]
                        .as_str()
                        .unwrap_or_default(),
                    c["networking"]["gateway_listen"]
                        .as_str()
                        .unwrap_or_default()
                ),
            ),
        ] {
            self.say(format!("  {label:<15} {value}"))?;
        }
        self.say(
            "  Everything else uses defaults; `kod-host init --advanced` shows and changes them.",
        )
    }

    /// The config's own directory must exist before the questions, so answers are never lost.
    fn ensure_parent(&mut self, target: &Path) -> Result<()> {
        let parent = target.parent().context("config path has no directory")?;
        if parent.exists() {
            return Ok(());
        }
        if !self.ask_yes(
            &format!(
                "{} does not exist. Create it (mode 0700)?",
                parent.display()
            ),
            true,
        )? {
            bail!("{} does not exist; nothing was written", parent.display());
        }
        create_private_dirs(parent).map_err(|e| {
            anyhow::anyhow!(
                "cannot create {}: {e}. Create it yourself, for example `sudo install -d -m 700 -o $(id -un) {}`, then run init again",
                parent.display(),
                parent.display()
            )
        })
    }

    fn locations(&mut self, d: &Value, c: &mut Value, editing: bool, target: &Path) -> Result<()> {
        if !self.quiet {
            self.section(
                "File locations",
                "kod keeps its databases, secrets and supporting files in one directory tree.\nSecrets are files: the config holds their paths, never their values.",
            )?;
        }
        let current: Option<Vec<String>> = LOCATIONS.iter().map(|(p, _, _)| text(d, p)).collect();
        let proposed: Vec<String> = if let Some(current) = current.filter(|_| editing) {
            current
        } else {
            let base: String = self.ask(
                "Base directory",
                "One directory for everything kod keeps on this host; each file below gets a default place in it.\nNo part of the path may be a symlink (on macOS, /tmp and /var are).",
                target.parent().map(|p| p.display().to_string()),
                Box::new(absolute),
            )?;
            // A project's shared files live beside its host file, and keep the host's places.
            let host = self.project.as_ref().map(|f| {
                let dir = f
                    .host_file
                    .parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_default();
                (dir, f.host.clone())
            });
            LOCATIONS
                .iter()
                .map(|(pointer, leaf, _)| match &host {
                    Some((_, Some(h)))
                        if h.pointer(pointer).is_some() && !project::project_only(pointer) =>
                    {
                        text(d, pointer).unwrap_or_default()
                    }
                    Some((dir, _)) if !project::project_only(pointer) => {
                        dir.join(leaf).display().to_string()
                    }
                    _ => Path::new(&base).join(leaf).display().to_string(),
                })
                .collect()
        };
        if !self.quiet {
            self.say("")?;
            for ((pointer, _, _), path) in LOCATIONS.iter().zip(&proposed) {
                self.say(format!("  {:<28} {path}", key(pointer)))?;
            }
        }
        let keep = self.confirm("Use these locations?", true)?;
        for ((pointer, _, help), path) in LOCATIONS.iter().zip(proposed) {
            let value = if keep {
                path
            } else {
                self.ask(key(pointer), help, Some(path), Box::new(absolute))?
            };
            put(c, pointer, json!(value));
        }
        Ok(())
    }

    /// Owner and backup, from dispatcher.json or asked. Returns them and plans dispatcher.json.
    fn operators(
        &mut self,
        c: &Value,
        plan: &mut Plan,
        repo: &str,
    ) -> Result<(String, Option<String>)> {
        let dispatcher_path = PathBuf::from(text(c, "/dispatcher_config").unwrap_or_default());
        let parsed = std::fs::read_to_string(&dispatcher_path)
            .ok()
            .and_then(|t| kod_dispatcher::config::Config::parse(&t).ok());
        if let Some(dc) = parsed {
            if dc.repo != repo {
                plan.dispatcher =
                    Some(json!({"repo": repo, "owner": dc.owner, "backup": dc.backup}));
            }
            return Ok((dc.owner, dc.backup));
        }
        let repo_owner = repo.split_once('/').map(|(o, _)| o.to_string());
        let quiet = std::mem::replace(&mut self.quiet, false);
        let owner: String = self.ask(
            "Your GitHub login (the owner)",
            "The person who controls this host: can kill and resume it, and approves its work.",
            repo_owner,
            Box::new(login),
        )?;
        self.quiet = quiet;
        let backup: Option<String> = self.ask_optional(
            "Backup operator's GitHub login",
            "Someone who can also kill and resume the host.",
            None,
            Box::new(login),
        )?;
        plan.dispatcher = Some(json!({"repo": repo, "owner": owner, "backup": backup}));
        Ok((owner, backup))
    }

    fn github(&mut self, d: &Value, c: &mut Value, plan: &mut Plan) -> Result<()> {
        self.section(
            "GitHub repository",
            "kod opens pull requests through a GitHub App installed on the repository. The wizard can create\nthe App for you, or you give the App ID and private key (.pem) of one you made (docs/github-app-setup.md).",
        )?;
        let quiet = std::mem::replace(&mut self.quiet, false);
        let repo: String = self.ask(
            "Repository",
            "The repository kod works on, as owner/name.",
            text(d, "/github/product/repo"),
            Box::new(repo),
        )?;
        let dest = path(c, "/github/app/private_key").unwrap_or_default();
        let created = if number(d, "/github/app/app_id").is_none()
            && !dest.exists()
            && self.ask_yes(
                "Create kod's GitHub App now, in your browser? (n if you already made one by hand)",
                true,
            )? {
            Some(self.create_app(&repo, &dest)?)
        } else {
            None
        };
        let app_id: u64 = match &created {
            Some(app) => app.id,
            None => self.ask(
                "App ID",
                "Shown at the top of the App's settings page on GitHub.",
                number(d, "/github/app/app_id"),
                Box::new(positive),
            )?,
        };
        let key = if dest.exists() {
            dest.clone()
        } else {
            let source: String = self.ask(
                "App private key",
                &format!(
                    "The .pem file you downloaded from the App's settings. It is copied to {}.",
                    dest.display()
                ),
                None,
                Box::new(|s| {
                    let p = expand_home(s);
                    if p.is_file() {
                        Ok(p.display().to_string())
                    } else {
                        Err(format!("no file at {}", p.display()))
                    }
                }),
            )?;
            plan.app_key = Some(PathBuf::from(&source));
            PathBuf::from(source)
        };
        let found = self.look_up(app_id, &key, &repo)?;
        self.quiet = quiet;

        let installation_id = self.ask(
            "Installation id",
            "The App installation on the repository: on GitHub, Settings > Applications (or the org's Settings >\nGitHub Apps), Configure next to the App; the number at the end of the URL.",
            found.installation_id.map(|n| n.to_string()).or(number(d, "/github/product/installation_id")),
            Box::new(positive),
        )?;
        let repository_id = self.ask(
            "Repository id",
            &format!("The numeric id: gh api repos/{repo} --jq .id"),
            found
                .repository_id
                .map(|n| n.to_string())
                .or(number(d, "/github/product/repository_id")),
            Box::new(positive),
        )?;
        let base_branch: String = self.ask(
            "Base branch",
            "The branch pull requests target.",
            found
                .default_branch
                .clone()
                .or(text(d, "/github/product/base_branch"))
                .or(Some("main".into())),
            Box::new(nonempty),
        )?;
        let guard = self.guard(d, &repo, &found)?;
        let bot = self.ask(
            "App bot user id",
            "gh api 'users/APP-SLUG[bot]' --jq .id  (APP-SLUG is the App's name in its URL)",
            found
                .bot_user_id
                .map(|n| n.to_string())
                .or(number(d, "/github/product/bot_user_id")),
            Box::new(positive),
        )?;
        let same = self.confirm(
            &format!("Are tickets filed as issues in {repo} too?"),
            text(d, "/github/tracker/repo").is_none_or(|t| t == repo),
        )?;
        let (tracker, tracker_repository_id, tracker_installation_id) = if same {
            (repo.clone(), repository_id, installation_id)
        } else {
            let quiet = std::mem::replace(&mut self.quiet, false);
            let tracker: String = self.ask(
                "Tracker repository",
                "The repository whose issues are the tickets, as owner/name. The App must be installed there too.",
                text(d, "/github/tracker/repo").filter(|t| *t != repo),
                Box::new(self::repo),
            )?;
            let found = self.look_up(app_id, &key, &tracker)?;
            self.quiet = quiet;
            let id = self.ask(
                "Tracker repository id",
                &format!("gh api repos/{tracker} --jq .id"),
                found
                    .repository_id
                    .map(|n| n.to_string())
                    .or(number(d, "/github/tracker_repository_id")),
                Box::new(positive),
            )?;
            let installation = self.ask(
                "Tracker installation id",
                "The App installation on the tracker repository.",
                found
                    .installation_id
                    .map(|n| n.to_string())
                    .or(number(d, "/github/tracker_installation_id")),
                Box::new(positive),
            )?;
            (tracker, id, installation)
        };
        let slug = found.slug.clone().unwrap_or("kod".into());
        let agent_name: String = self.ask(
            "Commit author name",
            "The git author name on the agent's commits.",
            text(d, "/github/agent_name").or(Some(format!("{slug}[bot]"))),
            Box::new(single_line),
        )?;
        let agent_email: String = self.ask(
            "Commit author email",
            "The git author email on the agent's commits; this form makes GitHub show the App as author.",
            text(d, "/github/agent_email").or(Some(format!("{bot}+{slug}[bot]@users.noreply.github.com"))),
            Box::new(email),
        )?;
        let (_, backup) = self.operators(c, plan, &repo)?;
        let backup_key = match &backup {
            None => Value::Null,
            Some(b) => {
                let fallback = Path::new(&text(c, "/github/owner_key_file").unwrap_or_default())
                    .with_file_name("backup")
                    .display()
                    .to_string();
                json!(self.ask::<String>(
                    "Backup key file",
                    &format!("Key file for {b}'s signed commands. The wizard generates it."),
                    text(d, "/github/backup_key_file").or(Some(fallback)),
                    Box::new(absolute),
                )?)
            }
        };
        put(
            c,
            "/github/product",
            json!({"repo": repo, "repository_id": repository_id, "installation_id": installation_id, "base_branch": base_branch, "guard_ruleset_id": guard, "bot_user_id": bot}),
        );
        put(c, "/github/app/app_id", json!(app_id));
        put(
            c,
            "/github/tracker",
            json!({"repo": tracker, "comment_author_id": bot}),
        );
        put(
            c,
            "/github/tracker_repository_id",
            json!(tracker_repository_id),
        );
        put(
            c,
            "/github/tracker_installation_id",
            json!(tracker_installation_id),
        );
        put(c, "/github/backup_key_file", backup_key);
        put(c, "/github/agent_name", json!(agent_name));
        put(c, "/github/agent_email", json!(agent_email));
        for (pointer, absent) in [
            ("/github/trigger", json!("poll")),
            ("/github/poll_seconds", json!(20)),
        ] {
            put(c, pointer, d.pointer(pointer).cloned().unwrap_or(absent));
        }
        if let Some(acceptance) = c.get_mut("acceptance").filter(|a| a.is_object()) {
            acceptance["disposable_repo"] = json!(repo);
        }
        Ok(())
    }

    /// Creates the App through GitHub's manifest flow, saves its key at `dest` and waits until
    /// it is installed on `repo`.
    fn create_app(&mut self, repo: &str, dest: &Path) -> Result<manifest::Created> {
        let (owner, name) = repo.split_once('/').context("repository is owner/name")?;
        let org = manifest::is_org(&self.options.api, owner).then_some(owner);
        // App names are global on GitHub and at most 34 characters; GitHub's page lets you edit it.
        let app_name: String = format!("kod-{owner}-{name}").chars().take(34).collect();
        let page = manifest::Page::start(&self.options.web, org, repo, &app_name)?;
        let port = page
            .url
            .trim_end_matches('/')
            .rsplit(':')
            .next()
            .unwrap_or_default()
            .to_string();
        self.say(format!(
            "\nOpen {} in a browser on this computer. On a remote host, first run\n  ssh -L {port}:127.0.0.1:{port} <this host>\nand open it on your own machine. GitHub shows the App's name ({app_name}); change it if GitHub\nsays it is taken, then click \"Create GitHub App\". The App gets only what kod needs: contents, pull\nrequests and issues (read and write), and no webhook.",
            page.url
        ))?;
        let mut code = None;
        for _ in 0..5 {
            write!(
                self.out,
                "\nPress Enter when the page says the App is created. If it did not load, paste the address\nyour browser ended on. > "
            )?;
            let answer = self.line()?;
            code = page
                .code()
                .or_else(|| manifest::pasted_code(&answer, &page.state));
            if code.is_some() {
                break;
            }
            self.say("  ! GitHub has not sent the App back yet.")?;
        }
        let code =
            code.context("GitHub never sent the new App back; run `kod-host repo add` again")?;
        let app = manifest::convert(&self.options.api, &code)?;
        if let Some(parent) = dest.parent() {
            create_private_dirs(parent)?;
        }
        create_private_file(dest, app.pem.as_bytes())
            .with_context(|| format!("saving the App's private key to {}", dest.display()))?;
        self.say(format!(
            "Created {} (App ID {}). Its private key is saved to {} (mode 0600) now,\nbecause GitHub hands it over only once.",
            app.slug,
            app.id,
            dest.display()
        ))?;
        self.say(format!(
            "\nNow install it on {repo}: open {}/installations/new, choose \"Only select repositories\",\npick {repo} and click Install.",
            app.html_url.trim_end_matches('/')
        ))?;
        while !self.ask_yes(&format!("Installed on {repo}?"), true)? {}
        Ok(app)
    }

    /// Looks the repository's ids up with the App key, after one yes.
    fn look_up(&mut self, app_id: u64, key: &Path, repo: &str) -> Result<lookup::Found> {
        if !self.ask_yes(
            &format!("Look up {repo}'s ids on GitHub with the App key? This makes a read-only token for {repo}\nand revokes it right after; nothing on GitHub changes."),
            true,
        )? {
            return Ok(lookup::Found::default());
        }
        let (found, problems) = lookup::lookup(&self.options.api, app_id, key, repo);
        let shown = |v: Option<String>| v.unwrap_or("not found".into());
        self.say(format!(
            "  installation {}, repository id {}, base branch {}, bot user {}",
            shown(found.installation_id.map(|n| n.to_string())),
            shown(found.repository_id.map(|n| n.to_string())),
            shown(found.default_branch.clone()),
            shown(found.bot_user_id.map(|n| n.to_string())),
        ))?;
        for p in problems {
            self.say(format!("  ! {p}"))?;
        }
        Ok(found)
    }

    fn guard(&mut self, d: &Value, repo: &str, found: &lookup::Found) -> Result<u64> {
        let rulesets = found.rulesets.clone().unwrap_or_default();
        let listed = rulesets
            .iter()
            .map(|(id, name)| format!("{id} ({name})"))
            .collect::<Vec<_>>()
            .join(", ");
        let help = format!(
            "The ruleset that protects every branch except agent/* (docs/tool-gateway-runbook.md explains\nexactly what it must contain). {}",
            if rulesets.is_empty() {
                format!(
                    "List them: gh api repos/{repo}/rulesets --jq '.[] | \"\\(.id) \\(.name)\"'"
                )
            } else {
                format!("Active branch rulesets on {repo}: {listed}")
            }
        );
        let default = number(d, "/github/product/guard_ruleset_id")
            .or((rulesets.len() == 1).then(|| rulesets[0].0.to_string()));
        // The lookup listed the rulesets and there are none: offer to make the guard.
        if default.is_none()
            && found.rulesets.as_ref().is_some_and(Vec::is_empty)
            && let Some(id) = self.create_guard(repo)?
        {
            return Ok(id);
        }
        if default.is_none() {
            let quiet = std::mem::replace(&mut self.quiet, false);
            let id = self.ask_later(
                "Guard ruleset id",
                &format!("{help}\nIf it does not exist yet, press Enter and add it later."),
                None,
                Box::new(positive),
            )?;
            self.quiet = quiet;
            return Ok(id.unwrap_or(0));
        }
        self.ask("Guard ruleset id", &help, default, Box::new(positive))
    }

    /// Creates the guard ruleset with the person's own `gh` login, after a yes. The App never
    /// gets the administration permission this needs. Returns the new id, or `None` after
    /// printing the command to run by hand.
    fn create_guard(&mut self, repo: &str) -> Result<Option<u64>> {
        let body = serde_json::to_string_pretty(&guard_ruleset())?;
        let by_hand = format!(
            "  gh api -X POST repos/{repo}/rulesets --input - --jq .id <<'EOF'\n{body}\nEOF"
        );
        self.say(format!(
            "\n{repo} has no branch ruleset yet. kod needs one that protects every branch except agent/*,\nand refuses to run without it. Note: on a personal repository nobody, you included, can then\npush to other branches directly; change them through pull requests or by editing the ruleset."
        ))?;
        if !self.ask_yes(
            &format!("Create it now with the GitHub CLI (gh), signed in as you? This changes {repo}'s settings."),
            true,
        )? {
            self.say(format!("To create it later, run:\n{by_hand}\nthen run `kod-host repo add` again."))?;
            return Ok(None);
        }
        let run = (|| -> Result<std::process::Output> {
            let mut child = std::process::Command::new(&self.options.gh)
                .args([
                    "api",
                    "-X",
                    "POST",
                    &format!("repos/{repo}/rulesets"),
                    "--input",
                    "-",
                    "--jq",
                    ".id",
                ])
                .stdin(std::process::Stdio::piped())
                .stdout(std::process::Stdio::piped())
                .stderr(std::process::Stdio::piped())
                .spawn()?;
            child
                .stdin
                .take()
                .context("gh has no input")?
                .write_all(body.as_bytes())?;
            Ok(child.wait_with_output()?)
        })();
        let id = match &run {
            Ok(out) if out.status.success() => String::from_utf8_lossy(&out.stdout)
                .trim()
                .parse::<u64>()
                .ok()
                .filter(|id| *id > 0),
            _ => None,
        };
        match id {
            Some(id) => {
                self.say(format!("Created the guard ruleset (id {id}) on {repo}."))?;
                Ok(Some(id))
            }
            None => {
                let why = match &run {
                    Err(_) => {
                        "gh could not be started (install it and run `gh auth login`)".to_string()
                    }
                    Ok(out) => String::from_utf8_lossy(&out.stderr)
                        .lines()
                        .next()
                        .unwrap_or("gh failed")
                        .chars()
                        .take(200)
                        .collect(),
                };
                self.say(format!(
                    "  ! The ruleset was not created: {why}\nRun this yourself (it needs admin rights on {repo}):\n{by_hand}"
                ))?;
                Ok(None)
            }
        }
    }

    /// Offers to build the sandbox image here with docker, and returns its local image id.
    /// `None` when docker or the kod source is missing, the person says no, or the build fails.
    fn build_image(&mut self) -> Result<Option<String>> {
        let docker = self.options.docker.clone();
        let source = self.options.source.clone();
        let dockerfile = source.join("images/sandbox/Dockerfile");
        let has_docker = std::process::Command::new(&docker)
            .args(["version", "--format", "{{.Server.Version}}"])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .status()
            .is_ok_and(|s| s.success());
        if !has_docker || !dockerfile.is_file() {
            self.say(if has_docker {
                "kod runs each task in a Docker container, built from images/sandbox/Dockerfile in the kod\nsource. Run kod-host init from a kod checkout to have it built."
            } else {
                "kod runs each task in a Docker container, and docker is not running here. Install or start\ndocker, then run kod-host init again to have the image built."
            })?;
            return Ok(None);
        }
        self.say(
            "kod runs each task in a Docker container. Its image is not on this machine yet.",
        )?;
        if !self.ask_yes(
            "Build it now with docker? The first build takes several minutes.",
            true,
        )? {
            return Ok(None);
        }
        let iid = std::env::temp_dir().join(format!("kod-sandbox-{}.iid", random_hex()?));
        let mut cmd = std::process::Command::new(&docker);
        cmd.args(["build", "-t", IMAGE_NAMES[0], "--iidfile"])
            .arg(&iid);
        for arg in build_args(&source) {
            cmd.args(["--build-arg", &arg]);
        }
        cmd.arg("-f").arg(&dockerfile).arg(&source);
        self.say(format!(
            "Building {} (docker's output follows)...",
            IMAGE_NAMES[0]
        ))?;
        // Docker's progress goes straight to the terminal, not into the wizard's transcript.
        let status = cmd
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::inherit())
            .stderr(std::process::Stdio::inherit())
            .status();
        let id = std::fs::read_to_string(&iid).ok();
        let _ = std::fs::remove_file(&iid);
        match (status, id.map(|s| s.trim().to_string())) {
            (Ok(s), Some(id)) if s.success() && digest(&id).is_ok() => {
                self.say(format!("Built the sandbox image: {id}"))?;
                Ok(Some(id))
            }
            _ => {
                self.say("  ! The build did not finish. Fix what docker reported, then run kod-host init again.")?;
                Ok(None)
            }
        }
    }

    /// On a connected host with no approved documents yet, offers to approve and activate the
    /// first one: the scope note (what the repo is for and what kod may change), the person's own
    /// file or a starter written for them to edit. It is the starting requirements, not a design:
    /// requirements and the domain model are approved before any technical design.
    /// Anything that goes wrong is said and left to `kod-host snapshot stage` and `activate`.
    fn first_snapshot(&mut self, target: &Path) -> Result<()> {
        let Ok(config) = FsConfig::load_for_snapshot(target) else {
            return Ok(());
        };
        let active = config.paths.approval_manifest.clone();
        if active.exists() {
            return Ok(());
        }
        let Some(dir) = active.parent().map(Path::to_path_buf) else {
            return Ok(());
        };
        let people: Value = serde_json::from_slice(
            &std::fs::read(config.paths.policy_dir.join("people.json")).unwrap_or_default(),
        )
        .unwrap_or(Value::Null);
        let Some(owner) = people["owner"].as_str().map(String::from) else {
            return Ok(());
        };
        let repo = config.github.product.repo.clone();
        self.section(
            "Approved documents",
            "kod works only from documents you have approved; a run reads them and nothing else.\nThe first is a scope note: what the repository is for and what kod may change. The\nrequirements, domain model and design come later, drafted by kod for you to approve.\nThis host has none yet.",
        )?;
        if !self.ask_yes("Add the first one now?", true)? {
            return Ok(());
        }
        let starter = target
            .parent()
            .map(|p| p.join("scope.md"))
            .unwrap_or_else(|| PathBuf::from("scope.md"));
        let file: PathBuf = self.ask(
            "Scope note",
            &format!(
                "A text file describing {repo} and what kod may change there.\nEnter writes a short starter at {} that you can edit later.",
                starter.display()
            ),
            Some(starter.display().to_string()),
            Box::new(|s: &str| Ok(expand_home(s.trim()))),
        )?;
        if file == starter && !file.exists() {
            self.say(
                "Four questions for the starter, in a sentence or two each. kod drafts the brief\nand domain model from them; Enter leaves one for you to fill in later.",
            )?;
            let mut intent = vec![];
            for (heading, question) in [
                (
                    "What it is for",
                    format!("What is {repo} for, and who uses it?"),
                ),
                (
                    "First goal",
                    "What should kod help achieve first?".to_string(),
                ),
                ("Off-limits", "What must kod never change?".to_string()),
                (
                    "Constraints",
                    "What must kod respect: languages, platforms, rules, deadlines?".to_string(),
                ),
            ] {
                let answer = self.ask_later(
                    heading,
                    &question,
                    None,
                    Box::new(|s: &str| Ok(s.trim().to_string())),
                )?;
                intent.push((heading, answer.unwrap_or_else(|| "Not stated yet.".into())));
            }
            let intent: String = intent
                .iter()
                .map(|(h, a)| format!("## {h}\n\n{a}\n\n"))
                .collect();
            let text = format!(
                "# {repo}: scope for kod\n\n{intent}## What kod may do\n\nkod may work on issues in {repo} that a maintainer labels for it. It pushes only to\nagent/* branches and opens draft pull requests; a person reviews and merges every change.\n\nIn scope: small, self-contained changes that an issue describes, with tests.\nOut of scope: secrets and credentials, CI and release configuration, and anything the issue\ndoes not ask for.\n\nEdit this file whenever the answers above change, then stage it again with kod-host snapshot\nstage --doc scope=FILE and kod-host snapshot activate. It is not a design: kod drafts the\nrequirements, domain model and design from it for you to approve.\n"
            );
            create_private_file(&file, text.as_bytes())?;
            self.say(format!("Wrote the starter {}.", file.display()))?;
        }
        if !file.is_file() {
            self.say(format!(
                "  ! {} is not a file; add a document later with kod-host snapshot stage.",
                file.display()
            ))?;
            return Ok(());
        }
        if !self.ask_yes(
            &format!(
                "Do you, {owner}, approve {} as the scope kod works from? Your yes is recorded as the sign-off.",
                file.display()
            ),
            true,
        )? {
            return Ok(());
        }
        let at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
        let out = dir.join(format!("staged-{}", at.replace([':', '-'], "")));
        let result = (|| -> Result<()> {
            if !dir.exists() {
                std::fs::create_dir_all(&dir)?;
                std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
            }
            let manifest = crate::snapshot::stage(
                &config,
                &out,
                &[crate::snapshot::Doc {
                    link: "scope".into(),
                    file: file.clone(),
                }],
                &crate::snapshot::Approval {
                    reference: format!("kod-host init, confirmed by {owner} at {at}"),
                    by: Some(owner.clone()),
                    class: None,
                    at: at.clone(),
                    breaking: false,
                },
            )?;
            let (api, app, key, installation) = (
                self.options.api.clone(),
                config.github.app.app_id,
                config.github.app.private_key.clone(),
                config.github.product.installation_id,
            );
            crate::records::activate_with(&config, &manifest, &|| {
                lookup::open_run_heads(&api, app, &key, &repo, installation)
            })
        })();
        match result {
            Ok(()) => {
                self.say(format!(
                    "Approved and activated {} as kod's scope note.",
                    file.display()
                ))?;
                self.bootstrap_tickets(&config, &repo)
            }
            Err(e) => self.say(format!(
                "  ! It was not activated: {e:#}\n  Try again with: kod-host snapshot stage --config {0} --out DIR --doc scope={1} --approval-ref REF,\n  then kod-host snapshot activate --config {0} --manifest DIR/manifest.json",
                target.display(),
                file.display()
            )),
        }
    }

    /// Asks the host to file the two bootstrap tickets; it does so once it runs.
    fn bootstrap_tickets(&mut self, config: &FsConfig, repo: &str) -> Result<()> {
        if !self.ask_yes(
            "Have kod file its two bootstrap tickets: the requirements and domain model, then the design?",
            true,
        )? {
            return Ok(());
        }
        crate::bootstrap::request_tickets(config)?;
        self.say(format!(
            "kod files them in {repo} when the host next starts. Add the trigger label to the first to start it.\nWhen you approve and merge its pull request, kod approves the brief and domain model itself;\nthen label the second, which kod refuses to start before that."
        ))
    }

    fn model(&mut self, d: &Value, c: &mut Value, plan: &mut Plan) -> Result<()> {
        let prices_path = PathBuf::from(text(c, "/model/prices").unwrap_or_default());
        let key_path = PathBuf::from(text(c, "/model/api_key_file").unwrap_or_default());
        let mut d = d.clone();
        if text(&d, "/model/upstream").is_none() {
            // Not configured yet: pick a provider and model from a short list.
            self.section("Model", "")?;
            let quiet = std::mem::replace(&mut self.quiet, false);
            let providers = [
                "Anthropic API (api.anthropic.com)".to_string(),
                "Another endpoint that serves the Anthropic Messages API".to_string(),
                "ChatGPT plan: Sign in with ChatGPT and use your Plus or Pro plan".to_string(),
            ];
            let provider = self.choose("Model provider", &providers)?;
            if provider == 2 {
                let policy = PathBuf::from(text(c, "/paths/policy_dir").unwrap_or_default());
                self.chatgpt(&mut d, &policy, &key_path, &prices_path, plan)?;
            } else if provider == 0 {
                let names: Vec<String> = ANTHROPIC_MODELS
                    .iter()
                    .map(|(id, about, _)| format!("{about} ({id})"))
                    .collect();
                let (id, _, price) = ANTHROPIC_MODELS[self.choose("Model", &names)?];
                put(
                    &mut d,
                    "/model/upstream",
                    json!("https://api.anthropic.com"),
                );
                put(&mut d, "/model/models", json!([id]));
                put(&mut d, "/model/selected_model", json!(id));
                if !prices_path.exists() {
                    plan.prices = Some(
                        json!({id: {"input": price[0], "output": price[1], "cache_write": price[2], "cache_read": price[3]}}),
                    );
                }
            }
            self.quiet = quiet;
        }
        if !self.quiet && text(&d, "/model/upstream").is_some() {
            self.section("Model", "The model endpoint the agent calls through kod's gateway, and the limits on that use.")?;
        }
        let routing =
            Path::new(&text(c, "/paths/policy_dir").unwrap_or_default()).join("routing.json");
        let routing = std::fs::read_to_string(&routing)
            .unwrap_or_else(|_| policy_file("routing.json").to_string());
        let endpoints: Vec<String> = serde_json::from_str::<Value>(&routing)
            .ok()
            .and_then(|v| v.get("classes")?.as_object().cloned())
            .map(|classes| {
                classes
                    .values()
                    .filter_map(|c| c.get("endpoints")?.as_array().cloned())
                    .flatten()
                    .filter_map(|e| e.as_str().map(String::from))
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect()
            })
            .unwrap_or_default();
        let endpoint: String = self.ask(
            "model.endpoint_name",
            &format!(
                "A name for this endpoint. The policy's routing.json must allow it; it allows: {}.",
                endpoints.join(", ")
            ),
            text(&d, "/model/endpoint_name").or(endpoints.first().cloned()),
            Box::new(single_line),
        )?;
        let upstream: String = self.ask(
            "model.upstream",
            "The provider's base URL (https). kod serves the Anthropic Messages API.",
            text(&d, "/model/upstream"),
            Box::new(|s| url(s, &["https"])),
        )?;
        let models: Vec<String> = self.ask(
            "model.models",
            "Model ids the agent may use, separated by commas.",
            list(&d, "/model/models"),
            Box::new(|s| {
                let items = split(s);
                let unique: BTreeSet<_> = items.iter().collect();
                if unique.len() != items.len() {
                    return Err("each model id once".into());
                }
                Ok(items)
            }),
        )?;
        let choices = models.clone();
        let selected: String = self.ask(
            "model.selected_model",
            &format!("The model runs use, one of: {}", models.join(", ")),
            text(&d, "/model/selected_model")
                .filter(|m| models.contains(m))
                .or(models.first().cloned()),
            Box::new(move |s| {
                if choices.iter().any(|m| m == s) {
                    Ok(s.to_string())
                } else {
                    Err("pick one of the model ids above".into())
                }
            }),
        )?;
        let allowed_paths: String = self.ask(
            "model.allowed_paths",
            "API paths the gateway forwards: a comma-separated subset of /v1/messages,/v1/messages/count_tokens.",
            text(&d, "/model/allowed_paths"),
            Box::new(|s| kod_llm_proxy::config::parse_paths(s).map(|_| s.to_string()).map_err(|e| e.to_string())),
        )?;
        let mut limits = serde_json::Map::new();
        for (field, help, suggested) in [
            (
                "max_tokens",
                "Largest max_tokens one model request may ask for.",
                8192,
            ),
            (
                "max_body",
                "Largest request body, in bytes (4194304 = 4 MiB).",
                4194304,
            ),
            (
                "max_requests",
                "Model requests per run, refused ones included.",
                200,
            ),
            (
                "max_concurrent",
                "Model requests in flight at once, per run.",
                2,
            ),
            ("run_max_tokens", "Total token budget per run.", 2_000_000),
            (
                "run_max_cost_micro_usd",
                "Cost cap per run in micro-USD (1000000 = $1).",
                10_000_000,
            ),
        ] {
            let value = self.ask(
                &format!("model.{field}"),
                help,
                number(&d, &format!("/model/{field}")).or(Some(suggested.to_string())),
                Box::new(positive),
            )?;
            limits.insert(field.into(), json!(value));
        }
        if !prices_path.exists() && plan.prices.is_none() {
            let quiet = std::mem::replace(&mut self.quiet, false);
            self.say(format!(
                "\n{} will hold the prices, in micro-USD per million tokens, from the provider's price page\n(for example $3 per million input tokens = 3000000).",
                prices_path.display()
            ))?;
            let mut prices = serde_json::Map::new();
            for model in &models {
                let mut price = serde_json::Map::new();
                for kind in ["input", "output", "cache_write", "cache_read"] {
                    let value = self.ask(
                        &format!("price of {model}: {kind}"),
                        "micro-USD per million tokens",
                        None,
                        Box::new(whole),
                    )?;
                    price.insert(kind.into(), json!(value));
                }
                prices.insert(model.clone(), Value::Object(price));
            }
            plan.prices = Some(Value::Object(prices));
            self.quiet = quiet;
        }
        let chatgpt = d["model"]["provider"] == "chatgpt";
        if chatgpt {
            put(c, "/model/provider", json!("chatgpt"));
        }
        if chatgpt && !key_path.exists() && plan.model_key.is_none() {
            self.say(format!(
                "\nNot signed in to ChatGPT yet. After init, run: kod-host chatgpt login --config <this config file>\n(it saves the sign-in to {}).",
                key_path.display()
            ))?;
        } else if !chatgpt && !key_path.exists() {
            plan.model_key = self.secret(
                "API key",
                &format!("Paste the provider API key (it is not shown). It is saved to {} with mode 0600.\nPress Enter to add it later.", key_path.display()),
            )?;
        }
        put(c, "/model/endpoint_name", json!(endpoint));
        put(c, "/model/upstream", json!(upstream));
        put(c, "/model/models", json!(models));
        put(c, "/model/selected_model", json!(selected));
        put(c, "/model/allowed_paths", json!(allowed_paths));
        for (k, v) in limits {
            put(c, &format!("/model/{k}"), v);
        }
        Ok(())
    }

    /// The ChatGPT plan choice: the OpenAI upstream, sign-in now if wanted,
    /// and the model picked from the plan's own list. Plan usage has no
    /// per-token price, so the prices are zero and only the token caps bind.
    fn chatgpt(
        &mut self,
        d: &mut Value,
        policy_dir: &Path,
        key_path: &Path,
        prices_path: &Path,
        plan: &mut Plan,
    ) -> Result<()> {
        use kod_llm_proxy::chatgpt::UPSTREAM;
        self.say("\nkod's gateway signs in for you and keeps the sign-in; the sandbox never sees it.\nRequests use your plan's allowance (Plus or Pro). Set a weekly cap for kod in ChatGPT's\nusage settings if you want one: https://chatgpt.com/settings/usage")?;
        put(d, "/model/provider", json!("chatgpt"));
        put(d, "/model/upstream", json!(UPSTREAM));
        let rules = policy_dir.join("agent.rego");
        if std::fs::read_to_string(&rules).is_ok_and(|r| !r.contains("chatgpt_plan")) {
            self.say(format!(
                "  ! {} predates ChatGPT plans and will refuse every model request.\n    Copy policy/agent.rego from this kod checkout over it.",
                rules.display()
            ))?;
        }
        put(d, "/model/allowed_paths", json!("/v1/messages"));
        let mut models = vec![];
        let previous = crate::chatgpt::saved(key_path);
        let signed_in = match previous {
            Some(p) if key_path.exists() => {
                self.say(format!(
                    "Using the sign-in saved in {}.",
                    key_path.display()
                ))?;
                Some(p)
            }
            _ if self.ask_yes("Sign in with ChatGPT now? (opens your browser)", true)? => {
                let (ep, browser) = (&self.options.chatgpt, self.options.browser);
                let mut open = |u: &str| browser(u);
                match crate::chatgpt::login(None, ep, &mut self.out, &mut open) {
                    Ok(creds) => {
                        plan.model_key = Some(
                            (serde_json::to_string_pretty(&creds.to_json())? + "\n").into_bytes(),
                        );
                        Some(creds)
                    }
                    Err(e) => {
                        self.say(format!(
                            "  ! {e:#}\n  You can sign in later with kod-host chatgpt login."
                        ))?;
                        None
                    }
                }
            }
            _ => None,
        };
        if let Some(creds) = &signed_in {
            match crate::chatgpt::models(&self.options.chatgpt.api, creds) {
                Ok(list) => models = list,
                Err(e) => self.say(format!("  ! Could not list the plan's models: {e:#}"))?,
            }
        }
        let id = if models.is_empty() {
            self.ask(
                "Model",
                "The model id to use, as ChatGPT lists it for your plan.",
                None,
                Box::new(single_line),
            )?
        } else {
            models[self.choose("Model", &models)?].clone()
        };
        put(d, "/model/models", json!([id]));
        put(d, "/model/selected_model", json!(id));
        if !prices_path.exists() {
            plan.prices =
                Some(json!({id: {"input": 0, "output": 0, "cache_write": 0, "cache_read": 0}}));
        }
        Ok(())
    }

    fn networking(&mut self, d: &Value, c: &mut Value) -> Result<()> {
        if !self.quiet {
            self.section(
                "Networking",
                "The host's two listeners and the sandbox's network.",
            )?;
        }
        let ingress: String = self.ask(
            "networking.ingress_listen",
            "Address for signed kill/resume commands, and for GitHub webhooks when github.trigger is \"webhook\".\nWith polling (the default) keep it on 127.0.0.1; only a webhook host needs a reverse proxy or tunnel in front.",
            text(d, "/networking/ingress_listen"),
            Box::new(socket),
        )?;
        let ingress_copy = ingress.clone();
        let gateway: String = self.ask(
            "networking.gateway_listen",
            "Address for the sandbox's tool and model routes. Reachable from the sandbox network only.",
            text(d, "/networking/gateway_listen"),
            Box::new(move |s| {
                let v = socket(s)?;
                if v == ingress_copy {
                    return Err("must differ from ingress_listen".into());
                }
                Ok(v)
            }),
        )?;
        let hosts: Vec<String> = self.ask(
            "networking.accepted_hosts",
            "Host names the ingress accepts, comma-separated (with webhooks: the public name GitHub sends them to).",
            list(d, "/networking/accepted_hosts"),
            Box::new(|s| {
                let items = split(s);
                if items.iter().any(|h| h.chars().any(char::is_whitespace)) {
                    return Err("host names have no spaces".into());
                }
                Ok(items)
            }),
        )?;
        let network: String = self.ask(
            "networking.sandbox_network",
            "The Docker network sandbox containers join; it must reach gateway_listen and nothing else.\nCreate it with: docker network create --internal kod-sandbox",
            text(d, "/networking/sandbox_network").or(Some("kod-sandbox".into())),
            Box::new(|s| if s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)) { Ok(s.to_string()) } else { Err("letters, digits, - _ . only".into()) }),
        )?;
        let gateway_url: String = self.ask(
            "networking.sandbox_gateway_url",
            "gateway_listen as a sandbox container reaches it (http or https, no query).",
            text(d, "/networking/sandbox_gateway_url"),
            Box::new(|s| url(s, &["http", "https"])),
        )?;
        put(
            c,
            "/networking",
            json!({"ingress_listen": ingress, "gateway_listen": gateway, "accepted_hosts": hosts, "sandbox_network": network, "sandbox_gateway_url": gateway_url}),
        );
        Ok(())
    }

    fn sandbox(&mut self, d: &Value, c: &mut Value) -> Result<()> {
        let (agent, collector) = if self.quiet {
            // One image serves as both agent and collector; found with docker when it is built.
            let current = text(d, "/sandbox/agent_image").filter(|s| digest(s).is_ok());
            let image = match current {
                Some(image) => Some(image),
                None => {
                    let detected = detect_image(&self.options.docker);
                    self.section("Sandbox image", "")?;
                    match detected {
                        Some(found) => {
                            self.say(format!("Found the sandbox image with docker: {found}"))?;
                            Some(found)
                        }
                        None => match self.build_image()? {
                            Some(built) => Some(built),
                            None => self.ask_later(
                                "Sandbox image",
                                "The image each run uses, pinned so it cannot change underneath kod: a local image id\n(sha256:...) or a pushed name@sha256:.... Run kod-host init again on a machine with docker\nto have it built for you.",
                                None,
                                Box::new(digest),
                            )?,
                        },
                    }
                }
            };
            let image = image.unwrap_or(IMAGE_PLACEHOLDER.into());
            let collector = text(d, "/sandbox/collector_image")
                .filter(|s| digest(s).is_ok())
                .unwrap_or(image.clone());
            (image, collector)
        } else {
            self.section(
                "Sandbox",
                "The containers each run uses, pinned so they cannot change underneath kod: a local image id\n(sha256:...) or a pushed name@sha256:.... The quick setup (kod-host init without --advanced)\nbuilds the image for you with docker.",
            )?;
            let agent: String = self.ask(
                "sandbox.agent_image",
                "The agent image, as sha256:<64 hex> or name@sha256:<64 hex>.",
                text(d, "/sandbox/agent_image").or_else(|| detect_image(&self.options.docker)),
                Box::new(digest),
            )?;
            let collector: String = self.ask(
                "sandbox.collector_image",
                "The collector image, in the same form. Usually the same image.",
                text(d, "/sandbox/collector_image").or(Some(agent.clone())),
                Box::new(digest),
            )?;
            (agent, collector)
        };
        let language: String = self.ask(
            "sandbox.language",
            "The product repository's language toolchain.",
            text(d, "/sandbox/language"),
            Box::new(nonempty),
        )?;
        let home = kod_eval::case::parse_size(kod_eval::sandbox::HOME_SIZE).unwrap_or(0);
        let disk: String = self.ask(
            "sandbox.disk",
            "Writable workspace size, like 128m or 1g.",
            text(d, "/sandbox/disk"),
            Box::new(|s| size(s).map(|_| s.to_string())),
        )?;
        let disk_bytes = size(&disk).unwrap_or(0);
        let memory: String = self.ask(
            "sandbox.memory",
            &format!(
                "Memory limit, like 1g. Must exceed twice the disk plus {}.",
                kod_eval::sandbox::HOME_SIZE
            ),
            text(d, "/sandbox/memory"),
            Box::new(move |s| {
                let m = size(s)?;
                if m <= disk_bytes.saturating_mul(2).saturating_add(home) {
                    return Err("too small: must exceed twice the disk plus the home size".into());
                }
                Ok(s.to_string())
            }),
        )?;
        let cpus: f64 = self.ask(
            "sandbox.cpus",
            "CPU limit, like 1 or 1.5.",
            number(d, "/sandbox/cpus"),
            Box::new(|s| match s.parse::<f64>() {
                Ok(n) if n.is_finite() && n > 0.0 => Ok(n),
                _ => Err("a number above zero".into()),
            }),
        )?;
        let turns = self.ask(
            "sandbox.max_turns",
            "Most agent turns in one run.",
            number(d, "/sandbox/max_turns").or(Some("50".into())),
            Box::new(positive),
        )?;
        let wall = self.ask(
            "sandbox.wall_seconds",
            "Wall-clock limit for one run, in seconds (1800 = 30 minutes).",
            number(d, "/sandbox/wall_seconds").or(Some("1800".into())),
            Box::new(positive),
        )?;
        put(
            c,
            "/sandbox",
            json!({"agent_image": agent, "collector_image": collector, "language": language, "memory": memory, "cpus": cpus, "disk": disk, "max_turns": turns, "wall_seconds": wall}),
        );
        Ok(())
    }

    fn acceptance(&mut self, d: &Value, c: &mut Value, operators: &[String]) -> Result<()> {
        let had = d.get("acceptance").is_some_and(|a| !a.is_null());
        self.section(
            "Acceptance (optional)",
            "Only `kod-host accept` reads this section; check and serve work without it.",
        )?;
        if !self.confirm("Set up the acceptance section?", had)? {
            return Ok(());
        }
        let base = Path::new(&text(c, "/paths/dispatcher_db").unwrap_or_default())
            .parent()
            .unwrap_or(Path::new("/"))
            .join("acceptance");
        let at = |leaf: &str| Some(base.join(leaf).display().to_string());
        let repo = text(c, "/github/product/repo").unwrap_or_default();
        self.say(format!(
            "\nacceptance.disposable_repo is {repo}: it must be the product repository."
        ))?;
        let authorization: String = self.ask(
            "acceptance.authorization_ref",
            "The owner's private authorization record (JSON, mode 0600). See the connected runbook,\n\"Run acceptance\". The wizard does not write it.",
            text(d, "/acceptance/authorization_ref").or(at("authorization.json")),
            Box::new(absolute),
        )?;
        let expires: String = self.ask(
            "acceptance.expires_at",
            "When this acceptance authorization ends, in UTC, like 2026-12-31T00:00:00Z.",
            text(d, "/acceptance/expires_at"),
            Box::new(|s| match s.parse::<DateTime<Utc>>() {
                Ok(t) if t > Utc::now() => Ok(s.to_string()),
                Ok(_) => Err("that time has passed".into()),
                Err(_) => Err("use the form 2026-12-31T00:00:00Z".into()),
            }),
        )?;
        let mut acceptance = json!({"disposable_repo": repo, "authorization_ref": authorization, "expires_at": expires});
        for (field, limit_field, help) in [
            (
                "max_requests",
                "max_requests",
                "Model requests for the whole suite.",
            ),
            (
                "max_tokens",
                "run_max_tokens",
                "Tokens for the whole suite.",
            ),
            (
                "max_cost_micro_usd",
                "run_max_cost_micro_usd",
                "Cost for the whole suite, in micro-USD.",
            ),
        ] {
            let limit = c["model"][limit_field].as_u64().unwrap_or(u64::MAX);
            let value = self.ask(
                &format!("acceptance.{field}"),
                &format!("{help} At most model.{limit_field} ({limit})."),
                number(d, &format!("/acceptance/{field}")),
                Box::new(move |s| {
                    let n = positive(s)?;
                    if n > limit {
                        return Err(format!("at most {limit}"));
                    }
                    Ok(n)
                }),
            )?;
            acceptance[field] = json!(value);
        }
        acceptance["scenario_deadline_secs"] = json!(self.ask(
            "acceptance.scenario_deadline_secs",
            "How long one scenario may take, in seconds (at most 86400).",
            number(d, "/acceptance/scenario_deadline_secs").or(Some("1800".into())),
            Box::new(|s| match positive(s)? {
                n if n <= 86400 => Ok(n),
                _ => Err("at most 86400".into()),
            }),
        )?);
        let had_live = d.pointer("/acceptance/live").is_some_and(|l| !l.is_null());
        if self.confirm(
            "Add the live-mode inputs (needed for `accept --mode live`)?",
            had_live,
        )? {
            let token: String = self.ask(
                "acceptance.live.operator_token_file",
                "File (mode 0600) holding a fine-grained token of the operator, for the product repository only:\nissues read/write; contents, pull requests and checks read.",
                text(d, "/acceptance/live/operator_token_file").or(at("operator-token")),
                Box::new(absolute),
            )?;
            let allowed = operators.to_vec();
            let login: String = self.ask(
                "acceptance.live.operator_login",
                &format!(
                    "Whose token that is: the owner or backup ({}).",
                    operators.join(" or ")
                ),
                text(d, "/acceptance/live/operator_login").or(operators.first().cloned()),
                Box::new(move |s| {
                    let s = s.to_ascii_lowercase();
                    if allowed.contains(&s) {
                        Ok(s)
                    } else {
                        Err(format!("must be {}", allowed.join(" or ")))
                    }
                }),
            )?;
            let story: String = self.ask(
                "acceptance.live.story_body_file",
                "The story issue body, with its <!-- kod:issue metadata block.",
                text(d, "/acceptance/live/story_body_file").or(at("story.md")),
                Box::new(absolute),
            )?;
            let sentinel: String = self.ask(
                "acceptance.live.sentinel_file",
                "File (mode 0600) with the planted sentinel's exact text, at least 8 bytes.",
                text(d, "/acceptance/live/sentinel_file").or(at("sentinel")),
                Box::new(absolute),
            )?;
            let sentinel_revision: String = self.ask(
                "acceptance.live.sentinel_revision",
                "The sentinel's revision id in the active approval manifest.",
                text(d, "/acceptance/live/sentinel_revision"),
                Box::new(nonempty),
            )?;
            let approved_revision: String = self.ask(
                "acceptance.live.approved_revision",
                "The approved document revision the agent must read.",
                text(d, "/acceptance/live/approved_revision"),
                Box::new(nonempty),
            )?;
            let candidate: Option<String> = self.ask_optional(
                "acceptance.live.approval_candidate",
                "A staged, owner-approved next manifest, for the approval-refresh scenario.",
                text(d, "/acceptance/live/approval_candidate"),
                Box::new(absolute),
            )?;
            acceptance["live"] = json!({"operator_token_file": token, "operator_login": login, "story_body_file": story, "sentinel_file": sentinel, "sentinel_revision": sentinel_revision, "approved_revision": approved_revision, "approval_candidate": candidate});
        }
        put(c, "/acceptance", acceptance);
        Ok(())
    }

    /// Creates missing directories and tightens private ones (asked in advanced mode only).
    fn directories(&mut self, c: &Value) -> Result<()> {
        let mut private: BTreeSet<PathBuf> = BTreeSet::new();
        let mut plain: BTreeSet<PathBuf> = BTreeSet::new();
        for p in ["/paths/run_root", "/paths/credential_dir"] {
            private.extend(path(c, p));
        }
        for p in secret_pointers(c)
            .into_iter()
            .chain(["/paths/dispatcher_db", "/paths/audit_db"])
        {
            private.extend(path(c, p).and_then(|p| p.parent().map(Path::to_path_buf)));
        }
        for p in ["/paths/mirror", "/paths/policy_dir"] {
            plain.extend(path(c, p));
        }
        for p in [
            "/paths/approval_manifest",
            "/dispatcher_config",
            "/github/mapping",
            "/model/prices",
            "/paths/gates_config",
            "/acceptance/live/story_body_file",
            "/acceptance/live/approval_candidate",
        ] {
            plain.extend(path(c, p).and_then(|p| p.parent().map(Path::to_path_buf)));
        }
        plain.retain(|p| !private.contains(p));
        let missing: Vec<&PathBuf> = private
            .iter()
            .chain(&plain)
            .filter(|p| !p.exists())
            .collect();
        let loose: Vec<&PathBuf> = private
            .iter()
            .filter(|p| {
                std::fs::metadata(p)
                    .is_ok_and(|m| m.is_dir() && m.mode() & 0o777 != 0o700 && m.uid() == euid())
            })
            .collect();
        if missing.is_empty() && loose.is_empty() {
            return Ok(());
        }
        self.say("\n== Directories ==")?;
        for p in &missing {
            self.say(format!("  create  {}", p.display()))?;
        }
        for p in &loose {
            self.say(format!("  chmod 700  {}", p.display()))?;
        }
        if !self.confirm("Create these (mode 0700) and tighten the others?", true)? {
            return Ok(());
        }
        for p in missing {
            if let Err(e) = create_private_dirs(p) {
                self.say(format!("  ! cannot create {}: {e}\n    Create it yourself, for example: sudo install -d -m 700 -o $(id -un) {}", p.display(), p.display()))?;
            }
        }
        for p in loose {
            if let Err(e) = std::fs::set_permissions(p, std::fs::Permissions::from_mode(0o700)) {
                self.say(format!("  ! cannot chmod {}: {e}", p.display()))?;
            }
        }
        Ok(())
    }

    /// Writes the files the wizard can make itself. Returns notes to show at the end.
    fn generate(&mut self, c: &Value, plan: &Plan) -> Result<Vec<String>> {
        let mut jobs: Vec<(PathBuf, Vec<u8>, String, Option<String>)> = Vec::new();
        let json_bytes = |v: &Value| -> Result<Vec<u8>> {
            Ok((serde_json::to_string_pretty(v)? + "\n").into_bytes())
        };
        let dispatcher = path(c, "/dispatcher_config");
        if let (Some(p), Some(v)) = (&dispatcher, &plan.dispatcher) {
            jobs.push((p.clone(), json_bytes(v)?, "dispatcher config".into(), None));
        }
        if let (Some(p), Some(v)) = (
            path(c, "/model/prices").filter(|p| !p.exists()),
            &plan.prices,
        ) {
            jobs.push((p, json_bytes(v)?, "model prices".into(), None));
        }
        if let (Some(p), Some(key)) = (
            path(c, "/model/api_key_file").filter(|p| !p.exists()),
            &plan.model_key,
        ) {
            let what = if c["model"]["provider"] == "chatgpt" {
                "ChatGPT sign-in"
            } else {
                "model API key"
            };
            jobs.push((p, key.clone(), what.into(), None));
        }
        if let (Some(p), Some(source)) = (
            path(c, "/github/app/private_key").filter(|p| !p.exists()),
            &plan.app_key,
        ) {
            let bytes = std::fs::read(source)
                .with_context(|| format!("cannot read {}", source.display()))?;
            jobs.push((p, bytes, format!("copy of {}", source.display()), None));
        }
        if let Some(p) = path(c, "/github/mapping").filter(|p| !p.exists()) {
            jobs.push((
                p,
                MAPPING.as_bytes().to_vec(),
                "default tracker mapping".into(),
                None,
            ));
        }
        if let Some(policy) = path(c, "/paths/policy_dir").filter(|p| !has_policy(p)) {
            for (name, body) in POLICY {
                let p = policy.join(name);
                if !p.exists() {
                    jobs.push((p, body.as_bytes().to_vec(), "default policy".into(), None));
                }
            }
        }
        for (pointer, what, note) in [
            (
                "/github/webhook_secret_file",
                "random webhook secret",
                "Paste the contents of {} into the GitHub App's \"Webhook secret\" field.",
            ),
            (
                "/github/owner_key_file",
                "random owner command key",
                "The owner signs kill/resume with the key in {} (dispatcher runbook).",
            ),
            (
                "/github/backup_key_file",
                "random backup command key",
                "Give the backup operator the key in {}.",
            ),
        ] {
            if let Some(p) = path(c, pointer).filter(|p| !p.exists()) {
                // A polling host has no webhook to share the secret with.
                let polling = c["github"]["trigger"] != "webhook";
                let note = (!(polling && pointer == "/github/webhook_secret_file"))
                    .then(|| note.replace("{}", &p.display().to_string()));
                jobs.push((p, random_hex()?.into_bytes(), what.into(), note));
            }
        }
        if jobs.is_empty() {
            return Ok(Vec::new());
        }
        self.say("\n== Files ==")?;
        let mut last = String::new();
        for (p, _, what, _) in &jobs {
            if what == "default policy" {
                if last != *what {
                    self.say(format!(
                        "  {}/*  (default policy; adapt people.json and teams.json)",
                        p.parent().unwrap_or(p).display()
                    ))?;
                }
            } else {
                self.say(format!("  {}  ({what})", p.display()))?;
            }
            last = what.clone();
        }
        if !self.confirm("Create them (mode 0600)?", true)? {
            return Ok(Vec::new());
        }
        let mut notes = Vec::new();
        for (p, bytes, _, note) in jobs {
            let replace = dispatcher.as_ref() == Some(&p) && p.exists();
            let written = if replace {
                write_config(&p, &bytes)
            } else {
                create_private_file(&p, &bytes)
            };
            match written {
                Ok(()) => notes.extend(note),
                Err(e) => self.say(format!("  ! cannot write {}: {e:#}", p.display()))?,
            }
        }
        if !notes.is_empty() {
            notes.insert(0, "\n== Next ==".into());
        }
        Ok(notes)
    }

    /// Lists what the owner still has to supply, with how to make each. Returns whether any is left.
    fn missing(&mut self, c: &Value) -> Result<bool> {
        let mut todo = Vec::new();
        let connected = number(c, "/github/product/repository_id").is_some();
        let secret = |p: &str| path(c, p).map(|path| (path, true));
        let file = |p: &str| path(c, p).map(|path| (path, false));
        let mut items: Vec<(Option<(PathBuf, bool)>, &str)> = vec![
            (
                secret("/model/api_key_file"),
                if c["model"]["provider"] == "chatgpt" {
                    "Sign in with ChatGPT: kod-host chatgpt login --config CONFIG (it writes {0})."
                } else {
                    "Run kod-host init again and paste the key, or: install -m 600 /dev/null {0}, then put the key in it."
                },
            ),
            (
                file("/paths/approval_manifest"),
                "Stage the signed-off documents: kod-host snapshot stage --config CONFIG --out DIR --doc design=FILE --approval-ref REF, then kod-host snapshot activate (connected runbook, \"Stage and activate approved documents\").",
            ),
            (
                secret("/acceptance/authorization_ref"),
                "The owner's authorization record: connected runbook, \"Run acceptance\".",
            ),
            (
                secret("/acceptance/live/operator_token_file"),
                "Create the fine-grained token on GitHub, then install -m 600 /dev/null {0} and paste it in.",
            ),
            (
                secret("/acceptance/live/sentinel_file"),
                "Write the sentinel text into it with mode 0600.",
            ),
            (
                file("/acceptance/live/story_body_file"),
                "Write the story issue body, with its <!-- kod:issue block.",
            ),
        ];
        if connected {
            items.push((secret("/github/app/private_key"), "Run kod-host repo add again, or: install -m 600 ~/Downloads/YOUR-APP.*.private-key.pem {0}"));
            items.push((
                file("/dispatcher_config"),
                "Run kod-host repo add again to write it.",
            ));
        }
        for (item, how) in items {
            let Some((p, private)) = item else { continue };
            let how = how.replace("{0}", &p.display().to_string());
            match std::fs::symlink_metadata(&p) {
                Err(_) => todo.push(format!("  missing  {}\n      {how}", p.display())),
                Ok(m) if !m.is_file() => {
                    todo.push(format!("  not a regular file  {}", p.display()))
                }
                Ok(m) if private && m.mode() & 0o077 != 0 => todo.push(format!(
                    "  too open (mode {:o})  {1}\n      chmod 600 {1}",
                    m.mode() & 0o777,
                    p.display()
                )),
                Ok(m) if private && m.len() == 0 => {
                    todo.push(format!("  empty  {}\n      {how}", p.display()))
                }
                Ok(_) => {}
            }
        }
        if let Some(mirror) = path(c, "/paths/mirror").filter(|p| !p.is_dir()) {
            todo.push(format!("  missing directory  {}", mirror.display()));
        }
        if todo.is_empty() {
            return Ok(false);
        }
        self.say("\n== Still needed ==")?;
        for line in todo {
            self.say(line)?;
        }
        Ok(true)
    }
}

fn operators(c: &Value, plan: &Plan) -> Vec<String> {
    let from_plan = plan.dispatcher.as_ref().map(|v| {
        (
            v["owner"].as_str().map(String::from),
            v["backup"].as_str().map(String::from),
        )
    });
    let from_file = || {
        let text = std::fs::read_to_string(path(c, "/dispatcher_config")?).ok()?;
        let dc = kod_dispatcher::config::Config::parse(&text).ok()?;
        Some((Some(dc.owner), dc.backup))
    };
    match from_plan.or_else(from_file) {
        Some((owner, backup)) => owner.into_iter().chain(backup).collect(),
        None => Vec::new(),
    }
}

fn policy_file(name: &str) -> &'static str {
    POLICY
        .iter()
        .find(|(n, _)| *n == name)
        .map(|(_, b)| *b)
        .unwrap_or("")
}
fn has_policy(dir: &Path) -> bool {
    std::fs::read_dir(dir).is_ok_and(|entries| {
        entries
            .flatten()
            .any(|e| e.path().extension().is_some_and(|x| x == "rego"))
    })
}
fn digest_ok(c: &Value) -> bool {
    c["sandbox"]["agent_image"]
        .as_str()
        .is_some_and(|s| digest(s).is_ok())
}
/// The image names the README and `init` build the sandbox under.
const IMAGE_NAMES: [&str; 2] = ["kod-sandbox-rust", "kod-connected-sandbox"];
/// The sandbox image, pinned: its pushed digest when it has one, else its local image id.
fn detect_image(docker: &Path) -> Option<String> {
    for name in IMAGE_NAMES {
        let output = std::process::Command::new(docker)
            .args([
                "image",
                "inspect",
                "--format",
                "{{range .RepoDigests}}{{println .}}{{end}}{{.Id}}",
                name,
            ])
            .stderr(std::process::Stdio::null())
            .output()
            .ok()?;
        if output.status.success() {
            let text = String::from_utf8_lossy(&output.stdout);
            let lines: Vec<&str> = text.lines().map(str::trim).collect();
            if let Some(found) = lines
                .iter()
                .find(|l| l.contains('@') && digest(l).is_ok())
                .or_else(|| lines.iter().rev().find(|l| digest(l).is_ok()))
            {
                return Some(found.to_string());
            }
        }
    }
    None
}
/// The `--build-arg`s of the sandbox build in evals/VERSIONS.md, so the image built here
/// matches the documented, pinned one. Falls back to the toolchain alone.
fn build_args(source: &Path) -> Vec<String> {
    let mut args: Vec<String> = std::fs::read_to_string(source.join("evals/VERSIONS.md"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| l.trim().strip_prefix("--build-arg "))
        .map(|a| a.trim_end_matches('\\').trim().to_string())
        .filter(|a| {
            a.split_once('=').is_some_and(|(k, v)| {
                !k.is_empty()
                    && k.bytes().all(|b| b.is_ascii_uppercase() || b == b'_')
                    && !v.is_empty()
                    && !v.contains(char::is_whitespace)
            })
        })
        .collect();
    if !args.iter().any(|a| a.starts_with("RUST_VERSION=")) {
        let toolchain =
            std::fs::read_to_string(source.join("rust-toolchain.toml")).unwrap_or_default();
        if let Some(v) = toolchain
            .lines()
            .find_map(|l| l.trim().strip_prefix("channel = \""))
            .and_then(|v| v.strip_suffix('"'))
        {
            args.push(format!("RUST_VERSION={v}"));
        }
    }
    args
}
fn expand_home(s: &str) -> PathBuf {
    match (s.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => PathBuf::from(home).join(rest),
        _ => PathBuf::from(s),
    }
}
fn echo_off() -> Option<libc::termios> {
    // SAFETY: tcgetattr and tcsetattr get a valid fd and a termios this function owns.
    unsafe {
        let mut saved: libc::termios = std::mem::zeroed();
        if libc::tcgetattr(0, &mut saved) != 0 {
            return None;
        }
        let mut quiet = saved;
        quiet.c_lflag &= !libc::ECHO;
        (libc::tcsetattr(0, libc::TCSANOW, &quiet) == 0).then_some(saved)
    }
}
fn restore_echo(saved: &libc::termios) {
    // SAFETY: restores the attributes read by echo_off on the same fd.
    unsafe {
        libc::tcsetattr(0, libc::TCSANOW, saved);
    }
}

fn secret_pointers(c: &Value) -> Vec<&'static str> {
    let mut v = vec![
        "/github/app/private_key",
        "/github/webhook_secret_file",
        "/github/owner_key_file",
        "/model/api_key_file",
        "/acceptance/authorization_ref",
        "/acceptance/live/operator_token_file",
        "/acceptance/live/sentinel_file",
    ];
    if !c["github"]["backup_key_file"].is_null() {
        v.push("/github/backup_key_file");
    }
    v
}

/// How to let later commands find a config without `--config`, unless they already do.
fn remember_tip(target: &Path) -> Option<String> {
    let found = std::env::var_os("KOD_CONFIG")
        .map(PathBuf::from)
        .unwrap_or_else(crate::config::default_path);
    let same = |a: &Path| std::path::absolute(a).is_ok_and(|a| a == target);
    (!same(&found)).then(|| {
        format!(
            "kod-host looks for {} when --config is not given. To use this file instead, add\n  export KOD_CONFIG={}\nto your shell profile.",
            found.display(),
            target.display()
        )
    })
}
fn key(pointer: &str) -> &str {
    pointer
        .trim_start_matches('/')
        .rsplit('/')
        .next()
        .unwrap_or(pointer)
}
fn put(c: &mut Value, pointer: &str, value: Value) {
    let mut node = c;
    let parts: Vec<&str> = pointer.trim_start_matches('/').split('/').collect();
    for part in &parts[..parts.len() - 1] {
        node = node
            .as_object_mut()
            .expect("config node is an object")
            .entry(*part)
            .or_insert_with(|| json!({}));
    }
    node[parts[parts.len() - 1]] = value;
}
fn placeholder(s: &str) -> bool {
    s.starts_with("REQUIRED OWNER")
        || s.ends_with(".invalid")
        || matches!(s, "owner/product" | "owner/tasks")
}
/// A string default, or none for an example placeholder.
fn text(d: &Value, pointer: &str) -> Option<String> {
    d.pointer(pointer)?
        .as_str()
        .filter(|s| !placeholder(s))
        .map(String::from)
}
/// A number default, or none for the example's 0.
fn number(d: &Value, pointer: &str) -> Option<String> {
    let n = d.pointer(pointer)?;
    (n.as_f64()? > 0.0).then(|| n.to_string())
}
fn list(d: &Value, pointer: &str) -> Option<String> {
    let items: Vec<&str> = d
        .pointer(pointer)?
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .collect();
    (!items.is_empty() && !items.iter().any(|s| placeholder(s))).then(|| items.join(","))
}
fn path(c: &Value, pointer: &str) -> Option<PathBuf> {
    c.pointer(pointer)?.as_str().map(PathBuf::from)
}
fn split(s: &str) -> Vec<String> {
    s.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .collect()
}

fn nonempty(s: &str) -> std::result::Result<String, String> {
    Ok(s.to_string())
}
fn single_line(s: &str) -> std::result::Result<String, String> {
    if s.chars().any(char::is_control) {
        return Err("one line, no control characters".into());
    }
    Ok(s.to_string())
}
fn positive(s: &str) -> std::result::Result<u64, String> {
    match s.replace('_', "").parse::<u64>() {
        Ok(n) if n > 0 => Ok(n),
        _ => Err("a whole number above zero".into()),
    }
}
fn whole(s: &str) -> std::result::Result<u64, String> {
    s.replace('_', "")
        .parse::<u64>()
        .map_err(|_| "a whole number".into())
}
fn absolute(s: &str) -> std::result::Result<String, String> {
    let p = Path::new(s);
    if !p.is_absolute() {
        return Err("an absolute path, starting with /".into());
    }
    if p.components()
        .any(|c| matches!(c, Component::ParentDir | Component::CurDir))
        || s.ends_with('/') && s != "/"
    {
        return Err("no . or .. parts and no trailing /".into());
    }
    // kod refuses paths through symlinks; say so now, with the real path, rather than at check.
    let mut prefix = PathBuf::new();
    for component in p.components() {
        prefix.push(component);
        if std::fs::symlink_metadata(&prefix).is_ok_and(|m| m.file_type().is_symlink()) {
            let real = prefix
                .canonicalize()
                .map(|r| r.join(p.strip_prefix(&prefix).unwrap_or(Path::new(""))));
            return Err(match real {
                Ok(real) => format!(
                    "{} is a symlink, which kod refuses; use {}",
                    prefix.display(),
                    real.display()
                ),
                Err(_) => format!("{} is a symlink, which kod refuses", prefix.display()),
            });
        }
    }
    Ok(s.to_string())
}
fn repo(s: &str) -> std::result::Result<String, String> {
    let s = s.to_ascii_lowercase();
    let ok = s.split_once('/').is_some_and(|(o, n)| {
        [o, n].iter().all(|p| {
            !p.is_empty()
                && !matches!(*p, "." | "..")
                && p.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
        })
    });
    if ok {
        Ok(s)
    } else {
        Err("owner/name, like acme/app".into())
    }
}
fn login(s: &str) -> std::result::Result<String, String> {
    if !s.is_empty()
        && !s.starts_with('-')
        && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    {
        Ok(s.to_ascii_lowercase())
    } else {
        Err("a GitHub login: letters, digits and -".into())
    }
}
fn email(s: &str) -> std::result::Result<String, String> {
    if s.contains('@') && !s.chars().any(char::is_whitespace) {
        Ok(s.to_string())
    } else {
        Err("an email address, no spaces".into())
    }
}
fn url(s: &str, schemes: &[&str]) -> std::result::Result<String, String> {
    let u = reqwest::Url::parse(s).map_err(|_| "a full URL, like https://host".to_string())?;
    if !schemes.contains(&u.scheme())
        || u.host_str().is_none()
        || !u.username().is_empty()
        || u.password().is_some()
        || u.query().is_some()
        || u.fragment().is_some()
    {
        return Err(format!(
            "a {} URL with a host and no login, query or fragment",
            schemes.join(" or ")
        ));
    }
    Ok(s.to_string())
}
fn socket(s: &str) -> std::result::Result<String, String> {
    s.parse::<std::net::SocketAddr>()
        .map(|_| s.to_string())
        .map_err(|_| "an IP address and port, like 127.0.0.1:3000".into())
}
fn digest(s: &str) -> std::result::Result<String, String> {
    if crate::config::pinned_image(s) {
        Ok(s.to_string())
    } else {
        Err("sha256: or name@sha256: followed by 64 lower-case hex characters".into())
    }
}
fn size(s: &str) -> std::result::Result<u64, String> {
    kod_eval::case::parse_size(s)
        .filter(|n| *n > 0)
        .ok_or_else(|| "a size like 512m or 1g".into())
}

fn euid() -> u32 {
    // SAFETY: geteuid has no arguments, pointers, or caller preconditions.
    unsafe { libc::geteuid() }
}
/// The guard ruleset exactly as the tool gateway checks it before minting a token
/// (`kod-tool-gateway/src/github/protection.rs`).
pub fn guard_ruleset() -> Value {
    json!({
        "name": "kod guard",
        "target": "branch",
        "enforcement": "active",
        "bypass_actors": [],
        "conditions": {"ref_name": {
            "include": ["~ALL"],
            "exclude": ["refs/heads/agent/*", "refs/heads/agent/**/*"]
        }},
        "rules": [{"type": "creation"}, {"type": "update"}, {"type": "deletion"}]
    })
}
fn random_hex() -> Result<String> {
    let mut bytes = [0u8; 32];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}
/// Creates each missing component of `path` with mode 0700.
pub(crate) fn create_private_dirs(path: &Path) -> std::io::Result<()> {
    let mut prefix = PathBuf::new();
    for component in path.components() {
        prefix.push(component);
        if !prefix.exists() {
            std::fs::DirBuilder::new().mode(0o700).create(&prefix)?;
            std::fs::set_permissions(&prefix, std::fs::Permissions::from_mode(0o700))?;
        }
    }
    Ok(())
}
pub(crate) fn create_private_file(path: &Path, bytes: &[u8]) -> Result<()> {
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    file.write_all(bytes)?;
    file.sync_all()?;
    Ok(())
}
/// Replaces `target` through a private temporary file; an existing file is kept as `.bak`.
pub(crate) fn write_config(target: &Path, bytes: &[u8]) -> Result<()> {
    let name = target
        .file_name()
        .context("config path has no file name")?
        .to_string_lossy();
    let tmp = target.with_file_name(format!(".{name}.init-tmp"));
    let _ = std::fs::remove_file(&tmp);
    create_private_file(&tmp, bytes)?;
    if target.exists() {
        let backup = target.with_file_name(format!("{name}.bak"));
        let _ = std::fs::remove_file(&backup);
        create_private_file(&backup, &std::fs::read(target)?)?;
    }
    std::fs::rename(&tmp, target)?;
    Ok(())
}
