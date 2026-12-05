#[path = "common/acceptance.rs"]
mod fixture;
use kod_host::{config, migrate};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

fn write_config(root: &Path, name: &str, value: &Value) -> PathBuf {
    let path = root.join(name);
    std::fs::write(&path, serde_json::to_vec_pretty(value).unwrap()).unwrap();
    path
}
fn run(old: &Path, kod: &Path, answer: &str) -> (anyhow::Result<bool>, String) {
    let mut out = Vec::new();
    let result = migrate::run(old, kod, false, answer.as_bytes(), &mut out);
    (result, String::from_utf8(out).unwrap())
}

#[test]
fn migrating_splits_the_config_without_changing_it() {
    let (dir, value) = fixture::fixture();
    let root = dir.path().canonicalize().unwrap();
    let kod = root.join("kod");
    let old = write_config(&root, "connected.json", &value);
    let (result, out) = run(&old, &kod, "y\n");
    result.unwrap();
    assert!(out.contains("project acme/app"), "{out}");
    let project = kod.join("projects/acme--app/project.json");
    // The project, read over its host file, is exactly the old config.
    assert_eq!(config::value(&project).unwrap(), value);
    let host: Value =
        serde_json::from_slice(&std::fs::read(kod.join("host.json")).unwrap()).unwrap();
    assert!(host.get("paths").is_none() && host["github"].get("product").is_none());
    assert_eq!(host["model"]["selected_model"], "model");
    // Nothing moved but the old file, renamed.
    assert!(!old.exists());
    assert!(root.join("connected.json.migrated").exists());
    assert!(root.join("manifest.json").exists());
    use std::os::unix::fs::PermissionsExt;
    let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(&project), 0o600);
    assert_eq!(mode(project.parent().unwrap()), 0o700);
}

#[test]
fn a_second_project_keeps_the_host_file_and_holds_only_what_differs() {
    let (dir, value) = fixture::fixture();
    let root = dir.path().canonicalize().unwrap();
    let kod = root.join("kod");
    let first = write_config(&root, "first.json", &value);
    run(&first, &kod, "y\n").0.unwrap();
    let host_before = std::fs::read(kod.join("host.json")).unwrap();
    let mut second = value.clone();
    second["github"]["product"]["repo"] = json!("acme/web");
    second["model"]["run_max_tokens"] = json!(500);
    std::fs::write(
        root.join("dispatcher2.json"),
        br#"{"repo":"acme/web","owner":"kiennt23","backup":null}"#,
    )
    .unwrap();
    second["dispatcher_config"] = json!(root.join("dispatcher2.json"));
    let old = write_config(&root, "second.json", &second);
    let (result, out) = run(&old, &kod, "y\n");
    result.unwrap();
    assert!(out.contains("(kept as it is)"), "{out}");
    assert_eq!(std::fs::read(kod.join("host.json")).unwrap(), host_before);
    let project = kod.join("projects/acme--web/project.json");
    let own: Value = serde_json::from_slice(&std::fs::read(&project).unwrap()).unwrap();
    assert_eq!(own["model"], json!({"run_max_tokens": 500}));
    assert_eq!(config::value(&project).unwrap(), second);
}

#[test]
fn migrate_refuses_what_it_cannot_carry_over_exactly() {
    let (dir, value) = fixture::fixture();
    let root = dir.path().canonicalize().unwrap();
    let kod = root.join("kod");
    // A host file with a setting the old config lacks would change the project.
    std::fs::create_dir_all(&kod).unwrap();
    let (mut host, _) = config::project::split(&value);
    host["model"]["provider"] = json!("chatgpt");
    std::fs::write(kod.join("host.json"), serde_json::to_vec(&host).unwrap()).unwrap();
    let old = write_config(&root, "connected.json", &value);
    let err = run(&old, &kod, "y\n").0.unwrap_err();
    assert!(format!("{err:#}").contains("model.provider"), "{err:#}");
    std::fs::remove_file(kod.join("host.json")).unwrap();
    // A dispatcher config naming another repository.
    std::fs::write(
        root.join("dispatcher.json"),
        br#"{"repo":"acme/ap","owner":"kiennt23","backup":null}"#,
    )
    .unwrap();
    let err = run(&old, &kod, "y\n").0.unwrap_err();
    assert!(
        format!("{err:#}").contains("names repository acme/ap"),
        "{err:#}"
    );
    std::fs::write(
        root.join("dispatcher.json"),
        br#"{"repo":"acme/app","owner":"kiennt23","backup":null}"#,
    )
    .unwrap();
    // No answer is no.
    let (result, out) = run(&old, &kod, "\n");
    assert!(!result.unwrap());
    assert!(out.contains("Nothing was changed"), "{out}");
    assert!(old.exists() && !kod.join("host.json").exists());
    // A config with no repository yet.
    let mut bare = value.clone();
    bare["github"]["product"]["repo"] = json!("REQUIRED OWNER VALUE");
    let unconnected = write_config(&root, "bare.json", &bare);
    let err = run(&unconnected, &kod, "y\n").0.unwrap_err();
    assert!(format!("{err:#}").contains("repo add"), "{err:#}");
    // Migrated once, never again over the same project.
    run(&old, &kod, "y\n").0.unwrap();
    let again = write_config(&root, "again.json", &value);
    let err = run(&again, &kod, "y\n").0.unwrap_err();
    assert!(
        format!("{err:#}").contains("already has a project file"),
        "{err:#}"
    );
    // A project file is not migrated.
    let project = kod.join("projects/acme--app/project.json");
    let err = run(&project, &kod, "y\n").0.unwrap_err();
    assert!(
        format!("{err:#}").contains("already a project file"),
        "{err:#}"
    );
}
