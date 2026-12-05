use anyhow::Result;
use clap::{Parser, Subcommand};
use std::path::PathBuf;
#[derive(Parser)]
struct Cli {
    /// Work on this project (a GitHub repository, owner/name): its file is
    /// ~/.config/kod/projects/<owner>--<name>/project.json. Not with --config or KOD_CONFIG.
    #[arg(long, global = true, value_name = "OWNER/NAME")]
    project: Option<String>,
    #[command(subcommand)]
    command: Command,
}
#[derive(Subcommand)]
enum Command {
    Accept {
        #[arg(long, env = "KOD_CONFIG", default_value_os_t = kod_host::config::default_path())]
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
        #[arg(long, env = "KOD_CONFIG", default_value_os_t = kod_host::config::default_path())]
        config: PathBuf,
    },
    #[command(subcommand)]
    Chatgpt(Chatgpt),
    /// Compare the repository's protection rulesets and settings with what this kod needs.
    /// `serve` does the same every 10 minutes and keeps a `kod:drift` issue with the fix.
    Drift {
        #[arg(long, env = "KOD_CONFIG", default_value_os_t = kod_host::config::default_path())]
        config: PathBuf,
        /// Offer to apply each fix with the GitHub CLI, signed in as you (needs admin rights).
        #[arg(long)]
        fix: bool,
        /// With --fix, apply every fix without asking.
        #[arg(long, requires = "fix")]
        yes: bool,
    },
    /// Set up this host: a few questions, working defaults for the rest, then a check.
    Init {
        /// The configuration file to write. Run again on an existing file to fill in what is missing.
        #[arg(long, env = "KOD_CONFIG", default_value_os_t = kod_host::config::default_path())]
        config: PathBuf,
        /// Show and change every setting, not only the ones without a default.
        #[arg(long)]
        advanced: bool,
    },
    /// Split a single-file config into the shared host file and a project file for its
    /// repository. No data moves; the old file is renamed `<name>.migrated`.
    Migrate {
        /// The single-file config to split.
        #[arg(long, env = "KOD_CONFIG", default_value_os_t = kod_host::config::default_path())]
        config: PathBuf,
        /// Migrate without asking.
        #[arg(long)]
        yes: bool,
    },
    #[command(subcommand)]
    Repo(Repo),
    Serve {
        #[arg(long, env = "KOD_CONFIG", default_value_os_t = kod_host::config::default_path())]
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
enum Chatgpt {
    /// Sign in with ChatGPT so the gateway can use your ChatGPT plan; run again to sign in anew.
    /// On a config that uses another provider, it offers to switch the config first.
    Login {
        #[arg(long, env = "KOD_CONFIG", default_value_os_t = kod_host::config::default_path())]
        config: PathBuf,
    },
}
#[derive(Subcommand)]
enum Repo {
    /// Connect the GitHub repository this host works on; its ids are looked up with the App key.
    Add {
        #[arg(long, env = "KOD_CONFIG", default_value_os_t = kod_host::config::default_path())]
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
    /// Stage approved documents into a new directory, with the manifest written for you.
    Stage {
        #[arg(long, env = "KOD_CONFIG", default_value_os_t = kod_host::config::default_path())]
        config: PathBuf,
        /// A new, empty directory for the staged snapshot.
        #[arg(long)]
        out: PathBuf,
        /// An approved document as LINK=FILE (for example design=docs/design.md); repeat for more.
        /// Documents already active and not named here are carried over unchanged.
        #[arg(long = "doc", required = true)]
        docs: Vec<kod_host::snapshot::Doc>,
        /// Where the sign-off is recorded: an issue, PR or review link, or a ticket id.
        #[arg(long)]
        approval_ref: String,
        /// Who signed off; defaults to the policy owner in people.json.
        #[arg(long)]
        approved_by: Option<String>,
        /// The data class; defaults to the policy's only class.
        #[arg(long)]
        class: Option<String>,
        /// Treat every domain change in this snapshot as breaking for every context, even one
        /// the model diff finds compatible. Open work pinned to the old models goes stale.
        #[arg(long)]
        breaking: bool,
    },
    /// Publish a staged snapshot. The gate App is needed only when kod has open pull requests.
    Activate {
        #[arg(long, env = "KOD_CONFIG", default_value_os_t = kod_host::config::default_path())]
        config: PathBuf,
        #[arg(long)]
        manifest: PathBuf,
    },
}
impl Command {
    fn config_mut(&mut self) -> &mut PathBuf {
        match self {
            Command::Init { config, .. }
            | Command::Migrate { config, .. }
            | Command::Accept { config, .. }
            | Command::Check { config }
            | Command::Drift { config, .. }
            | Command::Serve { config, .. }
            | Command::Chatgpt(Chatgpt::Login { config })
            | Command::Repo(Repo::Add { config, .. })
            | Command::Snapshot(Snapshot::Stage { config, .. })
            | Command::Snapshot(Snapshot::Activate { config, .. }) => config,
        }
    }
    /// The config file a command reads; `init` writes one, so it has none to require.
    fn config(&self) -> Option<&PathBuf> {
        match self {
            Command::Init { .. } => None,
            Command::Accept { config, .. }
            | Command::Check { config }
            | Command::Migrate { config, .. }
            | Command::Drift { config, .. }
            | Command::Serve { config, .. }
            | Command::Chatgpt(Chatgpt::Login { config })
            | Command::Repo(Repo::Add { config, .. })
            | Command::Snapshot(Snapshot::Stage { config, .. })
            | Command::Snapshot(Snapshot::Activate { config, .. }) => Some(config),
        }
    }
}
/// Whether `--config` or `KOD_CONFIG` named the config file, rather than its default.
fn config_named(matches: &clap::ArgMatches) -> bool {
    let mut m = matches;
    while let Some((_, sub)) = m.subcommand() {
        m = sub;
    }
    m.try_get_raw("config").ok().flatten().is_some()
        && m.value_source("config") != Some(clap::parser::ValueSource::DefaultValue)
}
/// Pick the config file: `--project`, else `--config` or `KOD_CONFIG`, else the current
/// folder's project, the only project, or the default single-file config. Returns what the
/// folder search found, when it ran.
fn select_config(
    cli: &mut Cli,
    matches: &clap::ArgMatches,
) -> Result<Option<kod_host::config::project::Found>> {
    use kod_host::config::project;
    let named = config_named(matches);
    if let Some(repo) = cli.project.as_deref() {
        anyhow::ensure!(
            !named,
            "give either --project or a config file (--config or KOD_CONFIG), not both"
        );
        anyhow::ensure!(
            !matches!(cli.command, Command::Migrate { .. }),
            "kod-host migrate reads a single-file config: name it with --config"
        );
        *cli.command.config_mut() = project::project_path(repo)?;
        return Ok(None);
    }
    // init writes the default file; it learns to propose the folder's project separately.
    if named || matches!(cli.command, Command::Init { .. } | Command::Migrate { .. }) {
        return Ok(None);
    }
    let Some(dir) = project::kod_dir() else {
        return Ok(None);
    };
    let folder = std::env::current_dir()
        .ok()
        .and_then(|cwd| project::folder_repo(std::path::Path::new("git"), &cwd));
    let found = project::find(&dir, folder, cli.command.config_mut().clone());
    *cli.command.config_mut() = found.file().to_path_buf();
    Ok(Some(found))
}
fn main() -> Result<()> {
    use clap::{CommandFactory, FromArgMatches};
    use kod_host::config::project::Found;
    let matches = Cli::command().get_matches();
    let mut cli = Cli::from_arg_matches(&matches).unwrap_or_else(|e| e.exit());
    let named = config_named(&matches);
    let found = match select_config(&mut cli, &matches) {
        Ok(found) => found,
        Err(e) => {
            eprintln!("{e:#}");
            std::process::exit(2);
        }
    };
    if let Some(note) = found.as_ref().and_then(Found::note) {
        eprintln!("kod-host: {note}");
    }
    let project = cli.project;
    let command = cli.command;
    if let Some(config) = command.config().filter(|c| !c.exists()) {
        if let Some(repo) = &project {
            let repo = kod_host::config::project::repo_name(repo).unwrap_or_else(|_| repo.clone());
            eprintln!(
                "{repo} is not a kod project yet: there is no {}",
                config.display()
            );
            std::process::exit(2);
        }
        eprintln!(
            "no config file at {}: run kod-host init to create it, or name yours with --config or the KOD_CONFIG environment variable",
            config.display()
        );
        if let Some(Found::Nothing {
            folder, projects, ..
        }) = &found
        {
            if let Some(repo) = folder {
                eprintln!("this folder is {repo} on GitHub, which is not a kod project yet");
            }
            if !projects.is_empty() {
                eprintln!(
                    "projects set up: {}; pick one with --project owner/name or run kod-host in its folder",
                    projects.join(", ")
                );
            }
        }
        std::process::exit(2);
    }
    match command {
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
                let unconnected = kod_host::config::value(&config).ok().is_some_and(|v| {
                    v.pointer("/github/product/repository_id") == Some(&serde_json::json!(0))
                });
                if unconnected {
                    eprintln!(
                        "no repository connected yet: run kod-host repo add --config {}",
                        config.display()
                    );
                } else if kod_host::config::FsConfig::load_for_snapshot(&config).is_ok() {
                    eprintln!(
                        "no approved documents yet: stage them with kod-host snapshot stage --config {0} --out DIR --doc design=FILE --approval-ref REF,\nthen kod-host snapshot activate --config {0} --manifest DIR/manifest.json",
                        config.display()
                    );
                }
                return Err(e);
            }
            let c = kod_host::config::FsConfig::parse(&config)?;
            println!("configuration valid");
            for line in kod_host::config::summary(&c) {
                println!("  {line}");
            }
            Ok(())
        }
        Command::Drift { config, fix, yes } => {
            let c = kod_host::config::FsConfig::parse(&config)?;
            let options = kod_host::drift::Options {
                fix,
                yes,
                ..Default::default()
            };
            wizard_exit(kod_host::drift::run(
                &c,
                &options,
                std::io::stdin().lock(),
                std::io::stdout(),
            ))
        }
        Command::Init { config, advanced } => {
            let options = wizard_options(advanced);
            let (input, output) = (std::io::stdin().lock(), std::io::stdout());
            let dir = kod_host::config::project::kod_dir();
            wizard_exit(match (&project, dir) {
                (Some(repo), Some(dir)) => {
                    let repo = kod_host::config::project::repo_name(repo)?;
                    kod_host::init::project(&config, &repo, &dir, input, output, options)
                }
                (None, Some(dir)) if !named => kod_host::init::here::run(
                    &config,
                    &std::env::current_dir()?,
                    &dir,
                    std::path::Path::new("git"),
                    input,
                    output,
                    options,
                ),
                _ => kod_host::init::run(&config, input, output, options),
            })
        }
        Command::Chatgpt(Chatgpt::Login { config }) => {
            if !kod_host::chatgpt::uses_chatgpt(&config)? {
                // Another provider: offer to switch the config, which signs in on the way.
                wizard_exit(kod_host::init::chatgpt_switch(
                    &config,
                    std::io::stdin().lock(),
                    std::io::stdout(),
                    wizard_options(false),
                ))
            }
            let file = kod_host::chatgpt::login_file(&config)?;
            kod_host::chatgpt::login_to(
                &file,
                &kod_host::chatgpt::Endpoints::default(),
                &mut std::io::stdout(),
            )?;
            Ok(())
        }
        Command::Migrate { config, yes } => {
            let dir = kod_host::config::project::kod_dir()
                .ok_or_else(|| anyhow::anyhow!("neither XDG_CONFIG_HOME nor HOME is set"))?;
            wizard_exit(kod_host::migrate::run(
                &config,
                &dir,
                yes,
                std::io::stdin().lock(),
                std::io::stdout(),
            ))
        }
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
        Command::Snapshot(Snapshot::Stage {
            config: path,
            out,
            docs,
            approval_ref,
            approved_by,
            class,
            breaking,
        }) => {
            let config = kod_host::config::FsConfig::load_for_snapshot(&path)?;
            let at = chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true);
            let manifest = kod_host::snapshot::stage(
                &config,
                &out,
                &docs,
                &kod_host::snapshot::Approval {
                    reference: approval_ref,
                    by: approved_by,
                    class,
                    at,
                    breaking,
                },
            )?;
            println!(
                "staged {}\nreview it, then run: kod-host snapshot activate --config {} --manifest {}",
                manifest.display(),
                path.display(),
                manifest.display()
            );
            Ok(())
        }
        Command::Snapshot(Snapshot::Activate { config, manifest }) => {
            let config = kod_host::config::FsConfig::load_for_snapshot(&config)?;
            kod_host::records::activate_cli(&config, &manifest)?;
            println!("activated {}", manifest.display());
            Ok(())
        }
    }
}
