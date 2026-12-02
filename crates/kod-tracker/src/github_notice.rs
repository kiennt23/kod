//! Standing notices: an issue the host keeps up to date about something only a person can fix
//! (the repository's protection settings drifting, say). One notice per label at a time; the
//! host finds it again by its label and its marker, so it keeps no state of its own and an
//! uncertain create is found on the next pass instead of filed twice.
use super::*;

/// What `notice` did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Noticed {
    /// Nothing to change: the open notice already says this, a person closed one that said
    /// exactly this, or there is nothing to report and no notice is open.
    Unchanged,
    Opened(String),
    Updated(String),
    Closed(String),
}

#[derive(Deserialize)]
struct Listed {
    number: u64,
    body: Option<String>,
    state: String,
    labels: Vec<Label>,
    pull_request: Option<Value>,
}

const RESOLVED: &str = "<!-- kod:notice-resolved -->";

fn marker(label: &str) -> String {
    format!("<!-- kod:notice {label} -->")
}

impl GitHub {
    /// Keeps the host's notice under `label` in step with `body`.
    ///
    /// `Some(body)`: the open notice is edited to say `body`, or one is opened when none is. A
    /// notice a person closed while it said exactly `body` stays closed: they have seen it, and
    /// a new one is opened only once there is something new to say. `None`: an open notice is
    /// closed with the comment `resolved`.
    pub fn notice(
        &self,
        label: &str,
        title: &str,
        body: Option<&str>,
        resolved: &str,
    ) -> Result<Noticed> {
        ensure!(
            label.starts_with("kod:")
                && label[4..]
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c == '-')
                && label.len() > 4,
            "invalid notice label"
        );
        let marker = marker(label);
        let _guard = self
            .writes
            .lock()
            .map_err(|_| anyhow::anyhow!("GitHub write lock poisoned"))?;
        let latest = self.latest_notice(label, &marker)?;
        let Some(body) = body else {
            return match latest {
                Some(n) if n.state == "open" => {
                    self.call(
                        Method::POST,
                        &format!("issues/{}/comments", n.number),
                        Some(&json!({"body": resolved})),
                    )?;
                    // The resolved mark tells this close from a person's: if the same problem
                    // comes back, a new notice is opened instead of staying quiet.
                    let body = format!("{}\n{RESOLVED}", n.body.unwrap_or_default());
                    self.call(
                        Method::PATCH,
                        &format!("issues/{}", n.number),
                        Some(
                            &json!({"state": "closed", "state_reason": "completed", "body": body}),
                        ),
                    )?;
                    Ok(Noticed::Closed(self.key(n.number)))
                }
                _ => Ok(Noticed::Unchanged),
            };
        };
        ensure!(
            !body.contains("<!-- kod:"),
            "kod markers are reserved for the host"
        );
        let text = format!("{body}\n\n{marker}");
        match latest {
            Some(n) if same(n.body.as_deref(), &text) => Ok(Noticed::Unchanged),
            Some(n) if n.state == "open" => {
                self.call(
                    Method::PATCH,
                    &format!("issues/{}", n.number),
                    Some(&json!({"body": text})),
                )?;
                Ok(Noticed::Updated(self.key(n.number)))
            }
            _ => {
                let value = self.call(
                    Method::POST,
                    "issues",
                    Some(&json!({"title": title, "body": text, "labels": [label]})),
                )?;
                let raw: RawIssue =
                    serde_json::from_value(value).context(WriteOutcome::Uncertain)?;
                self.bind(&raw, raw.number)
                    .context(WriteOutcome::Uncertain)?;
                Ok(Noticed::Opened(self.key(raw.number)))
            }
        }
    }

    /// The newest issue carrying both `label` and the host's marker for it.
    fn latest_notice(&self, label: &str, marker: &str) -> Result<Option<Listed>> {
        let listed: Vec<Listed> = serde_json::from_value(self.call(
            Method::GET,
            &format!("issues?labels={label}&state=all&sort=created&direction=desc&per_page=30"),
            None,
        )?)
        .context("invalid GitHub issue list")?;
        Ok(listed.into_iter().find(|n| {
            n.number > 0
                && n.pull_request.is_none()
                && n.labels.iter().any(|l| l.name == label)
                && n.body.as_deref().is_some_and(|b| b.contains(marker))
        }))
    }
}

fn same(current: Option<&str>, text: &str) -> bool {
    current.is_some_and(|c| c.replace("\r\n", "\n").trim_end() == text.trim_end())
}
