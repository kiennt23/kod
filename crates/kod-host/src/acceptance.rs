//! Explicit connected acceptance and private, allowlisted evidence.
mod auth;
mod budget;
#[cfg(feature = "connected-test-support")]
pub mod docker;
mod evidence;
pub mod live;
mod report;
use crate::config::FsConfig;
use anyhow::{Result, ensure};
pub use auth::{AcceptanceConfig, LiveInputs, authorize};
pub use budget::{Spend, SuiteBudget, SuiteSink, durable_spend_since};
pub use report::{
    DOCKER_SCENARIOS, Execution, LIVE_SCENARIOS, Mode, Observation, ObservationCode, Outcome,
    Report, Scenario,
};
use sha2::Digest;
use std::{path::Path, sync::Arc};

/// Docker fixtures spend nothing real; the cap only has to cover all 15 scenarios with margin.
const DOCKER_DEFAULT_CAPS: Spend = Spend {
    requests: 1000,
    tokens: 100_000_000,
    cost_micro_usd: 100_000_000,
};

/// Never used to spend: a live run without an acceptance section is always blocked.
const LIVE_NO_CAPS: Spend = Spend {
    requests: 1,
    tokens: 1,
    cost_micro_usd: 1,
};

pub fn preflight_report(mode: Mode, config: &FsConfig) -> Report {
    let mut report = Report::new(mode);
    match mode {
        Mode::Live => {
            // Live never falls back to the Docker fixture caps: the owner's limits are required.
            if config.acceptance.is_none() {
                report.blocked.push("acceptance_section_missing".into());
            }
            if authorize(config).is_err() {
                report.blocked.push("authorization".into());
            }
            if config.validate_local().is_err() {
                report.blocked.push("deployment_prerequisites".into());
            }
            // The driver's own owner-supplied inputs: operator token, story, sentinel.
            if live_inputs(config).is_err() {
                report.blocked.push("live_inputs".into());
            }
        }
        Mode::Docker => {
            if !cfg!(feature = "connected-test-support") {
                report
                    .blocked
                    .push("connected_test_support_disabled".into());
            }
            #[cfg(feature = "connected-test-support")]
            if let Err(e) = docker::preflight(config) {
                report.blocked.push("docker_prerequisites".into());
                // Only the fixed code: the underlying error may echo supplied values.
                report
                    .blocked_reasons
                    .push(format!("docker_prerequisites: {}", e.0));
                eprintln!("acceptance blocked: docker_prerequisites: {}", e.0);
            }
        }
    }
    if let Some(acceptance) = &config.acceptance {
        report.configured_spend = acceptance.caps();
    }
    report
}

fn live_inputs(config: &FsConfig) -> Result<()> {
    let live = config
        .acceptance
        .as_ref()
        .and_then(|a| a.live.as_ref())
        .ok_or_else(|| anyhow::anyhow!("live inputs missing"))?;
    let dispatcher = kod_dispatcher::Config::parse(std::str::from_utf8(
        &crate::config::read_local(&config.dispatcher_config)?,
    )?)?;
    live.validate(&dispatcher.owner, dispatcher.backup.as_deref())
}

pub async fn run(config: &FsConfig, evidence_path: &Path, mode: Mode) -> Result<Report> {
    run_with(config, evidence_path, mode, None).await
}

/// `run` with the live driver's target: the `kod-host` binary and config it starts, and the
/// GitHub API it drives. Without one, live mode stays blocked.
pub async fn run_with(
    config: &FsConfig,
    evidence_path: &Path,
    mode: Mode,
    target: Option<&live::Target>,
) -> Result<Report> {
    let evidence_path = evidence::create(evidence_path)?;
    let mut report = preflight_report(mode, config);
    // One suite-wide ledger for every model request of this run; docker fixtures get a generous default.
    let suite = Arc::new(SuiteBudget::new(match (&config.acceptance, mode) {
        (Some(a), _) => a.caps(),
        (None, Mode::Docker) => DOCKER_DEFAULT_CAPS,
        // Preflight has blocked this run, so nothing reserves; the smallest cap keeps it so.
        (None, Mode::Live) => {
            ensure!(!report.blocked.is_empty(), "live acceptance without caps");
            LIVE_NO_CAPS
        }
    })?);
    let mut live_spend: Option<Spend> = None;
    if report.blocked.is_empty() {
        match mode {
            Mode::Docker => {
                #[cfg(feature = "connected-test-support")]
                {
                    let (execution, result) =
                        docker::run(config, &evidence_path, suite.clone()).await;
                    report.scenarios = execution.scenarios;
                    report.external_writes = execution.external_writes;
                    if let Err(e) = result {
                        // Fixed text only: error chains can echo supplied values.
                        let stage = e.downcast_ref::<docker::Stage>().map(|s| s.0);
                        eprintln!(
                            "acceptance execution failed{}",
                            stage.map_or(String::new(), |s| format!(" in scenario {s}"))
                        );
                        if let Some(t) = e.downcast_ref::<docker::SuiteTimeout>() {
                            eprintln!("{t}");
                        }
                        // Blame the running scenario, else the first unfinished one: a failure
                        // is never reported as merely blocked.
                        let at = stage
                            .and_then(|n| report.scenarios.iter().position(|s| s.name == n))
                            .or_else(|| {
                                report
                                    .scenarios
                                    .iter()
                                    .position(|s| s.outcome == Outcome::Blocked)
                            });
                        if let Some(i) = at {
                            report.scenarios[i].outcome = Outcome::Fail;
                        }
                        report.blocked.push("scenario_execution_failed".into());
                    }
                }
            }
            Mode::Live => match target {
                None => report
                    .blocked
                    .push("live_driver_and_gate_prerequisites".into()),
                Some(target) => {
                    let (driven, result) = live::run(config, &evidence_path, target).await;
                    report.scenarios = driven.execution.scenarios;
                    report.external_writes = driven.execution.external_writes;
                    // The live suite's spend is what the host's own ledger durably recorded.
                    live_spend = Some(driven.execution.spend);
                    if result.is_err() {
                        // Fixed text only: the error chain can echo GitHub or host output.
                        eprintln!(
                            "live acceptance execution failed{}",
                            driven
                                .stage
                                .map_or(String::new(), |s| format!(" in scenario {s}"))
                        );
                        // Blame the scenario being driven, else the first unfinished one.
                        let at = driven
                            .stage
                            .and_then(|n| report.scenarios.iter().position(|s| s.name == n))
                            .or_else(|| {
                                report
                                    .scenarios
                                    .iter()
                                    .position(|s| s.outcome == Outcome::Blocked)
                            });
                        if let Some(i) = at {
                            report.scenarios[i].outcome = Outcome::Fail;
                        }
                        report.blocked.push("scenario_execution_failed".into());
                    }
                    if driven.actual {
                        report.mark_actual_live();
                    }
                    report.app_id = Some(config.github.app.app_id);
                    report.bot_id = Some(config.github.product.bot_user_id);
                    (report.deployed_commit, report.image_digests) = live::provenance(config);
                }
            },
        }
    }
    // The real ledger, also when execution errored or was stopped by the cap.
    report.actual_spend = match live_spend {
        Some(spend) => spend,
        None => suite.consumed()?,
    };
    if live_spend.is_some_and(|s| {
        config.acceptance.as_ref().is_some_and(|a| {
            let cap = a.caps();
            s.requests >= cap.requests
                || s.tokens >= cap.tokens
                || s.cost_micro_usd >= cap.cost_micro_usd
        })
    }) {
        report.blocked.push("suite_budget_exhausted".into());
    }
    report.model_requests = report.actual_spend.requests;
    if suite.refused() {
        report.blocked.push("suite_budget_exhausted".into());
    }
    #[cfg(feature = "connected-test-support")]
    if mode == Mode::Docker {
        (report.deployed_commit, report.image_digests) = docker::provenance(config);
    }
    if let Some(a) = &config.acceptance {
        report.repository = Some(a.disposable_repo.clone());
        report.authorization_sha256 = std::fs::read(&a.authorization_ref)
            .ok()
            .map(|b| format!("{:x}", sha2::Sha256::digest(b)));
    } else if mode == Mode::Docker {
        report.repository = Some(config.github.product.repo.clone());
    }
    evidence::write(&evidence_path, &report.json()?)?;
    Ok(report)
}
