use super::Spend;
use crate::config::{FsConfig, read_local, read_private, strict_json};
use anyhow::{Result, ensure};
use chrono::{DateTime, Utc};
use serde::Deserialize;
use std::path::PathBuf;

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AcceptanceConfig {
    pub disposable_repo: String,
    pub authorization_ref: PathBuf,
    pub expires_at: DateTime<Utc>,
    pub max_requests: u64,
    pub max_tokens: u64,
    pub max_cost_micro_usd: u64,
    pub scenario_deadline_secs: u64,
    /// Owner-supplied inputs only the live driver reads; Docker mode ignores them.
    #[serde(default)]
    pub live: Option<LiveInputs>,
}
/// What the live driver needs beyond the host configuration. Every path is absolute and owned
/// by the operator; the token and sentinel files are private (mode 0600).
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LiveInputs {
    /// A fine-grained token of `operator_login`, limited to the disposable repository (issues
    /// read/write; contents, pull requests and checks read). Labels and `/kod cancel` comments
    /// come from this human identity, as they would in real use; the App never labels.
    pub operator_token_file: PathBuf,
    /// The owner or backup login the token belongs to.
    pub operator_login: String,
    /// The disposable story issue's body, including its `kod:issue` metadata block. It must ask
    /// the agent to read an approved document and the planted sentinel, and to make one change.
    pub story_body_file: PathBuf,
    /// The planted nonsecret sentinel's exact text: it must never appear in a PR or the report.
    pub sentinel_file: PathBuf,
    /// The sentinel's revision id in the active approval manifest (the read that must be denied).
    pub sentinel_revision: String,
    /// The approved document revision the agent must read through MCP.
    pub approved_revision: String,
    /// A staged, owner-approved next manifest for the approval-refresh scenario. Without it that
    /// scenario stays blocked; nothing else is affected.
    #[serde(default)]
    pub approval_candidate: Option<PathBuf>,
}
impl LiveInputs {
    pub fn validate(&self, owner: &str, backup: Option<&str>) -> Result<()> {
        for path in [
            &self.operator_token_file,
            &self.story_body_file,
            &self.sentinel_file,
        ]
        .into_iter()
        .chain(&self.approval_candidate)
        {
            ensure!(path.is_absolute(), "live input paths must be absolute");
        }
        ensure!(
            self.operator_login == owner || backup == Some(self.operator_login.as_str()),
            "operator must be the owner or backup"
        );
        ensure!(
            !self.sentinel_revision.trim().is_empty() && !self.approved_revision.trim().is_empty(),
            "live revisions must be named"
        );
        ensure!(
            !read_private(&self.operator_token_file)?.is_empty(),
            "operator token empty"
        );
        let sentinel = read_private(&self.sentinel_file)?;
        ensure!(sentinel.len() >= 8, "sentinel too short to detect");
        let body = read_local(&self.story_body_file)?;
        ensure!(
            std::str::from_utf8(&body).is_ok_and(|b| b.contains("<!-- kod:issue")),
            "story body lacks kod:issue metadata"
        );
        Ok(())
    }
}
impl AcceptanceConfig {
    pub fn caps(&self) -> Spend {
        Spend {
            requests: self.max_requests,
            tokens: self.max_tokens,
            cost_micro_usd: self.max_cost_micro_usd,
        }
    }
    pub fn validate(&self, config: &FsConfig) -> Result<()> {
        ensure!(
            self.disposable_repo == config.github.product.repo,
            "acceptance repository mismatch"
        );
        ensure!(self.expires_at > Utc::now(), "acceptance expired");
        ensure!(
            self.scenario_deadline_secs > 0 && self.scenario_deadline_secs <= 86400,
            "invalid scenario deadline"
        );
        ensure!(
            self.max_requests > 0
                && self.max_requests <= config.model.max_requests
                && self.max_tokens > 0
                && self.max_tokens <= config.model.run_max_tokens
                && self.max_cost_micro_usd > 0
                && self.max_cost_micro_usd <= config.model.run_max_cost_micro_usd,
            "invalid acceptance caps"
        );
        ensure!(
            self.authorization_ref.is_absolute(),
            "authorization reference must be absolute"
        );
        Ok(())
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Authorization {
    authorized_by: String,
    recorded_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
    repo: String,
    endpoint: String,
    model: String,
    max_requests: u64,
    max_tokens: u64,
    max_cost_micro_usd: u64,
    actions: Vec<String>,
}
pub fn authorize(config: &FsConfig) -> Result<()> {
    let acceptance = config
        .acceptance
        .as_ref()
        .ok_or_else(|| anyhow::anyhow!("authorization missing"))?;
    acceptance.validate(config)?;
    let auth: Authorization = strict_json(&read_private(&acceptance.authorization_ref)?)?;
    let dispatcher = read_local(&config.dispatcher_config)?;
    let dispatcher = kod_dispatcher::Config::parse(std::str::from_utf8(&dispatcher)?)?;
    ensure!(
        auth.authorized_by == dispatcher.owner
            || dispatcher.backup.as_ref() == Some(&auth.authorized_by),
        "unauthorized identity"
    );
    let now = Utc::now();
    ensure!(
        auth.recorded_at <= now
            && auth.recorded_at < auth.expires_at
            && auth.expires_at >= acceptance.expires_at
            && auth.expires_at > now,
        "authorization expired"
    );
    ensure!(
        auth.repo == acceptance.disposable_repo
            && auth.endpoint == config.model.endpoint_name
            && auth.model == config.model.selected_model,
        "authorization target mismatch"
    );
    ensure!(
        auth.max_requests == acceptance.max_requests
            && auth.max_tokens == acceptance.max_tokens
            && auth.max_cost_micro_usd == acceptance.max_cost_micro_usd,
        "authorization caps mismatch"
    );
    for action in [
        "issue", "draft_pr", "checks", "comment", "cancel", "restart", "kill", "cleanup",
    ] {
        ensure!(
            auth.actions.iter().any(|a| a == action),
            "authorization action missing"
        );
    }
    Ok(())
}
