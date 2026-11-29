//! Polling: the task events a webhook would carry, read instead over the
//! installation's own authenticated API calls, so the host needs no public
//! address. A poll lists the issues updated since the cursor, then reads the
//! events and comments on them. Every event created at or after the cursor
//! is returned with GitHub's own ID, so an event read twice (at the window's
//! edge, or after a crash before the cursor was stored) is the same delivery
//! and the dispatcher's dedup drops it.
use super::*;

/// The oldest timestamp GitHub can return, for a repository with no issues.
const EPOCH: &str = "1970-01-01T00:00:00Z";

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Cursor {
    /// The newest `updated_at` seen; the next poll lists from here, inclusive.
    since: String,
    /// Set by the first poll: events at exactly `since` happened before Kod
    /// started and are not replayed. Cleared once `since` moves on.
    strict: bool,
}

#[derive(Deserialize)]
struct Updated {
    number: u64,
    repository_url: String,
    updated_at: String,
    pull_request: Option<Value>,
}

#[derive(Deserialize)]
struct IssueEvent {
    id: u64,
    event: String,
    actor: Option<User>,
    label: Option<Label>,
    created_at: String,
}

#[derive(Deserialize)]
struct PolledComment {
    id: u64,
    issue_url: String,
    body: Option<String>,
    user: Option<User>,
    created_at: String,
}

/// GitHub's `YYYY-MM-DDTHH:MM:SSZ`: one fixed width, so text order is time order.
fn timestamp(s: &str) -> Result<&str> {
    let b = s.as_bytes();
    let digits = |r: std::ops::Range<usize>| r.into_iter().all(|i| b[i].is_ascii_digit());
    ensure!(
        b.len() == 20
            && digits(0..4)
            && b[4] == b'-'
            && digits(5..7)
            && b[7] == b'-'
            && digits(8..10)
            && b[10] == b'T'
            && digits(11..13)
            && b[13] == b':'
            && digits(14..16)
            && b[16] == b':'
            && digits(17..19)
            && b[19] == b'Z',
        "GitHub returned a timestamp in an unexpected format"
    );
    Ok(s)
}

impl GitHub {
    pub(super) fn poll_since(&self, cursor: Option<&str>) -> Result<Polled> {
        let Some(cursor) = cursor else {
            return self.poll_start();
        };
        let cursor: Cursor = serde_json::from_str(cursor).context("invalid GitHub poll cursor")?;
        timestamp(&cursor.since)?;
        let new = |at: &str| -> Result<bool> {
            let at = timestamp(at)?;
            Ok(if cursor.strict {
                at > cursor.since.as_str()
            } else {
                at >= cursor.since.as_str()
            })
        };
        let since = format!("since={}&", cursor.since);
        // Issues first: an event or comment made after this list moves its
        // issue's `updated_at` past the next cursor, so the next poll sees it.
        let updated: Vec<Updated> = self.list_query(
            "issues",
            &format!("state=all&sort=updated&direction=asc&{since}"),
        )?;
        let mut next = cursor.since.clone();
        let mut issues = BTreeSet::new();
        let mut found: Vec<(String, u8, Delivery)> = Vec::new();
        for issue in &updated {
            let at = timestamp(&issue.updated_at)?;
            if at > next.as_str() {
                next = at.to_owned();
            }
            ensure!(
                issue.number > 0 && issue.repository_url.eq_ignore_ascii_case(&self.repo_url()),
                "GitHub returned another issue or repository"
            );
            // An issue last updated before the window has nothing new on it.
            if issue.pull_request.is_some() || !new(at)? {
                continue;
            }
            issues.insert(issue.number);
            for event in self.list::<IssueEvent>(&format!("issues/{}/events", issue.number))? {
                if !new(&event.created_at)? {
                    continue;
                }
                if let Some(task) = self.label_event(issue.number, &event)? {
                    found.push((
                        event.created_at.clone(),
                        0,
                        Delivery {
                            id: format!("event:{}", event.id),
                            event: task,
                        },
                    ));
                }
            }
            // Any change to the issue may be an edit; the dispatcher compares
            // revisions, so an update that changed nothing a run reads is a no-op.
            found.push((
                issue.updated_at.clone(),
                2,
                Delivery {
                    id: format!("updated:{}:{}", issue.number, issue.updated_at),
                    event: TaskEvent::Edited {
                        issue: self.key(issue.number),
                    },
                },
            ));
        }
        let comments: Vec<PolledComment> = self.list_query(
            "issues/comments",
            &format!("sort=updated&direction=asc&{since}"),
        )?;
        for comment in comments {
            if !new(&comment.created_at)? {
                continue;
            }
            let number = comment
                .issue_url
                .rsplit_once("/issues/")
                .filter(|(repo, _)| repo.eq_ignore_ascii_case(&self.repo_url()))
                .map(|(_, n)| n)
                .filter(|n| n.bytes().all(|b| b.is_ascii_digit()) && !n.starts_with('0'))
                .and_then(|n| n.parse::<u64>().ok())
                .context("GitHub returned a comment on another repository")?;
            // Pull request comments, and comments on issues this poll did not
            // list (they arrive with the next poll), are not read here.
            if !issues.contains(&number) {
                continue;
            }
            let Some(user) = comment.user.filter(|u| u.kind == "User") else {
                continue;
            };
            ensure!(
                comment.id > 0 && user.id > 0 && name(&user.login),
                "invalid comment identity"
            );
            found.push((
                comment.created_at.clone(),
                1,
                Delivery {
                    id: format!("comment:{}", comment.id),
                    event: TaskEvent::Commented {
                        issue: self.key(number),
                        author: user.login,
                        body: comment.body.unwrap_or_default(),
                    },
                },
            ));
        }
        found.sort_by(|a, b| (&a.0, a.1).cmp(&(&b.0, b.1)));
        let strict = cursor.strict && next == cursor.since;
        Ok(Polled {
            deliveries: found.into_iter().map(|(_, _, d)| d).collect(),
            cursor: serde_json::to_string(&Cursor {
                since: next,
                strict,
            })?,
        })
    }

    /// The first poll: the newest update so far becomes the cursor.
    fn poll_start(&self) -> Result<Polled> {
        let newest: Vec<Updated> = serde_json::from_value(self.call(
            Method::GET,
            "issues?state=all&sort=updated&direction=desc&per_page=1&page=1",
            None,
        )?)
        .context("invalid GitHub list response")?;
        let since = match newest.first() {
            Some(issue) => timestamp(&issue.updated_at)?.to_owned(),
            None => EPOCH.to_owned(),
        };
        Ok(Polled {
            deliveries: Vec::new(),
            cursor: serde_json::to_string(&Cursor {
                since,
                strict: true,
            })?,
        })
    }

    /// The trigger label or a `kod:` workflow label, added or removed by a
    /// person: the same rules as a label webhook. Anything else is `None`.
    fn label_event(&self, number: u64, event: &IssueEvent) -> Result<Option<TaskEvent>> {
        if !matches!(event.event.as_str(), "labeled" | "unlabeled") {
            return Ok(None);
        }
        let label = &event.label.as_ref().context("missing event label")?.name;
        if *label != self.mapping.trigger_label && !label.starts_with("kod:") {
            return Ok(None);
        }
        let Some(actor) = event.actor.as_ref().filter(|a| a.kind == "User") else {
            return Ok(None);
        };
        ensure!(
            event.id > 0 && actor.id > 0 && name(&actor.login),
            "invalid event actor"
        );
        let issue = self.key(number);
        Ok(Some(if label.starts_with("kod:") {
            TaskEvent::Edited { issue }
        } else if event.event == "labeled" {
            TaskEvent::Labeled {
                issue,
                by: actor.login.clone(),
            }
        } else {
            TaskEvent::Unlabeled {
                issue,
                by: actor.login.clone(),
            }
        }))
    }
}
