//! `kod-host drift` against a stand-in for api.github.com and a stand-in `gh`.
mod common;
use serde_json::{Value, json};
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

const GATE_APP: u64 = 4242;

fn guard() -> Value {
    let mut g = kod_host::init::guard_ruleset();
    g["id"] = json!(33);
    g
}

/// The gates ruleset as installed before `domain-contract` became a required check.
fn old_gates() -> Value {
    let mut r = kod_gates::ruleset(GATE_APP).unwrap();
    r["id"] = json!(7);
    for rule in r["rules"].as_array_mut().unwrap() {
        if let Some(checks) = rule["parameters"]["required_status_checks"].as_array_mut() {
            checks.retain(|c| c["context"] != "domain-contract");
        }
    }
    r
}

/// Serves the reads `drift` makes. Once `applied` exists (the fake gh wrote the fix there), the
/// gates ruleset reads back as that fix.
fn github(applied: PathBuf) -> (String, Arc<Mutex<Vec<String>>>) {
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
            let gates = match fs::read(&applied) {
                Ok(bytes) => {
                    let mut v: Value = serde_json::from_slice(&bytes).unwrap();
                    v["id"] = json!(7);
                    v
                }
                Err(_) => old_gates(),
            };
            let (status, reply) = match line.as_str() {
                "POST /app/installations/22/access_tokens" => {
                    let asked: Value = serde_json::from_slice(&body).unwrap();
                    assert_eq!(asked["permissions"], json!({"metadata": "read"}));
                    (201, json!({"token": "ghs_test"}))
                }
                "GET /repos/acme/app" => (200, json!({"id": 1, "allow_auto_merge": false})),
                "GET /repos/acme/app/rulesets?per_page=100&page=1" => (
                    200,
                    json!([{"id": 33, "name": "kod guard"}, {"id": 7, "name": "kod-gates"},
                           {"id": 8, "name": "tags"}]),
                ),
                "GET /repos/acme/app/rulesets/33" => (200, guard()),
                "GET /repos/acme/app/rulesets/7" => (200, gates),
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

fn host(dir: &Path) -> kod_host::config::FsConfig {
    let mut c = (*common::config(dir, &dir.join("dispatcher.db"))).clone();
    c.github.product.installation_id = 22;
    c.github.product.guard_ruleset_id = 33;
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
            .arg(&c.github.app.private_key)
            .stderr(std::process::Stdio::null())
            .status()
            .unwrap()
            .success()
    );
    fs::set_permissions(&c.github.app.private_key, fs::Permissions::from_mode(0o600)).unwrap();
    c
}

fn fake_gh(dir: &Path, applied: &Path) -> PathBuf {
    let gh = dir.join("gh");
    fs::write(
        &gh,
        format!(
            "#!/bin/sh\necho \"$@\" > '{0}/gh.args'\ncat > '{1}'\n",
            dir.display(),
            applied.display()
        ),
    )
    .unwrap();
    fs::set_permissions(&gh, fs::Permissions::from_mode(0o700)).unwrap();
    gh
}

fn drift(
    config: &kod_host::config::FsConfig,
    api: &str,
    gh: &Path,
    fix: bool,
    answers: &str,
) -> (bool, String) {
    let mut out = Vec::new();
    let options = kod_host::drift::Options {
        api: api.into(),
        gh: gh.into(),
        fix,
        yes: false,
    };
    let ok = kod_host::drift::run(config, &options, answers.as_bytes(), &mut out).unwrap();
    (ok, String::from_utf8(out).unwrap())
}

#[test]
fn an_old_gates_ruleset_is_reported_then_fixed_with_the_persons_gh() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    let config = host(&root);
    let applied = root.join("applied.json");
    let (api, seen) = github(applied.clone());
    let gh = fake_gh(&root, &applied);

    // Report only: names the missing check and the command, changes nothing.
    let (ok, out) = drift(&config, &api, &gh, false, "");
    assert!(!ok);
    assert!(out.contains("The kod-gates ruleset (id 7):"), "{out}");
    assert!(out.contains("`domain-contract` is missing"), "{out}");
    assert!(out.contains("gh api -X PUT repos/acme/app/rulesets/7 --input - <<'EOF'"));
    assert!(out.contains("--fix"));
    assert!(!applied.exists());
    assert!(
        !seen
            .lock()
            .unwrap()
            .iter()
            .any(|l| l.contains("rulesets/8")),
        "only kod's rulesets are read"
    );
    assert_eq!(
        seen.lock().unwrap().last().map(String::as_str),
        Some("DELETE /installation/token")
    );

    // A no leaves it.
    let (ok, out) = drift(&config, &api, &gh, true, "n\n");
    assert!(!ok);
    assert!(out.contains("Skipped."));
    assert!(!applied.exists());

    // A yes runs gh with the PUT, then reads again and finds nothing left.
    let (ok, out) = drift(&config, &api, &gh, true, "y\n");
    assert!(ok, "{out}");
    assert!(out.contains("No drift left."), "{out}");
    assert_eq!(
        fs::read_to_string(root.join("gh.args")).unwrap().trim(),
        "api -X PUT repos/acme/app/rulesets/7 --input -"
    );
    let put: Value = serde_json::from_slice(&fs::read(&applied).unwrap()).unwrap();
    assert!(put.to_string().contains("\"domain-contract\""));

    let (ok, out) = drift(&config, &api, &gh, false, "");
    assert!(ok);
    assert!(out.starts_with("No drift"), "{out}");
}
