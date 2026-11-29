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

## Quick path: let `kod-host repo add` create the App

```sh
kod-host repo add --config /srv/kod/connected.json
```

Give the repository, then answer **yes** to "Create kod's GitHub App now?".
The wizard opens a page on `127.0.0.1` that sends GitHub an App manifest
(GitHub's [manifest flow](https://docs.github.com/en/apps/sharing-github-apps/registering-a-github-app-from-a-manifest)):
the permissions below, no events and no webhook. On GitHub, check the name and
click **Create GitHub App**. GitHub sends you back to the local page, and the
wizard saves the App's private key (mode 0600) and its App ID. Then it shows the
install link: choose **Only select repositories**, pick the repository, and
click **Install**. The wizard then looks up the installation, repository and
bot ids itself. If the repository has no ruleset yet, it offers to create the
guard ruleset of step 4 with the [GitHub CLI](https://cli.github.com) signed in
as you (`gh auth login` first): the App never gets the admin permission that
takes. Answer no, or without `gh`, and it prints the command to run yourself.

On a remote host the page is on the host's `127.0.0.1`. Forward the port it
prints (`ssh -L PORT:127.0.0.1:PORT host`) and open it on your own machine. If
the page GitHub sends you back to does not load, paste the address your browser
ended on into the wizard.

The steps below do the same by hand.

## 0. Only for `trigger: "webhook"`: a public webhook URL with ngrok

Skip this step with the default `github.trigger: "poll"`. The host then reads
events itself and needs no public address
([kod-host runbook](kod-host-runbook.md#trigger-poll-or-webhook)).

GitHub must reach one route on the host, `/webhook` on `networking.ingress_listen`
(`127.0.0.1:3000` in the example config). Nothing else needs to be public: the
model and tool gateways, sandbox and databases stay private. ngrok forwards a
public HTTPS address to that one local port, so the host can sit behind NAT.

1. Sign up at [ngrok.com](https://ngrok.com), install the agent
   (`brew install ngrok` or the Linux package from the
   [download page](https://ngrok.com/download)), and add your token:
   `ngrok config add-authtoken <token from the dashboard>`.
2. In the dashboard, claim your free **static domain** (Domains page), for
   example `kod-steven.ngrok-free.app`. Use it: a random URL changes on every
   restart, and the webhook URL is saved in the App.
3. Start the tunnel to the ingress port:

   ```sh
   ngrok http --url=kod-steven.ngrok-free.app 3000
   ```

4. The App's webhook URL is then `https://kod-steven.ngrok-free.app/webhook`.

ngrok must run whenever the host runs, or GitHub's deliveries fail (GitHub
shows them under the App's **Advanced** > **Recent Deliveries**, and you can
redeliver from there). To keep it up, run `ngrok service install --config
~/.config/ngrok/ngrok.yml` with the tunnel defined in that file, or a systemd
unit running the command above.

The webhook secret still authenticates every delivery: the host rejects any
request without a valid signature, so the public URL alone grants nothing. The
ingress also serves `/command` (kill and resume), which needs the owner's or
backup's signature, so it is equally safe to expose.
Keep `ingress_listen` on `127.0.0.1` so only ngrok reaches it.

## 1. Create the App

GitHub: your avatar > **Settings** > **Developer settings** > **GitHub Apps** >
**New GitHub App** (for an organization: the org's Settings > Developer
settings).

| Field | Value |
| --- | --- |
| GitHub App name | Anything unique, e.g. `kod-steven`. Its URL name (the "slug") is used below. |
| Homepage URL | Any URL, e.g. the repository's. |
| Callback URL, Setup URL, device flow | Leave empty and off. |
| Webhook > Active | Off with polling (the default). On only with `trigger: "webhook"`. |
| Webhook URL | Webhook trigger only: `https://<public host>/webhook`, a public HTTPS address that forwards to the host's `networking.ingress_listen`. [Step 0](#0-only-for-trigger-webhook-a-public-webhook-url-with-ngrok) sets this up with ngrok. |
| Webhook secret | Webhook trigger only: the contents of the host's `github.webhook_secret_file`, which `kod-host init` generates. |
| Where can this App be installed? | **Only on this account.** |

**Repository permissions** (leave everything else at *No access*):

| Permission | Access | Used for |
| --- | --- | --- |
| Contents | Read and write | Pushing the agent's `agent/*` branch |
| Pull requests | Read and write | Opening and updating the draft PR |
| Issues | Read and write | Reading stories, the status comment, labels |
| Metadata | Read-only | Required by GitHub; collaborator permissions |

No organization or account permissions.

**Subscribe to events:** none with polling. With `trigger: "webhook"`: **Issues** and **Issue comment** only.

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
everything except the agent's branches is protected. `kod-host repo add` offers
to create it when the repository has none. By hand with `gh`, as a repository
admin:

```sh
gh api -X POST repos/OWNER/REPO/rulesets --input - --jq .id <<'EOF'
{"name": "kod guard", "target": "branch", "enforcement": "active",
 "bypass_actors": [],
 "conditions": {"ref_name": {"include": ["~ALL"],
   "exclude": ["refs/heads/agent/*", "refs/heads/agent/**/*"]}},
 "rules": [{"type": "creation"}, {"type": "update"}, {"type": "deletion"}]}
EOF
```

Or in the browser:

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

## 6. The gate App (for head-bound checks, can wait)

A pilot can start without it: snapshot activation needs it only once kod has
open pull requests, and nothing else on the host does.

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
