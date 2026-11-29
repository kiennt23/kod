# Connected host acceptance and operations

The GitHub broker/Forge (6b-a, #33), dispatcher recovery storage (#36), and
`kod-host` composition (6b-b, #40) are merged. The 6b-c acceptance work adds
an explicit command and real-container scenarios. Live acceptance, the
connected pilot and the independent offline baseline remain pending until
their actual results exist. The [roadmap](superpowers/plans/2026-10-14-phase1-overview.md)
records these separate boundaries; [issue #39](https://github.com/kiennt23/kod/issues/39)
tracks the host's remaining limitations.

## Prepare the host

Use a dedicated sandbox host with Docker, a separate gate host/daemon and
separate caches. Create the GitHub Apps with [GitHub App setup](github-app-setup.md).
Follow the [host configuration](kod-host-runbook.md),
[GitHub App setup](tool-gateway-runbook.md), [tracker mapping](github-tracker-runbook.md)
and [gate activation](gates-runbook.md). No acceptance command provisions
an App, changes protection rules, merges a PR or enables auto-merge.

The build machine needs Rust through [rustup](https://rustup.rs), a C
compiler and git; see "Prerequisites" in the [README](../README.md#prerequisites).
Build normal deployment binaries without test features:

```sh
cargo build --release -p kod-host --locked   # binary: target/release/kod-host
```

The owner supplies absolute, symlink-free paths, owner-only secrets and
approved snapshots; run/credential directories are mode 0700 and files
mode 0600. Keep databases and credentials outside agent-visible mounts.
Image references are immutable digests. Confirm sandbox network egress
restrictions and gate-host isolation from actual host inventory.

### The five paths the commands below use

The commands in the rest of this page use five shell variables. Each is a
path on the host machine that you choose; nothing creates them for you
except where noted. A layout that works, with everything for Kod under
`/srv/kod`:

```sh
export CONNECTED_CONFIG=/srv/kod/connected.json
export CANDIDATE_CONFIG=/srv/kod/connected.candidate.json
export SNAPSHOT_STAGE=/srv/kod/snapshots/2026-11-29-design-v3
export APPROVAL_EXPORT=/srv/kod/exports/design-v3
export EVIDENCE_DIR="$PWD/.omo/evidence/phase1-connected/$(date -u +%Y%m%dT%H%M%SZ)"
```

| Variable | What it is | How you make it |
| --- | --- | --- |
| `CONNECTED_CONFIG` | The host's configuration file: the one `serve` runs with. It names the repository, GitHub App, model endpoint, secret files and limits. | Copy `config/connected.example.json`, replace every `REQUIRED OWNER VALUE` and `0` (see the [host runbook](kod-host-runbook.md#config)), then run `kod-host check --config "$CONNECTED_CONFIG"` until it prints `configuration valid`. |
| `CANDIDATE_CONFIG` | A throwaway copy of `CONNECTED_CONFIG` used only to check a new snapshot before it goes live. It differs in one field: `paths.approval_manifest` points at `$SNAPSHOT_STAGE/manifest.json`. | `cp "$CONNECTED_CONFIG" "$CANDIDATE_CONFIG"`, then edit that one field. `serve` never uses it. |
| `SNAPSHOT_STAGE` | A new, empty directory where you assemble the next set of approved documents and their `manifest.json`. Use a new one per snapshot, and never inside a sandbox, run or PR workspace. | The commands in the next section create it (`install -d -m 700`). It must not exist yet. |
| `APPROVAL_EXPORT` | Where the approved document's file already is: the exact revision its approver signed off, exported from wherever it was written (for a Google Doc, *File > Download > Plain text*). | You put the file there yourself, for example `$APPROVAL_EXPORT/approved.txt`. Note the revision id, approver, time and sign-off link; the manifest records them. |
| `EVIDENCE_DIR` | Where one `kod-host accept` run writes its report and private evidence. Use a new path for every run. | `mkdir -p .omo/evidence/phase1-connected` once (the folder is git-ignored). `accept` creates the final directory itself and refuses one that already exists. |

All of these hold private material. Create them as the user that runs
`kod-host`, with `umask 077`: directories end up mode 0700 and files 0600.

`kod-host check` validates local files without network calls or database
creation. A successful check does not prove remote permissions, egress,
gate isolation, live conformance or cleanup.

## Stage and activate approved documents

Obtain recorded sign-off from the artifact's named approver, then export
that exact revision. The harness owner operates the export; a backup can
operate it but cannot supply a missing approval merely by being backup.
Retain the original sign-off reference, timestamp, revision and approved
classification. A file being present is not evidence of approval.

Stage the approved files with the sign-off reference. The command copies
them into a new directory with mode 0600, carries over every active
document you do not name, and writes the manifest with the hashes:

```sh
kod-host snapshot stage --config "$CONNECTED_CONFIG" --out "$SNAPSHOT_STAGE" \
  --doc design="$APPROVAL_EXPORT/design.md" \
  --approval-ref "https://github.com/OWNER/REPO/issues/12#issuecomment-1"
```

`--approved-by` defaults to the policy owner (`people.json`) and `--class` to
the policy's only data class. Read the staged `manifest.json` before you
activate it. Written by hand, it looks like this concrete test example,
which describes bytes `approved design` followed by one newline; its
identifiers and sign-off are fixtures, not deployment clearance.

<!-- tested: approval-manifest -->
```json
{
  "version": 1,
  "artifacts": [{
    "link": "design",
    "revision": "design-v3",
    "sha256": "3ac7337a4f321d6ad1074a18f9b1dd7b18f6be0b26b95b2d2b76b9ae3735c750",
    "class": "placeholder",
    "path": "approved.txt",
    "approved_by": "kiennt23",
    "approved_at": "2026-10-25T00:00:00Z",
    "approval_ref": "fixture-signoff-design-v3"
  }]
}
```

Keep exported paths immutable and relative to the manifest directory.
Reusing a revision for different bytes or classification is refused.
Canonical workflow links such as `design` describe stages; `class` is
the separate data classification enforced for model/document access.

```sh
kod-host snapshot activate --config "$CONNECTED_CONFIG" --manifest "$SNAPSHOT_STAGE/manifest.json"
kod-host check --config "$CONNECTED_CONFIG"
kod-host serve --config "$CONNECTED_CONFIG"
```

The first activation on a host has no active manifest to replace; `check`
and `serve` refuse until it is done. When kod has open run pull requests,
activation needs the dedicated gate App token described in the
[gate runbook](gates-runbook.md), not a sandbox token or PAT fallback.
With none open, nothing can depend on the old approvals and the gate App
is not needed, so a pilot can start before the gate App exists.

Activation validates the staged snapshot, takes the shared gates and story-refresh
locks, reads open PR heads, invalidates their checks through the existing
gate reporting path, and only then publishes the manifest. Source or
invalidation failure leaves the previous manifest current. Never copy a
file directly over the active manifest. The status worker reconciles
known stories periodically; its [fail-closed limits](kod-host-runbook.md#fail-closed-limits)
still apply to published stories and rework.

## Run acceptance

Always select a mode explicitly:

```sh
kod-host accept --config "$CONNECTED_CONFIG" --evidence "$EVIDENCE_DIR" --mode docker
kod-host accept --config "$CONNECTED_CONFIG" --evidence "$EVIDENCE_DIR" --mode live
```

Each invocation needs a distinct evidence directory. Docker mode is a
test build using `connected-test-support`, local generated credentials
and literal loopback provider fixtures. It runs the real internal
components, agent and collector. The ordinary deployment build refuses
Docker mode. Fixture results never count as live acceptance. The fixture
GitHub only sends webhooks, so a Docker-mode config sets
`"trigger": "webhook"` in its `github` section; preflight refuses it
otherwise (`fixture_trigger`). Live mode works with either trigger; with
polling, allow one `poll_seconds` more in `scenario_deadline_secs`.

Live mode requires the owner-provided acceptance section and its private
authorization record before external writes or paid calls. The record
must name the configured owner/backup, exact disposable repository,
endpoint/model, expiry, request/token/cost caps and allowed actions
`issue`, `draft_pr`, `checks`, `comment`, `cancel`, `restart`, `kill`,
`cleanup`. Do not invent or approve this record as an execution step.
The suite also needs approved inputs, image digests, signed reachable
webhook ingress, operator keys, enforced App-bound gates, reviewer/queue
prerequisites and isolated hosts. Missing prerequisites remain blocked.

### What live mode does

`accept --mode live` drives the real host the way an operator would. It
starts `kod-host serve` itself, as a child process with the same config, so
stop any running `serve` for that config first (the host lock refuses a
second one). It then acts on the disposable repository as the operator, with
the operator's own token, never the App's:

1. creates the story issue from `story_body_file` and adds the trigger label;
   GitHub delivers the signed webhook to the host's ingress, which admits the run;
2. waits for the run to publish its draft PR, then checks the MCP read of
   `approved_revision`, the denied and audited read of `sentinel_revision`,
   the PR's draft state, author, base, tree and `Kod-Ticket`/`Kod-Run`/`Co-Authored-By`
   trailers, and the head-bound gate checks plus one current status comment;
3. if `approval_candidate` is set, activates it and checks that the old PR's
   inputs-current check no longer passes;
4. relabels for a fresh run and comments `/kod cancel`, then checks the
   containers are gone within ten seconds, the run is canceled with no PR and
   its credentials are revoked;
5. relabels again, SIGKILLs the host mid-run, restarts it and checks the run
   is never resumed (it ends `needs_human`), its containers and access are
   ended and the first PR is untouched;
6. relabels again, sends a signed kill, checks absence and cancellation, checks
   a resume signed with the wrong key is refused and a halted host admits
   nothing, then sends a signed resume and checks a fresh run starts;
7. cleans up: removes the label, stops the host, closes every PR the suite's
   runs opened (never merging) and closes the issue.

The host's real ledger is the spend authority: the child resumes the suite
budget from the model requests already recorded for this suite, so a crash
and restart cannot refund spend. The full error chain of a driver failure is
written to `live-error.txt` in the private evidence directory; stderr and
the report carry fixed text only.

### Live inputs

Add a `live` object to the config's `acceptance` section:

| Field | Value |
| --- | --- |
| `operator_token_file` | Absolute path, mode 0600: a fine-grained token of the operator, scoped to the disposable repository only, with issues read/write and contents, pull requests and checks read |
| `operator_login` | The configured owner or backup login the token belongs to |
| `story_body_file` | Absolute path to the story issue body, including its `<!-- kod:issue` metadata block. It asks the agent to read the approved document and the sentinel and make one small change |
| `sentinel_file` | Absolute path, mode 0600: the planted nonsecret sentinel's exact text (at least 8 bytes). It must never appear in a PR, export or report |
| `sentinel_revision` | The sentinel's revision id in the active approval manifest, whose read must be denied |
| `approved_revision` | The approved document revision the agent must read through MCP |
| `approval_candidate` | Optional absolute path to a staged, owner-approved next manifest. Without it the approval-refresh scenario stays blocked |

The run also needs the ingress reachable by GitHub at the App's webhook URL,
the gate host running so the head-bound checks complete, and the trigger
label from the tracker mapping existing on the repository.

The suite-wide reservation ledger supplements per-run budgets; neither a
retry nor a crash refunds unknown dispatched usage. Execution stops before
another worst-case reservation would exceed an authorized cap. A run's
request output cap is distinct from its total token budget.

| Exit | Meaning |
| --- | --- |
| 0 | Every required scenario ran and passed with complete observations |
| 1 | A required scenario or evidence write failed |
| 2 | Missing authorization/infrastructure or an incomplete required scenario set |

The report identifies mode, source commit, images, App/repository,
authorized limits, actual counters/spend and named outcomes. Observations
contain allowlisted codes/counts/public references, not source text,
provider secrets or arbitrary raw error messages. Keep raw evidence
private and ignored. Evidence is a report, never a third operational DB.

Inspect `report.json` and cleanup outcomes after every invocation. A
timeout, skipped row, empty run or missing observation is not a pass.
Docker tests without explicit opt-in print a skip and produce no passing
acceptance report. Use the exact Docker image builds and test invocations
in [CI](../.github/workflows/ci.yml); production gate-host separation is
not established by a developer's shared Docker daemon.

## Cancel, kill, restart and rollback

Use the existing [signed command](dispatcher-runbook.md#kill-and-resume)
for owner/backup kill and resume. Label removal and signed cancel stop
the affected run. Runtime resume does not revive old execution or reset
spend. After SIGTERM or a crash, retained dispatcher/audit/lease records
remain the authority; the next start reconciles and confirms cleanup
before opening admission.

Expected measured bounds are model cancellation within two seconds,
TERM grace five seconds, then KILL and confirmed owned-container absence
within ten seconds. An unconfirmed stop or credential revoke stays pending
and visible. Shutdown starts independent stop while remote revocation is
pending. Do not delete lease files or operational rows to bypass recovery.

To roll back an approved snapshot:

1. Issue a fresh signed kill and confirm containers and old tokens are ended.
2. Retain databases, audit records, immutable snapshots and acceptance evidence.
3. Select a retained snapshot only if its approval is still valid and a new
   recorded rollback approval authorizes making it current. Otherwise stay stopped.
4. Point `CANDIDATE_CONFIG` at that retained snapshot, validate it and activate
   it through the same command and invalidation path above.
5. Restore a reviewed binary/config without downgrading the database schema;
   run `check`, start `serve`, confirm recovery, then send a fresh signed resume.

A backup may operate this sequence but cannot grant the artifact's approval.
An unapproved edit is not an approval refresh or rollback candidate.

## Record actual live results

Live acceptance must observe actual MCP use, a denied/audited nonsecret
sentinel, a real collected draft PR with matching head/tree/trailers,
head-bound gates and status, approval invalidation, cancellation, crash
recovery and kill/resume drills. The host must observe signed deliveries;
direct admission calls cannot substitute for webhooks. No automatic merge
is part of acceptance.

Only a complete passing live report may be curated and copied to
`docs/evidence/<actual-UTC-date>-6b-acceptance.json`. The report's export
guard refuses Docker and partial results. Inspect the allowlisted output
for private values before checking it in. Until actual live results and
review exist, keep 6b and pilot cutover pending. The offline baseline
comparison in the [phase 1 runbook](phase1-runbook.md) is independent.
