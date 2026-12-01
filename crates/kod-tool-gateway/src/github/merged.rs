//! Reads for adopting merged documents: kod's merged run pull requests with their approving
//! reviewers, and files at a commit. Each call mints a short-lived token and revokes it.
use super::*;
use base64::Engine;
use reqwest::Method;

/// A merged pull request kod opened from an `agent/` branch of this repository.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MergedPull {
    pub number: u64,
    pub url: String,
    pub branch: String,
    /// The commit the merge produced on the base branch.
    pub merge_sha: String,
    /// RFC 3339, UTC.
    pub merged_at: String,
    /// Human reviewers whose latest review approves.
    pub approvers: Vec<String>,
    /// The files the pull request changed (first 300), by their path after the change.
    pub paths: Vec<String>,
}

#[derive(Deserialize)]
struct Repo {
    id: u64,
}
#[derive(Deserialize)]
struct Head {
    repo: Repo,
    #[serde(rename = "ref")]
    branch: String,
}
#[derive(Deserialize)]
struct Base {
    #[serde(rename = "ref")]
    branch: String,
}
#[derive(Deserialize)]
struct Author {
    id: u64,
}
#[derive(Deserialize)]
struct Closed {
    number: u64,
    html_url: String,
    user: Author,
    head: Head,
    base: Base,
    merged_at: Option<String>,
    merge_commit_sha: Option<String>,
}
#[derive(Deserialize)]
struct Reviewer {
    login: String,
    #[serde(rename = "type")]
    kind: String,
}
#[derive(Deserialize)]
struct Review {
    user: Option<Reviewer>,
    state: String,
}
#[derive(Deserialize)]
struct Changed {
    filename: String,
}
#[derive(Deserialize)]
struct Content {
    #[serde(rename = "type")]
    kind: String,
    encoding: Option<String>,
    content: Option<String>,
}

const PROBE: &str = "adoption-probe";

impl GitHub {
    fn probe<T>(&self, f: impl FnOnce(&Secret) -> Result<T>) -> Result<T> {
        use crate::broker::Broker;
        self.register_run(RunPermit {
            run: PROBE.into(),
            ticket: "adoption".into(),
            repo: self.config.repo.clone(),
            base: "0".repeat(40),
        })?;
        let token = self.mint(PROBE, &self.config.repo)?;
        let out = f(&token);
        let revoked = self.revoke(PROBE);
        let out = out?;
        revoked?;
        Ok(out)
    }

    /// kod's run pull requests merged into the base branch, most recently updated first (one
    /// page of 50), each with its approving human reviewers.
    pub fn merged_pulls(&self) -> Result<Vec<MergedPull>> {
        self.probe(|t| {
            let reply = self.http.request(
                Method::GET,
                t.expose(),
                &self.repo_path(&["pulls"]),
                &[
                    ("state", "closed".into()),
                    ("base", self.config.base_branch.clone()),
                    ("sort", "updated".into()),
                    ("direction", "desc".into()),
                    ("per_page", "50".into()),
                ],
                None,
            )?;
            let mut out = vec![];
            for p in reply.json::<Vec<Closed>>()? {
                let (Some(merged_at), Some(merge_sha)) = (p.merged_at, p.merge_commit_sha) else {
                    continue;
                };
                if !p.head.branch.starts_with("agent/")
                    || p.user.id != self.config.bot_user_id
                    || p.head.repo.id != self.config.repository_id
                    || p.base.branch != self.config.base_branch
                {
                    continue;
                }
                ensure!(
                    p.number > 0
                        && sha(&merge_sha)
                        && p.html_url
                            == format!("https://github.com/{}/pull/{}", self.config.repo, p.number),
                    "GitHub merged PR identity mismatch"
                );
                let number = p.number.to_string();
                let reviews = self
                    .http
                    .request(
                        Method::GET,
                        t.expose(),
                        &self.repo_path(&["pulls", &number, "reviews"]),
                        &[("per_page", "100".into())],
                        None,
                    )?
                    .json::<Vec<Review>>()?;
                let mut paths = vec![];
                for page in 1..=3 {
                    let files = self
                        .http
                        .request(
                            Method::GET,
                            t.expose(),
                            &self.repo_path(&["pulls", &number, "files"]),
                            &[("per_page", "100".into()), ("page", page.to_string())],
                            None,
                        )?
                        .json::<Vec<Changed>>()?;
                    let full = files.len() == 100;
                    paths.extend(files.into_iter().map(|f| f.filename));
                    if !full {
                        break;
                    }
                }
                let mut latest = BTreeMap::new();
                for r in reviews {
                    if let Some(u) = r.user.filter(|u| u.kind == "User")
                        && matches!(
                            r.state.as_str(),
                            "APPROVED" | "CHANGES_REQUESTED" | "DISMISSED"
                        )
                    {
                        latest.insert(u.login.to_ascii_lowercase(), (u.login, r.state));
                    }
                }
                out.push(MergedPull {
                    number: p.number,
                    url: p.html_url,
                    branch: p.head.branch,
                    merge_sha,
                    merged_at,
                    approvers: latest
                        .into_values()
                        .filter(|(_, s)| s == "APPROVED")
                        .map(|(l, _)| l)
                        .collect(),
                    paths,
                });
            }
            Ok(out)
        })
    }

    /// A file's bytes at exactly `sha`, or `None` when the commit has no file there.
    pub fn read_file(&self, sha_: &str, path: &str) -> Result<Option<Vec<u8>>> {
        ensure!(sha(sha_), "invalid commit");
        ensure!(
            !path.is_empty()
                && path
                    .split('/')
                    .all(|s| !s.is_empty() && s != "." && s != ".."),
            "invalid repository path"
        );
        self.probe(|t| {
            let mut tail = vec!["contents"];
            tail.extend(path.split('/'));
            let reply = self.http.request(
                Method::GET,
                t.expose(),
                &self.repo_path(&tail),
                &[("ref", sha_.to_string())],
                None,
            )?;
            if reply.status == reqwest::StatusCode::NOT_FOUND {
                return Ok(None);
            }
            let c: Content = reply.json()?;
            ensure!(
                c.kind == "file" && c.encoding.as_deref() == Some("base64"),
                "{path} is not a file"
            );
            let text: String = c
                .content
                .unwrap_or_default()
                .chars()
                .filter(|c| !c.is_whitespace())
                .collect();
            Ok(Some(
                base64::engine::general_purpose::STANDARD
                    .decode(text)
                    .context("invalid GitHub file content")?,
            ))
        })
    }
}
