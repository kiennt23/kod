//! `kod-host init`: an interactive walk through the connected host configuration.
//!
//! The wizard asks for each value with a short explanation and a default, checks each answer
//! as it is typed, writes the file (mode 0600), offers to create the directories and the files
//! it can make itself (generated keys, `dispatcher.json`, `prices.json`, the default mapping),
//! lists what the owner still has to supply, and ends with the same validation as
//! `kod-host check`. Run against an existing file, it edits it: every current value is the
//! default, so pressing Enter keeps it.
use crate::config::{FsConfig, strict_json};
use anyhow::{Context, Result, bail};
use chrono::{DateTime, Utc};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    io::{BufRead, Read, Write},
    os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Component, Path, PathBuf},
};

const EXAMPLE: &str = include_str!("../../../config/connected.example.json");
const MAPPING: &str = include_str!("../../../registry/trackers/github.json");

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
        "Policy directory (*.rego, *.json). Copy the repository's policy/ here.",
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
        "Dispatcher config: repository, owner and backup logins. The wizard can write it.",
    ),
    (
        "/github/app/private_key",
        "secrets/app.pem",
        "The GitHub App's private key (.pem from the App settings), mode 0600.",
    ),
    (
        "/github/mapping",
        "github.json",
        "Tracker label mapping. The wizard can install the default one.",
    ),
    (
        "/github/webhook_secret_file",
        "secrets/webhook",
        "Webhook secret shared with the GitHub App. The wizard can generate it.",
    ),
    (
        "/github/owner_key_file",
        "secrets/owner",
        "Owner key for signed kill/resume commands. The wizard can generate it.",
    ),
    (
        "/model/api_key_file",
        "secrets/model",
        "Model provider API key, alone in the file, mode 0600.",
    ),
    (
        "/model/prices",
        "prices.json",
        "Model prices (micro-USD per million tokens). The wizard can write it.",
    ),
];

/// What the wizard offers to create after the config is written.
#[derive(Default)]
struct Plan {
    dispatcher: Option<Value>,
    prices: Option<Value>,
}

struct Wizard<R, W> {
    input: R,
    out: W,
}

/// Runs the wizard for `target`. Returns whether the written file passed `kod-host check`.
pub fn run<R: BufRead, W: Write>(target: &Path, input: R, out: W) -> Result<bool> {
    let target = std::path::absolute(target)?;
    Wizard { input, out }.main(&target)
}

type Check<T> = Box<dyn Fn(&str) -> std::result::Result<T, String>>;

impl<R: BufRead, W: Write> Wizard<R, W> {
    fn say(&mut self, text: impl AsRef<str>) -> Result<()> {
        writeln!(self.out, "{}", text.as_ref())?;
        Ok(())
    }
    fn section(&mut self, title: &str, intro: &str) -> Result<()> {
        self.say(format!("\n== {title} =="))?;
        self.say(intro)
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
    /// A required value. Enter takes the default when there is one.
    fn ask<T>(
        &mut self,
        key: &str,
        help: &str,
        default: Option<String>,
        check: Check<T>,
    ) -> Result<T> {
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
    /// An optional value: Enter keeps the default, `-` clears it.
    fn ask_optional<T>(
        &mut self,
        key: &str,
        help: &str,
        default: Option<String>,
        check: Check<T>,
    ) -> Result<Option<T>> {
        self.header(
            key,
            &format!("{help}\n(Optional. Enter keeps what is shown; - for none.)"),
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
    fn confirm(&mut self, question: &str, default: bool) -> Result<bool> {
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

    fn main(&mut self, target: &Path) -> Result<bool> {
        let existing = match std::fs::read(target) {
            Ok(bytes) => Some(strict_json::<Value>(&bytes).with_context(|| {
                format!(
                    "{} is not valid JSON; fix it or move it aside first",
                    target.display()
                )
            })?),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e).context(format!("cannot read {}", target.display())),
        };
        self.say("kod-host init: set up the connected host configuration.")?;
        self.say(format!("File: {}", target.display()))?;
        if existing.is_some() {
            self.say(
                "The file exists, so its values are the defaults: press Enter to keep each one.",
            )?;
        } else {
            self.say("Press Enter to take the default shown in [brackets].")?;
        }
        self.say("Nothing is written until you confirm at the end; Ctrl-C quits.")?;
        self.say("Run this on the machine that will run `kod-host serve`: it checks files there.")?;
        self.ensure_parent(target)?;
        let editing = existing.is_some();
        let d = match existing {
            Some(v) => v,
            None => serde_json::from_str(EXAMPLE)?,
        };
        let mut c = json!({});
        let mut plan = Plan::default();
        self.locations(&d, &mut c, editing, target)?;
        let operators = self.github(&d, &mut c, &mut plan)?;
        self.model(&d, &mut c, &mut plan)?;
        self.networking(&d, &mut c)?;
        self.sandbox(&d, &mut c)?;
        self.acceptance(&d, &mut c, &operators)?;

        // The wizard's own output must parse as the host's configuration.
        let text = serde_json::to_string_pretty(&c)? + "\n";
        strict_json::<FsConfig>(text.as_bytes())
            .context("internal error: wizard built an unparsable config")?;
        self.say("\n== Review ==")?;
        self.say(&text)?;
        if !self.confirm(&format!("Write this to {}?", target.display()), true)? {
            self.say("Nothing was written.")?;
            return Ok(false);
        }
        write_config(target, text.as_bytes())?;
        self.say(format!("Wrote {} (mode 0600).", target.display()))?;
        self.directories(&c)?;
        let generated = self.generate(&c, &plan)?;
        self.missing(&c)?;
        for note in generated {
            self.say(note)?;
        }
        self.say("\n== kod-host check ==")?;
        match FsConfig::load(target) {
            Ok(_) => {
                self.say("configuration valid")?;
                Ok(true)
            }
            Err(e) => {
                self.say(format!("not valid yet: {e:#}"))?;
                self.say(format!(
                    "Fix the items above, then run `kod-host check --config {0}`, or run `kod-host init --config {0}` again to change answers.",
                    target.display()
                ))?;
                Ok(false)
            }
        }
    }

    /// The config's own directory must exist before the questions, so answers are never lost.
    fn ensure_parent(&mut self, target: &Path) -> Result<()> {
        let parent = target.parent().context("config path has no directory")?;
        if parent.exists() {
            return Ok(());
        }
        if !self.confirm(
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
        self.section(
            "File locations",
            "kod keeps its databases, secrets and supporting files in one directory tree.\nSecrets are files: the config holds their paths, never their values.",
        )?;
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
            LOCATIONS
                .iter()
                .map(|(_, leaf, _)| Path::new(&base).join(leaf).display().to_string())
                .collect()
        };
        self.say("")?;
        for ((pointer, _, _), path) in LOCATIONS.iter().zip(&proposed) {
            self.say(format!("  {:<28} {path}", key(pointer)))?;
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

    /// Returns the owner and backup logins.
    fn github(&mut self, d: &Value, c: &mut Value, plan: &mut Plan) -> Result<Vec<String>> {
        self.section(
            "GitHub",
            "kod works through a GitHub App installed on the product repository (and the tracker, if it is a\ndifferent one). docs/github-app-setup.md walks through creating it; `gh` commands below read the ids.",
        )?;
        let repo: String = self.ask(
            "github.product.repo",
            "The repository kod opens pull requests in, as owner/name.",
            text(d, "/github/product/repo"),
            Box::new(repo),
        )?;
        let repository_id = self.ask(
            "github.product.repository_id",
            &format!("Its numeric id: gh api repos/{repo} --jq .id"),
            number(d, "/github/product/repository_id"),
            Box::new(positive),
        )?;
        let app_id = self.ask(
            "github.app.app_id",
            "The App's \"App ID\", shown at the top of the App's settings page.",
            number(d, "/github/app/app_id"),
            Box::new(positive),
        )?;
        let installation_id = self.ask(
            "github.product.installation_id",
            "The App installation on that repository: open Settings > Applications (or the org's Settings >\nGitHub Apps), click Configure next to the App; the number at the end of the URL.",
            number(d, "/github/product/installation_id"),
            Box::new(positive),
        )?;
        let base_branch: String = self.ask(
            "github.product.base_branch",
            "The branch pull requests target.",
            text(d, "/github/product/base_branch").or(Some("main".into())),
            Box::new(nonempty),
        )?;
        let guard = self.ask(
            "github.product.guard_ruleset_id",
            &format!(
                "The repository ruleset that protects every branch except agent/* (tool gateway runbook).\nList them: gh api repos/{repo}/rulesets --jq '.[] | \"\\(.id) \\(.name)\"'"
            ),
            number(d, "/github/product/guard_ruleset_id"),
            Box::new(positive),
        )?;
        let bot = self.ask(
            "github.product.bot_user_id",
            "The App's bot user id: gh api 'users/APP-SLUG[bot]' --jq .id  (APP-SLUG is the App's URL name)",
            number(d, "/github/product/bot_user_id"),
            Box::new(positive),
        )?;
        let tracker: String = self.ask(
            "github.tracker.repo",
            "The repository whose issues are the tickets. Often the same as the product repository.",
            text(d, "/github/tracker/repo").or(Some(repo.clone())),
            Box::new(self::repo),
        )?;
        let same = tracker == repo;
        let tracker_repository_id = self.ask(
            "github.tracker_repository_id",
            &format!("The tracker repository's numeric id: gh api repos/{tracker} --jq .id"),
            number(d, "/github/tracker_repository_id").or(same.then(|| repository_id.to_string())),
            Box::new(positive),
        )?;
        let tracker_installation_id = self.ask(
            "github.tracker_installation_id",
            "The App installation id on the tracker repository (same place as above).",
            number(d, "/github/tracker_installation_id").or(Some(installation_id.to_string())),
            Box::new(positive),
        )?;
        let author = self.ask(
            "github.tracker.comment_author_id",
            "The user id status comments are posted as: the App's bot user id.",
            number(d, "/github/tracker/comment_author_id").or(Some(bot.to_string())),
            Box::new(positive),
        )?;
        let agent_name: String = self.ask(
            "github.agent_name",
            "The git author name on the agent's commits.",
            text(d, "/github/agent_name").or(Some("kod-agent".into())),
            Box::new(single_line),
        )?;
        let agent_email: String = self.ask(
            "github.agent_email",
            &format!(
                "The git author email on the agent's commits. To have GitHub show the App as author:\n{bot}+APP-SLUG[bot]@users.noreply.github.com"
            ),
            text(d, "/github/agent_email"),
            Box::new(email),
        )?;

        // Owner and backup live in dispatcher.json; the backup needs its own key file.
        let dispatcher_path = PathBuf::from(text(c, "/dispatcher_config").unwrap_or_default());
        let parsed = std::fs::read_to_string(&dispatcher_path)
            .ok()
            .and_then(|t| kod_dispatcher::config::Config::parse(&t).ok());
        let (owner, backup) = match parsed {
            Some(dc) => {
                self.say(format!(
                    "\nOwner and backup come from {}: owner {}, backup {}.",
                    dispatcher_path.display(),
                    dc.owner,
                    dc.backup.as_deref().unwrap_or("none")
                ))?;
                if dc.repo != repo
                    && self.confirm(
                        &format!(
                            "It names repository {}, but product.repo is {repo}. Update it?",
                            dc.repo
                        ),
                        true,
                    )?
                {
                    plan.dispatcher =
                        Some(json!({"repo": repo, "owner": dc.owner, "backup": dc.backup}));
                }
                (dc.owner, dc.backup)
            }
            None => {
                self.say(format!(
                    "\n{} does not exist yet; the wizard will write it from your answers.",
                    dispatcher_path.display()
                ))?;
                let owner: String = self.ask(
                    "owner (dispatcher.json)",
                    "The GitHub login of the harness owner: the person who can kill and resume the host.",
                    None,
                    Box::new(login),
                )?;
                let backup: Option<String> = self.ask_optional(
                    "backup (dispatcher.json)",
                    "The GitHub login of a backup operator.",
                    None,
                    Box::new(login),
                )?;
                plan.dispatcher = Some(json!({"repo": repo, "owner": owner, "backup": backup}));
                (owner, backup)
            }
        };
        let backup_key = match &backup {
            None => Value::Null,
            Some(b) => {
                let fallback = Path::new(&text(c, "/github/owner_key_file").unwrap_or_default())
                    .with_file_name("backup")
                    .display()
                    .to_string();
                json!(self.ask::<String>(
                    "github.backup_key_file",
                    &format!("Key file for {b}'s signed commands. The wizard can generate it."),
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
            json!({"repo": tracker, "comment_author_id": author}),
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
        Ok(std::iter::once(owner).chain(backup).collect())
    }

    fn model(&mut self, d: &Value, c: &mut Value, plan: &mut Plan) -> Result<()> {
        self.section(
            "Model",
            "The model endpoint the agent calls through kod's gateway, and the limits on that use.",
        )?;
        let routing =
            Path::new(&text(c, "/paths/policy_dir").unwrap_or_default()).join("routing.json");
        let endpoints: Vec<String> = std::fs::read_to_string(&routing)
            .ok()
            .and_then(|t| serde_json::from_str::<Value>(&t).ok())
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
        let endpoint_help = if endpoints.is_empty() {
            "A name for this endpoint. The policy's routing.json must allow it, and the acceptance\nauthorization names it.".to_string()
        } else {
            format!(
                "A name for this endpoint. The policy's routing.json must allow it; yours allows: {}.",
                endpoints.join(", ")
            )
        };
        let endpoint: String = self.ask(
            "model.endpoint_name",
            &endpoint_help,
            text(d, "/model/endpoint_name").or(endpoints.first().cloned()),
            Box::new(single_line),
        )?;
        let upstream: String = self.ask(
            "model.upstream",
            "The provider's base URL (https). kod serves the Anthropic Messages API.",
            text(d, "/model/upstream").or(Some("https://api.anthropic.com".into())),
            Box::new(|s| url(s, &["https"])),
        )?;
        let models: Vec<String> = self.ask(
            "model.models",
            "Model ids the agent may use, separated by commas.",
            list(d, "/model/models"),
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
            text(d, "/model/selected_model")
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
            text(d, "/model/allowed_paths"),
            Box::new(|s| {
                kod_llm_proxy::config::parse_paths(s)
                    .map(|_| s.to_string())
                    .map_err(|e| e.to_string())
            }),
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
            let pointer = format!("/model/{field}");
            let value = self.ask(
                &format!("model.{field}"),
                help,
                number(d, &pointer).or(Some(suggested.to_string())),
                Box::new(positive),
            )?;
            limits.insert(field.into(), json!(value));
        }
        let prices_path = PathBuf::from(text(c, "/model/prices").unwrap_or_default());
        if !prices_path.exists() {
            self.say(format!(
                "\n{} does not exist yet; the wizard will write it. Prices are micro-USD per million tokens,\nfrom the provider's price page (for example $3 per million input tokens = 3000000).",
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

    fn networking(&mut self, d: &Value, c: &mut Value) -> Result<()> {
        self.section(
            "Networking",
            "The host's two listeners and the sandbox's network.",
        )?;
        let ingress: String = self.ask(
            "networking.ingress_listen",
            "Address for webhooks and signed commands. Put your reverse proxy in front of it.",
            text(d, "/networking/ingress_listen"),
            Box::new(socket),
        )?;
        let gateway_default = text(d, "/networking/gateway_listen");
        let ingress_copy = ingress.clone();
        let gateway: String = self.ask(
            "networking.gateway_listen",
            "Address for the sandbox's tool and model routes. Reachable from the sandbox network only.",
            gateway_default,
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
            "Host names the ingress accepts (the public name GitHub sends webhooks to), comma-separated.",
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
            Box::new(|s| {
                if s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)) {
                    Ok(s.to_string())
                } else {
                    Err("letters, digits, - _ . only".into())
                }
            }),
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
        self.section(
            "Sandbox",
            "The containers each run uses. Images are pinned by digest: build them (README, \"Build the\nsandbox images\"), push them, then read the digest with\ndocker inspect --format '{{index .RepoDigests 0}}' IMAGE",
        )?;
        let agent: String = self.ask(
            "sandbox.agent_image",
            "The agent image, as name@sha256:<64 hex>.",
            text(d, "/sandbox/agent_image"),
            Box::new(digest),
        )?;
        let collector: String = self.ask(
            "sandbox.collector_image",
            "The collector image, as name@sha256:<64 hex>.",
            text(d, "/sandbox/collector_image"),
            Box::new(digest),
        )?;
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
        let mut caps = serde_json::Map::new();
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
            caps.insert(field.into(), json!(value));
        }
        let deadline = self.ask(
            "acceptance.scenario_deadline_secs",
            "How long one scenario may take, in seconds (at most 86400).",
            number(d, "/acceptance/scenario_deadline_secs").or(Some("1800".into())),
            Box::new(|s| match positive(s)? {
                n if n <= 86400 => Ok(n),
                _ => Err("at most 86400".into()),
            }),
        )?;
        let mut acceptance = json!({"disposable_repo": repo, "authorization_ref": authorization, "expires_at": expires, "scenario_deadline_secs": deadline});
        for (k, v) in caps {
            acceptance[k] = v;
        }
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

    /// Creates missing directories and tightens private ones, after one confirmation.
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
                self.say(format!(
                    "  ! cannot create {}: {e}\n    Create it yourself, for example: sudo install -d -m 700 -o $(id -un) {}",
                    p.display(),
                    p.display()
                ))?;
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
        let mut jobs: Vec<(PathBuf, Vec<u8>, &str, Option<String>)> = Vec::new();
        let dispatcher = path(c, "/dispatcher_config");
        if let (Some(p), Some(v)) = (&dispatcher, &plan.dispatcher) {
            jobs.push((
                p.clone(),
                (serde_json::to_string_pretty(v)? + "\n").into_bytes(),
                "dispatcher config",
                None,
            ));
        }
        if let (Some(p), Some(v)) = (
            path(c, "/model/prices").filter(|p| !p.exists()),
            &plan.prices,
        ) {
            jobs.push((
                p,
                (serde_json::to_string_pretty(v)? + "\n").into_bytes(),
                "model prices",
                None,
            ));
        }
        if let Some(p) = path(c, "/github/mapping").filter(|p| !p.exists()) {
            jobs.push((
                p,
                MAPPING.as_bytes().to_vec(),
                "default tracker mapping (registry/trackers/github.json)",
                None,
            ));
        }
        for (pointer, what, note) in [
            (
                "/github/webhook_secret_file",
                "random webhook secret",
                Some("Paste the contents of {} into the GitHub App's \"Webhook secret\" field."),
            ),
            (
                "/github/owner_key_file",
                "random owner command key",
                Some("The owner signs kill/resume with the key in {} (dispatcher runbook)."),
            ),
            (
                "/github/backup_key_file",
                "random backup command key",
                Some("Give the backup operator the key in {}."),
            ),
        ] {
            if let Some(p) = path(c, pointer).filter(|p| !p.exists()) {
                let note = note.map(|n| n.replace("{}", &p.display().to_string()));
                jobs.push((p, random_hex()?.into_bytes(), what, note));
            }
        }
        if jobs.is_empty() {
            return Ok(Vec::new());
        }
        self.say("\n== Files the wizard can create ==")?;
        for (p, _, what, _) in &jobs {
            self.say(format!("  {}  ({what})", p.display()))?;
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

    /// Lists what the owner still has to supply, with how to make each.
    fn missing(&mut self, c: &Value) -> Result<()> {
        let mut todo = Vec::new();
        let secret = |p: &str| path(c, p).map(|path| (path, true));
        let file = |p: &str| path(c, p).map(|path| (path, false));
        let items: Vec<(Option<(PathBuf, bool)>, &str)> = vec![
            (
                secret("/github/app/private_key"),
                "Generate a private key on the GitHub App's settings page, then:\n      install -m 600 ~/Downloads/YOUR-APP.*.private-key.pem {}",
            ),
            (
                secret("/github/webhook_secret_file"),
                "openssl rand -hex 32 > {0} && chmod 600 {0}; paste it into the App's webhook secret.",
            ),
            (
                secret("/github/owner_key_file"),
                "openssl rand -hex 32 > {0} && chmod 600 {0}",
            ),
            (
                secret("/github/backup_key_file"),
                "openssl rand -hex 32 > {0} && chmod 600 {0}",
            ),
            (
                secret("/model/api_key_file"),
                "install -m 600 /dev/null {0}, then paste the provider API key into it.",
            ),
            (
                file("/dispatcher_config"),
                "Run init again to write it, or see the dispatcher runbook.",
            ),
            (
                file("/github/mapping"),
                "cp registry/trackers/github.json {} (from the kod checkout).",
            ),
            (
                file("/model/prices"),
                "Run init again to write it, or see the LLM gateway runbook.",
            ),
            (
                file("/paths/approval_manifest"),
                "Stage approved documents: connected runbook, \"Stage and activate approved documents\".",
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
        for (item, how) in items {
            let Some((p, private)) = item else { continue };
            let how = how
                .replace("{0}", &p.display().to_string())
                .replace("{}", &p.display().to_string());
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
        if let Some(policy) = path(c, "/paths/policy_dir") {
            let has_rego = std::fs::read_dir(&policy).is_ok_and(|entries| {
                entries
                    .flatten()
                    .any(|e| e.path().extension().is_some_and(|x| x == "rego"))
            });
            if !has_rego {
                todo.push(format!(
                    "  no policy  {0}\n      install -m 600 policy/* {0}/ (from the kod checkout), then adapt people.json and teams.json.",
                    policy.display()
                ));
            }
        }
        if let Some(mirror) = path(c, "/paths/mirror").filter(|p| !p.is_dir()) {
            todo.push(format!("  missing directory  {}", mirror.display()));
        }
        if todo.is_empty() {
            return Ok(());
        }
        self.say("\n== Still needed ==")?;
        for line in todo {
            self.say(line)?;
        }
        Ok(())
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
    let ok = s.rsplit_once("@sha256:").is_some_and(|(name, hash)| {
        !name.is_empty()
            && !name.contains('@')
            && hash.len() == 64
            && hash
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    });
    if ok {
        Ok(s.to_string())
    } else {
        Err("name@sha256: followed by 64 lower-case hex characters".into())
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
fn random_hex() -> Result<String> {
    let mut bytes = [0u8; 32];
    std::fs::File::open("/dev/urandom")?.read_exact(&mut bytes)?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}
/// Creates each missing component of `path` with mode 0700.
fn create_private_dirs(path: &Path) -> std::io::Result<()> {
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
fn create_private_file(path: &Path, bytes: &[u8]) -> Result<()> {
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
fn write_config(target: &Path, bytes: &[u8]) -> Result<()> {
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
