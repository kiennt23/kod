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
                "DELETE /installation/token" => (204, Value::Null),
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
        &["Acme/App", "5", pem.to_str().unwrap(), "", "kiennt23", ""],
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
            &["acme/app", "5", pem.to_str().unwrap(), "", "kiennt23", ""]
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
        &["other/repo", "5", pem.to_str().unwrap(), ""],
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
            &["acme/app", "5", pem.to_str().unwrap(), "", "kiennt23", ""]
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
