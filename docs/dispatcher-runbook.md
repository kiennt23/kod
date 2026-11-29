# Dispatcher runbook

`kod-dispatcher` takes tracker events, from webhooks or from polling the tracker, queues them in SQLite, admits or refuses runs, and starts them through the tool gateway. It is a library mounted by the merged [`kod-host`](kod-host-runbook.md) composition binary. The host exposes signed webhook/command ingress separately from sandbox gateway routes. [Connected acceptance](connected-runbook.md) remains separate from component implementation.

## Config

A JSON file with exactly three keys, read with `Config::load`:

    {"repo": "acme/payments", "owner": "<github login>", "backup": "<github login or null>"}

`repo` is lower-case `owner/name`. Logins are lower-cased. The backup must differ from the owner. Owner and backup live here, not only in the policy, so their kill switch works when the policy fails to load. The database path, the policy, the audit log, the tracker adapter and the gateway are passed to `Dispatcher::open`. If the policy failed to load, pass its error: everything that needs it is refused and the owner's or backup's kill switch still works.

## Polling

`Dispatcher::poll` asks the tracker adapter for the events since its stored cursor and queues them exactly as a webhook would be queued. The events and the new cursor are written in one transaction, so a crash or a failed write reads the same events again on the next poll, and each event's tracker ID (`poll:<id>` in the store) makes the second read a duplicate. The very first poll only records where to start: nothing from before it is replayed. Call it on a timer; `kod-host` does when `github.trigger` is `poll`. A polling host has no public address and serves no `/webhook`; use `command_router` instead of `router`.

The GitHub adapter lists the issues updated since the cursor, then reads each one's label events and the new comments on them, with the installation token it already uses for comments. Every update to an issue is also queued as an edit; the dispatcher compares the ticket revision, so an update that changed nothing a run reads does nothing. Events show up within one poll interval plus GitHub's own delay.

## Webhook setup

The router serves `POST /webhook`. Point the tracker's webhook at it. The tracker adapter checks the signature, so give it the tracker's webhook secret (the adapter's own config, not the dispatcher's). The reply tells the tracker what to do:

| Status | Meaning |
| --- | --- |
| 202 | queued |
| 200 | duplicate (same signed body seen before) or an event Kod ignores |
| 401 | not genuine or malformed |
| 500 | the store failed; the tracker should retry |

Events acted on: label added (the delegation label), label removed, ticket edited, and a comment whose first line is `/kod kill`, `/kod cancel` or `/kod resume`. Other comments are ignored.

A failed delivery is retried with backoff (2 s doubling, five attempts). After that it is a dead letter and the ticket gets a comment saying so. Run `work_once` (or `work_at`) on a timer to process the queue.

## Kill and resume

`/kod kill` and `/kod cancel` can come from a signed tracker comment. `/kod resume` in a comment is refused. Resume only comes from the signed CLI request.

| Action | Who |
| --- | --- |
| Cancel one run | owner, backup, or anyone the policy's run-scope `cancel` rule allows (a tech lead) |
| Kill switch | owner or backup, always; anyone else through the policy's all-scope `cancel` rule |
| Resume | owner or backup only, through the policy's `resume` rule; fails while the policy is unavailable |

The kill switch cancels every live run, revokes credentials, stops all sandboxes and refuses new runs until resume. If the audit log is down, the owner's or backup's kill still works. The reply names every part that did not complete.

The signed request is `POST /command` with a JSON body and the header `x-kod-signature`:

    body='{"command":"kill","by":"<login>","at":'$(date +%s)'}'
    sig=$(printf '%s' "$body" | openssl dgst -sha256 -hmac "$KOD_CLI_KEY" -hex | awk '{print $NF}')
    curl -X POST "$DISPATCHER/command" -H "x-kod-signature: $sig" -d "$body"

`command` is `kill` or `resume`. The signature is the hex HMAC-SHA256 of the exact body bytes under that login's key (`with_cli_key`). The request must be within 300 s of the dispatcher's clock and can be used once. Answers: 200 `killed` or `resumed`, 403 with the reason. If a resume says a global stop is in flight, or a kill landed during it, retry with a fresh request.

## Recovery

- On open, queued and running executions are atomically ended as `needs_human`, with revoke/stop follow-ups in the same transaction. Cleanup is attempted before interrupted-publication lookups. Old execution never resumes; failed cleanup remains queued for retry.
- On open, a run left in `publishing` is settled: done if the gateway finds its draft PR, `needs_human` otherwise. No run is left live.
- Follow-ups (revoke, stop, ticket moves, comments) are stored with the state change and retried until they succeed. Stops go first.
- A failed global stop is retried. Check the ticket comments if a kill reported an error.
- If a cancel lands after publish already opened the PR, the ticket says so: close the PR, do not merge it.
- The database is one SQLite file with a single dispatcher process. Do not run two.

## Connected storage foundations

Sub-plan 6b-b Task 1 adds three tables to the existing dispatcher database: immutable `run_bindings`, per-request `model_requests`, and `tracker_write_intents`. It adds no database or second run-state machine. Migration is transactional, preserves existing runs/deliveries/control/cleanup, enables foreign keys, and records SQLite `user_version=1`. Opening an already migrated store does not acquire a migration write lock. Negative or newer unsupported schema versions are refused. A schema fingerprint test freezes version one; later schema changes require a new versioned migration.

The host will validate the complete execution-binding shape before calling `store::bind_once`; the store requires a version-one JSON object and a real canonical positive `run-N`. Only queued/running runs accept a new binding. Identical retries succeed even after retirement, changed bindings fail, and SQL update/delete of a binding is refused. Binding, reservation and settlement writes join an existing caller transaction, so admission can commit or roll them back together; standalone calls acquire an immediate write transaction.

`reserve_model` records an immutable request reservation before forwarding. Tokens and cost use decimal text to preserve the full unsigned range; cost is in picodollars, matching the model gateway ledger. `model_charge` includes the full reservation until `settle_model` durably records confirmed usage. A failed or missing settlement never releases charge, and a repeated registration/reservation cannot reset it. Ended runs cannot reserve new requests, but an identical reservation retry succeeds and an in-flight request may still settle after cancellation. A retry acknowledges storage only; it does not authorize another provider call.

Confirmed usage above its reservation is retained in full, matching the gateway ledger's overrun accounting. Aggregate charge saturates at `u64::MAX`; callers must treat that value as exhausted, while individual usage records remain lossless. Budget enforcement must halt an overrun rather than reject its settlement. Existing unbound runs with no requests report zero charge; unknown runs, malformed IDs and corrupt request records still fail. These APIs are storage foundations; dynamic proxy registration and its reservation sink are Task 2.

One unresolved status-write intent per story is enforced by a partial unique index. A restart does not clear it; the host refresh worker reconciles the bot-owned remote comment before another create. Host composition, provider wiring and approved snapshots merged in #40; real-container acceptance and live cutover are tracked in [6b-c](superpowers/plans/2026-10-23-phase1-connected-acceptance.md).
