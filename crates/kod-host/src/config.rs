use anyhow::{Context, Result, ensure};
use serde::{Deserialize, de::DeserializeOwned};
use std::path::{Path, PathBuf};
mod files;
pub mod project;
mod validate;
pub use files::{private_file, read_local, read_private};
/// The config file kod-host uses when neither `--config` nor `KOD_CONFIG` names one:
/// `$XDG_CONFIG_HOME/kod/config.json`, else `~/.config/kod/config.json`.
pub fn default_path() -> PathBuf {
    match project::kod_dir() {
        Some(dir) => dir.join("config.json"),
        None => PathBuf::from("kod-config.json"),
    }
}
pub fn strict_json<T: DeserializeOwned>(bytes: &[u8]) -> Result<T> {
    strict_from_value(strict_value(bytes)?)
}
/// Parse JSON, refusing duplicate fields.
fn strict_value(bytes: &[u8]) -> Result<serde_json::Value> {
    let text = std::str::from_utf8(bytes).context("configuration must be UTF-8")?;
    kod_tracker::parse_json_unique(text)
        .map_err(|_| anyhow::anyhow!("invalid or duplicate JSON field"))
}
fn strict_from_value<T: DeserializeOwned>(value: serde_json::Value) -> Result<T> {
    serde_json::from_value(value).map_err(|error| {
        let message = error.to_string();
        if message.starts_with("missing field") || message.starts_with("unknown field") {
            anyhow::anyhow!(message)
        } else {
            anyhow::anyhow!("invalid configuration field type")
        }
    })
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FsPaths {
    pub dispatcher_db: PathBuf,
    pub audit_db: PathBuf,
    pub policy_dir: PathBuf,
    pub run_root: PathBuf,
    pub mirror: PathBuf,
    pub approval_manifest: PathBuf,
    pub gates_config: PathBuf,
    pub credential_dir: PathBuf,
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FsGithub {
    pub product: kod_tool_gateway::github::Config,
    pub app: kod_tool_gateway::github::AppCredentials,
    pub tracker: kod_tracker::github::Config,
    pub tracker_repository_id: u64,
    pub tracker_installation_id: u64,
    pub mapping: PathBuf,
    pub webhook_secret_file: PathBuf,
    pub owner_key_file: PathBuf,
    #[serde(deserialize_with = "required_nullable")]
    pub backup_key_file: Option<PathBuf>,
    pub agent_name: String,
    pub agent_email: String,
    /// How task events reach the host. Absent means `poll`.
    #[serde(default)]
    pub trigger: Trigger,
    /// Seconds between tracker polls when `trigger` is `poll`.
    #[serde(default = "default_poll_seconds")]
    pub poll_seconds: u64,
}
/// How the host learns about labels and comments.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Trigger {
    /// The host reads events itself with its tracker token; nothing on the
    /// host is public and `/webhook` is not served.
    #[default]
    Poll,
    /// GitHub pushes signed webhooks to `/webhook`, which must be reachable
    /// from the internet.
    Webhook,
}
pub const POLL_SECONDS: std::ops::RangeInclusive<u64> = 5..=300;
fn default_poll_seconds() -> u64 {
    20
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FsModel {
    /// Who serves the model. With `chatgpt`, `upstream` must be
    /// https://api.openai.com and `api_key_file` holds the sign-in written by
    /// `kod-host chatgpt login` instead of a key.
    #[serde(default)]
    pub provider: Provider,
    pub endpoint_name: String,
    pub upstream: String,
    pub api_key_file: PathBuf,
    pub models: Vec<String>,
    pub selected_model: String,
    pub prices: PathBuf,
    pub allowed_paths: String,
    pub max_tokens: u64,
    pub max_body: usize,
    pub max_requests: u64,
    pub max_concurrent: usize,
    pub run_max_tokens: u64,
    pub run_max_cost_micro_usd: u64,
}
/// The model provider behind the gateway.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Provider {
    /// An endpoint serving the Anthropic Messages API, paid by API key.
    #[default]
    Anthropic,
    /// A ChatGPT Plus or Pro plan through Sign in with ChatGPT.
    Chatgpt,
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FsNetworking {
    pub ingress_listen: std::net::SocketAddr,
    pub gateway_listen: std::net::SocketAddr,
    pub accepted_hosts: Vec<String>,
    pub sandbox_network: String,
    pub sandbox_gateway_url: String,
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FsSandbox {
    pub agent_image: String,
    pub collector_image: String,
    pub language: String,
    pub memory: String,
    pub cpus: f64,
    pub disk: String,
    pub max_turns: u32,
    pub wall_seconds: u64,
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FsConfig {
    #[serde(default)]
    pub acceptance: Option<crate::acceptance::AcceptanceConfig>,
    pub paths: FsPaths,
    pub github: FsGithub,
    pub model: FsModel,
    pub networking: FsNetworking,
    pub sandbox: FsSandbox,
    pub dispatcher_config: PathBuf,
}
fn required_nullable<'de, D, T>(d: D) -> std::result::Result<Option<T>, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Deserialize<'de>,
{
    Option::<T>::deserialize(d)
}

impl FsConfig {
    /// Parse only. Callers must validate (`prepare` validates paths first, then the rest under the lock).
    pub fn parse(path: &Path) -> Result<Self> {
        strict_from_value(value(path)?)
    }
    pub fn load(path: &Path) -> Result<Self> {
        let config = Self::parse(path)?;
        config.validate_local()?;
        Ok(config)
    }
    /// As `load`, for the snapshot commands: the host may not have an active manifest yet.
    pub fn load_for_snapshot(path: &Path) -> Result<Self> {
        let config = Self::parse(path)?;
        config.validate_before_first_snapshot()?;
        Ok(config)
    }
}

/// The config at `path` as one JSON value: a single-file config as it is, or a project file laid
/// over the host file it names (see [`project`]).
pub fn value(path: &Path) -> Result<serde_json::Value> {
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()?.join(path)
    };
    let own = strict_value(&read_local(&absolute)?)?;
    match project::host_of(&own)? {
        None => Ok(own),
        Some(host_file) => {
            let host = strict_value(
                &read_local(&host_file)
                    .with_context(|| format!("reading host file {}", host_file.display()))?,
            )
            .with_context(|| format!("host file {}", host_file.display()))?;
            project::combine(&host_file, host, own)
        }
    }
}

/// Whether the file at `path` is a project file (it names a host file).
pub fn is_project_file(path: &Path) -> bool {
    std::fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .is_some_and(|v| v.get(project::HOST_KEY).is_some())
}

/// The limits and choices in effect, for `kod-host check` to show: the pilot runs on these.
pub fn summary(c: &FsConfig) -> Vec<String> {
    let m = &c.model;
    let trigger = match c.github.trigger {
        Trigger::Poll => format!(
            "poll GitHub every {}s (no public address)",
            c.github.poll_seconds
        ),
        Trigger::Webhook => "webhook (needs a public /webhook)".into(),
    };
    let usd = |micro: u64| format!("${}.{:02}", micro / 1_000_000, micro % 1_000_000 / 10_000);
    vec![
        format!(
            "repository  {} (base {})",
            c.github.product.repo, c.github.product.base_branch
        ),
        format!("trigger     {trigger}"),
        format!("model       {} at {}", m.selected_model, m.upstream),
        format!(
            "per run     at most {} model requests, {} tokens, {}; {} turns, {}s wall time",
            m.max_requests,
            m.run_max_tokens,
            usd(m.run_max_cost_micro_usd),
            c.sandbox.max_turns,
            c.sandbox.wall_seconds
        ),
        format!(
            "sandbox     {} memory, {} cpus, {} disk",
            c.sandbox.memory, c.sandbox.cpus, c.sandbox.disk
        ),
    ]
}

/// A sandbox image that cannot change underneath kod: a pushed `name@sha256:<digest>`, or a
/// local image id `sha256:<id>` (the content hash docker gives an image it built here).
pub fn pinned_image(value: &str) -> bool {
    let hex = |h: &str| {
        h.len() == 64
            && h.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    };
    match value.rsplit_once("@sha256:") {
        Some((name, hash)) => !name.is_empty() && !name.contains('@') && hex(hash),
        None => value.strip_prefix("sha256:").is_some_and(hex),
    }
}
