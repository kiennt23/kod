//! Startup, route mounting and shutdown ordering for the connected host.
use anyhow::{Result, bail};
use axum::Router;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use tokio::sync::watch;

pub fn recover_then_open<T>(
    recover: impl FnOnce() -> Result<()>,
    open: impl FnOnce() -> Result<T>,
) -> Result<T> {
    recover()?;
    open()
}

/// Quiesces first, then runs revoke and stop concurrently; every phase runs even if another failed.
pub fn cleanup_all(
    quiesce: impl FnOnce() -> Result<()>,
    revoke: impl FnOnce() -> Result<()> + Send,
    stop: impl FnOnce() -> Result<()> + Send,
) -> Result<()> {
    // Revocation and container stop run side by side so a failing revoke never delays the stop.
    let q = quiesce();
    let (r, s) = std::thread::scope(|sc| {
        let r = sc.spawn(revoke);
        let s = stop();
        (
            r.join()
                .unwrap_or_else(|_| Err(anyhow::anyhow!("revoke panicked"))),
            s,
        )
    });
    let outcomes = [q, r, s];
    let errors: Vec<String> = outcomes
        .into_iter()
        .filter_map(Result::err)
        .map(|e| kod_tool_gateway::scrub(&format!("{e:#}")))
        .collect();
    if !errors.is_empty() {
        bail!("cleanup remains pending: {}", errors.join("; "));
    }
    Ok(())
}

/// Public ingress gets only `control`; tool and model routes stay internal.
pub fn split_routes(control: Router, tools: Router, model: Router) -> (Router, Router) {
    (control, tools.fallback_service(model))
}

pub fn instance_lock(private_root: &std::path::Path) -> Result<std::fs::File> {
    use anyhow::{Context, ensure};
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    let root = std::fs::symlink_metadata(private_root)?;
    ensure!(
        root.is_dir() && !root.file_type().is_symlink() && root.permissions().mode() & 0o077 == 0,
        "host root must be private"
    );
    let path = private_root.join("host.lock");
    match std::fs::symlink_metadata(&path) {
        Ok(m) => ensure!(
            m.is_file() && !m.file_type().is_symlink(),
            "invalid host lock file"
        ),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    ensure!(
        file.metadata()?.permissions().mode() & 0o077 == 0,
        "host lock must be private"
    );
    file.try_lock().context("another host owns this runtime")?;
    Ok(file)
}

/// Creates `path` as an empty owner-only file unless it already exists (never following a link).
fn create_private(path: &std::path::Path) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    match std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
    {
        Ok(_) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => Ok(()),
        Err(e) => Err(e.into()),
    }
}

/// Revocation and stop confirmation are polled, not awaited: the first call
/// starts remote work and reports pending. Retry until confirmed or the bound.
pub fn retry_until_confirmed(mut f: impl FnMut() -> Result<()>) -> Result<()> {
    let end = std::time::Instant::now() + CONFIRM_WITHIN;
    loop {
        match f() {
            Ok(()) => return Ok(()),
            Err(e) if std::time::Instant::now() >= end => return Err(e),
            Err(_) => std::thread::sleep(std::time::Duration::from_millis(50)),
        }
    }
}
/// Longer than a healthy tick (250 ms) plus a store retry, far shorter than a hung call.
const WORKER_JOIN: std::time::Duration = std::time::Duration::from_secs(5);
const CONFIRM_WITHIN: std::time::Duration = std::time::Duration::from_secs(20);

pub async fn recover_and_attach(
    runtime: Arc<crate::runtime::Runtime>,
    open_dispatcher: impl FnOnce() -> Result<kod_dispatcher::Dispatcher> + Send + 'static,
) -> Result<Arc<kod_dispatcher::Dispatcher>> {
    tokio::task::spawn_blocking(move || {
        let dispatcher = Arc::new(recover_then_open(
            || retry_until_confirmed(|| runtime.recover_local()),
            open_dispatcher,
        )?);
        runtime.attach(Arc::downgrade(&dispatcher))?;
        Ok(dispatcher)
    })
    .await?
}

/// Admission state: `ready` is the guard read by the dispatcher; `shutting_down` is sticky.
#[derive(Clone, Default)]
pub struct Admission {
    pub ready: Arc<AtomicBool>,
    pub shutting_down: Arc<AtomicBool>,
}
impl Admission {
    pub fn close_for_shutdown(&self) {
        self.shutting_down.store(true, Ordering::Release);
        self.ready.store(false, Ordering::Release);
    }
    /// Re-opens only when nothing forbids it; re-checks so a racing shutdown wins.
    fn reopen(&self, cleanup_pending: bool) {
        if self.shutting_down.load(Ordering::Acquire) || cleanup_pending {
            return;
        }
        self.ready.store(true, Ordering::Release);
        if self.shutting_down.load(Ordering::Acquire) {
            self.ready.store(false, Ordering::Release);
        }
    }
}

pub async fn dispatch_worker(
    dispatcher: Arc<kod_dispatcher::Dispatcher>,
    admission: Admission,
    cleanup_pending: Arc<dyn Fn() -> bool + Send + Sync>,
    stop: watch::Receiver<bool>,
) -> Result<()> {
    worker_loop(
        Arc::new(move |allow| dispatcher.work_once_with_admission(allow)),
        admission,
        cleanup_pending,
        stop,
        std::time::Duration::from_millis(250),
    )
    .await
}

/// Polls the tracker every `period` until stopped, the first time at once. A
/// failed poll is logged and tried again at the next tick: it queues nothing,
/// keeps the cursor and leaves admission as it is, as an undelivered webhook
/// would. A poll still in flight at shutdown finishes on its own thread; what
/// it queues waits for the next start.
pub async fn poll_loop(
    dispatcher: Arc<kod_dispatcher::Dispatcher>,
    mut stop: watch::Receiver<bool>,
    period: std::time::Duration,
) {
    let mut tick = tokio::time::interval(period);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        if *stop.borrow() {
            return;
        }
        tokio::select! {
            biased;
            _ = stop.changed() => return,
            _ = tick.tick() => {
                let d = dispatcher.clone();
                let error = match tokio::task::spawn_blocking(move || d.poll()).await {
                    Ok(Ok(_)) => continue,
                    Ok(Err(error)) => format!("{error:#}"),
                    Err(error) => error.to_string(),
                };
                eprintln!("tracker poll failed: {}", kod_tool_gateway::scrub(&error));
            }
        }
    }
}

/// A failed tick closes admission; a later successful tick re-opens it unless cleanup is
/// pending or shutdown has begun. Ticks run (cancel/cleanup deliveries) whether or not ready.
pub async fn worker_loop(
    work: Arc<dyn Fn(bool) -> Result<bool> + Send + Sync>,
    admission: Admission,
    cleanup_pending: Arc<dyn Fn() -> bool + Send + Sync>,
    mut stop: watch::Receiver<bool>,
    period: std::time::Duration,
) -> Result<()> {
    let mut tick = tokio::time::interval(period);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        if *stop.borrow() {
            return Ok(());
        }
        tokio::select! {
            biased;
            _ = stop.changed() => return Ok(()),
            _ = tick.tick() => {
                let w = work.clone();
                let allow = admission.ready.load(Ordering::Acquire);
                let result = tokio::task::spawn_blocking(move || w(allow)).await;
                // Checked (and, in the host, retried) on every tick, even when the tick failed,
                // so a failed revocation is retried while the dispatcher itself is erroring.
                let pending = cleanup_pending();
                let error = match result {
                    Ok(Ok(_)) => None,
                    Ok(Err(error)) => Some(format!("{error:#}")),
                    Err(error) => Some(error.to_string()),
                };
                match error {
                    Some(error) => {
                        admission.ready.store(false, Ordering::Release);
                        eprintln!("maintenance retry: {}", kod_tool_gateway::scrub(&error));
                    }
                    None => admission.reopen(pending),
                }
            }
        }
    }
}

/// Everything `serve` takes from outside the config files. The tracker is
/// built by the caller because its credentials are not part of the host config.
#[derive(Clone)]
pub struct Parts {
    pub tracker: Arc<dyn kod_tracker::Tracker>,
    pub artifacts: Arc<crate::artifacts::Artifacts>,
    pub base: Arc<dyn Fn() -> Result<String> + Send + Sync>,
    pub now: Arc<dyn Fn() -> i64 + Send + Sync>,
    pub execute: crate::runtime::Execute,
    /// Called with the name of each startup/shutdown phase as it begins.
    pub trace: Arc<dyn Fn(&str) + Send + Sync>,
}

pub fn system_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_secs() as i64)
}

/// Production parts over an already-built tracker: mirror head, wall clock,
/// the real runner.
pub fn production_parts(
    config: &Arc<crate::config::FsConfig>,
    tracker: Arc<dyn kod_tracker::Tracker>,
) -> Result<Parts> {
    let artifacts = Arc::new(crate::artifacts::Artifacts::new(
        config.paths.approval_manifest.clone(),
        &config.paths.policy_dir,
    )?);
    let (mirror, branch) = (
        config.paths.mirror.clone(),
        config.github.product.base_branch.clone(),
    );
    Ok(Parts {
        tracker,
        artifacts,
        base: Arc::new(move || crate::production::mirror_base(&mirror, &branch)),
        now: Arc::new(system_now),
        execute: crate::production::execute(config.clone()),
        trace: Arc::new(|_| {}),
    })
}

pub struct Service {
    pub runtime: Arc<crate::runtime::Runtime>,
    pub registry: kod_llm_proxy::RunRegistry,
    pub dispatcher: Arc<kod_dispatcher::Dispatcher>,
    pub ingress: std::net::SocketAddr,
    pub gateway: std::net::SocketAddr,
    admission: Admission,
    stop: watch::Sender<bool>,
    worker: tokio::task::JoinHandle<Result<()>>,
    listeners: Vec<tokio::task::JoinHandle<()>>,
    trace: Arc<dyn Fn(&str) + Send + Sync>,
    _lock: std::fs::File,
}

fn private_subdir(path: &std::path::Path) -> Result<std::path::PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(path)?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700))?;
    Ok(path.to_owned())
}

/// Where the host's GitHub adapters point, and (acceptance only) the suite-wide ledger every
/// model request must reserve against. `serve` uses `Production(None)`.
#[derive(Clone)]
pub enum AdapterOrigin {
    Production(Option<Arc<crate::acceptance::SuiteBudget>>),
    #[cfg(feature = "connected-test-support")]
    Loopback(String, Option<Arc<crate::acceptance::SuiteBudget>>),
}
impl AdapterOrigin {
    fn suite(&self) -> Option<Arc<crate::acceptance::SuiteBudget>> {
        match self {
            Self::Production(suite) => suite.clone(),
            #[cfg(feature = "connected-test-support")]
            Self::Loopback(_, suite) => suite.clone(),
        }
    }
    fn open(
        &self,
        config: &crate::config::FsConfig,
        dir: &std::path::Path,
    ) -> Result<kod_tool_gateway::github::GitHub> {
        match self {
            Self::Production(_) => kod_tool_gateway::github::GitHub::new(
                config.github.product.clone(),
                config.github.app.clone(),
                dir,
            ),
            #[cfg(feature = "connected-test-support")]
            Self::Loopback(api, _) => kod_tool_gateway::github::GitHub::with_test_api(
                config.github.product.clone(),
                config.github.app.clone(),
                dir,
                api,
                Arc::new(system_now),
            ),
        }
    }
}

struct Assembled {
    runtime: Arc<crate::runtime::Runtime>,
    registry: kod_llm_proxy::RunRegistry,
    tool: Arc<kod_tool_gateway::Gateway>,
    model_router: Router,
    policy: Arc<kod_policy::Policy>,
    audit: Arc<kod_audit::AuditLog>,
    dcfg: kod_dispatcher::Config,
    cli_keys: Vec<(String, Vec<u8>)>,
}

/// Blocking: GitHub's HTTP client owns a runtime that must not be built or dropped on an async thread.
fn assemble(
    config: &Arc<crate::config::FsConfig>,
    parts: Parts,
    origin: &AdapterOrigin,
) -> Result<Assembled> {
    use anyhow::Context;
    let p = &config.paths;
    let m = &config.model;
    // Recovery reads the dispatcher database before the dispatcher opens it. It is created
    // owner-only whatever the umask, so the next start's private-file check accepts it (SQLite
    // gives its -wal and -shm files the database's own mode).
    create_private(&p.dispatcher_db)?;
    drop(kod_dispatcher::store::open(&p.dispatcher_db)?);
    let policy = Arc::new(kod_policy::Policy::load(&p.policy_dir).context("loading policy")?);
    let audit = Arc::new(kod_audit::AuditLog::open(&p.audit_db).context("opening audit log")?);
    let auth = match m.provider {
        crate::config::Provider::Anthropic => {
            let key = String::from_utf8(crate::config::read_private(&m.api_key_file)?)?;
            kod_llm_proxy::Auth::ApiKey(key.trim().parse().context("invalid model api key")?)
        }
        crate::config::Provider::Chatgpt => {
            // Checks the file is owner-only before the gateway takes it over.
            crate::config::read_private(&m.api_key_file)?;
            kod_llm_proxy::Auth::Plan(Arc::new(
                kod_llm_proxy::chatgpt::PlanLogin::load(&m.api_key_file)
                    .context("loading the ChatGPT sign-in")?,
            ))
        }
    };
    let models = m.models.clone();
    let prices = kod_llm_proxy::config::parse_prices(
        &String::from_utf8(crate::config::read_local(&m.prices)?)?,
        &models,
    )?;
    let (model_router, registry) = kod_llm_proxy::app_with_registry(kod_llm_proxy::Config {
        endpoint: kod_llm_proxy::Endpoint {
            name: m.endpoint_name.clone(),
            upstream: m.upstream.trim_end_matches('/').to_owned(),
            auth,
        },
        allowed_paths: kod_llm_proxy::config::parse_paths(&m.allowed_paths)?,
        limits: kod_llm_proxy::Limits {
            allowed_models: models,
            max_tokens: m.max_tokens,
            max_body: m.max_body,
            max_requests: m.max_requests,
            max_concurrent: m.max_concurrent,
        },
        prices,
        runs: Default::default(),
        policy: policy.clone(),
        audit: audit.clone(),
    });
    let durable = Arc::new(crate::runtime::model_sink::DurableSink(
        p.dispatcher_db.clone(),
    ));
    registry.set_reservation_sink(match origin.suite() {
        Some(budget) => Arc::new(crate::acceptance::SuiteSink::new(budget, durable)),
        None => durable,
    })?;
    let github =
        Arc::new(origin.open(config, &private_subdir(&p.credential_dir.join("publish"))?)?);
    let workspace = Arc::new(crate::workspace::CollectedWorkspace::default());
    let gate = Arc::new(kod_eval::connected::SpawnGate::default());
    let tool = Arc::new(kod_tool_gateway::Gateway::new(
        policy.clone(),
        audit.clone(),
        kod_tool_gateway::Adapters {
            tracker: parts.tracker.clone(),
            docs: parts.artifacts.clone(),
            stopped: crate::runtime::stopped_reader(p.dispatcher_db.clone()),
            broker: github.clone(),
            forge: github.clone(),
            workspace: workspace.clone(),
        },
        kod_tool_gateway::forge::Identity {
            name: config.github.agent_name.clone(),
            email: config.github.agent_email.clone(),
        },
    )?);
    let resolve = crate::production::resolve(
        config.clone(),
        crate::production::Sources {
            tracker: parts.tracker.clone(),
            artifacts: parts.artifacts.clone(),
            base: parts.base.clone(),
            now: parts.now.clone(),
        },
    );
    let runtime = crate::runtime::Runtime::new(
        config.clone(),
        crate::runtime::RuntimeAdapters {
            tool: tool.clone(),
            model: registry.clone(),
            github,
            workspace,
            gate,
            resolve,
            execute: parts.execute.clone(),
        },
    );
    let dcfg = kod_dispatcher::Config::load(&config.dispatcher_config)?;
    let mut cli_keys = vec![(
        dcfg.owner.clone(),
        crate::config::read_private(&config.github.owner_key_file)?,
    )];
    if let (Some(b), Some(f)) = (&dcfg.backup, &config.github.backup_key_file) {
        cli_keys.push((b.clone(), crate::config::read_private(f)?));
    }
    // Required sources must answer before anything is opened.
    parts.artifacts.current_manifest()?;
    (parts.base)()?;
    Ok(Assembled {
        runtime,
        registry,
        tool,
        model_router,
        policy,
        audit,
        dcfg,
        cli_keys,
    })
}

impl Service {
    /// Order: lock, orphan/lease reconcile + tombstones + dispatcher recovery
    /// + confirmed cleanup (one `recover_and_attach`), then listeners, then ready.
    ///   Any failure after recovery starts runs the cleanup path before returning.
    pub async fn start(config: Arc<crate::config::FsConfig>, parts: Parts) -> Result<Service> {
        use anyhow::Context;
        (parts.trace)("lock");
        let root = config
            .paths
            .dispatcher_db
            .parent()
            .context("dispatcher_db has no parent")?;
        let lock = instance_lock(root)?;
        Self::start_locked(config, parts, lock).await
    }

    /// Acceptance-only origin selection. The real adapter validates literal loopback.
    #[cfg(feature = "connected-test-support")]
    pub async fn start_connected_fixture(
        config: Arc<crate::config::FsConfig>,
        parts: Parts,
        api: &str,
        suite: Option<Arc<crate::acceptance::SuiteBudget>>,
    ) -> Result<Service> {
        use anyhow::Context;
        let origin = AdapterOrigin::Loopback(api.to_owned(), suite);
        let root = config
            .paths
            .dispatcher_db
            .parent()
            .context("dispatcher_db has no parent")?;
        let lock = instance_lock(root)?;
        Self::start_inner(config, parts, lock, origin).await
    }

    /// `start` for a caller that already holds the instance lock (see `prepare`).
    pub async fn start_locked(
        config: Arc<crate::config::FsConfig>,
        parts: Parts,
        lock: std::fs::File,
    ) -> Result<Service> {
        Self::start_locked_from(config, parts, lock, AdapterOrigin::Production(None)).await
    }

    /// `start_locked` with the adapters' origin chosen (live acceptance adds its suite ledger).
    pub async fn start_locked_from(
        config: Arc<crate::config::FsConfig>,
        parts: Parts,
        lock: std::fs::File,
        origin: AdapterOrigin,
    ) -> Result<Service> {
        // The lock stays held (dup shares the flock) while a failed start cleans up durable runs.
        let held = lock.try_clone()?;
        match Self::start_inner(config.clone(), parts, lock, origin).await {
            Ok(s) => Ok(s),
            Err(cause) => {
                let cleaned = tokio::task::spawn_blocking(move || safety_cleanup(&config)).await;
                drop(held);
                match cleaned {
                    Ok(Ok(())) => Err(cause),
                    Ok(Err(e)) => Err(cause.context(format!("safety cleanup incomplete: {e:#}"))),
                    Err(e) => Err(cause.context(format!("safety cleanup panicked: {e}"))),
                }
            }
        }
    }

    async fn start_inner(
        config: Arc<crate::config::FsConfig>,
        parts: Parts,
        lock: std::fs::File,
        origin: AdapterOrigin,
    ) -> Result<Service> {
        use anyhow::Context;
        let trace = parts.trace.clone();
        let t = |p: &str| trace(p);
        let (cfg, tr) = (config.clone(), parts.tracker.clone());
        let known_contexts: kod_dispatcher::KnownContexts = {
            let artifacts = parts.artifacts.clone();
            Arc::new(move || artifacts.known_contexts())
        };
        let active_links: kod_dispatcher::ActiveLinks = {
            let artifacts = parts.artifacts.clone();
            Arc::new(move || artifacts.active_links())
        };
        let parts2 = Parts {
            trace: trace.clone(),
            ..parts
        };
        let assembly_origin = origin.clone();
        let asm = tokio::task::spawn_blocking(move || assemble(&cfg, parts2, &assembly_origin))
            .await
            .context("assembly panicked")??;
        let Assembled {
            runtime,
            registry,
            tool,
            model_router,
            policy,
            audit,
            dcfg,
            cli_keys,
        } = asm;
        let (p, parts_tracker) = (&config.paths, tr);
        let admission = Admission::default();
        let guard = {
            let (ready, rt) = (admission.ready.clone(), Arc::downgrade(&runtime));
            Arc::new(move || {
                ready.load(Ordering::Acquire) && rt.upgrade().is_some_and(|r| !r.cleanup_pending())
            })
        };
        t("recover");
        // Unconfirmed revocation refuses the start, so admission never opens. The live publish
        // GitHub owns its dir lock and is recovered by runtime cleanup.
        let leased = config.clone();
        tokio::task::spawn_blocking(move || {
            recover_leases_with(&leased, &LEASE_DIRS[1..], &|dir| origin.open(&leased, dir))
        })
        .await
        .context("lease recovery panicked")??;
        let (db, tracker, gateway) = (p.dispatcher_db.clone(), parts_tracker, runtime.clone());
        let tr = trace.clone();
        let dispatcher = recover_and_attach(runtime.clone(), move || {
            tr("dispatcher");
            let mut d =
                kod_dispatcher::Dispatcher::open(dcfg, &db, Ok(policy), audit, tracker, gateway)?
                    .with_admission_guard(guard)
                    .with_known_contexts(known_contexts)
                    .with_active_links(active_links);
            for (login, key) in cli_keys {
                d = d.with_cli_key(&login, &key);
            }
            Ok(d)
        })
        .await
        .inspect_err(|_| {
            // The cleanup failed or is pending; the next start retries from durable identities.
        })?;
        let (stop, stop_rx) = watch::channel(false);
        let build = async {
            t("bind");
            let n = &config.networking;
            let ingress = tokio::net::TcpListener::bind(n.ingress_listen).await?;
            let gateway = tokio::net::TcpListener::bind(n.gateway_listen).await?;
            Ok::<_, anyhow::Error>((ingress, gateway))
        };
        let (ingress_l, gateway_l) = match build.await {
            Ok(l) => l,
            Err(e) => {
                let _ = shutdown_cleanup(&runtime, &trace).await;
                let _ = tokio::task::spawn_blocking(move || drop((runtime, dispatcher))).await;
                return Err(e);
            }
        };
        let polling = config.github.trigger == crate::config::Trigger::Poll;
        let (control, tools) = (
            if polling {
                kod_dispatcher::command_router(dispatcher.clone())
            } else {
                kod_dispatcher::router(dispatcher.clone())
            },
            kod_tool_gateway::router(tool, config.networking.accepted_hosts.clone()),
        );
        let (public, internal) = split_routes(control, tools, model_router);
        let (ia, ga) = (ingress_l.local_addr()?, gateway_l.local_addr()?);
        let serve = |l: tokio::net::TcpListener, r: Router, mut s: watch::Receiver<bool>| {
            tokio::spawn(async move {
                let _ = axum::serve(l, r)
                    .with_graceful_shutdown(async move {
                        let _ = s.wait_for(|v| *v).await;
                    })
                    .await;
            })
        };
        let mut listeners = vec![
            serve(ingress_l, public, stop_rx.clone()),
            serve(gateway_l, internal, stop_rx.clone()),
        ];
        if polling {
            listeners.push(tokio::spawn(poll_loop(
                dispatcher.clone(),
                stop_rx.clone(),
                std::time::Duration::from_secs(config.github.poll_seconds),
            )));
        }
        let pending = {
            let rt = Arc::downgrade(&runtime);
            // The worker is the only caller that retries cleanup; probes only read the debt.
            Arc::new(move || {
                rt.upgrade().is_none_or(|r| {
                    r.retry_cleanup();
                    r.cleanup_pending()
                })
            })
        };
        let worker = tokio::spawn(dispatch_worker(
            dispatcher.clone(),
            admission.clone(),
            pending,
            stop_rx,
        ));
        admission.ready.store(true, Ordering::Release);
        t("ready");
        Ok(Service {
            runtime,
            registry,
            dispatcher: dispatcher.clone(),
            ingress: ia,
            gateway: ga,
            admission,
            stop,
            worker,
            listeners,
            trace,
            _lock: lock,
        })
    }

    /// Admission is open and no revocation or container stop is pending.
    pub fn is_ready(&self) -> bool {
        self.admission.ready.load(Ordering::Acquire) && !self.runtime.cleanup_pending()
    }

    /// SIGTERM path: close admission, stop the worker, quiesce/revoke/stop with
    /// every phase attempted, then close the listeners. Err while cleanup is pending.
    pub async fn shutdown(mut self) -> Result<()> {
        (self.trace)("close-admission");
        self.admission.close_for_shutdown();
        (self.trace)("stop-worker");
        let _ = self.stop.send(true);
        // A tick stuck in a blocking call must not hold up quiesce/revoke/stop.
        stop_worker(&mut self.worker, WORKER_JOIN).await;
        let result = shutdown_cleanup(&self.runtime, &self.trace).await;
        (self.trace)("stop-listeners");
        for l in self.listeners {
            let _ = l.await;
        }
        // The last owners hold a blocking HTTP client; drop them off the async threads.
        let Service {
            runtime,
            registry,
            dispatcher,
            ..
        } = self;
        let _ = tokio::task::spawn_blocking(move || drop((runtime, registry, dispatcher))).await;
        result
    }
}

/// Passes `result` through; on error runs the safety cleanup (blocking, so off the async threads).
pub async fn cleanup_on_error<T>(
    config: &Arc<crate::config::FsConfig>,
    result: Result<T>,
) -> Result<T> {
    let Err(cause) = result else { return result };
    let config = config.clone();
    let cleaned = tokio::task::spawn_blocking(move || safety_cleanup(&config))
        .await
        .unwrap_or_else(|e| Err(anyhow::anyhow!("cleanup panicked: {e}")));
    Err(match cleaned {
        Ok(()) => cause,
        Err(e) => cause.context(format!("safety cleanup incomplete: {e:#}")),
    })
}

/// Process exit sequence: drop the runtime without waiting forever on a stuck blocking task, then
/// always run the tracker revoke. A failure of either is reported.
pub fn exit_sequence<T>(
    runtime: tokio::runtime::Runtime,
    result: Result<T>,
    bound: std::time::Duration,
    revoke: impl FnOnce() -> Result<()>,
) -> Result<T> {
    runtime.shutdown_timeout(bound);
    let revoked = revoke();
    result.and_then(|v| revoked.map(|()| v))
}

/// Waits for the worker up to `within`, then aborts it; returns whether it stopped in time.
async fn stop_worker(
    worker: &mut tokio::task::JoinHandle<Result<()>>,
    within: std::time::Duration,
) -> bool {
    if tokio::time::timeout(within, &mut *worker).await.is_ok() {
        return true;
    }
    eprintln!("dispatch worker did not stop in time; continuing with cleanup");
    worker.abort();
    false
}

async fn shutdown_cleanup(
    runtime: &Arc<crate::runtime::Runtime>,
    trace: &Arc<dyn Fn(&str) + Send + Sync>,
) -> Result<()> {
    let (rt, tr) = (runtime.clone(), trace.clone());
    tokio::task::spawn_blocking(move || {
        cleanup_all(
            || {
                tr("quiesce");
                rt.quiesce()
            },
            || {
                tr("revoke");
                retry_until_confirmed(|| rt.revoke_all())
            },
            || {
                tr("stop");
                retry_until_confirmed(|| kod_dispatcher::Gateway::stop_all(rt.as_ref()))
            },
        )
    })
    .await?
}

/// Start, wait for `term` (SIGTERM in `main`), then shut down in order.
pub async fn serve(
    config: Arc<crate::config::FsConfig>,
    parts: Parts,
    term: impl std::future::Future<Output = ()>,
) -> Result<()> {
    let service = Service::start(config, parts).await?;
    term.await;
    service.shutdown().await
}

/// `serve` plus the 30 s status refresh: once at startup and then every `RECONCILE`. The loop
/// is stopped before shutdown begins and never joined, so a stuck status call cannot hold up kill.
pub async fn serve_refreshing(
    config: Arc<crate::config::FsConfig>,
    parts: Parts,
    tracker: Arc<kod_tracker::github::GitHub>,
    lock: std::fs::File,
    term: impl std::future::Future<Output = ()>,
) -> Result<()> {
    serve_refreshing_from(
        config,
        parts,
        tracker,
        lock,
        AdapterOrigin::Production(None),
        term,
    )
    .await
}

/// `serve_refreshing` with the adapters' origin chosen; see [`AdapterOrigin`].
pub async fn serve_refreshing_from(
    config: Arc<crate::config::FsConfig>,
    parts: Parts,
    tracker: Arc<kod_tracker::github::GitHub>,
    lock: std::fs::File,
    origin: AdapterOrigin,
    term: impl std::future::Future<Output = ()>,
) -> Result<()> {
    (parts.trace)("lock");
    let service =
        Service::start_locked_from(config.clone(), parts.clone(), lock, origin.clone()).await?;
    (parts.trace)(&format!("ingress {}", service.ingress));
    // The refresher's GitHub clients are blocking (each owns a runtime): build them off ours.
    let refresh = {
        let (config, parts, origin) = (config.clone(), parts.clone(), origin.clone());
        tokio::task::spawn_blocking(move || start_refresh(&config, &parts, tracker, &origin))
            .await
            .map_err(|e| anyhow::anyhow!("refresh start panicked: {e}"))
            .and_then(|r| r)
    };
    let (refresher, adopter, watcher) = match refresh {
        Ok(r) => r,
        Err(e) => {
            return match service.shutdown().await {
                Ok(()) => Err(e),
                Err(s) => Err(e.context(format!("shutdown incomplete: {s:#}"))),
            };
        }
    };
    term.await;
    refresher.stop();
    adopter.stop();
    if let Some(w) = watcher {
        w.stop();
    }
    service.shutdown().await
}

fn start_refresh(
    config: &Arc<crate::config::FsConfig>,
    parts: &Parts,
    tracker: Arc<kod_tracker::github::GitHub>,
    origin: &AdapterOrigin,
) -> Result<(
    crate::refresh::Refresher,
    crate::bootstrap::Adopter,
    Option<crate::drift::Watcher>,
)> {
    let notices: Arc<dyn crate::drift::Notices> = tracker.clone();
    let dir = private_subdir(&config.paths.credential_dir.join("refresh"))?;
    let adoption = Arc::new(origin.open(
        config,
        &private_subdir(&config.paths.credential_dir.join("bootstrap-github"))?,
    )?);
    let scratch = private_subdir(&config.paths.credential_dir.join("refresh-records"))?;
    let product = Arc::new(origin.open(config, &dir)?);
    let source = crate::refresh::Timed::production(Arc::new(crate::refresh::WorkflowSource {
        tracker: parts.tracker.clone(),
        artifacts: parts.artifacts.clone(),
        dispatcher_db: config.paths.dispatcher_db.clone(),
        scratch,
        open: Arc::new(move || {
            Ok(product
                .open_pulls()?
                .into_iter()
                .map(|p| p.branch)
                .collect())
        }),
    }));
    let db = config.paths.dispatcher_db.clone();
    let (cfg, audit_db) = (config.clone(), config.paths.audit_db.clone());
    let db2 = db.clone();
    let blocked = crate::refresh::BlockedLog::default();
    let refresher = crate::refresh::Refresher::spawn(
        move || {
            kod_dispatcher::store::open(&db2)
                .and_then(|c| crate::refresh::stories(&c))
                .unwrap_or_default()
        },
        move |story| {
            let mut c = kod_dispatcher::store::open(&db)?;
            let audit = kod_audit::AuditLog::open(&audit_db)?;
            crate::refresh::refresh_story(&cfg, &tracker, &source, &audit, &mut c, story)
                .inspect(|_| blocked.clear(story))
                .inspect_err(|e| blocked.record(&audit, story, e))
        },
        crate::deadlines::RECONCILE,
    );
    let adopter = crate::bootstrap::Adopter::spawn(
        config.clone(),
        parts.tracker.clone(),
        adoption,
        crate::deadlines::BOOTSTRAP,
    );
    // Drift is watched on a real host only: not against the loopback fixture, and not during a
    // live acceptance run, which must not file issues of its own.
    let watcher = matches!(origin, AdapterOrigin::Production(None)).then(|| {
        crate::drift::Watcher::spawn(
            config.clone(),
            crate::init::GITHUB_API.into(),
            notices,
            crate::deadlines::DRIFT,
        )
    });
    Ok((refresher, adopter, watcher))
}

/// What `prepare` hands to the service: the validated config, the instance lock and the caller's extra.
pub struct Prepared<T> {
    pub config: Arc<crate::config::FsConfig>,
    pub lock: std::fs::File,
    pub extra: T,
}

/// Boot gate. Order: path validation, instance lock, full validation, caller start (tracker
/// credentials). Nothing is touched before the lock; a failure after it runs safety cleanup.
pub fn prepare<T>(
    config: crate::config::FsConfig,
    start: impl FnOnce(&Arc<crate::config::FsConfig>) -> Result<T>,
) -> Result<Prepared<T>> {
    use anyhow::Context;
    config.validate_paths()?;
    let config = Arc::new(config);
    let root = config
        .paths
        .dispatcher_db
        .parent()
        .context("dispatcher_db has no parent")?;
    let lock = instance_lock(root)?;
    let fail = |cause: anyhow::Error| -> anyhow::Error {
        match safety_cleanup(&config) {
            Ok(()) => cause,
            Err(e) => cause.context(format!("safety cleanup incomplete: {e:#}")),
        }
    };
    if let Err(e) = config.validate_local() {
        return Err(fail(e));
    }
    match start(&config) {
        Ok(extra) => Ok(Prepared {
            config,
            lock,
            extra,
        }),
        Err(e) => Err(fail(e)),
    }
}

/// Product-token lease directories under `credential_dir`: publish, the 30s refresh listing and
/// snapshot activation all mint write-scoped installation tokens.
// ponytail: listing still mints contents/pull_requests:write (issuance verifies that exact set);
// a read-only mint needs a per-purpose permission set threaded through issuance.
pub const LEASE_DIRS: [&str; 3] = ["publish", "refresh", "activate"];

/// Revokes every leftover lease in each product dir; every dir is attempted, any unconfirmed revoke is an error.
pub fn recover_leases_with(
    config: &crate::config::FsConfig,
    dirs: &[&str],
    open: &dyn Fn(&std::path::Path) -> Result<kod_tool_gateway::github::GitHub>,
) -> Result<()> {
    let errors: Vec<String> = dirs
        .iter()
        .filter_map(|name| {
            private_subdir(&config.paths.credential_dir.join(name))
                .and_then(|d| open(&d))
                .and_then(|g| retry_until_confirmed(|| g.recover()))
                .err()
                .map(|e| format!("{name} leases: {e:#}"))
        })
        .collect();
    anyhow::ensure!(errors.is_empty(), "{}", errors.join("; "));
    Ok(())
}

pub fn recover_leases(config: &crate::config::FsConfig, dirs: &[&str]) -> Result<()> {
    recover_leases_with(config, dirs, &|d| {
        kod_tool_gateway::github::GitHub::new(
            config.github.product.clone(),
            config.github.app.clone(),
            d,
        )
    })
}

/// Stops containers of every durably bound run and revokes publish leases, using only
/// path-validated durable state (no policy, model, tracker or artifact sources). Caller holds the lock.
pub fn safety_cleanup(config: &crate::config::FsConfig) -> Result<()> {
    let mut errors = Vec::new();
    let db = &config.paths.dispatcher_db;
    if db.exists() {
        let ids: Result<Vec<String>> = (|| {
            let c = kod_dispatcher::store::open_read_only(db)?;
            let mut st = c.prepare("SELECT run_seq FROM run_bindings ORDER BY run_seq")?;
            let seqs = st
                .query_map([], |r| r.get::<_, i64>(0))?
                .collect::<rusqlite::Result<Vec<_>>>()?;
            Ok(seqs.into_iter().map(kod_dispatcher::run_id).collect())
        })();
        match ids {
            Ok(ids) => {
                for id in ids {
                    if let Err(e) = retry_until_confirmed(|| {
                        kod_eval::connected::stop_owned(
                            &id,
                            &kod_eval::connected::names(&id)?,
                            crate::deadlines::TERM_GRACE,
                            crate::deadlines::ABSENCE,
                        )
                    }) {
                        errors.push(format!("stop {id}: {e:#}"));
                    }
                }
            }
            Err(e) => errors.push(format!("reading bound runs: {e:#}")),
        }
    }
    if let Err(e) = recover_leases(config, &LEASE_DIRS) {
        errors.push(format!("credential leases: {e:#}"));
    }
    anyhow::ensure!(
        errors.is_empty(),
        "{}",
        kod_tool_gateway::scrub(&errors.join("; "))
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        body::Body,
        http::{Request, StatusCode},
        routing::post,
    };
    use std::cell::RefCell;
    use tower::ServiceExt;

    fn adm() -> (Admission, watch::Sender<bool>, watch::Receiver<bool>) {
        let (tx, rx) = watch::channel(false);
        (Admission::default(), tx, rx)
    }
    const FAST: std::time::Duration = std::time::Duration::from_millis(10);
    async fn until(f: impl Fn() -> bool) {
        for _ in 0..300 {
            if f() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        panic!("condition never held");
    }

    #[tokio::test]
    async fn readiness_reopens_after_a_transient_error_only_when_nothing_forbids_it() {
        use std::sync::atomic::AtomicUsize;
        let (a, tx, rx) = adm();
        a.ready.store(true, Ordering::SeqCst);
        let calls = Arc::new(AtomicUsize::new(0));
        let pending = Arc::new(AtomicBool::new(true));
        let (c, p) = (calls.clone(), pending.clone());
        let worker = tokio::spawn(worker_loop(
            Arc::new(move |_| {
                // Fail once, then succeed.
                if c.fetch_add(1, Ordering::SeqCst) == 0 {
                    anyhow::bail!("busy")
                }
                Ok(false)
            }),
            a.clone(),
            Arc::new(move || p.load(Ordering::SeqCst)),
            rx,
            FAST,
        ));
        until(|| calls.load(Ordering::SeqCst) > 3).await;
        assert!(
            !a.ready.load(Ordering::SeqCst),
            "cleanup pending keeps it closed"
        );
        pending.store(false, Ordering::SeqCst);
        until(|| a.ready.load(Ordering::SeqCst)).await;
        // Sticky shutdown: later successful ticks never re-open.
        a.close_for_shutdown();
        let seen = calls.load(Ordering::SeqCst);
        until(|| calls.load(Ordering::SeqCst) > seen + 3).await;
        assert!(!a.ready.load(Ordering::SeqCst));
        tx.send(true).unwrap();
        worker.await.unwrap().unwrap();
    }

    #[tokio::test]
    async fn unready_worker_still_processes_cancel_and_cleanup() {
        use std::sync::atomic::AtomicUsize;
        let (a, tx, rx) = adm();
        let (ticks, allowed) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let (t, al) = (ticks.clone(), allowed.clone());
        let worker = tokio::spawn(worker_loop(
            Arc::new(move |allow| {
                t.fetch_add(1, Ordering::SeqCst);
                if allow {
                    al.fetch_add(1, Ordering::SeqCst);
                }
                Ok(false)
            }),
            a.clone(),
            Arc::new(|| true),
            rx,
            FAST,
        ));
        until(|| ticks.load(Ordering::SeqCst) > 5).await;
        assert_eq!(
            allowed.load(Ordering::SeqCst),
            0,
            "unready ticks must not admit"
        );
        tx.send(true).unwrap();
        worker.await.unwrap().unwrap();
    }

    #[test]
    fn the_dispatcher_database_is_created_owner_only_and_never_replaced() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("dispatcher.db");
        super::create_private(&db).unwrap();
        let mode = std::fs::metadata(&db).unwrap().permissions().mode();
        assert_eq!(mode & 0o077, 0, "{mode:o}");
        std::fs::write(&db, b"kept").unwrap();
        super::create_private(&db).unwrap();
        assert_eq!(std::fs::read(&db).unwrap(), b"kept");
    }

    #[test]
    fn exit_revokes_even_when_a_blocking_task_is_stuck() {
        let rt = tokio::runtime::Runtime::new().unwrap();
        let (release, held) = std::sync::mpsc::channel::<()>();
        let entered = Arc::new(AtomicBool::new(false));
        let e = entered.clone();
        rt.spawn_blocking(move || {
            e.store(true, Ordering::SeqCst);
            let _ = held.recv_timeout(std::time::Duration::from_secs(30));
        });
        while !entered.load(Ordering::SeqCst) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        let revoked = AtomicBool::new(false);
        let start = std::time::Instant::now();
        let out = exit_sequence(rt, Ok(7), std::time::Duration::from_millis(200), || {
            revoked.store(true, Ordering::SeqCst);
            Ok(())
        });
        assert_eq!(out.unwrap(), 7);
        assert!(revoked.load(Ordering::SeqCst));
        assert!(
            start.elapsed() < std::time::Duration::from_secs(5),
            "{:?}",
            start.elapsed()
        );
        drop(release);
        let rt = tokio::runtime::Runtime::new().unwrap();
        assert!(
            exit_sequence(
                rt,
                Ok(()),
                std::time::Duration::from_millis(10),
                || anyhow::bail!("revoke failed")
            )
            .is_err()
        );
    }

    #[tokio::test]
    async fn a_stuck_worker_does_not_hold_up_cleanup() {
        let (a, tx, rx) = adm();
        let (release, held) = std::sync::mpsc::channel::<()>();
        let held = std::sync::Mutex::new(held);
        let mut worker = tokio::spawn(worker_loop(
            Arc::new(move |_| {
                let _ = held
                    .lock()
                    .unwrap()
                    .recv_timeout(std::time::Duration::from_secs(30));
                Ok(false)
            }),
            a,
            Arc::new(|| false),
            rx,
            FAST,
        ));
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        tx.send(true).unwrap();
        let start = std::time::Instant::now();
        assert!(!stop_worker(&mut worker, std::time::Duration::from_millis(200)).await);
        assert!(start.elapsed() < std::time::Duration::from_secs(5));
        drop(release);
    }

    #[test]
    fn failed_recovery_does_not_open_dispatcher_or_enable_admission() {
        let events = RefCell::new(Vec::new());
        let result = recover_then_open(
            || {
                events.borrow_mut().push("recover");
                anyhow::bail!("revoke pending")
            },
            || {
                events.borrow_mut().push("open");
                Ok(())
            },
        );
        assert!(result.is_err());
        assert_eq!(*events.borrow(), ["recover"]);
    }

    #[test]
    fn shutdown_attempts_stop_even_when_quiesce_and_revoke_fail() {
        let events = std::sync::Mutex::new(Vec::new());
        let result = cleanup_all(
            || {
                events.lock().unwrap().push("quiesce");
                anyhow::bail!("store unavailable")
            },
            || {
                events.lock().unwrap().push("revoke");
                anyhow::bail!("provider unavailable")
            },
            || {
                events.lock().unwrap().push("stop");
                Ok(())
            },
        );
        assert!(result.is_err());
        let mut seen = events.lock().unwrap().clone();
        seen.sort();
        assert_eq!(seen, ["quiesce", "revoke", "stop"]);
    }

    #[test]
    fn stop_starts_at_once_while_revocation_keeps_failing() {
        let t = std::time::Instant::now();
        let stopped_at = std::sync::Mutex::new(None);
        let result = cleanup_all(
            || Ok(()),
            || {
                std::thread::sleep(std::time::Duration::from_secs(2));
                anyhow::bail!("provider unavailable")
            },
            || {
                *stopped_at.lock().unwrap() = Some(t.elapsed());
                Ok(())
            },
        );
        assert!(result.is_err());
        let at = stopped_at.lock().unwrap().unwrap();
        assert!(at < std::time::Duration::from_millis(500), "{at:?}");
    }

    #[test]
    fn second_host_cannot_own_the_same_directory() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        let first = instance_lock(dir.path()).unwrap();
        assert!(instance_lock(dir.path()).is_err());
        drop(first);
        // A concurrently forked child can briefly hold the descriptor until it execs.
        let reacquired = (0..50).any(|_| {
            instance_lock(dir.path()).is_ok() || {
                std::thread::sleep(std::time::Duration::from_millis(20));
                false
            }
        });
        assert!(reacquired);
    }

    #[test]
    fn the_lock_refuses_a_public_root_and_a_symlinked_lock_file() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o755)).unwrap();
        assert!(instance_lock(dir.path()).is_err());
        std::fs::set_permissions(dir.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
        std::os::unix::fs::symlink("/etc/hosts", dir.path().join("host.lock")).unwrap();
        assert!(instance_lock(dir.path()).is_err());
    }

    #[tokio::test]
    async fn model_and_tools_are_not_mounted_on_public_ingress() {
        let control = axum::Router::new()
            .route("/webhook", post(|| async { StatusCode::ACCEPTED }))
            .route("/command", post(|| async { StatusCode::FORBIDDEN }));
        let tools =
            axum::Router::new().route("/r/{token}/mcp", post(|| async { StatusCode::NO_CONTENT }));
        let model = axum::Router::new().fallback(|| async { StatusCode::UNAUTHORIZED });
        let (ingress, internal) = split_routes(control, tools, model);
        for path in ["/r/known/mcp", "/r/known/v1/messages"] {
            let request = Request::post(path).body(Body::empty()).unwrap();
            assert_eq!(
                ingress.clone().oneshot(request).await.unwrap().status(),
                StatusCode::NOT_FOUND
            );
        }
        let request = Request::post("/r/known/mcp").body(Body::empty()).unwrap();
        assert_eq!(
            internal.clone().oneshot(request).await.unwrap().status(),
            StatusCode::NO_CONTENT
        );
        let request = Request::post("/r/known/v1/messages")
            .body(Body::empty())
            .unwrap();
        assert_eq!(
            internal.oneshot(request).await.unwrap().status(),
            StatusCode::UNAUTHORIZED
        );
        let request = Request::post("/command").body(Body::empty()).unwrap();
        assert_eq!(
            ingress.oneshot(request).await.unwrap().status(),
            StatusCode::FORBIDDEN
        );
    }
}
