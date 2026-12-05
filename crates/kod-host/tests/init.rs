use kod_host::init::{Mode, Options};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

fn private(path: &Path, bytes: &[u8]) {
    fs::write(path, bytes).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}
fn private_dir(path: &Path) {
    fs::create_dir_all(path).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}
fn mode(path: &Path) -> u32 {
    fs::metadata(path).unwrap().mode() & 0o777
}

/// A host with only what no wizard can make: an approved snapshot, and an App key downloaded
/// outside kod's tree.
fn host() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    let base = root.join("kod");
    private_dir(&base.join("snapshots"));
    private(&base.join("snapshots/design.txt"), b"approved design");
    let manifest = json!({"version":1,"artifacts":[{"link":"design","revision":"v1","sha256":format!("{:x}",Sha256::digest(b"approved design")),"class":"placeholder","path":"design.txt","approved_by":"kiennt23","approved_at":"2026-10-24T00:00:00Z","approval_ref":"approval-1"}]});
    private(
        &base.join("snapshots/manifest.json"),
        &serde_json::to_vec(&manifest).unwrap(),
    );
    private_dir(&root.join("downloads"));
    assert!(
        std::process::Command::new("openssl")
            .args([
                "genpkey",
                "-algorithm",
                "RSA",
                "-pkeyopt",
                "rsa_keygen_bits:2048",
                "-out"
            ])
            .arg(root.join("downloads/app.pem"))
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .success()
    );
    (dir, base)
}

/// A stand-in for api.github.com that answers the lookup's calls and records them.
fn github() -> (String, Arc<Mutex<Vec<String>>>) {
    github_with(String::new())
}

/// `github` that also converts the manifest code `fixturecode` into an App whose key is `pem`.
fn github_with(pem: String) -> (String, Arc<Mutex<Vec<String>>>) {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(Mutex::new(Vec::new()));
    let log = seen.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming() {
            let mut stream = stream.unwrap();
            let mut reader = BufReader::new(stream.try_clone().unwrap());
            let mut request = String::new();
            reader.read_line(&mut request).unwrap();
            let mut length = 0;
            loop {
                let mut header = String::new();
                reader.read_line(&mut header).unwrap();
                if header.trim().is_empty() {
                    break;
                }
                if let Some(v) = header.to_ascii_lowercase().strip_prefix("content-length:") {
                    length = v.trim().parse().unwrap();
                }
            }
            let mut body = vec![0; length];
            reader.read_exact(&mut body).unwrap();
            let line = request
                .split_whitespace()
                .take(2)
                .collect::<Vec<_>>()
                .join(" ");
            log.lock().unwrap().push(line.clone());
            let (status, reply) = match line.as_str() {
                "GET /app" => (200, json!({"id": 5, "slug": "kod-test"})),
                "GET /repos/acme/app/installation" => (200, json!({"id": 22})),
                "POST /app/installations/22/access_tokens" => (201, json!({"token": "ghs_test"})),
                "GET /repos/acme/app" => (200, json!({"id": 11, "default_branch": "trunk"})),
                "GET /repos/acme/app/rulesets" => (
                    200,
                    json!([{"id": 33, "name": "guard", "target": "branch", "enforcement": "active"},
                           {"id": 34, "name": "tags", "target": "tag", "enforcement": "active"}]),
                ),
                "GET /users/kod-test%5Bbot%5D" => (200, json!({"id": 44})),
                "GET /repos/acme/bare/installation" => (200, json!({"id": 22})),
                "GET /repos/acme/bare" => (200, json!({"id": 12, "default_branch": "main"})),
                "GET /repos/acme/bare/rulesets" => (200, json!([])),
                "DELETE /installation/token" => (204, Value::Null),
                "GET /repos/acme/app/pulls?state=open&per_page=100&page=1" => (
                    200,
                    json!([{"head": {"ref": "feature/x", "sha": "a".repeat(40)}}]),
                ),
                "POST /app-manifests/fixturecode/conversions" if !pem.is_empty() => (
                    201,
                    json!({"id": 5, "slug": "kod-test", "pem": pem, "html_url": "https://github.com/apps/kod-test", "webhook_secret": null}),
                ),
                _ => (404, json!({"message": "Not Found"})),
            };
            let text = if reply.is_null() {
                String::new()
            } else {
                reply.to_string()
            };
            let _ = write!(
                stream,
                "HTTP/1.1 {status} X\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{text}",
                text.len()
            );
        }
    });
    (base, seen)
}

fn options(mode: Mode, api: &str) -> Options {
    Options {
        api: api.into(),
        // No docker in these tests unless one says so: the image is typed in.
        docker: "/nonexistent/docker".into(),
        ..Options::new(mode)
    }
}
fn init(target: &Path, mode: Mode, api: &str, answers: &[&str]) -> (anyhow::Result<bool>, String) {
    drive(target, answers, |t, i, o| {
        kod_host::init::run(t, i, o, options(mode, api))
    })
}
fn repo_add(target: &Path, api: &str, answers: &[&str]) -> (anyhow::Result<bool>, String) {
    drive(target, answers, |t, i, o| {
        kod_host::init::repo_add(t, i, o, options(Mode::Quick, api))
    })
}
fn drive(
    target: &Path,
    answers: &[&str],
    f: impl FnOnce(&Path, &[u8], &mut Vec<u8>) -> anyhow::Result<bool>,
) -> (anyhow::Result<bool>, String) {
    let input = answers.join("\n") + "\n";
    let mut out = Vec::new();
    let result = f(target, input.as_bytes(), &mut out);
    let out = String::from_utf8(out).unwrap();
    println!("{out}"); // the whole transcript, with --nocapture
    (result, out)
}
fn digest() -> String {
    format!("kod-sandbox@sha256:{}", "a".repeat(64))
}
fn config(target: &Path) -> Value {
    serde_json::from_slice(&fs::read(target).unwrap()).unwrap()
}

/// The quick setup: provider, model, key, image, "not now" for the repository, write.
fn quick_setup(target: &Path) -> String {
    let image = digest();
    let (result, out) = init(
        target,
        Mode::Quick,
        "http://unused.invalid",
        &["", "", "sk-test-key", &image, "n", ""],
    );
    assert!(
        !result.unwrap(),
        "no repository yet, so not valid yet:\n{out}"
    );
    out
}

#[test]
fn quick_setup_asks_six_things_and_defaults_the_rest() {
    let (_dir, base) = host();
    let target = base.join("connected.json");
    let out = quick_setup(&target);
    assert!(out.contains("Next: kod-host repo add --config"), "{out}");
    // Provider, model, API key, image, "connect now?", "write?": nothing else is asked.
    assert_eq!(out.matches("> ").count(), 6, "{out}");

    let c = config(&target);
    assert_eq!(c["model"]["selected_model"], "claude-opus-5-5");
    assert_eq!(c["model"]["upstream"], "https://api.anthropic.com");
    assert_eq!(c["model"]["endpoint_name"], "placeholder");
    assert_eq!(c["sandbox"]["agent_image"], digest());
    assert_eq!(c["sandbox"]["collector_image"], digest());
    assert_eq!(c["paths"]["run_root"], json!(base.join("runs")));
    assert_eq!(
        fs::read(base.join("secrets/model")).unwrap(),
        b"sk-test-key"
    );
    let prices: Value =
        serde_json::from_slice(&fs::read(base.join("prices.json")).unwrap()).unwrap();
    assert_eq!(prices["claude-opus-5-5"]["input"], 4_000_000);
    assert!(base.join("policy/kod.rego").exists());
    assert_eq!(fs::read(base.join("secrets/webhook")).unwrap().len(), 64);
    for p in [
        "connected.json",
        "secrets/model",
        "prices.json",
        "policy/kod.rego",
        "github.json",
    ] {
        assert_eq!(mode(&base.join(p)), 0o600, "{p}");
    }
    for p in ["runs", "credentials", "mirror", "secrets"] {
        assert_eq!(mode(&base.join(p)), 0o700, "{p}");
    }
    assert!(!base.join("dispatcher.db").exists());
}

#[test]
fn repo_add_looks_up_the_ids_and_the_config_then_passes_check() {
    let (_dir, base) = host();
    let target = base.join("connected.json");
    quick_setup(&target);
    let (api, seen) = github();
    let pem = base.parent().unwrap().join("downloads/app.pem");
    let (result, out) = repo_add(
        &target,
        &api,
        &[
            "Acme/App",
            "n",
            "5",
            pem.to_str().unwrap(),
            "",
            "kiennt23",
            "",
        ],
    );
    assert!(result.unwrap(), "{out}");
    assert!(out.contains("configuration valid"), "{out}");
    let c = config(&target);
    assert_eq!(
        c["github"]["product"],
        json!({"repo":"acme/app","repository_id":11,"installation_id":22,"base_branch":"trunk","guard_ruleset_id":33,"bot_user_id":44})
    );
    assert_eq!(
        c["github"]["tracker"],
        json!({"repo":"acme/app","comment_author_id":44})
    );
    assert_eq!(
        c["github"]["agent_email"],
        "44+kod-test[bot]@users.noreply.github.com"
    );
    assert_eq!(
        fs::read(base.join("secrets/app.pem")).unwrap(),
        fs::read(&pem).unwrap()
    );
    assert_eq!(mode(&base.join("secrets/app.pem")), 0o600);
    let dispatcher: Value =
        serde_json::from_slice(&fs::read(base.join("dispatcher.json")).unwrap()).unwrap();
    assert_eq!(
        dispatcher,
        json!({"repo":"acme/app","owner":"kiennt23","backup":null})
    );
    let seen = seen.lock().unwrap();
    assert_eq!(
        seen.last().unwrap(),
        "DELETE /installation/token",
        "{seen:?}"
    );

    // Running init again on a complete file asks nothing but the write, and changes nothing.
    let before = fs::read(&target).unwrap();
    let (result, out) = init(&target, Mode::Quick, &api, &[""]);
    assert!(result.unwrap(), "{out}");
    assert_eq!(fs::read(&target).unwrap(), before);
    assert_eq!(fs::read(base.join("connected.json.bak")).unwrap(), before);
}

#[test]
fn advanced_rerun_shows_every_value_and_enter_keeps_them() {
    let (_dir, base) = host();
    let target = base.join("connected.json");
    quick_setup(&target);
    let (api, _) = github();
    let pem = base.parent().unwrap().join("downloads/app.pem");
    assert!(
        repo_add(
            &target,
            &api,
            &[
                "acme/app",
                "n",
                "5",
                pem.to_str().unwrap(),
                "",
                "kiennt23",
                ""
            ]
        )
        .0
        .unwrap()
    );
    let before = fs::read(&target).unwrap();
    let (result, out) = init(&target, Mode::Advanced, &api, &[""; 80]);
    assert!(result.unwrap(), "{out}");
    assert!(out.contains("sandbox.wall_seconds"), "{out}");
    assert!(out.contains("Guard ruleset id"), "{out}");
    assert_eq!(fs::read(&target).unwrap(), before);
}

#[test]
fn a_missing_app_installation_is_explained() {
    let (_dir, base) = host();
    let target = base.join("connected.json");
    quick_setup(&target);
    let (api, _) = github();
    let pem = base.parent().unwrap().join("downloads/app.pem");
    // other/repo has no installation, so every id is asked; input ends there.
    let (result, out) = repo_add(
        &target,
        &api,
        &["other/repo", "n", "5", pem.to_str().unwrap(), ""],
    );
    assert!(result.is_err());
    assert!(
        out.contains("the App is not installed on other/repo"),
        "{out}"
    );
    assert!(out.contains("Installation id"), "{out}");
}

#[test]
fn repo_add_needs_a_config_and_asks_before_replacing() {
    let (_dir, base) = host();
    let target = base.join("connected.json");
    let (result, _) = repo_add(&target, "http://unused.invalid", &[]);
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("run `kod-host init")
    );
    quick_setup(&target);
    let (api, _) = github();
    let pem = base.parent().unwrap().join("downloads/app.pem");
    assert!(
        repo_add(
            &target,
            &api,
            &[
                "acme/app",
                "n",
                "5",
                pem.to_str().unwrap(),
                "",
                "kiennt23",
                ""
            ]
        )
        .0
        .unwrap()
    );
    let before = fs::read(&target).unwrap();
    let (result, out) = repo_add(&target, &api, &[""]);
    assert!(!result.unwrap());
    assert!(out.contains("Replace acme/app?"), "{out}");
    assert_eq!(fs::read(&target).unwrap(), before);
}

#[test]
fn input_ending_early_writes_nothing() {
    let (_dir, base) = host();
    let target = base.join("connected.json");
    let (result, _) = init(&target, Mode::Quick, "http://unused.invalid", &["", ""]);
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("nothing was written")
    );
    assert!(!target.exists());
    assert!(!base.join("prices.json").exists());
}

#[test]
fn a_path_through_a_symlink_is_refused_with_the_real_path() {
    let (_dir, base) = host();
    let link = base.parent().unwrap().join("link");
    std::os::unix::fs::symlink(&base, &link).unwrap();
    let target = base.join("connected.json");
    let (result, out) = init(
        &target,
        Mode::Advanced,
        "http://unused.invalid",
        &[link.join("x").to_str().unwrap()],
    );
    assert!(result.is_err());
    assert!(
        out.contains(&format!(
            "{} is a symlink, which kod refuses; use {}",
            link.display(),
            base.join("x").display()
        )),
        "{out}"
    );
}

#[test]
fn repo_add_can_create_the_app_through_the_manifest_flow() {
    let (_dir, base) = host();
    let target = base.join("connected.json");
    quick_setup(&target);
    let c = config(&target);
    assert_eq!(c["github"]["trigger"], "poll", "new configs poll");
    let pem = fs::read_to_string(base.parent().unwrap().join("downloads/app.pem")).unwrap();
    let (api, seen) = github_with(pem.clone());
    // Create: yes; the browser page did not load, so the code is pasted; installed: yes.
    let (result, out) = repo_add(
        &target,
        &api,
        &["acme/app", "", "fixturecode", "", "", "kiennt23", ""],
    );
    assert!(result.unwrap(), "{out}");
    assert!(out.contains("Open http://127.0.0.1:"), "{out}");
    assert!(
        out.contains("https://github.com/apps/kod-test/installations/new"),
        "{out}"
    );
    assert!(!out.contains("App ID\n"), "the App ID is not asked:\n{out}");
    assert!(
        !out.contains("Webhook secret\" field"),
        "a polling host has no webhook secret to paste:\n{out}"
    );
    assert_eq!(
        fs::read_to_string(base.join("secrets/app.pem")).unwrap(),
        pem
    );
    assert_eq!(mode(&base.join("secrets/app.pem")), 0o600);
    let c = config(&target);
    assert_eq!(c["github"]["app"]["app_id"], 5);
    assert_eq!(c["github"]["product"]["installation_id"], 22);
    assert_eq!(c["github"]["trigger"], "poll");
    let seen = seen.lock().unwrap();
    assert!(
        seen.contains(&"POST /app-manifests/fixturecode/conversions".to_string()),
        "{seen:?}"
    );
}

#[test]
fn the_manifest_asks_only_what_kod_needs_and_no_webhook() {
    use kod_host::init::manifest::{manifest, pasted_code};
    let m = manifest("acme/app", "kod-acme-app", "http://127.0.0.1:9/callback");
    assert_eq!(
        m["default_permissions"],
        json!({"contents":"write","pull_requests":"write","issues":"write","metadata":"read"})
    );
    assert_eq!(m["default_events"], json!([]));
    assert_eq!(m["hook_attributes"]["active"], false);
    assert_eq!(m["public"], false);
    assert_eq!(pasted_code(" abc123 ", "s"), Some("abc123".into()));
    assert_eq!(
        pasted_code("http://127.0.0.1:9/callback?code=abc&state=s", "s"),
        Some("abc".into())
    );
    assert_eq!(
        pasted_code("http://127.0.0.1:9/callback?code=abc&state=other", "s"),
        None
    );
    assert_eq!(pasted_code("", "s"), None);
    assert_eq!(pasted_code("a b", "s"), None);
}

#[test]
fn the_local_page_posts_the_manifest_and_catches_only_its_own_redirect() {
    use kod_host::init::manifest::Page;
    let page = Page::start(
        "https://github.example",
        Some("acme"),
        "acme/app",
        "kod-acme-app",
    )
    .unwrap();
    assert!(page.url.starts_with("http://127.0.0.1:"));
    let get = |path: &str| {
        reqwest::blocking::get(format!("{}{path}", page.url))
            .unwrap()
            .text()
            .unwrap()
    };
    let start = get("");
    assert!(
        start.contains(&format!(
            "action=\"https://github.example/organizations/acme/settings/apps/new?state={}\"",
            page.state
        )),
        "{start}"
    );
    assert!(start.contains("name=manifest"), "{start}");
    assert!(get("callback?code=forged&state=wrong").contains("not the page"));
    assert_eq!(page.code(), None);
    assert!(get(&format!("callback?code=real1&state={}", page.state)).contains("created"));
    assert_eq!(page.code(), Some("real1".into()));
}

/// A stand-in `gh` that saves its arguments and input, then prints `reply` (or fails).
fn fake_gh(dir: &Path, reply: Option<&str>) -> PathBuf {
    let gh = dir.join("gh");
    let script = match reply {
        Some(id) => format!(
            "#!/bin/sh\necho \"$@\" > '{0}/gh.args'\ncat > '{0}/gh.input'\necho {id}\n",
            dir.display()
        ),
        None => "#!/bin/sh\ncat >/dev/null\necho 'HTTP 403: Resource not accessible' >&2\nexit 1\n"
            .into(),
    };
    fs::write(&gh, script).unwrap();
    fs::set_permissions(&gh, fs::Permissions::from_mode(0o700)).unwrap();
    gh
}

fn repo_add_with_gh(
    target: &Path,
    api: &str,
    gh: &Path,
    answers: &[&str],
) -> (anyhow::Result<bool>, String) {
    drive(target, answers, |t, i, o| {
        let options = Options {
            gh: gh.to_path_buf(),
            ..options(Mode::Quick, api)
        };
        kod_host::init::repo_add(t, i, o, options)
    })
}

#[test]
fn a_missing_guard_ruleset_is_created_with_the_persons_gh_login() {
    let (dir, base) = host();
    let target = base.join("connected.json");
    quick_setup(&target);
    let (api, _) = github();
    let pem = base.parent().unwrap().join("downloads/app.pem");
    let gh = fake_gh(dir.path(), Some("77"));
    let (result, out) = repo_add_with_gh(
        &target,
        &api,
        &gh,
        &[
            "acme/bare",
            "n",
            "5",
            pem.to_str().unwrap(),
            "",
            "",
            "kiennt23",
            "",
        ],
    );
    assert!(result.unwrap(), "{out}");
    assert!(out.contains("Created the guard ruleset (id 77)"), "{out}");
    assert_eq!(config(&target)["github"]["product"]["guard_ruleset_id"], 77);
    assert_eq!(
        fs::read_to_string(dir.path().join("gh.args"))
            .unwrap()
            .trim(),
        "api -X POST repos/acme/bare/rulesets --input - --jq .id"
    );
    let sent: Value =
        serde_json::from_str(&fs::read_to_string(dir.path().join("gh.input")).unwrap()).unwrap();
    assert_eq!(sent, kod_host::init::guard_ruleset());
    assert_eq!(
        sent["conditions"]["ref_name"]["exclude"],
        json!(["refs/heads/agent/*", "refs/heads/agent/**/*"])
    );
    assert_eq!(sent["bypass_actors"], json!([]));
}

#[test]
fn a_failed_gh_prints_the_command_and_leaves_the_ruleset_for_later() {
    let (dir, base) = host();
    let target = base.join("connected.json");
    quick_setup(&target);
    let (api, _) = github();
    let pem = base.parent().unwrap().join("downloads/app.pem");
    let gh = fake_gh(dir.path(), None);
    // gh fails, so the id is asked; Enter leaves it for later.
    let (result, out) = repo_add_with_gh(
        &target,
        &api,
        &gh,
        &[
            "acme/bare",
            "n",
            "5",
            pem.to_str().unwrap(),
            "",
            "",
            "",
            "kiennt23",
            "",
        ],
    );
    assert!(out.contains("HTTP 403: Resource not accessible"), "{out}");
    assert!(
        out.contains("gh api -X POST repos/acme/bare/rulesets --input - --jq .id <<'EOF'"),
        "{out}"
    );
    assert!(!result.unwrap(), "no guard yet, so not valid yet:\n{out}");
}

/// A docker that has no sandbox image (or the given inspect output) and "builds" one.
fn fake_docker(dir: &Path, inspect: Option<&str>) -> PathBuf {
    let docker = dir.join("docker");
    let inspect = match inspect {
        Some(out) => format!("echo '{out}'"),
        None => "exit 1".into(),
    };
    let script = format!(
        "#!/bin/sh\ncase \"$1\" in\n  version) echo 29.0 ;;\n  image) {inspect} ;;\n  build) echo \"$@\" > '{0}/docker.args'\n    while [ \"$1\" != --iidfile ]; do shift; done\n    printf 'sha256:%s' {1} > \"$2\" ;;\nesac\n",
        dir.display(),
        "b".repeat(64)
    );
    fs::write(&docker, script).unwrap();
    fs::set_permissions(&docker, fs::Permissions::from_mode(0o700)).unwrap();
    docker
}
fn kod_source(dir: &Path) -> PathBuf {
    let src = dir.join("kod-src");
    fs::create_dir_all(src.join("images/sandbox")).unwrap();
    fs::create_dir_all(src.join("evals")).unwrap();
    fs::write(src.join("images/sandbox/Dockerfile"), "FROM scratch\n").unwrap();
    fs::write(
        src.join("evals/VERSIONS.md"),
        "## Build\n\n    docker build -t kod-sandbox-rust \\\n      --build-arg RUST_VERSION=1.99.0 \\\n      --build-arg NODE_VERSION=22.23.3 \\\n      -f images/sandbox/Dockerfile .\n",
    )
    .unwrap();
    src
}
fn init_with_docker(
    target: &Path,
    docker: &Path,
    source: &Path,
    answers: &[&str],
) -> (anyhow::Result<bool>, String) {
    drive(target, answers, |t, i, o| {
        let options = Options {
            docker: docker.to_path_buf(),
            source: source.to_path_buf(),
            ..options(Mode::Quick, "http://unused.invalid")
        };
        kod_host::init::run(t, i, o, options)
    })
}

#[test]
fn quick_setup_builds_the_sandbox_image_with_docker_and_pins_its_id() {
    let (_dir, base) = host();
    let target = base.join("connected.json");
    let tools = base.parent().unwrap().join("tools");
    fs::create_dir_all(&tools).unwrap();
    let docker = fake_docker(&tools, None);
    let source = kod_source(&tools);
    // Provider, model, key, "build it now?" (Enter is yes), "connect now?", "write?".
    let (result, out) = init_with_docker(
        &target,
        &docker,
        &source,
        &["", "", "sk-test-key", "", "n", ""],
    );
    assert!(!result.unwrap(), "{out}");
    let id = format!("sha256:{}", "b".repeat(64));
    assert!(
        out.contains(&format!("Built the sandbox image: {id}")),
        "{out}"
    );
    let c = config(&target);
    assert_eq!(c["sandbox"]["agent_image"], id);
    assert_eq!(c["sandbox"]["collector_image"], id);
    let args = fs::read_to_string(tools.join("docker.args")).unwrap();
    assert!(
        args.starts_with("build -t kod-sandbox-rust --iidfile ")
            && args.contains("--build-arg RUST_VERSION=1.99.0 --build-arg NODE_VERSION=22.23.3")
            && args.contains(&format!(
                "-f {}",
                source.join("images/sandbox/Dockerfile").display()
            )),
        "{args}"
    );
}

#[test]
fn quick_setup_takes_a_built_image_without_asking() {
    let (_dir, base) = host();
    let target = base.join("connected.json");
    let tools = base.parent().unwrap().join("tools");
    fs::create_dir_all(&tools).unwrap();
    let pushed = digest();
    let docker = fake_docker(
        &tools,
        Some(&format!("{pushed}\nsha256:{}", "c".repeat(64))),
    );
    let source = kod_source(&tools);
    // Provider, model, key, "connect now?", "write?": the image is not asked.
    let (result, out) =
        init_with_docker(&target, &docker, &source, &["", "", "sk-test-key", "n", ""]);
    assert!(!result.unwrap(), "{out}");
    assert_eq!(out.matches("> ").count(), 5, "{out}");
    assert_eq!(config(&target)["sandbox"]["agent_image"], pushed);
    assert!(!tools.join("docker.args").exists());
}

#[test]
fn declining_the_build_leaves_the_image_for_later() {
    let (_dir, base) = host();
    let target = base.join("connected.json");
    let tools = base.parent().unwrap().join("tools");
    fs::create_dir_all(&tools).unwrap();
    let docker = fake_docker(&tools, None);
    let source = kod_source(&tools);
    let (result, out) = init_with_docker(
        &target,
        &docker,
        &source,
        &["", "", "sk-test-key", "n", "-", "n", ""],
    );
    assert!(!result.unwrap(), "{out}");
    assert!(!tools.join("docker.args").exists());
    assert_eq!(
        config(&target)["sandbox"]["agent_image"],
        "REQUIRED OWNER DIGEST"
    );
}

#[test]
fn repo_add_approves_and_activates_a_starter_scope_note_on_a_new_host() {
    let (_dir, base) = host();
    fs::remove_file(base.join("snapshots/manifest.json")).unwrap();
    let target = base.join("connected.json");
    quick_setup(&target);
    let (api, seen) = github();
    let pem = base.parent().unwrap().join("downloads/app.pem");
    // ... then "add the first one now?" (quick setup takes the starter path), the four intent
    // questions, "do you approve it?" and "file the bootstrap tickets?".
    let (result, out) = repo_add(
        &target,
        &api,
        &[
            "Acme/App",
            "n",
            "5",
            pem.to_str().unwrap(),
            "",
            "kiennt23",
            "",
            "",
            "A shop's order desk, used by its staff.",
            "Take phone orders.",
            "-",
            "Rust only.",
            "",
            "",
        ],
    );
    assert!(result.unwrap(), "{out}");
    assert!(out.contains("Approved and activated"), "{out}");
    assert!(out.contains("configuration valid"), "{out}");
    let scope = fs::read_to_string(base.join("scope.md")).unwrap();
    assert!(scope.starts_with("# acme/app: scope for kod"), "{scope}");
    assert!(
        scope.contains("## What it is for\n\nA shop's order desk, used by its staff.\n"),
        "{scope}"
    );
    assert!(
        scope.contains("## Off-limits\n\nNot stated yet.\n"),
        "{scope}"
    );
    assert!(scope.contains("## Constraints\n\nRust only.\n"), "{scope}");
    // The host files the bootstrap tickets once it runs; init only asks for them.
    assert!(out.contains("kod files them in acme/app"), "{out}");
    let state: Value =
        serde_json::from_slice(&fs::read(base.join("audit.db.bootstrap.json")).unwrap()).unwrap();
    assert_eq!(state["file_tickets"], true, "{state}");
    let active: Value =
        serde_json::from_slice(&fs::read(base.join("snapshots/manifest.json")).unwrap()).unwrap();
    let doc = &active["artifacts"][0];
    assert_eq!(doc["link"], "scope");
    assert_eq!(doc["approved_by"], "kiennt23");
    assert!(
        doc["approval_ref"]
            .as_str()
            .unwrap()
            .starts_with("kod-host init, confirmed by kiennt23 at "),
        "{doc}"
    );
    assert_eq!(mode(&base.join("snapshots")), 0o700);
    // The open pull requests were read (none of them kod's) before anything was published.
    assert!(
        seen.lock()
            .unwrap()
            .iter()
            .any(|l| l.starts_with("GET /repos/acme/app/pulls?state=open")),
        "{seen:?}"
    );
}

fn init_project(
    target: &Path,
    repo: &str,
    dir: &Path,
    api: &str,
    answers: &[&str],
) -> (anyhow::Result<bool>, String) {
    drive(target, answers, |t, i, o| {
        kod_host::init::project(t, repo, dir, i, o, options(Mode::Quick, api))
    })
}

#[test]
fn a_first_project_writes_the_host_file_and_its_own_file() {
    let (_dir, base) = host();
    let target = kod_host::config::project::project_path_in(&base, "acme/app").unwrap();
    let image = digest();
    let (result, out) = init_project(
        &target,
        "acme/app",
        &base,
        "http://unused.invalid",
        &["", "", "", "sk-test-key", &image, "n", ""],
    );
    assert!(!result.unwrap(), "no repository connected yet:\n{out}");
    assert!(out.contains("Wrote host file"), "{out}");
    let host = config(&base.join("host.json"));
    let own = config(&target);
    // Shared settings and secrets sit with the host file; the project's state in its directory.
    assert_eq!(host["model"]["selected_model"], "claude-opus-5-5");
    assert_eq!(
        host["model"]["api_key_file"],
        json!(base.join("secrets/model"))
    );
    assert!(host.get("paths").is_none());
    assert_eq!(own["host"], json!(base.join("host.json")));
    let project_dir = target.parent().unwrap();
    assert_eq!(own["paths"]["run_root"], json!(project_dir.join("runs")));
    assert_eq!(own["github"]["product"]["repo"], "acme/app");
    assert_eq!(own["networking"]["gateway_listen"], "127.0.0.1:3001");
    assert!(own.get("model").is_none(), "{own}");
    assert_eq!(
        fs::read(base.join("secrets/model")).unwrap(),
        b"sk-test-key"
    );
    assert_eq!(mode(&target), 0o600);
    assert_eq!(mode(&base.join("host.json")), 0o600);

    // repo add works on the project file, keeping it a project file.
    let (api, _seen) = github();
    let pem = base.parent().unwrap().join("downloads/app.pem");
    let (result, out) = repo_add(
        &target,
        &api,
        &["", "n", "5", pem.to_str().unwrap(), "", "kiennt23", "", "n"],
    );
    assert!(!result.unwrap(), "no approved document yet:\n{out}");
    assert!(out.contains("Updated host file"), "{out}");
    let own = config(&target);
    assert_eq!(own["github"]["product"]["repository_id"], 11);
    assert_eq!(own["host"], json!(base.join("host.json")));
    assert_eq!(
        config(&base.join("host.json"))["github"]["app"]["app_id"],
        5
    );
    assert!(own["github"].get("app").is_none(), "{own}");

    // A second project reuses the host file, asks nothing about the model, and gets its own ports.
    let host_before = fs::read(base.join("host.json")).unwrap();
    let second = kod_host::config::project::project_path_in(&base, "acme/web").unwrap();
    let (result, out) = init_project(&second, "acme/web", &base, &api, &["", "n", ""]);
    assert!(!result.unwrap(), "{out}");
    assert!(!out.contains("API key"), "{out}");
    assert_eq!(fs::read(base.join("host.json")).unwrap(), host_before);
    let own = config(&second);
    assert_eq!(own["networking"]["ingress_listen"], "127.0.0.1:3002");
    assert_eq!(own["networking"]["gateway_listen"], "127.0.0.1:3003");
    assert_eq!(
        own["networking"]["sandbox_gateway_url"],
        "http://host.docker.internal:3003"
    );
    assert_eq!(own["github"]["product"]["repo"], "acme/web");
    assert!(
        own.get("model").is_none() && own.get("sandbox").is_none(),
        "{own}"
    );
}

fn here(
    default: &Path,
    cwd: &Path,
    dir: &Path,
    gh: &Path,
    answers: &[&str],
) -> (anyhow::Result<bool>, String) {
    drive(default, answers, |t, i, o| {
        let options = Options {
            gh: gh.to_path_buf(),
            ..options(Mode::Quick, "http://unused.invalid")
        };
        kod_host::init::here::run(t, cwd, dir, Path::new("git"), i, o, options)
    })
}
fn git(dir: &Path, args: &[&str]) {
    assert!(
        std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .status()
            .unwrap()
            .success()
    );
}
/// A gh that is signed in as `me`, records `repo create`, and makes it the checkout's origin.
fn signed_in_gh(dir: &Path) -> PathBuf {
    let gh = dir.join("gh");
    let script = format!(
        "#!/bin/sh\ncase \"$1\" in\n  api) echo me ;;\n  repo) echo \"$@\" >> '{0}/gh.calls'; for a; do last=\"$a\"; done; src=\"\"; prev=\"\"; for a; do [ \"$prev\" = --source ] && src=\"$a\"; prev=\"$a\"; done; git -C \"$src\" remote add origin \"https://github.com/me/$3.git\" ;;\nesac\n",
        dir.display()
    );
    fs::write(&gh, script).unwrap();
    fs::set_permissions(&gh, fs::Permissions::from_mode(0o700)).unwrap();
    gh
}

#[test]
fn init_in_a_github_checkout_proposes_it_as_a_project() {
    let (_dir, base) = host();
    let root = base.parent().unwrap();
    let work = root.join("work/app");
    fs::create_dir_all(work.join("src")).unwrap();
    git(&work, &["init", "-q"]);
    git(
        &work,
        &["remote", "add", "origin", "git@github.com:acme/app.git"],
    );
    let gh = signed_in_gh(root);
    let default = base.join("config.json");
    let image = digest();
    let (result, out) = here(
        &default,
        &work.join("src"),
        &base,
        &gh,
        &["", "", "", "", "sk-test-key", &image, "n", ""],
    );
    assert!(!result.unwrap(), "{out}");
    assert!(
        out.contains("This folder is acme/app on GitHub. Set it up as a kod project? [Y/n]"),
        "{out}"
    );
    let project = base.join("projects/acme--app/project.json");
    assert_eq!(config(&project)["github"]["product"]["repo"], "acme/app");
    assert!(!default.exists());
    // Run again: it is a project now, so init updates it without asking which.
    let (_, out) = here(&default, &work, &base, &gh, &[""]);
    assert!(
        out.contains("This folder is acme/app, a kod project: updating"),
        "{out}"
    );
    assert!(!out.contains("Set it up"), "{out}");
}

#[test]
fn init_says_to_migrate_a_single_file_config_first() {
    let (_dir, base) = host();
    let root = base.parent().unwrap();
    let work = root.join("app");
    fs::create_dir_all(&work).unwrap();
    git(&work, &["init", "-q"]);
    git(
        &work,
        &["remote", "add", "origin", "https://github.com/acme/app"],
    );
    let default = base.join("config.json");
    fs::write(&default, "{}").unwrap();
    let (result, out) = here(&default, &work, &base, &fake_gh(root, None), &[]);
    assert!(result.is_err(), "{out}");
    assert!(out.contains("kod-host migrate"), "{out}");
    assert_eq!(fs::read(&default).unwrap(), b"{}");
}

#[test]
fn init_offers_a_github_repository_for_a_checkout_without_one() {
    let (_dir, base) = host();
    let root = base.parent().unwrap();
    let work = root.join("my tool");
    fs::create_dir_all(&work).unwrap();
    git(&work, &["init", "-q"]);
    let gh = signed_in_gh(root);
    let default = base.join("config.json");
    // Declining sets up the single-file config, as init always did.
    let image = digest();
    let (_, out) = here(
        &default,
        &work,
        &base,
        &gh,
        &["n", "", "", "sk-test-key", &image, "n", ""],
    );
    assert!(out.contains("Create the private GitHub repository me/my-tool for it with gh, and make it origin? [y/N]"), "{out}");
    assert!(
        out.contains("Then this sets up the single-file config"),
        "{out}"
    );
    assert!(default.exists());
    assert!(!root.join("gh.calls").exists());
    fs::remove_file(&default).unwrap();
    // Yes creates it (no commits yet, so nothing is pushed) and sets the project up.
    let (_, out) = here(
        &default,
        &work,
        &base,
        &gh,
        &["y", "", "", "", "sk-test-key", &image, "n", ""],
    );
    let calls = fs::read_to_string(root.join("gh.calls")).unwrap();
    assert!(
        calls.starts_with("repo create my-tool --private --remote origin --source"),
        "{calls}"
    );
    assert!(!calls.contains("--push"), "{calls}");
    assert!(
        base.join("projects/me--my-tool/project.json").exists(),
        "{out}"
    );
}

#[test]
fn init_offers_git_init_only_in_an_ordinary_folder() {
    let (_dir, base) = host();
    let root = base.parent().unwrap();
    let work = root.join("notes");
    fs::create_dir_all(&work).unwrap();
    fs::write(work.join("a.md"), "x").unwrap();
    let gh = signed_in_gh(root);
    let default = base.join("config.json");
    let image = digest();
    let (_, out) = here(
        &default,
        &work,
        &base,
        &gh,
        &["y", "", "", "", "sk-test-key", &image, "n", ""],
    );
    assert!(out.contains("(1 files) is not a git repository"), "{out}");
    assert!(work.join(".git").is_dir());
    assert!(
        base.join("projects/me--notes/project.json").exists(),
        "{out}"
    );
    // A large folder gets no offer: plain init.
    let big = root.join("big");
    fs::create_dir_all(&big).unwrap();
    for i in 0..1001 {
        fs::write(big.join(format!("{i}")), "").unwrap();
    }
    let (_, out) = here(
        &default,
        &big,
        &base,
        &gh,
        &["", "", "sk-test-key", &image, "n", ""],
    );
    assert!(!out.contains("git init"), "{out}");
    assert!(!big.join(".git").exists());
}
