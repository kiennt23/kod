//! Per-project configuration: a host file shared by every project, and one project file per
//! GitHub repository.
//!
//! A project file is an ordinary kod-host config with a top-level `"host"` key naming the host
//! file (an absolute path). Loading it reads the host file, lays the project file over it (objects
//! merge key by key, anything else in the project file replaces the host's value) and parses the
//! result as one config, so everything downstream sees the same `FsConfig` as before. A file
//! without `"host"` is a single-file config and loads exactly as it always has.
//!
//! The default layout is `~/.config/kod/host.json` and
//! `~/.config/kod/projects/<owner>--<name>/project.json`.
use anyhow::{Context, Result, bail, ensure};
use serde_json::{Map, Value};
use std::path::{Path, PathBuf};

/// The key that marks a project file and names its host file.
pub const HOST_KEY: &str = "host";

/// Settings that belong to one repository. A host file holding any of them would apply them to
/// every project silently, so it is refused.
const PROJECT_ONLY: &[&str] = &[
    "/paths",
    "/dispatcher_config",
    "/github/product",
    "/github/tracker",
    "/github/tracker_repository_id",
    "/github/tracker_installation_id",
    "/github/mapping",
    "/github/webhook_secret_file",
    "/github/trigger",
    "/github/poll_seconds",
    "/networking/ingress_listen",
    "/networking/gateway_listen",
    "/networking/sandbox_gateway_url",
    "/acceptance",
];

/// kod's own config directory: `$XDG_CONFIG_HOME/kod`, else `~/.config/kod`.
pub fn kod_dir() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .map(|base| base.join("kod"))
}

/// The default host file, `~/.config/kod/host.json`.
pub fn host_path() -> Option<PathBuf> {
    kod_dir().map(|d| d.join("host.json"))
}

/// Check an `owner/name` repository name and return it lower-cased.
pub fn repo_name(repo: &str) -> Result<String> {
    let ok = |part: &str| {
        !part.is_empty()
            && part != "."
            && part != ".."
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    };
    match repo.split_once('/') {
        Some((owner, name)) if ok(owner) && ok(name) && !owner.contains('.') => {
            Ok(repo.to_ascii_lowercase())
        }
        _ => bail!("a project is a GitHub repository written owner/name, got {repo:?}"),
    }
}

/// The project file for `owner/name` under `dir`: `dir/projects/<owner>--<name>/project.json`.
/// GitHub owners cannot contain `--` at the start or end, and never contain `/`, so the directory
/// name is unambiguous.
pub fn project_path_in(dir: &Path, repo: &str) -> Result<PathBuf> {
    let repo = repo_name(repo)?;
    let (owner, name) = repo.split_once('/').expect("checked by repo_name");
    Ok(dir
        .join("projects")
        .join(format!("{owner}--{name}"))
        .join("project.json"))
}

/// The default project file for `owner/name`.
pub fn project_path(repo: &str) -> Result<PathBuf> {
    let dir = kod_dir().context("neither XDG_CONFIG_HOME nor HOME is set")?;
    project_path_in(&dir, repo)
}

/// The host file a project file names, if `value` is a project file.
pub fn host_of(value: &Value) -> Result<Option<PathBuf>> {
    match value.get(HOST_KEY) {
        None => Ok(None),
        Some(Value::String(s)) if Path::new(s).is_absolute() => Ok(Some(PathBuf::from(s))),
        Some(_) => bail!("\"{HOST_KEY}\" must be the absolute path of the host file"),
    }
}

/// Lay `project` over `host`: objects merge key by key, anything else replaces.
pub fn merge(host: Value, project: Value) -> Value {
    match (host, project) {
        (Value::Object(mut base), Value::Object(over)) => {
            for (key, value) in over {
                let merged = match base.remove(&key) {
                    Some(old) => merge(old, value),
                    None => value,
                };
                base.insert(key, merged);
            }
            Value::Object(base)
        }
        (_, over) => over,
    }
}

/// Combine a project file with its host file into one config value. `host_file` is where the host
/// value was read from, for errors.
pub fn combine(host_file: &Path, host: Value, mut project: Value) -> Result<Value> {
    ensure!(
        host.is_object(),
        "host file {} must hold a JSON object",
        host_file.display()
    );
    ensure!(
        host.get(HOST_KEY).is_none(),
        "host file {} names another host file; only a project file has \"{HOST_KEY}\"",
        host_file.display()
    );
    let misplaced: Vec<&str> = PROJECT_ONLY
        .iter()
        .copied()
        .filter(|p| host.pointer(p).is_some())
        .collect();
    if !misplaced.is_empty() {
        let names: Vec<String> = misplaced
            .iter()
            .map(|p| p.trim_start_matches('/').replace('/', "."))
            .collect();
        bail!(
            "host file {} holds per-project settings ({}); move them to each project.json",
            host_file.display(),
            names.join(", ")
        );
    }
    let object: &mut Map<String, Value> = project
        .as_object_mut()
        .context("a project file must hold a JSON object")?;
    object.remove(HOST_KEY);
    Ok(merge(host, project))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn merge_overrides_leaves_and_keeps_siblings() {
        let host = json!({"model": {"max_tokens": 1, "upstream": "u"}, "sandbox": {"cpus": 1}});
        let project = json!({"model": {"max_tokens": 2}, "paths": {"run_root": "/r"}});
        assert_eq!(
            merge(host, project),
            json!({"model": {"max_tokens": 2, "upstream": "u"}, "sandbox": {"cpus": 1}, "paths": {"run_root": "/r"}})
        );
    }

    #[test]
    fn combine_drops_the_host_key_and_refuses_project_settings_in_the_host() {
        let host = json!({"model": {"upstream": "u"}});
        let project = json!({"host": "/h/host.json", "paths": {}});
        assert_eq!(
            combine(Path::new("/h/host.json"), host, project).unwrap(),
            json!({"model": {"upstream": "u"}, "paths": {}})
        );
        let bad = json!({"github": {"product": {}, "app": {}}});
        let err = combine(
            Path::new("/h/host.json"),
            bad,
            json!({"host": "/h/host.json"}),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("github.product"), "{err}");
        let chained = json!({"host": "/other.json"});
        assert!(combine(Path::new("/h/host.json"), chained, json!({})).is_err());
    }

    #[test]
    fn host_must_be_absolute() {
        assert_eq!(host_of(&json!({})).unwrap(), None);
        assert_eq!(
            host_of(&json!({"host": "/a/host.json"})).unwrap(),
            Some(PathBuf::from("/a/host.json"))
        );
        assert!(host_of(&json!({"host": "host.json"})).is_err());
        assert!(host_of(&json!({"host": 1})).is_err());
    }

    #[test]
    fn project_paths_are_per_repository() {
        let p = project_path_in(Path::new("/c/kod"), "KienNT23/Kod-Sandbox").unwrap();
        assert_eq!(
            p,
            PathBuf::from("/c/kod/projects/kiennt23--kod-sandbox/project.json")
        );
        for bad in ["kod", "a/b/c", "../x", "a/..", "a./b", "/b", "a/"] {
            assert!(project_path_in(Path::new("/c"), bad).is_err(), "{bad}");
        }
    }
}
