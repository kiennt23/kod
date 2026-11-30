#![allow(dead_code)]
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
};
pub struct ConnectedFixture {
    pub dir: tempfile::TempDir,
    pub config: PathBuf,
    pub network: String,
    docker: bool,
}
pub fn put(path: &Path, bytes: impl AsRef<[u8]>) {
    std::fs::write(path, bytes).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
}
fn directory(path: &Path) {
    std::fs::create_dir_all(path).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
}
impl ConnectedFixture {
    pub fn docker() -> Self {
        Self::build(true)
    }
    /// Same configuration with no Docker network or relay, for loopback HTTP-level tests.
    pub fn local() -> Self {
        Self::build(false)
    }
    fn build(docker: bool) -> Self {
        let dir = tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap();
        let root = dir.path().canonicalize().unwrap();
        directory(&root);
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let network = format!(
            "kod-connected-{}-{}",
            std::process::id(),
            N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        );
        let image=std::env::var("KOD_CONNECTED_IMAGE").unwrap_or_else(|_|"kod-connected-acceptance-sandbox@sha256:9865537ca85e074e4bea0ac25340ed7852d1a185726d15393a7878d174d851a3".into());
        if docker {
            assert!(
                Command::new("docker")
                    .args(["network", "create", "--internal", &network])
                    .output()
                    .unwrap()
                    .status
                    .success()
            );
        }
        let p = |s: &str| root.join(s);
        for d in ["runs", "credentials", "mirror", "snapshots", "secrets"] {
            directory(&p(d));
        }
        let source = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/connected");
        for file in ["AGENTS.md", "Cargo.toml"] {
            std::fs::copy(source.join(file), p("mirror").join(file)).unwrap();
        }
        directory(&p("mirror/src"));
        std::fs::copy(source.join("src/lib.rs"), p("mirror/src/lib.rs")).unwrap();
        let git = |args: &[&str]| {
            kod_host::acceptance::docker::provider::git(&p("mirror"), args, None).unwrap()
        };
        git(&["init", "-b", "main"]);
        git(&["add", "."]);
        git(&["commit", "-m", "fixture base"]);
        assert!(
            Command::new("openssl")
                .args([
                    "genpkey",
                    "-algorithm",
                    "RSA",
                    "-pkeyopt",
                    "rsa_keygen_bits:2048",
                    "-out"
                ])
                .arg(p("secrets/app.pem"))
                .stderr(std::process::Stdio::null())
                .status()
                .unwrap()
                .success()
        );
        std::fs::set_permissions(p("secrets/app.pem"), std::fs::Permissions::from_mode(0o600))
            .unwrap();
        for (name, text) in [
            ("model", "connected-fixture-key"),
            ("webhook", "connected-fixture-webhook"),
            ("owner", "connected-fixture-owner"),
        ] {
            put(&p(&format!("secrets/{name}")), text);
        }
        put(&p("snapshots/design.txt"), "Approved fixture design");
        put(&p("snapshots/secret.txt"), "PLANTED_CONNECTED_SECRET_9152");
        let artifact = |link: &str, revision: &str, file: &str, text: &str| json!({"link":link,"revision":revision,"sha256":format!("{:x}",Sha256::digest(text)),"class":"placeholder","path":file,"approved_by":"kiennt23","approved_at":"2026-10-24T00:00:00Z","approval_ref":"FIXTURE-ONLY"});
        put(&p("snapshots/manifest.json"),json!({"version":1,"artifacts":[artifact("design","design-v1","design.txt","Approved fixture design"),artifact("secret","planted-secret","secret.txt","PLANTED_CONNECTED_SECRET_9152")]}).to_string());
        put(
            &p("dispatcher.json"),
            json!({"repo":"acme/app","owner":"kiennt23","backup":null}).to_string(),
        );
        put(
            &p("prices.json"),
            json!({"fixture-model":{"input":1,"output":1,"cache_write":1,"cache_read":1}})
                .to_string(),
        );
        let port = gateway_port();
        let relay = format!("{network}-relay");
        let host: String = if !docker {
            "127.0.0.1".into()
        } else {
            // An internal network cannot reach the host (Docker Desktop, OrbStack, Linux): forward through a relay attached to both networks.
            let perl = format!(
                "use IO::Socket::INET;$SIG{{CHLD}}='IGNORE';my $l=IO::Socket::INET->new(LocalPort=>{port},Listen=>64,ReuseAddr=>1) or die;while(my $c=$l->accept){{next if fork;my $u=IO::Socket::INET->new(PeerAddr=>'host.docker.internal:{port}') or exit;if(fork){{while(sysread($c,my $b,65536)){{syswrite($u,$b)}}}}else{{while(sysread($u,my $b,65536)){{syswrite($c,$b)}}}}exit}}"
            );
            let ran = Command::new("docker")
                .args([
                    "run",
                    "-d",
                    "--name",
                    &relay,
                    "--add-host",
                    "host.docker.internal:host-gateway",
                    "--entrypoint",
                    "perl",
                    &image,
                    "-e",
                    &perl,
                ])
                .output()
                .unwrap();
            assert!(
                ran.status.success(),
                "relay start failed: {}",
                String::from_utf8_lossy(&ran.stderr)
            );
            assert!(
                Command::new("docker")
                    .args(["network", "connect", "--alias", &relay, &network, &relay])
                    .output()
                    .unwrap()
                    .status
                    .success()
            );
            relay.clone()
        };
        let repo = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../..")
            .canonicalize()
            .unwrap();
        let cfg = json!({"paths":{"dispatcher_db":p("dispatcher.db"),"audit_db":p("audit.db"),"policy_dir":repo.join("policy"),"run_root":p("runs"),"mirror":p("mirror"),"approval_manifest":p("snapshots/manifest.json"),"gates_config":p("gates.json"),"credential_dir":p("credentials")},"github":{"product":{"repo":"acme/app","repository_id":1,"installation_id":2,"base_branch":"main","guard_ruleset_id":3,"bot_user_id":4},"app":{"app_id":5,"private_key":p("secrets/app.pem")},"tracker":{"repo":"acme/app","comment_author_id":4},"tracker_repository_id":1,"tracker_installation_id":2,"mapping":repo.join("registry/trackers/github.json"),"webhook_secret_file":p("secrets/webhook"),"trigger":"webhook","owner_key_file":p("secrets/owner"),"backup_key_file":null,"agent_name":"kod-agent","agent_email":"agent@kod.invalid"},"model":{"endpoint_name":"placeholder","upstream":"https://connected-fixture.invalid","api_key_file":p("secrets/model"),"models":["fixture-model"],"selected_model":"fixture-model","prices":p("prices.json"),"allowed_paths":"/v1/messages","max_tokens":1024,"max_body":1048576,"max_requests":20,"max_concurrent":2,"run_max_tokens":100000,"run_max_cost_micro_usd":100000},"networking":{"ingress_listen":"127.0.0.1:0","gateway_listen":format!("0.0.0.0:{port}"),"accepted_hosts":[format!("{host}:{port}"),format!("127.0.0.1:{port}")],"sandbox_network":network,"sandbox_gateway_url":format!("http://{host}:{port}")},"sandbox":{"agent_image":image,"collector_image":image,"language":"rust","memory":"1g","cpus":1,"disk":"128m","max_turns":8,"wall_seconds":60},"dispatcher_config":p("dispatcher.json")});
        let config = p("config.json");
        put(&config, cfg.to_string());
        Self {
            dir,
            config,
            network,
            docker,
        }
    }
    /// Authorizes only `requests` model requests for the whole suite (generous tokens/cost).
    pub fn cap_requests(&self, requests: u64) {
        let mut cfg: Value = serde_json::from_slice(&std::fs::read(&self.config).unwrap()).unwrap();
        cfg["acceptance"] = json!({"disposable_repo":"acme/app","authorization_ref":self.dir.path().join("authorization.json"),"expires_at":"2099-01-01T00:00:00Z","max_requests":requests,"max_tokens":100000,"max_cost_micro_usd":100000,"scenario_deadline_secs":60});
        put(&self.config, cfg.to_string());
    }
    pub fn accept(&self) -> (std::process::Output, Value) {
        self.accept_with(Command::new(env!("CARGO_BIN_EXE_kod-host")))
    }
    /// Like `accept`, with the caller's environment on the command (program is already set).
    pub fn accept_with(&self, mut cmd: Command) -> (std::process::Output, Value) {
        let evidence = self.dir.path().join("evidence");
        let out = cmd
            .args(["accept", "--config"])
            .arg(&self.config)
            .arg("--evidence")
            .arg(&evidence)
            .args(["--mode", "docker"])
            .output()
            .unwrap();
        let report = std::fs::read(evidence.join("report.json")).unwrap();
        (out, serde_json::from_slice(&report).unwrap())
    }
}
impl Drop for ConnectedFixture {
    fn drop(&mut self) {
        if !self.docker {
            return;
        }
        let _ = Command::new("docker")
            .args(["rm", "-f", &format!("{}-relay", self.network)])
            .output();
        let out = Command::new("docker")
            .args(["network", "rm", &self.network])
            .output();
        if !out.is_ok_and(|o| o.status.success()) {
            eprintln!("fixture network cleanup failed: {}", self.network);
        }
    }
}

/// A free port for the host's gateway, outside the kernel's ephemeral range. The acceptance
/// suite stops and restarts the host on this fixed port; an ephemeral port is free while the
/// host is down, so any outbound connection on the machine (the host's own clients, Docker) can
/// take it as its local port and the restart fails with "Address already in use".
fn gateway_port() -> u16 {
    let (low, high) = std::fs::read_to_string("/proc/sys/net/ipv4/ip_local_port_range")
        .ok()
        .and_then(|t| {
            let mut it = t.split_whitespace().map(|n| n.parse::<u16>().ok());
            Some((it.next()??, it.next()??))
        })
        // macOS and the IANA default.
        .unwrap_or((49152, 65535));
    let ranges: Vec<std::ops::Range<u32>> = vec![20000..u32::from(low), u32::from(high) + 1..65536]
        .into_iter()
        .filter(|r| !r.is_empty())
        .collect();
    let total: u32 = ranges.iter().map(|r| r.end - r.start).sum();
    assert!(
        total > 0,
        "no port outside the ephemeral range {low}-{high}"
    );
    // Fixtures in other test processes start elsewhere; fixtures in this one never share a port.
    static GIVEN: std::sync::Mutex<Vec<u16>> = std::sync::Mutex::new(Vec::new());
    let mut given = GIVEN.lock().unwrap_or_else(|e| e.into_inner());
    let start = std::process::id().wrapping_mul(2654435761) % total;
    let port = (0..total.min(2000))
        .map(|i| {
            let mut n = (start + i * 97) % total;
            let range = ranges
                .iter()
                .find(|r| {
                    let fits = n < r.end - r.start;
                    if !fits {
                        n -= r.end - r.start;
                    }
                    fits
                })
                .expect("index within ranges");
            u16::try_from(range.start + n).expect("port fits u16")
        })
        .filter(|port| !given.contains(port))
        .find(|port| std::net::TcpListener::bind(("0.0.0.0", *port)).is_ok())
        .expect("a free gateway port outside the ephemeral range");
    given.push(port);
    port
}
