use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs,
    os::unix::fs::{MetadataExt, PermissionsExt},
    path::{Path, PathBuf},
};

fn private(path: &Path, bytes: &[u8]) {
    fs::write(path, bytes).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}
fn private_dir(path: &Path) {
    fs::create_dir_all(path).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}

/// A host with only what the owner must supply by hand: policy, approved snapshot, App key and
/// model key. Everything else is left for the wizard to create.
fn host() -> (tempfile::TempDir, PathBuf) {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    let base = root.join("kod");
    private_dir(&base.join("policy"));
    let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    for file in fs::read_dir(repo.join("policy")).unwrap() {
        let file = file.unwrap();
        private(
            &base.join("policy").join(file.file_name()),
            &fs::read(file.path()).unwrap(),
        );
    }
    private_dir(&base.join("snapshots"));
    private(&base.join("snapshots/design.txt"), b"approved design");
    let manifest = serde_json::json!({"version":1,"artifacts":[{"link":"design","revision":"v1","sha256":format!("{:x}",Sha256::digest(b"approved design")),"class":"placeholder","path":"design.txt","approved_by":"kiennt23","approved_at":"2026-10-24T00:00:00Z","approval_ref":"approval-1"}]});
    private(
        &base.join("snapshots/manifest.json"),
        &serde_json::to_vec(&manifest).unwrap(),
    );
    private_dir(&base.join("secrets"));
    private(&base.join("secrets/app.pem"), b"test app key");
    private(&base.join("secrets/model"), b"test model key");
    (dir, base)
}

fn wizard(target: &Path, answers: &[&str]) -> (anyhow::Result<bool>, String) {
    let input = answers.join("\n") + "\n";
    let mut out = Vec::new();
    let result = kod_host::init::run(target, input.as_bytes(), &mut out);
    let out = String::from_utf8(out).unwrap();
    if result.is_err() {
        eprintln!("{out}");
    }
    (result, out)
}

fn fresh_answers(base: &str) -> Vec<String> {
    let agent = format!("agent@sha256:{}", "a".repeat(64));
    let collector = format!("collector@sha256:{}", "b".repeat(64));
    let mut a: Vec<String> = vec![
        base.into(),
        "".into(),         // use the proposed locations
        "Bad Repo".into(), // refused, asked again
        "Acme/App".into(), // product repo
        "1".into(),        // repository id
        "0".into(),        // refused: must be above zero
        "5".into(),        // app id
        "2".into(),        // installation id
        "".into(),         // base branch: main
        "3".into(),        // guard ruleset
        "4".into(),        // bot user id
        "".into(),         // tracker repo = product
        "".into(),         // tracker repository id = product's
        "".into(),         // tracker installation id = product's
        "".into(),         // comment author = bot
        "".into(),         // agent name
        "agent@example.com".into(),
        "kiennt23".into(), // owner
        "".into(),         // no backup
        "".into(),         // endpoint: first allowed by routing.json
        "".into(),         // upstream
        "model".into(),    // models
        "".into(),         // selected model
        "".into(),         // allowed paths
    ];
    a.extend(std::iter::repeat_n(String::new(), 6)); // model limits
    a.extend(["1", "1", "1", "1"].map(String::from)); // prices
    a.extend(std::iter::repeat_n(String::new(), 5)); // networking
    a.push(agent);
    a.push(collector);
    a.extend(std::iter::repeat_n(String::new(), 6)); // language .. wall seconds
    a.push("".into()); // no acceptance section
    a.push("".into()); // write
    a.push("".into()); // create directories
    a.push("".into()); // create generated files
    a
}

#[test]
fn fresh_setup_writes_a_config_that_passes_check() {
    let (_dir, base) = host();
    let target = base.join("connected.json");
    let answers = fresh_answers(base.to_str().unwrap());
    let refs: Vec<&str> = answers.iter().map(String::as_str).collect();
    let (result, out) = wizard(&target, &refs);
    println!("{out}"); // the whole transcript, with --nocapture
    assert!(result.unwrap(), "{out}");
    assert!(out.contains("! owner/name"), "{out}");
    assert!(out.contains("! a whole number above zero"), "{out}");
    assert!(out.contains("configuration valid"), "{out}");

    let config: Value = serde_json::from_slice(&fs::read(&target).unwrap()).unwrap();
    assert_eq!(config["github"]["product"]["repo"], "acme/app");
    assert_eq!(config["github"]["tracker_repository_id"], 1);
    assert_eq!(config["github"]["tracker"]["comment_author_id"], 4);
    assert_eq!(config["github"]["backup_key_file"], Value::Null);
    assert_eq!(config["model"]["endpoint_name"], "placeholder");
    assert!(config.get("acceptance").is_none());
    assert_eq!(fs::metadata(&target).unwrap().mode() & 0o777, 0o600);
    for dir in ["runs", "credentials", "mirror"] {
        assert_eq!(
            fs::metadata(base.join(dir)).unwrap().mode() & 0o777,
            0o700,
            "{dir}"
        );
    }
    for file in [
        "secrets/webhook",
        "secrets/owner",
        "dispatcher.json",
        "prices.json",
        "github.json",
    ] {
        assert_eq!(
            fs::metadata(base.join(file)).unwrap().mode() & 0o777,
            0o600,
            "{file}"
        );
    }
    assert_eq!(fs::read(base.join("secrets/webhook")).unwrap().len(), 64);
    let dispatcher: Value =
        serde_json::from_slice(&fs::read(base.join("dispatcher.json")).unwrap()).unwrap();
    assert_eq!(
        dispatcher,
        serde_json::json!({"repo":"acme/app","owner":"kiennt23","backup":null})
    );
    assert!(!base.join("dispatcher.db").exists());
}

#[test]
fn rerun_keeps_every_value_when_enter_is_pressed() {
    let (_dir, base) = host();
    let target = base.join("connected.json");
    let answers = fresh_answers(base.to_str().unwrap());
    let refs: Vec<&str> = answers.iter().map(String::as_str).collect();
    assert!(wizard(&target, &refs).0.unwrap());
    let before = fs::read(&target).unwrap();

    let (result, out) = wizard(&target, &[""; 60]);
    assert!(result.unwrap(), "{out}");
    assert!(!out.contains("does not exist yet"), "{out}");
    assert_eq!(fs::read(&target).unwrap(), before);
    assert_eq!(fs::read(base.join("connected.json.bak")).unwrap(), before);
}

#[test]
fn acceptance_section_is_added_and_missing_live_files_are_listed() {
    let (_dir, base) = host();
    let target = base.join("connected.json");
    let answers = fresh_answers(base.to_str().unwrap());
    let refs: Vec<&str> = answers.iter().map(String::as_str).collect();
    assert!(wizard(&target, &refs).0.unwrap());

    let mut edit = vec![""; 38]; // locations through sandbox, all kept
    edit.extend([
        "y",                    // acceptance section
        "",                     // authorization_ref default
        "2020-01-01T00:00:00Z", // refused: passed
        "2999-01-01T00:00:00Z",
        "201", // refused: above model.max_requests (200)
        "10",
        "1000",
        "1000",
        "",             // scenario deadline
        "y",            // live inputs
        "",             // operator token file
        "someone-else", // refused: not owner or backup
        "",             // operator login: owner
        "",             // story body
        "",             // sentinel file
        "sentinel-v1",
        "v1",
        "", // no approval candidate
        "", // write
        "", // create directories
    ]);
    let (result, out) = wizard(&target, &edit);
    assert!(result.unwrap(), "{out}");
    assert!(out.contains("! that time has passed"), "{out}");
    assert!(out.contains("! at most 200"), "{out}");
    assert!(out.contains("! must be kiennt23"), "{out}");
    let token = base.join("acceptance/operator-token");
    assert!(
        out.contains(&format!("missing  {}", token.display())),
        "{out}"
    );
    let config: Value = serde_json::from_slice(&fs::read(&target).unwrap()).unwrap();
    assert_eq!(config["acceptance"]["disposable_repo"], "acme/app");
    assert_eq!(config["acceptance"]["live"]["operator_login"], "kiennt23");
    assert_eq!(
        config["acceptance"]["live"]["approval_candidate"],
        Value::Null
    );
    assert_eq!(
        fs::metadata(base.join("acceptance")).unwrap().mode() & 0o777,
        0o700
    );
}

#[test]
fn input_ending_early_writes_nothing() {
    let (_dir, base) = host();
    let target = base.join("connected.json");
    let (result, _) = wizard(&target, &[base.to_str().unwrap(), "", "acme/app"]);
    assert!(
        result
            .unwrap_err()
            .to_string()
            .contains("nothing was written")
    );
    assert!(!target.exists());
}

#[test]
fn declining_the_review_writes_nothing() {
    let (_dir, base) = host();
    let target = base.join("connected.json");
    let mut answers = fresh_answers(base.to_str().unwrap());
    answers.truncate(answers.len() - 2);
    *answers.last_mut().unwrap() = "n".into();
    let refs: Vec<&str> = answers.iter().map(String::as_str).collect();
    let (result, out) = wizard(&target, &refs);
    assert!(!result.unwrap());
    assert!(out.contains("Nothing was written."), "{out}");
    assert!(!target.exists());
    assert!(!base.join("dispatcher.json").exists());
}

#[test]
fn a_path_through_a_symlink_is_refused_with_the_real_path() {
    let (_dir, base) = host();
    let link = base.parent().unwrap().join("link");
    std::os::unix::fs::symlink(&base, &link).unwrap();
    let target = base.join("connected.json");
    let (result, out) = wizard(&target, &[link.join("x").to_str().unwrap()]);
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
