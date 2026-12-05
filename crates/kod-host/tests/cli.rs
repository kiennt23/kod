#[path = "common/acceptance.rs"]
mod fixture;
use std::process::Command;
fn binary() -> Command {
    Command::new(env!("CARGO_BIN_EXE_kod-host"))
}
#[test]
fn acceptance_requires_explicit_supported_mode() {
    // Given a command missing mode or naming an unsupported one.
    for mode in [None, Some("fixture")] {
        let mut command = binary();
        command.args(["accept", "--config", "/missing", "--evidence", "/missing"]);
        if let Some(mode) = mode {
            command.args(["--mode", mode]);
        }
        // When parsed, then the CLI refuses it before configuration or calls.
        assert_eq!(command.output().unwrap().status.code(), Some(2));
    }
}
#[test]
fn missing_authorization_blocks_before_network_and_sanitizes_errors() {
    // Given a listening upstream and a live config lacking authorization.
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let (dir, mut config) = fixture::fixture();
    config["model"]["upstream"] =
        serde_json::json!(format!("http://{}", listener.local_addr().unwrap()));
    let root = dir.path().canonicalize().unwrap();
    let path = root.join("config.json");
    std::fs::write(&path, serde_json::to_vec(&config).unwrap()).unwrap();
    // When acceptance runs, then no connection is attempted and exit is BLOCKED.
    let output = binary()
        .arg("accept")
        .arg("--config")
        .arg(path)
        .arg("--evidence")
        .arg(root.join("evidence"))
        .args(["--mode", "live"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
    let report: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.join("evidence/report.json")).unwrap()).unwrap();
    assert_eq!(report["outcome"], "blocked");
    // Blocked for the authorization itself, not for some other reason.
    assert!(
        report["blocked"]
            .as_array()
            .unwrap()
            .iter()
            .any(|b| b == "authorization")
    );
    assert_eq!(report["model_requests"], 0);
}
#[test]
fn malformed_config_and_evidence_failure_are_sanitized_blocked_exits() {
    // Given a malformed input containing a secret marker.
    let dir = tempfile::tempdir().unwrap();
    let config = dir.path().join("config.json");
    std::fs::write(&config, b"{\"planted-secret-token\":true}").unwrap();
    // When the binary parses it, then it emits no raw error content.
    let output = binary()
        .arg("accept")
        .arg("--config")
        .arg(config)
        .arg("--evidence")
        .arg(dir.path())
        .args(["--mode", "live"])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(!String::from_utf8_lossy(&output.stderr).contains("planted-secret-token"));
}
#[test]
fn the_config_comes_from_the_flag_then_kod_config_then_the_default() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let named = |c: &mut Command| {
        let out = c
            .env("HOME", &home)
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("RUST_BACKTRACE")
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2));
        String::from_utf8(out.stderr).unwrap()
    };
    // Nothing given: the default under the home directory.
    let err = named(binary().args(["check"]).env_remove("KOD_CONFIG"));
    assert!(
        err.contains(&format!(
            "no config file at {}",
            home.join(".config/kod/config.json").display()
        )),
        "{err}"
    );
    // KOD_CONFIG wins over the default, and --config over both.
    let err = named(binary().args(["check"]).env("KOD_CONFIG", "/env/kod.json"));
    assert!(err.contains("no config file at /env/kod.json"), "{err}");
    let err = named(
        binary()
            .args(["check", "--config", "/flag/kod.json"])
            .env("KOD_CONFIG", "/env/kod.json"),
    );
    assert!(err.contains("no config file at /flag/kod.json"), "{err}");
}
#[test]
fn project_names_a_file_under_the_kod_directory() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path().join("home");
    let run = |c: &mut Command| {
        let out = c
            .env("HOME", &home)
            .env_remove("XDG_CONFIG_HOME")
            .env_remove("KOD_CONFIG")
            .env_remove("RUST_BACKTRACE")
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(2));
        String::from_utf8(out.stderr).unwrap()
    };
    let err = run(binary().args(["check", "--project", "Acme/App"]));
    assert!(
        err.contains(&format!(
            "acme/app is not a kod project yet: there is no {}",
            home.join(".config/kod/projects/acme--app/project.json")
                .display()
        )),
        "{err}"
    );
    // The flag also works after a nested subcommand.
    let err = run(binary().args([
        "snapshot",
        "activate",
        "--manifest",
        "/m",
        "--project",
        "acme/app",
    ]));
    assert!(err.contains("projects/acme--app/project.json"), "{err}");
    // Not with an explicit config file, nor with init, nor with a malformed name.
    let err = run(binary().args(["check", "--project", "acme/app", "--config", "/c.json"]));
    assert!(err.contains("not both"), "{err}");
    let out = binary()
        .args(["check", "--project", "acme/app"])
        .env("KOD_CONFIG", "/c.json")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&out.stderr).contains("not both"));
    let err = run(binary().args(["init", "--project", "acme/app"]));
    assert!(err.contains("cannot create a project file"), "{err}");
    let err = run(binary().args(["check", "--project", "acme"]));
    assert!(err.contains("owner/name"), "{err}");
}
#[test]
fn the_wizard_leaves_project_files_alone() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("project.json");
    let body = br#"{"host":"/nowhere/host.json"}"#;
    std::fs::write(&path, body).unwrap();
    for args in [["init", "--config"], ["repo", "add"]] {
        let mut c = binary();
        c.args(args);
        if args[0] == "repo" {
            c.arg("--config");
        }
        let out = c.arg(&path).env_remove("KOD_CONFIG").output().unwrap();
        assert_eq!(out.status.code(), Some(2));
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(err.contains("is a project file"), "{err}");
    }
    assert_eq!(std::fs::read(&path).unwrap(), body);
}
