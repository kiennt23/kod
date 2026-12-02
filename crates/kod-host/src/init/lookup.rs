//! Reads a repository's ids from GitHub with the App key, so the wizard need not ask for them.
//!
//! Calls made, in order: the App itself (`GET /app`, App JWT), the App's installation on the
//! repository (`GET /repos/{repo}/installation`, App JWT), then a short-lived installation token
//! limited to that one repository and `metadata: read`, which reads the repository, its rulesets
//! and the App's bot user, and is revoked at the end. Nothing is written to GitHub.
use anyhow::{Context, Result, bail};
use serde_json::{Value, json};
use std::path::Path;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Found {
    pub slug: Option<String>,
    pub bot_user_id: Option<u64>,
    pub installation_id: Option<u64>,
    pub repository_id: Option<u64>,
    pub default_branch: Option<String>,
    /// Active rulesets that target branches: (id, name).
    pub rulesets: Option<Vec<(u64, String)>>,
}

struct Api {
    base: String,
    http: reqwest::blocking::Client,
}

impl Api {
    fn call(
        &self,
        method: reqwest::Method,
        path: &str,
        auth: &str,
        body: Option<Value>,
    ) -> Result<(u16, Value)> {
        let mut request = self
            .http
            .request(method, format!("{}{path}", self.base))
            .header("Accept", "application/vnd.github+json")
            .header("X-GitHub-Api-Version", "2022-11-28")
            .header("User-Agent", "kod-host-init")
            .header("Authorization", auth);
        if let Some(body) = body {
            request = request.json(&body);
        }
        let response = request.send().context("GitHub could not be reached")?;
        let status = response.status().as_u16();
        let text = response.text().unwrap_or_default();
        Ok((status, serde_json::from_str(&text).unwrap_or(Value::Null)))
    }
}

fn explain(what: &str, status: u16) -> String {
    match status {
        401 => format!("{what}: GitHub refused the App key (check the App ID and the .pem file)"),
        403 => format!("{what}: the App is not allowed to read this (HTTP 403)"),
        404 => format!("{what}: not found (HTTP 404)"),
        s => format!("{what}: HTTP {s}"),
    }
}

/// Looks up what it can; each problem is returned as one plain sentence instead of failing.
pub fn lookup(base: &str, app_id: u64, key: &Path, repo: &str) -> (Found, Vec<String>) {
    let mut found = Found::default();
    let mut problems = Vec::new();
    if let Err(e) = run(base, app_id, key, repo, &mut found, &mut problems) {
        problems.push(format!("{e:#}"));
    }
    (found, problems)
}

fn run(
    base: &str,
    app_id: u64,
    key: &Path,
    repo: &str,
    found: &mut Found,
    problems: &mut Vec<String>,
) -> Result<()> {
    let app = kod_tool_gateway::github::AppCredentials {
        app_id,
        private_key: key.to_path_buf(),
    };
    let now = chrono::Utc::now().timestamp();
    let jwt = app.jwt(now).map_err(|_| {
        anyhow::anyhow!("the App key could not be read; it must be the .pem GitHub gave you")
    })?;
    let jwt = format!("Bearer {}", jwt.expose());
    let api = Api {
        base: base.trim_end_matches('/').to_string(),
        http: reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(20))
            .build()?,
    };
    let (status, body) = api.call(reqwest::Method::GET, "/app", &jwt, None)?;
    if status != 200 {
        bail!(explain("reading the App", status));
    }
    found.slug = body["slug"].as_str().map(String::from);
    let (status, body) = api.call(
        reqwest::Method::GET,
        &format!("/repos/{repo}/installation"),
        &jwt,
        None,
    )?;
    if status == 404 {
        bail!(
            "the App is not installed on {repo}: open the App's page on GitHub, choose Install App, and add {repo}"
        );
    }
    if status != 200 {
        bail!(explain("finding the App's installation", status));
    }
    let installation = body["id"]
        .as_u64()
        .context("GitHub returned no installation id")?;
    found.installation_id = Some(installation);
    let name = repo.split_once('/').map(|(_, n)| n).unwrap_or(repo);
    let (status, body) = api.call(
        reqwest::Method::POST,
        &format!("/app/installations/{installation}/access_tokens"),
        &jwt,
        Some(json!({"repositories": [name], "permissions": {"metadata": "read"}})),
    )?;
    if status != 201 {
        bail!(explain("making a read-only token", status));
    }
    let token = format!(
        "token {}",
        body["token"].as_str().context("GitHub returned no token")?
    );
    let reads = (|| -> Result<()> {
        let (status, body) = api.call(
            reqwest::Method::GET,
            &format!("/repos/{repo}"),
            &token,
            None,
        )?;
        if status == 200 {
            found.repository_id = body["id"].as_u64();
            found.default_branch = body["default_branch"].as_str().map(String::from);
        } else {
            problems.push(explain("reading the repository", status));
        }
        let (status, body) = api.call(
            reqwest::Method::GET,
            &format!("/repos/{repo}/rulesets"),
            &token,
            None,
        )?;
        if status == 200 {
            found.rulesets = Some(
                body.as_array()
                    .into_iter()
                    .flatten()
                    .filter(|r| r["target"] == "branch" && r["enforcement"] == "active")
                    .filter_map(|r| {
                        Some((
                            r["id"].as_u64()?,
                            r["name"].as_str().unwrap_or("").to_string(),
                        ))
                    })
                    .collect(),
            );
        } else {
            problems.push(explain("listing the repository's rulesets", status));
        }
        if let Some(slug) = &found.slug {
            let (status, body) = api.call(
                reqwest::Method::GET,
                &format!("/users/{slug}%5Bbot%5D"),
                &token,
                None,
            )?;
            if status == 200 {
                found.bot_user_id = body["id"].as_u64();
            } else {
                problems.push(explain("reading the App's bot user", status));
            }
        }
        Ok(())
    })();
    // The token is revoked whatever the reads did.
    match api.call(reqwest::Method::DELETE, "/installation/token", &token, None) {
        Ok((204, _)) => {}
        _ => problems.push(
            "the read-only token could not be revoked; it expires on its own within an hour".into(),
        ),
    }
    reads
}

/// The heads of kod's open run pull requests (`agent/...` branches), read with a short-lived
/// token limited to `repo` and `pull_requests: read`, revoked at the end. Any failure is an
/// error, so a snapshot is never activated on a partial read.
pub fn open_run_heads(
    base: &str,
    app_id: u64,
    key: &Path,
    repo: &str,
    installation: u64,
) -> Result<Vec<crate::records::Open>> {
    let app = kod_tool_gateway::github::AppCredentials {
        app_id,
        private_key: key.to_path_buf(),
    };
    let jwt = app
        .jwt(chrono::Utc::now().timestamp())
        .map_err(|_| anyhow::anyhow!("the App key could not be read"))?;
    let jwt = format!("Bearer {}", jwt.expose());
    let api = Api {
        base: base.trim_end_matches('/').to_string(),
        http: reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(20))
            .build()?,
    };
    let name = repo.split_once('/').map(|(_, n)| n).unwrap_or(repo);
    let (status, body) = api.call(
        reqwest::Method::POST,
        &format!("/app/installations/{installation}/access_tokens"),
        &jwt,
        Some(json!({"repositories": [name], "permissions": {"pull_requests": "read"}})),
    )?;
    if status != 201 {
        bail!(explain("making a read-only token", status));
    }
    let token = format!(
        "token {}",
        body["token"].as_str().context("GitHub returned no token")?
    );
    let read = (|| -> Result<Vec<crate::records::Open>> {
        let mut heads = Vec::new();
        for page in 1..=100 {
            let (status, body) = api.call(
                reqwest::Method::GET,
                &format!("/repos/{repo}/pulls?state=open&per_page=100&page={page}"),
                &token,
                None,
            )?;
            if status != 200 {
                bail!(explain("listing open pull requests", status));
            }
            let pulls = body.as_array().context("GitHub returned no pull list")?;
            for pull in pulls {
                let branch = pull["head"]["ref"].as_str().unwrap_or_default();
                if branch.starts_with("agent/") {
                    heads.push(crate::records::Open {
                        story: crate::records::story_of_branch(branch)?,
                        head: pull["head"]["sha"]
                            .as_str()
                            .context("GitHub returned a pull request without a head")?
                            .to_string(),
                    });
                }
            }
            if pulls.len() < 100 {
                return Ok(heads);
            }
        }
        bail!("too many open pull requests to read")
    })();
    let _ = api.call(reqwest::Method::DELETE, "/installation/token", &token, None);
    read
}

/// The protection settings drift detection compares (`crate::drift`): the full rules of the
/// guard ruleset and of every ruleset named `kod-gates`, and the repository itself. Read with a
/// short-lived token limited to `repo` and `metadata: read`, revoked at the end. Any failed read
/// is an error, so drift is never reported from a partial read.
pub fn protection(
    base: &str,
    app_id: u64,
    key: &Path,
    repo: &str,
    installation: u64,
    guard: u64,
) -> Result<crate::drift::Observed> {
    let app = kod_tool_gateway::github::AppCredentials {
        app_id,
        private_key: key.to_path_buf(),
    };
    let jwt = app
        .jwt(chrono::Utc::now().timestamp())
        .map_err(|_| anyhow::anyhow!("the App key could not be read"))?;
    let jwt = format!("Bearer {}", jwt.expose());
    let api = Api {
        base: base.trim_end_matches('/').to_string(),
        http: reqwest::blocking::Client::builder()
            .timeout(std::time::Duration::from_secs(20))
            .build()?,
    };
    let name = repo.split_once('/').map(|(_, n)| n).unwrap_or(repo);
    let (status, body) = api.call(
        reqwest::Method::POST,
        &format!("/app/installations/{installation}/access_tokens"),
        &jwt,
        Some(json!({"repositories": [name], "permissions": {"metadata": "read"}})),
    )?;
    if status != 201 {
        bail!(explain("making a read-only token", status));
    }
    let token = format!(
        "token {}",
        body["token"].as_str().context("GitHub returned no token")?
    );
    let read = (|| -> Result<crate::drift::Observed> {
        let (status, repository) = api.call(
            reqwest::Method::GET,
            &format!("/repos/{repo}"),
            &token,
            None,
        )?;
        if status != 200 {
            bail!(explain("reading the repository", status));
        }
        let mut wanted = Vec::new();
        for page in 1..=10 {
            let (status, body) = api.call(
                reqwest::Method::GET,
                &format!("/repos/{repo}/rulesets?per_page=100&page={page}"),
                &token,
                None,
            )?;
            if status != 200 {
                bail!(explain("listing the repository's rulesets", status));
            }
            let listed = body.as_array().context("GitHub returned no ruleset list")?;
            wanted.extend(
                listed
                    .iter()
                    .filter(|r| {
                        r["id"].as_u64() == Some(guard)
                            || r["name"].as_str() == Some(crate::drift::GATES_RULESET)
                    })
                    .filter_map(|r| r["id"].as_u64()),
            );
            if listed.len() < 100 {
                break;
            }
        }
        let mut rulesets = Vec::new();
        for id in wanted {
            let (status, body) = api.call(
                reqwest::Method::GET,
                &format!("/repos/{repo}/rulesets/{id}"),
                &token,
                None,
            )?;
            if status != 200 {
                bail!(explain("reading a ruleset", status));
            }
            rulesets.push(body);
        }
        Ok(crate::drift::Observed {
            rulesets,
            repository,
        })
    })();
    let _ = api.call(reqwest::Method::DELETE, "/installation/token", &token, None);
    read
}
