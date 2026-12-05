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

/// Whether the setting at a JSON `pointer` belongs to one project rather than the host.
pub fn project_only(pointer: &str) -> bool {
    PROJECT_ONLY.iter().any(|p| {
        pointer == *p
            || pointer
                .strip_prefix(p)
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

/// The ingress and gateway ports a new project under `dir` can listen on: the first pair from
/// 3000 up that no project there uses.
pub fn free_ports(dir: &Path) -> (u16, u16) {
    let mut used = std::collections::BTreeSet::new();
    for (_, file) in registered(dir) {
        let Some(v) = std::fs::read(&file)
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        else {
            continue;
        };
        for key in ["ingress_listen", "gateway_listen"] {
            if let Some(port) = v["networking"][key]
                .as_str()
                .and_then(|a| a.parse::<std::net::SocketAddr>().ok())
            {
                used.insert(port.port());
            }
        }
    }
    let mut port = 3000u16;
    while used.contains(&port) || used.contains(&(port + 1)) {
        port += 2;
    }
    (port, port + 1)
}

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

/// Split a single-file config into the part a host file may hold and the per-project part
/// (without its `"host"` key). `merge(host, project)` gives `config` back.
pub fn split(config: &Value) -> (Value, Value) {
    let mut host = config.clone();
    let mut project = Value::Object(Map::new());
    for pointer in PROJECT_ONLY {
        if let Some(value) = take(&mut host, pointer) {
            put(&mut project, pointer, value);
        }
    }
    (host, project)
}

/// The leaves of `wanted` that `base` lacks or holds differently, as a value to lay over `base`.
pub fn overrides(base: &Value, wanted: &Value) -> Value {
    match (base, wanted) {
        (Value::Object(b), Value::Object(w)) => Value::Object(
            w.iter()
                .filter_map(|(k, v)| match b.get(k) {
                    Some(old) if old == v => None,
                    Some(old) if old.is_object() && v.is_object() => {
                        Some((k.clone(), overrides(old, v)))
                    }
                    _ => Some((k.clone(), v.clone())),
                })
                .collect(),
        ),
        _ => wanted.clone(),
    }
}

/// Split `overrides` of `base` into the leaves that only fill in a placeholder of `base` (an
/// example value, zero or null: the host was never finished) and the ones that really differ.
pub fn fills(base: &Value, overrides: &Value) -> (Value, Value) {
    fn placeholder(v: &Value) -> bool {
        match v {
            Value::Null => true,
            Value::Number(n) => n.as_u64() == Some(0),
            Value::String(s) => {
                s.starts_with("REQUIRED OWNER")
                    || s.ends_with(".invalid")
                    || matches!(s.as_str(), "owner/product" | "owner/tasks")
            }
            Value::Array(a) => a.is_empty() || a.iter().all(placeholder),
            _ => false,
        }
    }
    fn walk(
        base: Option<&Value>,
        over: &Value,
        fill: &mut Map<String, Value>,
        real: &mut Map<String, Value>,
    ) {
        let Value::Object(o) = over else { return };
        for (k, v) in o {
            let b = base.and_then(|b| b.get(k));
            match (b, v) {
                (Some(b @ Value::Object(_)), Value::Object(_)) => {
                    let (mut f, mut r) = (Map::new(), Map::new());
                    walk(Some(b), v, &mut f, &mut r);
                    if !f.is_empty() {
                        fill.insert(k.clone(), Value::Object(f));
                    }
                    if !r.is_empty() {
                        real.insert(k.clone(), Value::Object(r));
                    }
                }
                (Some(b), _) if placeholder(b) => {
                    fill.insert(k.clone(), v.clone());
                }
                _ => {
                    real.insert(k.clone(), v.clone());
                }
            }
        }
    }
    let (mut fill, mut real) = (Map::new(), Map::new());
    walk(Some(base), overrides, &mut fill, &mut real);
    (Value::Object(fill), Value::Object(real))
}

/// The dotted names of every leaf in `value`.
pub fn leaves(value: &Value) -> Vec<String> {
    fn walk(prefix: &str, v: &Value, out: &mut Vec<String>) {
        match v {
            Value::Object(o) if !o.is_empty() => {
                for (k, v) in o {
                    let name = if prefix.is_empty() {
                        k.clone()
                    } else {
                        format!("{prefix}.{k}")
                    };
                    walk(&name, v, out);
                }
            }
            _ => out.push(prefix.to_string()),
        }
    }
    let mut out = Vec::new();
    if value.as_object().is_some_and(|o| !o.is_empty()) {
        walk("", value, &mut out);
    }
    out
}

/// The dotted names of leaves in `base` that `wanted` lacks: values a project would inherit from
/// its host file without having had them.
pub fn inherited(base: &Value, wanted: &Value) -> Vec<String> {
    fn walk(prefix: &str, base: &Value, wanted: &Value, out: &mut Vec<String>) {
        if let (Value::Object(b), Value::Object(w)) = (base, wanted) {
            for (k, v) in b {
                let name = if prefix.is_empty() {
                    k.clone()
                } else {
                    format!("{prefix}.{k}")
                };
                match w.get(k) {
                    None => out.push(name),
                    Some(theirs) => walk(&name, v, theirs, out),
                }
            }
        }
    }
    let mut out = Vec::new();
    walk("", base, wanted, &mut out);
    out
}

fn take(value: &mut Value, pointer: &str) -> Option<Value> {
    let (parent, key) = pointer.rsplit_once('/')?;
    let parent = if parent.is_empty() {
        Some(value)
    } else {
        value.pointer_mut(parent)
    };
    parent?.as_object_mut()?.remove(key)
}

fn put(value: &mut Value, pointer: &str, leaf: Value) {
    let mut at = value;
    let mut parts = pointer.trim_start_matches('/').split('/').peekable();
    while let Some(part) = parts.next() {
        let object = at.as_object_mut().expect("built from objects");
        if parts.peek().is_none() {
            object.insert(part.to_string(), leaf);
            return;
        }
        at = object
            .entry(part.to_string())
            .or_insert_with(|| Value::Object(Map::new()));
    }
}

/// The `owner/name` of a GitHub remote URL, lower-cased: `https://github.com/o/n(.git)`,
/// `git@github.com:o/n(.git)` or `ssh://git@github.com/o/n(.git)`. Anything else is `None`.
pub fn github_repo(url: &str) -> Option<String> {
    let url = url.trim();
    let rest = [
        "https://github.com/",
        "http://github.com/",
        "ssh://git@github.com/",
        "git://github.com/",
    ]
    .iter()
    .find_map(|p| url.strip_prefix(p))
    .or_else(|| url.strip_prefix("git@github.com:"))?;
    let rest = rest.trim_end_matches('/');
    let rest = rest.strip_suffix(".git").unwrap_or(rest);
    repo_name(rest).ok()
}

/// The GitHub repository of the git checkout holding `dir`: its `origin` remote when that is on
/// GitHub, else its only GitHub remote. `None` outside a checkout, without git, or when the
/// remotes don't settle it.
pub fn folder_repo(git: &Path, dir: &Path) -> Option<String> {
    let out = std::process::Command::new(git)
        .arg("-C")
        .arg(dir)
        .args(["config", "--get-regexp", r"^remote\..*\.url$"])
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let text = String::from_utf8(out.stdout).ok()?;
    let remotes: Vec<(&str, String)> = text
        .lines()
        .filter_map(|line| {
            let (key, url) = line.split_once(' ')?;
            let name = key.strip_prefix("remote.")?.strip_suffix(".url")?;
            Some((name, github_repo(url)?))
        })
        .collect();
    if let Some((_, repo)) = remotes.iter().find(|(name, _)| *name == "origin") {
        return Some(repo.clone());
    }
    let mut repos: Vec<&String> = remotes.iter().map(|(_, r)| r).collect();
    repos.sort();
    repos.dedup();
    match repos.as_slice() {
        [only] => Some((*only).clone()),
        _ => None,
    }
}

/// The projects with a project file under `dir`, as `(owner/name, file)`, sorted.
pub fn registered(dir: &Path) -> Vec<(String, PathBuf)> {
    let Ok(entries) = std::fs::read_dir(dir.join("projects")) else {
        return Vec::new();
    };
    let mut found: Vec<(String, PathBuf)> = entries
        .filter_map(|e| {
            let e = e.ok()?;
            let file = e.path().join("project.json");
            // GitHub owners never hold two hyphens in a row, so the first `--` splits the name.
            let name = e.file_name().into_string().ok()?;
            let (owner, repo) = name.split_once("--")?;
            let repo = repo_name(&format!("{owner}/{repo}")).ok()?;
            file.is_file().then_some((repo, file))
        })
        .collect();
    found.sort();
    found
}

/// Where a command's config came from, when neither `--project`, `--config` nor `KOD_CONFIG`
/// named one.
#[derive(Debug, PartialEq, Eq)]
pub enum Found {
    /// The project of the current folder's GitHub remote.
    Folder { repo: String, file: PathBuf },
    /// The only project there is; `folder` is the current folder's repository, if it has one.
    Only {
        repo: String,
        file: PathBuf,
        folder: Option<String>,
    },
    /// The single-file config at the default path.
    Default {
        file: PathBuf,
        folder: Option<String>,
    },
    /// Nothing to use.
    Nothing {
        default: PathBuf,
        folder: Option<String>,
        projects: Vec<String>,
    },
}
impl Found {
    pub fn file(&self) -> &Path {
        match self {
            Found::Folder { file, .. } | Found::Only { file, .. } | Found::Default { file, .. } => {
                file
            }
            Found::Nothing { default, .. } => default,
        }
    }
    /// One line saying which config is used and why, for stderr; `None` for the default file
    /// when the folder says nothing, which is how kod-host has always behaved.
    pub fn note(&self) -> Option<String> {
        let not_project = |folder: &Option<String>| {
            folder
                .as_ref()
                .map(|r| format!(" ({r}, this folder's repository, is not a kod project)"))
                .unwrap_or_default()
        };
        match self {
            Found::Folder { repo, .. } => Some(format!("project {repo}, from this folder")),
            Found::Only { repo, folder, .. } => Some(format!(
                "project {repo}, the only one set up{}",
                not_project(folder)
            )),
            Found::Default { file, folder } if folder.is_some() => {
                Some(format!("config {}{}", file.display(), not_project(folder)))
            }
            Found::Default { .. } | Found::Nothing { .. } => None,
        }
    }
}

/// Pick the config from the folder: the folder's project, else the only project, else the
/// single-file config at `default` if it exists.
pub fn find(dir: &Path, folder: Option<String>, default: PathBuf) -> Found {
    let projects = registered(dir);
    if let Some(repo) = &folder
        && let Some((_, file)) = projects.iter().find(|(r, _)| r == repo)
    {
        return Found::Folder {
            repo: repo.clone(),
            file: file.clone(),
        };
    }
    if let [(repo, file)] = projects.as_slice() {
        return Found::Only {
            repo: repo.clone(),
            file: file.clone(),
            folder,
        };
    }
    if default.exists() {
        return Found::Default {
            file: default,
            folder,
        };
    }
    Found::Nothing {
        default,
        folder,
        projects: projects.into_iter().map(|(r, _)| r).collect(),
    }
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

    #[test]
    fn github_urls_name_their_repository() {
        for url in [
            "https://github.com/Acme/App.git",
            "https://github.com/acme/app",
            "https://github.com/acme/app/",
            "git@github.com:acme/app.git",
            "ssh://git@github.com/acme/app.git",
        ] {
            assert_eq!(github_repo(url).as_deref(), Some("acme/app"), "{url}");
        }
        for url in [
            "https://gitlab.com/acme/app.git",
            "/srv/git/app",
            "https://github.com/acme",
            "https://github.com/acme/app/tree/main",
        ] {
            assert_eq!(github_repo(url), None, "{url}");
        }
    }

    fn git(dir: &Path, args: &[&str]) {
        let ok = std::process::Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok, "git {args:?}");
    }

    #[test]
    fn the_folder_repository_is_origin_else_the_only_github_remote() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("r");
        std::fs::create_dir_all(repo.join("sub")).unwrap();
        let git_bin = Path::new("git");
        assert_eq!(folder_repo(git_bin, &repo), None, "not a checkout");
        git(&repo, &["init", "-q"]);
        assert_eq!(folder_repo(git_bin, &repo), None, "no remotes");
        git(
            &repo,
            &["remote", "add", "fork", "git@github.com:me/app.git"],
        );
        git(&repo, &["remote", "add", "mirror", "/srv/app"]);
        assert_eq!(
            folder_repo(git_bin, &repo.join("sub")).as_deref(),
            Some("me/app")
        );
        git(
            &repo,
            &["remote", "add", "upstream", "https://github.com/acme/app"],
        );
        assert_eq!(
            folder_repo(git_bin, &repo),
            None,
            "two GitHub remotes, no origin"
        );
        git(
            &repo,
            &["remote", "add", "origin", "https://github.com/Acme/App.git"],
        );
        assert_eq!(folder_repo(git_bin, &repo).as_deref(), Some("acme/app"));
        assert_eq!(folder_repo(Path::new("/nonexistent/git"), &repo), None);
    }

    #[test]
    fn find_prefers_the_folder_then_the_only_project_then_the_default_file() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        let default = dir.join("config.json");
        let add = |repo: &str| {
            let file = project_path_in(dir, repo).unwrap();
            std::fs::create_dir_all(file.parent().unwrap()).unwrap();
            std::fs::write(&file, "{}").unwrap();
            file
        };
        let folder = Some("acme/app".to_string());
        assert_eq!(
            find(dir, folder.clone(), default.clone()),
            Found::Nothing {
                default: default.clone(),
                folder: folder.clone(),
                projects: vec![]
            }
        );
        std::fs::write(&default, "{}").unwrap();
        assert_eq!(
            find(dir, folder.clone(), default.clone()),
            Found::Default {
                file: default.clone(),
                folder: folder.clone()
            }
        );
        let other = add("acme/other");
        let only = find(dir, folder.clone(), default.clone());
        assert_eq!(
            only,
            Found::Only {
                repo: "acme/other".into(),
                file: other,
                folder: folder.clone()
            }
        );
        assert!(
            only.note()
                .unwrap()
                .contains("acme/app, this folder's repository, is not a kod project")
        );
        let app = add("acme/app");
        assert_eq!(
            find(dir, folder.clone(), default.clone()),
            Found::Folder {
                repo: "acme/app".into(),
                file: app
            }
        );
        // Two projects and a folder that is neither: the default file, else nothing.
        add("acme/third");
        std::fs::remove_file(&default).unwrap();
        assert_eq!(
            find(dir, Some("x/y".into()), default.clone()),
            Found::Nothing {
                default,
                folder: Some("x/y".into()),
                projects: vec!["acme/app".into(), "acme/other".into(), "acme/third".into()],
            }
        );
    }

    #[test]
    fn split_and_merge_give_the_config_back() {
        let config = json!({
            "paths": {"run_root": "/r"},
            "github": {"product": {"repo": "a/b"}, "app": {"app_id": 1}, "trigger": "poll"},
            "networking": {"ingress_listen": "127.0.0.1:3000", "sandbox_network": "kod"},
            "model": {"upstream": "u"},
            "dispatcher_config": "/d.json"
        });
        let (host, project) = split(&config);
        assert_eq!(
            host,
            json!({"github": {"app": {"app_id": 1}}, "networking": {"sandbox_network": "kod"}, "model": {"upstream": "u"}})
        );
        assert!(combine(Path::new("/h"), host.clone(), project.clone()).is_ok());
        assert_eq!(merge(host, project), config);
    }

    #[test]
    fn overrides_hold_only_what_differs_and_inherited_names_what_is_missing() {
        let host = json!({"model": {"upstream": "u", "max_tokens": 1, "provider": "chatgpt"}, "sandbox": {"cpus": 1}});
        let wanted = json!({"model": {"upstream": "u", "max_tokens": 2}, "sandbox": {"cpus": 1}});
        let over = overrides(&host, &wanted);
        assert_eq!(over, json!({"model": {"max_tokens": 2}}));
        assert_eq!(
            inherited(&host, &wanted),
            vec!["model.provider".to_string()]
        );
        let merged = merge(host, over);
        assert_eq!(merged["model"]["max_tokens"], 2);
    }

    #[test]
    fn project_only_settings_and_free_ports() {
        assert!(project_only("/paths/run_root"));
        assert!(project_only("/github/product"));
        assert!(!project_only("/github/app/private_key"));
        assert!(!project_only("/pathsx"));
        let tmp = tempfile::tempdir().unwrap();
        assert_eq!(free_ports(tmp.path()), (3000, 3001));
        let file = project_path_in(tmp.path(), "a/b").unwrap();
        std::fs::create_dir_all(file.parent().unwrap()).unwrap();
        std::fs::write(&file, r#"{"networking":{"ingress_listen":"127.0.0.1:3000","gateway_listen":"127.0.0.1:3003"}}"#).unwrap();
        assert_eq!(free_ports(tmp.path()), (3004, 3005));
    }

    #[test]
    fn fills_go_to_the_host_and_real_differences_stay() {
        let host = json!({"github": {"app": {"app_id": 0, "private_key": "/k"}, "agent_name": "REQUIRED OWNER VALUE"}, "model": {"max_tokens": 100}});
        let over = json!({"github": {"app": {"app_id": 5}, "agent_name": "kod"}, "model": {"max_tokens": 50, "provider": "chatgpt"}});
        let (fill, real) = fills(&host, &over);
        assert_eq!(
            fill,
            json!({"github": {"app": {"app_id": 5}, "agent_name": "kod"}})
        );
        assert_eq!(
            real,
            json!({"model": {"max_tokens": 50, "provider": "chatgpt"}})
        );
        assert_eq!(
            leaves(&fill),
            vec!["github.agent_name", "github.app.app_id"]
        );
        assert!(leaves(&json!({})).is_empty());
    }
}
