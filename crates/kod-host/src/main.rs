use anyhow::Result;
use clap::{Parser, Subcommand};
use std::path::PathBuf;
#[derive(Parser)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}
#[derive(Subcommand)]
enum Command {
    Accept {
        #[arg(long)]
        config: PathBuf,
        #[arg(long)]
        evidence: PathBuf,
        #[arg(long, value_enum)]
        mode: kod_host::acceptance::Mode,
        /// Test builds only: drive live mode against this literal loopback GitHub fixture. Such a
        /// run is never live evidence.
        #[cfg(feature = "connected-test-support")]
        #[arg(long, hide = true)]
        test_api: Option<String>,
    },
    Check {
        #[arg(long)]
        config: PathBuf,
    },
    /// Set up this host: a few questions, working defaults for the rest, then a check.
    Init {
        /// The configuration file to write. Run again on an existing file to fill in what is missing.
        #[arg(long)]
        config: PathBuf,
        /// Show and change every setting, not only the ones without a default.
        #[arg(long)]
        advanced: bool,
    },
    #[command(subcommand)]
    Repo(Repo),
    Serve {
        #[arg(long)]
        config: PathBuf,
        /// Live acceptance only (started by `accept --mode live`): reserve every model request
        /// against the suite caps, counting what runs after this sequence already charged, and
        /// announce startup phases on stdout.
        #[arg(long, hide = true)]
        acceptance_from_seq: Option<i64>,
        /// Test builds only: point every GitHub adapter at this literal loopback fixture.
        #[cfg(feature = "connected-test-support")]
        #[arg(long, hide = true)]
        test_api: Option<String>,
    },
    #[command(subcommand)]
    Snapshot(Snapshot),
}
#[derive(Subcommand)]
enum Repo {
    /// Connect the GitHub repository this host works on; its ids are looked up with the App key.
    Add {
        #[arg(long)]
        config: PathBuf,
        /// Show every value, not only the ones that could not be looked up.
        #[arg(long)]
        advanced: bool,
    },
}
fn wizard_options(advanced: bool) -> kod_host::init::Options {
    use std::io::IsTerminal;
    let mode = if advanced {
        kod_host::init::Mode::Advanced
    } else {
        kod_host::init::Mode::Quick
    };
    kod_host::init::Options {
        terminal: std::io::stdin().is_terminal(),
        ..kod_host::init::Options::new(mode)
    }
}
fn wizard_exit(result: Result<bool>) -> ! {
    let code = match result {
        Ok(true) => 0,
        Ok(false) => 1,
        Err(e) => {
            eprintln!("\nstopped: {e:#}");
            2
        }
    };
    std::process::exit(code);
}
#[derive(Subcommand)]
enum Snapshot {
    Activate {
        #[arg(long)]
        config: PathBuf,
        #[arg(long)]
        manifest: PathBuf,
    },
}
fn main() -> Result<()> {
    match Cli::parse().command {
        Command::Accept {
            config,
            evidence,
            mode,
            #[cfg(feature = "connected-test-support")]
            test_api,
        } => {
            let result = (|| -> Result<i32> {
                let path = std::path::absolute(&config)?;
                let config = kod_host::config::FsConfig::parse(&path)?;
                // The live driver starts this same binary as the host under test.
                #[allow(unused_mut)]
                let mut target =
                    kod_host::acceptance::live::Target::github(std::env::current_exe()?, path);
                #[cfg(feature = "connected-test-support")]
                if let Some(api) = test_api {
                    target.api = api.clone();
                    target.launch.test_api = Some(api);
                    target.actual = false;
                }
                let runtime = tokio::runtime::Runtime::new()?;
                let report = runtime.block_on(kod_host::acceptance::run_with(
                    &config,
                    &evidence,
                    mode,
                    Some(&target),
                ));
                // A stuck blocking task must not keep the process alive after the report exists.
                runtime.shutdown_timeout(std::time::Duration::from_secs(5));
                Ok(report?.exit_code())
            })();
            let code = match result {
                Ok(code) => code,
                Err(_) => {
                    eprintln!("acceptance blocked: configuration or evidence unavailable");
                    2
                }
            };
            std::process::exit(code);
        }
        Command::Check { config } => {
            if let Err(e) = kod_host::config::FsConfig::load(&config) {
                // Name the next step when the gap is one the wizard fills.
                let unconnected = std::fs::read(&config)
                    .ok()
                    .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
                    .is_some_and(|v| {
                        v.pointer("/github/product/repository_id") == Some(&serde_json::json!(0))
                    });
                if unconnected {
                    eprintln!(
                        "no repository connected yet: run kod-host repo add --config {}",
                        config.display()
                    );
                }
                return Err(e);
            }
            println!("configuration valid");
            Ok(())
        }
        Command::Init { config, advanced } => wizard_exit(kod_host::init::run(
            &config,
            std::io::stdin().lock(),
            std::io::stdout(),
            wizard_options(advanced),
        )),
        Command::Repo(Repo::Add { config, advanced }) => wizard_exit(kod_host::init::repo_add(
            &config,
            std::io::stdin().lock(),
            std::io::stdout(),
            wizard_options(advanced),
        )),
        Command::Serve {
            config,
            acceptance_from_seq,
            #[cfg(feature = "connected-test-support")]
            test_api,
        } => {
            #[cfg(not(feature = "connected-test-support"))]
            let test_api: Option<String> = None;
            let config = kod_host::config::FsConfig::parse(&config)?;
            let loopback = test_api.is_some();
            let prepared = kod_host::service::prepare(config, |config| {
                let creds = if loopback {
                    None
                } else {
                    let creds = kod_host::tracker_credentials::TrackerCredentials::new(config)?;
                    creds.start()?;
                    Some(creds)
                };
                let mapping = kod_tracker::mapping::Mapping::load(&config.github.mapping)?;
                let secret = kod_host::config::read_private(&config.github.webhook_secret_file)?;
                Ok((creds, mapping, secret))
            })?;
            let (creds, mapping, secret) = prepared.extra;
            let config = prepared.config;
            // The loopback fixture also stands in for the model upstream (validated as https above).
            #[cfg(feature = "connected-test-support")]
            let config = match &test_api {
                Some(api) => {
                    let mut c = (*config).clone();
                    c.model.upstream = api.clone();
                    std::sync::Arc::new(c)
                }
                None => config,
            };
            // The tracker's blocking HTTP client owns a runtime, so it is built outside ours.
            let tracker = {
                let secret = std::str::from_utf8(&secret)?.trim();
                match (&creds, &test_api) {
                    (Some(creds), _) => kod_tracker::github::GitHub::with_token_source(
                        config.github.tracker.clone(),
                        mapping,
                        creds.token_source(),
                        secret,
                    )?,
                    #[cfg(feature = "connected-test-support")]
                    (None, Some(api)) => kod_tracker::github::GitHub::with_test_api(
                        config.github.tracker.clone(),
                        mapping,
                        "connected-fixture-token",
                        secret,
                        api,
                    )?,
                    _ => anyhow::bail!("no tracker credentials"),
                }
            };
            let tracker = std::sync::Arc::new(tracker);
            let run = async {
                let mut parts = kod_host::service::cleanup_on_error(
                    &config,
                    kod_host::service::production_parts(&config, tracker.clone()),
                )
                .await?;
                let suite = match acceptance_from_seq {
                    None => None,
                    Some(seq) => {
                        // The child of `accept --mode live`: its phases go to stdout for the driver.
                        parts.trace = std::sync::Arc::new(|phase| {
                            use std::io::Write;
                            let mut out = std::io::stdout().lock();
                            let _ = writeln!(out, "kod-host trace {phase}");
                            let _ = out.flush();
                        });
                        let caps = config
                            .acceptance
                            .as_ref()
                            .map(|a| a.caps())
                            .ok_or_else(|| anyhow::anyhow!("acceptance section missing"))?;
                        let used = kod_host::acceptance::durable_spend_since(
                            &config.paths.dispatcher_db,
                            seq,
                        )?;
                        Some(std::sync::Arc::new(
                            kod_host::acceptance::SuiteBudget::resume(caps, used)?,
                        ))
                    }
                };
                let origin = match &test_api {
                    #[cfg(feature = "connected-test-support")]
                    Some(api) => kod_host::service::AdapterOrigin::Loopback(api.clone(), suite),
                    _ => kod_host::service::AdapterOrigin::Production(suite),
                };
                kod_host::service::serve_refreshing_from(
                    config.clone(),
                    parts,
                    tracker,
                    prepared.lock,
                    origin,
                    async {
                        let term = tokio::signal::unix::signal(
                            tokio::signal::unix::SignalKind::terminate(),
                        );
                        // No handler means shut down at once (fail closed), not panic.
                        if let Ok(mut term) = term {
                            tokio::select! {
                                _ = tokio::signal::ctrl_c() => {}
                                _ = term.recv() => {}
                            }
                        }
                    },
                )
                .await
            };
            let runtime = tokio::runtime::Runtime::new()?;
            let result = runtime.block_on(run);
            // A stuck blocking tick must not keep the process (or the tracker revoke) waiting.
            kod_host::service::exit_sequence(
                runtime,
                result,
                std::time::Duration::from_secs(5),
                || creds.as_ref().map_or(Ok(()), |c| c.shutdown()),
            )
        }
        Command::Snapshot(Snapshot::Activate { config, manifest }) => {
            let config = kod_host::config::FsConfig::load(&config)?;
            kod_host::records::activate_cli(&config, &manifest)
        }
    }
}
