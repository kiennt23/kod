//! The live driver's own view of GitHub, as the operator: the human identity that creates and
//! labels the disposable story, comments `/kod cancel`, and reads back what the host published.
//! It never uses the App's credentials and never merges.
use anyhow::{Context, Result, ensure};
use reqwest::{Method, StatusCode};
use serde_json::{Value, json};
use std::collections::BTreeMap;

pub struct Forge {
    http: reqwest::Client,
    api: String,
    repo: String,
    token: String,
}

/// A pull request the host opened, as GitHub reports it.
#[derive(Clone, Debug)]
pub struct Pull {
    pub number: u64,
    pub url: String,
    pub draft: bool,
    pub state: String,
    pub head_ref: String,
    pub head_sha: String,
    pub base_ref: String,
    pub author_id: u64,
}

/// One check run on a commit: name, status and conclusion (if completed).
#[derive(Clone, Debug)]
pub struct Check {
    pub id: u64,
    pub name: String,
    pub status: String,
    pub conclusion: Option<String>,
}

impl Forge {
    pub fn new(api: &str, repo: &str, token: &str) -> Result<Self> {
        ensure!(
            repo.split_once('/')
                .is_some_and(|(o, n)| !o.is_empty() && !n.is_empty() && !n.contains('/')),
            "invalid repository"
        );
        Ok(Self {
            http: reqwest::Client::builder()
                .timeout(std::time::Duration::from_secs(30))
                .redirect(reqwest::redirect::Policy::none())
                .build()?,
            api: api.trim_end_matches('/').to_owned(),
            repo: repo.to_owned(),
            token: token.trim().to_owned(),
        })
    }

    async fn call(
        &self,
        method: Method,
        path: &str,
        body: Option<Value>,
    ) -> Result<(StatusCode, Value)> {
        let url = format!("{}/repos/{}{path}", self.api, self.repo);
        let mut request = self
            .http
            .request(method, &url)
            .bearer_auth(&self.token)
            .header("accept", "application/vnd.github+json")
            .header("x-github-api-version", "2022-11-28")
            .header("user-agent", "kod-acceptance");
        if let Some(body) = body {
            request = request.json(&body);
        }
        // The URL and token never reach an error message.
        let reply = request
            .send()
            .await
            .map_err(|e| anyhow::anyhow!("GitHub request failed: {}", e.without_url()))?;
        let status = reply.status();
        let bytes = reply.bytes().await.context("reading GitHub response")?;
        let value = if bytes.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&bytes).unwrap_or(Value::Null)
        };
        Ok((status, value))
    }
    async fn ok(&self, method: Method, path: &str, body: Option<Value>) -> Result<Value> {
        let (status, value) = self.call(method, path, body).await?;
        ensure!(
            status.is_success(),
            "GitHub returned HTTP {}",
            status.as_u16()
        );
        Ok(value)
    }

    pub async fn create_issue(&self, title: &str, body: &str) -> Result<u64> {
        let v = self
            .ok(
                Method::POST,
                "/issues",
                Some(json!({"title": title, "body": body})),
            )
            .await?;
        v["number"].as_u64().context("issue number")
    }
    pub async fn add_label(&self, issue: u64, label: &str) -> Result<()> {
        self.ok(
            Method::POST,
            &format!("/issues/{issue}/labels"),
            Some(json!({"labels": [label]})),
        )
        .await
        .map(drop)
    }
    /// Removing a label that is already gone is not an error.
    pub async fn remove_label(&self, issue: u64, label: &str) -> Result<()> {
        let (status, _) = self
            .call(
                Method::DELETE,
                &format!("/issues/{issue}/labels/{label}"),
                None,
            )
            .await?;
        ensure!(
            status.is_success() || status == StatusCode::NOT_FOUND,
            "GitHub returned HTTP {}",
            status.as_u16()
        );
        Ok(())
    }
    pub async fn comment(&self, issue: u64, body: &str) -> Result<()> {
        self.ok(
            Method::POST,
            &format!("/issues/{issue}/comments"),
            Some(json!({"body": body})),
        )
        .await
        .map(drop)
    }
    pub async fn close_issue(&self, issue: u64) -> Result<()> {
        self.ok(
            Method::PATCH,
            &format!("/issues/{issue}"),
            Some(json!({"state": "closed"})),
        )
        .await
        .map(drop)
    }
    /// Comments on the issue as (author id, body).
    pub async fn issue_comments(&self, issue: u64) -> Result<Vec<(u64, String)>> {
        let v = self
            .ok(
                Method::GET,
                &format!("/issues/{issue}/comments?per_page=100"),
                None,
            )
            .await?;
        Ok(v.as_array()
            .context("comments")?
            .iter()
            .filter_map(|c| Some((c["user"]["id"].as_u64()?, c["body"].as_str()?.to_owned())))
            .collect())
    }
    /// Every pull request (open or closed) whose head branch belongs to `run`.
    pub async fn pulls_of(&self, run: &str) -> Result<Vec<Pull>> {
        let tail = format!("-{run}");
        let mut out = vec![];
        for page in 1..=10 {
            let v = self
                .ok(
                    Method::GET,
                    &format!("/pulls?state=all&per_page=100&page={page}"),
                    None,
                )
                .await?;
            let list = v.as_array().context("pulls")?;
            for p in list {
                let head_ref = p["head"]["ref"].as_str().unwrap_or_default();
                if head_ref.ends_with(&tail) {
                    out.push(Pull {
                        number: p["number"].as_u64().context("number")?,
                        url: p["html_url"].as_str().unwrap_or_default().to_owned(),
                        draft: p["draft"] == true,
                        state: p["state"].as_str().unwrap_or_default().to_owned(),
                        head_ref: head_ref.to_owned(),
                        head_sha: p["head"]["sha"].as_str().unwrap_or_default().to_owned(),
                        base_ref: p["base"]["ref"].as_str().unwrap_or_default().to_owned(),
                        author_id: p["user"]["id"].as_u64().unwrap_or_default(),
                    });
                }
            }
            if list.len() < 100 {
                return Ok(out);
            }
        }
        anyhow::bail!("too many pull requests to list")
    }
    /// Closes a pull request; acceptance never merges.
    pub async fn close_pull(&self, number: u64) -> Result<()> {
        self.ok(
            Method::PATCH,
            &format!("/pulls/{number}"),
            Some(json!({"state": "closed"})),
        )
        .await
        .map(drop)
    }
    /// A commit's message and tree.
    pub async fn commit(&self, sha: &str) -> Result<(String, String)> {
        let v = self
            .ok(Method::GET, &format!("/git/commits/{sha}"), None)
            .await?;
        Ok((
            v["message"].as_str().context("message")?.to_owned(),
            v["tree"]["sha"].as_str().context("tree")?.to_owned(),
        ))
    }
    /// Every blob of a tree as path -> (mode, blob sha).
    pub async fn tree(&self, sha: &str) -> Result<BTreeMap<String, (String, String)>> {
        let v = self
            .ok(Method::GET, &format!("/git/trees/{sha}?recursive=1"), None)
            .await?;
        ensure!(v["truncated"] != true, "tree too large to compare");
        Ok(v["tree"]
            .as_array()
            .context("tree")?
            .iter()
            .filter(|e| e["type"] == "blob")
            .filter_map(|e| {
                Some((
                    e["path"].as_str()?.to_owned(),
                    (
                        e["mode"].as_str()?.to_owned(),
                        e["sha"].as_str()?.to_owned(),
                    ),
                ))
            })
            .collect())
    }
    pub async fn checks(&self, sha: &str) -> Result<Vec<Check>> {
        let v = self
            .ok(
                Method::GET,
                &format!("/commits/{sha}/check-runs?per_page=100"),
                None,
            )
            .await?;
        Ok(v["check_runs"]
            .as_array()
            .context("check runs")?
            .iter()
            .filter_map(|c| {
                Some(Check {
                    id: c["id"].as_u64()?,
                    name: c["name"].as_str()?.to_owned(),
                    status: c["status"].as_str()?.to_owned(),
                    conclusion: c["conclusion"].as_str().map(str::to_owned),
                })
            })
            .collect())
    }
}
