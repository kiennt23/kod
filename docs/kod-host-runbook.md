# kod-host runbook

`kod-host` is the connected composition binary (sub-plan 6b-b). It reuses the dispatcher, the tool gateway and the LLM gateway as libraries and adds the concrete adapters: run bindings, sandbox launch, trusted collection, approved-document pins, a renewable tracker credential and the status refresh loop. It is not a new domain service. Live GitHub, model and acceptance steps (6b-c) still need owner credentials; see the end of this page.

## Commands

| Command | What it does |
| --- | --- |
| `kod-host init --config <file>` | Sets up the host: a few questions, working defaults for the rest, then a check. `--advanced` shows every value. See below. |
| `kod-host repo add --config <file>` | Connects the GitHub repository. It can create the GitHub App for you; its ids are looked up with the App key. |
| `kod-host chatgpt login --config <file>` | Signs in with ChatGPT and saves the sign-in to `model.api_key_file`. Run it again if the sign-in ends. On a config that uses another provider it offers to switch the model to your ChatGPT plan first, see below and the [LLM gateway runbook](llm-gateway-runbook.md#chatgpt-plan). |
| `kod-host check --config <file>` | Loads and validates the configuration. Prints `configuration valid` and the limits in effect (trigger, model, per-run requests, tokens and cost, sandbox size), or stops with the reason and the next step. Touches no network. |
| `kod-host serve --config <file>` | Runs the host until SIGINT or SIGTERM. |
| `kod-host drift --config <file> [--fix]` | Compares the repository's protection rulesets and settings with what this version of kod needs, see below. `--fix` applies each fix with your own `gh` login after showing it and asking. Exits 0 when nothing has drifted. |
| `kod-host snapshot stage --config <file> --out <new dir> --doc design=<file> --approval-ref <ref>` | Stages approved documents and writes their manifest, see below. A domain model is staged as `--doc domain/<context>=docs/domain/<context>/model.yaml` with `--doc domain/context-map=docs/domain/context-map.yaml`; stage refuses domain documents that aren't one valid model (`kod-domain validate`). Stage compares a new model with the active one entry by entry: when the change is compatible for a context, open work in that context pinned to the older model stays current; when it breaks a context, only that context's work goes stale. Add `--breaking` to treat the change as breaking for every context. Stage refuses, even with `--breaking`, a model that removes an event another context consumes or drops one of its consumers: add a new event version and mark the old one `replaced_by` it instead. |
| `kod-host snapshot activate --config <file> --manifest <candidate>` | Replaces the approved-document manifest, see below. |
| `kod-host migrate [--config <file>] [--yes]` | Splits a single-file config into the shared host file and a project file, moving no data. See [Migrating a single-file config](#migrating-a-single-file-config). |

## Config

Every command takes `--config <file>`. Without it, kod-host uses the `KOD_CONFIG` environment variable, and without that the current folder's project (see [Host file and project files](#host-file-and-project-files)) or `~/.config/kod/config.json` (`$XDG_CONFIG_HOME/kod/config.json` when that is set). `init` writes the default file when given no path, and prints the `export KOD_CONFIG=...` line to add to your shell profile when you name another one. A command other than `init` stops with the path it tried when the file isn't there.

### Host file and project files

A config can also be split in two, so several repositories share one host setup. The host file (by default `~/.config/kod/host.json`) holds what every project shares: the model and its budgets, the sandbox, the GitHub App, the owner key and the agent's name. Each project file (by default `~/.config/kod/projects/<owner>--<name>/project.json`) holds what belongs to one repository, and names its host file with a top-level `"host"` key, an absolute path:

```json
{
  "host": "/Users/you/.config/kod/host.json",
  "paths": { "...": "as in a single-file config" },
  "dispatcher_config": "/Users/you/.config/kod/projects/acme--app/dispatcher.json",
  "github": { "product": {}, "tracker": {}, "tracker_repository_id": 0, "tracker_installation_id": 0, "mapping": "...", "webhook_secret_file": "..." },
  "networking": { "ingress_listen": "127.0.0.1:3000", "gateway_listen": "127.0.0.1:3001", "sandbox_gateway_url": "http://host.docker.internal:3001" }
}
```

kod-host reads the host file and lays the project file over it: sections merge key by key, and a value in the project file replaces the host's. A project can override a host value, for example `"model": {"run_max_tokens": 500}`, and keep the rest of that section. The host file must not hold per-project settings (`paths`, `dispatcher_config`, the repository, tracker, mapping, webhook secret, trigger, listeners and `acceptance`); kod-host refuses it and names them. Pass a project file anywhere a config file goes, or name the project with `--project owner/name`, which reads its default project file. `--project` can't be combined with `--config` or `KOD_CONFIG`.

Without `--project`, `--config` or `KOD_CONFIG`, kod-host picks the config from the folder you run it in (any folder inside a git checkout works). It reads the checkout's `origin` remote, or its only GitHub remote when `origin` isn't on GitHub, and uses that repository's project file when there is one. Otherwise it uses the only project set up, then the single-file config at the default path. When it picks anything other than the default file it prints one line on stderr saying which project and why, for example `kod-host: project acme/app, from this folder`. `kod-host init` with no `--config`, `KOD_CONFIG` or `--project` looks at the folder too, and proposes before it writes anything:

| Folder | What init does |
| --- | --- |
| A checkout of a GitHub repository that is a project | Updates that project. |
| A checkout of a GitHub repository that isn't | Asks "Set it up as a kod project?" (default yes). The repository is filled in and the listeners are free ones. A first project also writes the host file. |
| The same, while a single-file config exists at the default path and there is no host file yet | Stops and says to run `kod-host migrate` first. |
| A checkout with no GitHub remote | Offers to create a private repository `<you>/<folder>` with your `gh` login and make it `origin`, pushing when there are commits (default no). |
| Not a checkout | Offers `git init` plus that private repository (default no). Nothing is offered in your home directory, at `/`, in a folder of more than 1,000 files, or when `gh` isn't signed in. |

Declining any of these sets up the single-file config at the default path, as init always did. `kod-host init --project owner/name` sets up or updates that project from anywhere.

### Migrating a single-file config

`kod-host migrate --config <file>` splits a single-file config into the host file and a project file for its repository, in `~/.config/kod/` (`$XDG_CONFIG_HOME/kod/` when set). Without `--config` it takes `KOD_CONFIG`, then the default file. It shows what it will write and asks first (`--yes` skips the question). No data moves: the project file keeps every path of the old config, so the databases, the audit chain, the active manifest, the mirror and the secrets stay where they are. The old file is renamed `<name>.migrated`; renaming it back undoes the migration. Afterwards remove `KOD_CONFIG` from your shell profile, so kod-host finds the project from the repository's folder.

Migrating a second config keeps the existing host file and writes into the project file only the host values that differ, such as its own budgets. migrate refuses, and changes nothing, when the config has no repository yet, when its dispatcher config names a different repository, when the project already has a file, or when the existing host file sets something the old config doesn't (the project would silently inherit it). A file without `"host"` loads exactly as before. `init`, `repo add` and `chatgpt login` edit project files too: they read the project over its host file and write back only the project's own settings and the values that differ from the host. Filling in a host placeholder (the App id and key, the agent's name and email when the host file was written before a repository was connected) updates the host file instead, and says so. Each project runs its own `serve`; init gives a new project the first free pair of listener ports (3000/3001, then 3002/3003, ...).

The quickest way to a working file is the wizard. Run it on the machine that will run `serve`, as the user that will run it, because it checks the files there:

```sh
kod-host init --config /srv/kod/connected.json
kod-host repo add --config /srv/kod/connected.json   # now or later
```

`init` asks only what has no safe default:

1. the model: Anthropic API, another endpoint that serves the Messages API, or a ChatGPT plan; then a model from a short list (prices are filled in; zero for a plan);
2. the API key, pasted without echo (or Enter to add it later). For a ChatGPT plan, a browser sign-in instead, and the model is picked from the plan's own list;
3. the sandbox image: found with `docker` if it is already built, otherwise built for you with `docker build` from `images/sandbox/Dockerfile` (with the pinned versions in `evals/VERSIONS.md`) after a yes, and pinned by its local image id. Answer no, or without docker, to add it later;
4. whether to connect a repository now.

Everything else gets a working default: every file under the config file's directory, per-run limits of 200 requests, 2,000,000 tokens and $10, local listeners, sandbox sizes. It shows a short summary, writes the file (mode 0600, an existing file kept as `<file>.bak`), creates the directories (mode 0700) and the files it can make itself (random webhook secret and command keys, `prices.json`, the default policy and tracker mapping), lists what you still have to supply, and runs the same validation as `kod-host check`.

`repo add` asks for the repository, then offers to create kod's GitHub App in your browser through GitHub's manifest flow ([GitHub App setup](github-app-setup.md#quick-path-let-kod-host-repo-add-create-the-app)). It saves the key and the App ID, and waits while you install the App. Answer no to give the App ID and the `.pem` of an App you made by hand instead. It also asks for your GitHub login. With your yes it reads the rest from GitHub with the App key (installation, repository id, base branch, guard ruleset, bot user), through a read-only token for that one repository that it revokes right after. If the repository has no ruleset, it offers to create the guard ruleset with your own `gh` login, or prints the command. Anything it cannot find is asked instead, with where to find it. It copies the key in and writes `dispatcher.json`. Once a repository is connected and no approved documents are active, `init` and `repo add` offer to add the first one: the scope note, which says what the repository is for and what kod may change. It is your own file, or a short starter (`scope.md` next to the config) for you to edit. It is the starting requirements, not a design: requirements, the domain model and the design are approved later, in that order (see "Bootstrap" in the design doc). After you confirm as the policy owner that you approve it, they stage it as the `scope` link, with your confirmation and its time as the approval reference, and activate it. Before publishing, they read the repository's open `agent/*` pull requests with a read-only token, as `snapshot activate` does. The host serves one repository; `repo add` on a connected host asks before replacing it.

Run `init` again at any time: it keeps every value and asks only for what is still missing. `kod-host init --advanced` walks through every value with its current default, including the optional acceptance section. The wizard never writes the acceptance authorization record; that stays the owner's decision.

To fill the file in by hand instead, copy `config/connected.example.json`. The file is strict: unknown fields are refused, images must be pinned: a local image id (`sha256:<id>`) or a pushed `name@sha256:<digest>`, and the placeholder values (`REQUIRED OWNER VALUE`, `0`) are meant to be replaced; `kod-host check` is the authority on what is accepted. Run `kod-host check` after every edit.

| Section | Holds |
| --- | --- |
| `paths` | Dispatcher DB, audit DB, policy dir, run root, mirror, approval manifest, gates config, credential dir. |
| `github` | Product repo (id, installation, base branch, guard ruleset, bot user), App id and private key file, tracker repo and comment author id, tracker repository and installation ids, label mapping, webhook secret file, owner and backup key files, agent name and email. |
| `model` | `provider` (`anthropic`, the default, or `chatgpt`), endpoint name, upstream URL, key file (for `chatgpt`, the sign-in file), allowed models, prices file, allowed paths, per-request and per-run token, body, request, concurrency and cost limits. |
| `networking` | `ingress_listen`, `gateway_listen`, accepted hosts, sandbox network, the gateway URL as the sandbox sees it. |
| `sandbox` | Agent and collector image digests, language, memory, CPUs, disk, turns and wall time. |
| `dispatcher_config` | Path to the existing dispatcher configuration ([dispatcher runbook](dispatcher-runbook.md)). |

Secrets are files, not values in the config. Key files must be owner-only (no group or other access); directories holding credentials must be mode 0700.

The dispatcher DB and the audit DB are SQLite in WAL mode, so each has `-wal` and `-shm` files beside it with the database's own mode. Copy a database together with its `-wal` file while the host is stopped, or use `sqlite3 <db> ".backup <copy>"` while it runs.

## Serve

Startup order is fixed and the first failure stops the host:

1. **Instance lock** on the directory holding the dispatcher DB. A second `serve` on the same directory is refused before it touches any credential.
2. Tracker credential start. Safety cleanup (stop durable runs, revoke leftover publish, refresh and activate leases) runs only when preparation fails: a config that parses but fails validation, or a tracker outage at boot, still stops and removes durable runs before the host exits.
3. Assembly: policy, audit, gateways, runtime.
4. **Recovery**: leftover refresh and activate leases are revoked (an unconfirmed revoke refuses the start), then orphan and publish-lease reconcile, then dispatcher recovery. Queued and running executions become `needs_human`; nothing resumes. Revoke and stop must be confirmed before the next step.
5. **Bind** both listeners.
6. Start the dispatch worker, then flip **ready**.

Admission opens last. While not ready, the dispatcher keeps new labels pending and starts nothing, but cancels and cleanup still run. Ready reopens after a transient error only when nothing forbids it: no cleanup pending and no shutdown begun. A failed credential revocation is retried only by the dispatch worker, on its 250 ms tick, with backoff between attempts (1 s, doubling to at most 30 s); health probes and the admission guard only read whether cleanup is pending.

Two listeners:

| Listener | Serves | Who reaches it |
| --- | --- | --- |
| `ingress_listen` | Webhook (webhook trigger only) and signed CLI command routes | With `trigger: "poll"`: only you, for kill and resume; keep it on `127.0.0.1`. With `trigger: "webhook"`: the public side (reverse proxy or tunnel). The model and tool routes are not mounted here. |
| `gateway_listen` | Per-run tool (`/r/{token}/mcp`) and model routes | The sandbox network only. Do not expose it. |

The status refresh runs on a 30 second loop after start.

### Trigger: poll or webhook

`github.trigger` says how labels and comments reach the host:

| Value | How | Needs |
| --- | --- | --- |
| `poll` (the default) | Every `github.poll_seconds` (default 20, 5 to 300) the host reads the issues updated since its last poll, their label events and new comments, with its own tracker token. The first poll only marks where to start. | Nothing public. The App needs no webhook (leave **Webhook > Active** off). |
| `webhook` | GitHub pushes signed deliveries to `/webhook`. | A public HTTPS URL forwarding to `ingress_listen`, and the App's webhook URL and secret. |

Pick one: a polling host does not serve `/webhook`, so the same event can never arrive twice. A failed poll is logged as `tracker poll failed` and retried at the next tick; it never closes admission. `webhook_secret_file` is still required in both modes for now.

**SIGTERM / SIGINT**: admission closes, listeners and the worker are signalled together, the worker is joined (5 s, then aborted), runs are quiesced, revoked and stopped, listeners are awaited after cleanup, then the tracker credential is revoked. A stuck blocking task cannot hold the revoke. A failed revoke or stop is kept as a follow-up and retried at next start. A SIGTERM during publish leaves the exact-PR recovery to the next start.

## Snapshot stage and activate

`kod-host snapshot stage --out <new dir> --doc LINK=FILE [--doc ...] --approval-ref <ref>` writes a staged snapshot: each named file copied in (mode 0600) under a revision made from its link and content hash, every active document not named carried over unchanged, and `manifest.json` with the hashes filled in. A file whose bytes are already active keeps its revision and its original approval. `--approval-ref` is where the sign-off is recorded (an issue, PR or review link); the tool records it but cannot check it, so a file being staged is still not evidence of approval. `--approved-by` defaults to the policy owner in `people.json` and must be its owner or backup; `--class` defaults to the policy's only data class. The staged manifest is validated before the command returns.

`kod-host snapshot activate --manifest <candidate>` validates the candidate manifest, reads open PR heads from the product repository with a live call, invalidates their checks through the gates report path, then replaces `approval_manifest`. When there is no active manifest yet, the candidate is the host's first snapshot; `check` and `serve` refuse until one is active. The gate App is needed only when there are open run pull requests to invalidate: then it needs `KOD_GITHUB_TOKEN` (a dedicated installation token, as for `kod-gates run`) and the gates config, and refuses without them. With no open run PR (a pilot before its first PR) no check can depend on the old approvals, so neither is read. Any source or invalidation error refuses with "nothing was published"; the old manifest stays. Activation and the refresh share the global gates lock.

## Bootstrap

When `init` or `repo add` activates the first scope note, it asks four intent questions (what the repository is for and who uses it, what kod should achieve first, what is off-limits, what it must respect) and writes the answers into the starter. It then offers to have kod file its two bootstrap tickets and records the request in `<audit_db>.bootstrap.json`. Every two minutes `serve` reads that file and:

- **Files the tickets once.** G1 (`KOD-BOOTSTRAP-G1`: brief and domain model, pins `scope`) and G3 (`KOD-BOOTSTRAP-G3`: design, pins `scope`, `brief` and `domain/context-map`), labelled `kod:bootstrap`, risk class low, no trigger label. Add the trigger label to start each. Admission refuses a ticket that pins a document not approved yet and names it, so G3 is refused until G1's files are active. A filing whose outcome is unknown is never repeated: the log says to check the tracker and remove that entry from the file.
- **Approves merged documents.** For each kod run PR merged since the file was created whose ticket is `kod:bootstrap` or `kod:domain`, it stages the files the PR changed (`docs/brief.md` as `brief`, `docs/design.md` as `design`, the whole `docs/domain/` model when anything outside `storming/` changed; a domain ticket only the model) from the merge commit, approved by the policy owner or backup who approved the PR, at the merge time, with the PR link as the approval reference, then activates them as `snapshot activate` does and comments on the ticket. A PR merged without such a review, or whose model stage refuses, gets a comment saying why and is not retried; approve those files by hand with `snapshot stage` and `snapshot activate`. A read or activation error is retried on the next pass. Activation with open run PRs needs `KOD_GITHUB_TOKEN` in the host's environment, as `snapshot activate` does.

## Drift

A protection setting drifts when kod moves on after it was put in (an upgrade adds a required check, as `domain-contract` did) or when someone changes it by hand. Every 10 minutes `serve` reads, with a read-only (`metadata: read`) token from the App:

- **The guard ruleset** (`github.product.guard_ruleset_id`): active, on every branch except `agent/*`, with one creation, update and deletion rule each and only team bypasses, as the tool gateway checks before every token. A loosened guard already stops every run; drift says why and how to put it back.
- **The gates ruleset**, the one named `kod-gates`, once installed: every check `kod-gates` requires today, each advisory check the gates configuration `enforce`s, no check kod no longer reports, and the pull request, merge queue and other rules `kod-gates ruleset` generates for the App its checks are bound to. Its enforcement is never compared or changed: activating it is your call. Rules kod doesn't generate are kept.
- **Auto-merge**, off, once the gates ruleset is installed (`gates/repository-settings.json`).

kod's App can't change any of these. They need admin rights, and an agent's App that can rewrite its own guard is no guard. Instead `serve` keeps one tracker issue labelled `kod:drift` saying what drifted and the exact `gh api` call that fixes each, edits it when the drift changes, and closes it with a comment once the settings match. If you close it yourself, it stays closed until something new drifts. Each open, edit and close is audited as `config_drift`. Fix everything in one step on the host:

```sh
kod-host drift --config <file> --fix
```

It shows each change, asks before making it, runs it with `gh` signed in as you (a repository admin), then reads the settings again. Without `--fix` it prints the commands instead. A drift kod can't fix with one call (a deleted guard, two `kod-gates` rulesets, checks bound to different Apps) is explained in words.

## Tracker credentials

The host mints its own tracker installation token from the App key: tracker repository only, `issues:write` (plus implicit `metadata:read`), never the publish token. It lives in `credential_dir/tracker` (mode 0700, files 0600), is renewed five minutes before expiry and is revoked on exit. The installation identity is validated before use. Keep the publish credentials in a different directory.

## Status refresh

Every 30 seconds the host recomputes each story's status ([status runbook](status-runbook.md)) and writes one comment through the tracker, with an audit intent before the write. A story is refreshed under its own story lock and the global gates lock. One failing story never stops the others.

Status writes are guarded in the dispatcher DB. A write whose outcome is unknown (timeout, unreadable success) leaves an uncertain intent that survives restart and blocks a second create for that story until it is resolved. A rejected (4xx) write allows retry. The audience is the issue reporter being a team member (`Tracker::is_team_member`).

## Fail-closed limits

These are deliberate. They show up as a missing or stale status comment, not as a wrong one.

- **Stories with rework rows fail the status refresh.** The dispatcher keeps no resolved-rework record, so rework reconciliation is not implemented. The refresh logs the reason (scrubbed) and audits `status_refresh_blocked`, once per state change. Those stories get no status comment updates until a follow-up adds rework reconcile.
- **Stories with any publish attempt fail the status refresh** (a run that is `publishing` or `done`, or a `check_publish` follow-up exists, open or resolved: a published or needs_human run may have left a PR that no source can list once merged or closed) until a merged/closed PR source exists. Published stories get no status comment updates until then.
- **Do not build release binaries with `--all-features`.** That enables the `test-support` seams (loopback API overrides, injected clocks). Build with default features: `cargo build --release -p kod-host`.
- **Revision history is in memory.** Approved-document revisions pinned at admission are readable while the host runs; after a restart an old pinned revision can no longer be read.

## Failure modes

| Symptom | Cause and action |
| --- | --- |
| `serve` exits at once, "lock" error | Another host owns the directory, or the lock path is public or a symlink. Stop the other host. |
| Exits after "safety cleanup incomplete" | A durable run could not be stopped or revoked. Fix Docker or the gateway and start again; it retries from durable identities. |
| Never becomes ready | Cleanup still pending. Check the host log and `docker ps` for run containers. A failed revocation is retried at most every 30 s once the forge or model upstream is back. |
| Labels stay pending | Not ready, or WIP full. See [dispatcher runbook](dispatcher-runbook.md). |
| Kill switch during an outage | Still works: it bypasses policy and audit. |
| Status comment stale | Check for `status_refresh_blocked` in the audit log, then the limits above. |
| Bootstrap tickets not filed, or merged documents not approved | Look for `bootstrap:` lines in the host log. Tickets are filed only after init asked and a scope note is active; documents only from PRs merged after `<audit_db>.bootstrap.json` was created, with an approving review from the owner or backup. |
| A `kod:drift` issue opened | A protection setting no longer matches this version of kod. Run `kod-host drift --config <file> --fix` as a repository admin; kod closes the issue on its next check. `drift:` lines in the host log show read errors. |
| Old run token returns 401 after restart | Expected; tokens do not survive a restart and runs do not resume. |

## Owner steps that remain

Nothing below can be done without the owner's credentials. It is not claimed as verified.

1. Create and install the GitHub App for the product and tracker repositories; fill `github.*` ids and key files.
2. Provide the model key, `prices.json`, endpoint name, model ids and budgets.
3. Provide image digests and the sandbox network.
4. Run `kod-host init` and `kod-host repo add` (or edit the file and run `kod-host check`), then a live `serve` against a real ticket.
5. Sub-plan 6b-c acceptance: a real ticket from webhook to sandboxed kod-loop run to draft PR with the story ID and agent trailers, conformance items 2, 4 and 7 with kod-loop, and the kill switch drill on live runs.
