# GitHub App setup

`kod-host` reaches GitHub only through a GitHub App: there is no personal
access token fallback. This page creates the App, installs it, and collects
the ids that `kod-host init` asks for. The why behind each setting is in the
[tool gateway](tool-gateway-runbook.md), [tracker](github-tracker-runbook.md)
and [gates](gates-runbook.md) runbooks.

Use a **disposable repository** (for example `kiennt23/kod-sandbox`), never
`kiennt23/kod` itself. Kod opens issues, branches and draft PRs there, and
acceptance creates and closes them. Create the repository first, with at
least one commit on `main`.

## 1. Create the App

GitHub: your avatar > **Settings** > **Developer settings** > **GitHub Apps** >
**New GitHub App** (for an organization: the org's Settings > Developer
settings).

| Field | Value |
| --- | --- |
| GitHub App name | Anything unique, e.g. `kod-steven`. Its URL name (the "slug") is used below. |
| Homepage URL | Any URL, e.g. the repository's. |
| Callback URL, Setup URL, device flow | Leave empty and off. |
| Webhook > Active | On. |
| Webhook URL | `https://<public host>/webhook`, the public address of the host's `networking.ingress_listen` (through a reverse proxy or tunnel that terminates HTTPS). |
| Webhook secret | The contents of the host's `github.webhook_secret_file`. `kod-host init` can generate that file; paste its contents here. |
| Where can this App be installed? | **Only on this account.** |

**Repository permissions** (leave everything else at *No access*):

| Permission | Access | Used for |
| --- | --- | --- |
| Contents | Read and write | Pushing the agent's `agent/*` branch |
| Pull requests | Read and write | Opening and updating the draft PR |
| Issues | Read and write | Reading stories, the status comment, labels |
| Metadata | Read-only | Required by GitHub; collaborator permissions |

No organization or account permissions.

**Subscribe to events:** **Issues** and **Issue comment** only.

Click **Create GitHub App**.

## 2. Private key

On the App's settings page, under **Private keys**, click **Generate a private
key**. A `.pem` file downloads. Move it to the path the config names in
`github.app.private_key` and lock it down:

```sh
install -m 600 ~/Downloads/kod-steven.*.private-key.pem /srv/kod/secrets/app.pem
rm ~/Downloads/kod-steven.*.private-key.pem
```

The directory holding it must be mode 0700. Never commit it, copy it into a
sandbox, or paste it anywhere.

## 3. Install it on the disposable repository

On the App's page: **Install App** > your account > **Only select
repositories** > the disposable repository > **Install**.

## 4. Protect the repository

The host refuses to mint tokens unless the repository has a guard ruleset:
everything except the agent's branches is protected.

Repository **Settings** > **Rules** > **Rulesets** > **New branch ruleset**:

- Enforcement status: **Active**
- Target branches: **Include all branches**, then exclude by pattern
  `agent/*` and `agent/**/*`
- Rules: **Restrict creations**, **Restrict updates**, **Restrict deletions**
- Bypass list: empty, or only an organization team. App, role and other bypass
  actors are refused. On a personal repository that means no bypass at all:
  you then edit `main` only by changing the ruleset.

## 5. Collect the ids

`kod-host init` asks for these. With the [GitHub CLI](https://cli.github.com)
(`gh auth login` first), replacing `OWNER/REPO` and `APP-SLUG`:

| Config field | Where it is |
| --- | --- |
| `github.app.app_id` | The App's settings page, top: **App ID** |
| `github.product.installation_id` | Settings > **Applications** > **Configure** next to the App: the number at the end of the URL |
| `github.product.repository_id` | `gh api repos/OWNER/REPO --jq .id` |
| `github.product.guard_ruleset_id` | `gh api repos/OWNER/REPO/rulesets --jq '.[] \| "\(.id) \(.name)"'` |
| `github.product.bot_user_id` | `gh api 'users/APP-SLUG[bot]' --jq .id` |
| `github.tracker.comment_author_id` | Same as the bot user id |
| `github.agent_email` | `<bot user id>+APP-SLUG[bot]@users.noreply.github.com`, so GitHub shows the App as the commit author |

When stories live in the same repository, the tracker ids equal the product
ones and `init` fills them in.

## 6. The gate App (for head-bound checks)

The seven PR checks are reported by a **second, separate App** so that the
agent's App can never mark its own work as passing. It needs **Checks: Read
and write**, plus **Contents**, **Pull requests** and **Metadata: Read-only**.
Install it on the same repository, then follow
[GitHub activation](gates-runbook.md#github-activation) with its App ID. Live
acceptance's head-bound gates scenario fails without it.

## Check

```sh
./target/release/kod-host check --config /srv/kod/connected.json
```

`check` validates the files only. The first `serve` makes the real calls: a
wrong id, missing permission or ruleset stops it with the reason.
