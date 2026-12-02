# Phase 1.10 Domain Model (DDD) Implementation Plan

> **For agentic workers:** six mergeable slices, 10a to 10f, in the order of **Execution**. Each slice is its own PR with its own tests; later slices build on earlier ones but never change their file formats without a version bump. Spec: "Domain-driven design" and "Rework and staleness" in `docs/kod-harness-design.md`.

**Goal:** give the harness a domain model it can read, pin, compare and check: strict `docs/domain/` files, a validator, an entry-by-entry compatibility diff, the *bounded context* tracker field feeding the required set, compatibility-aware staleness and `inputs-current`, `docs/domain/**` protection with domain and bootstrap ticket kinds, the advisory `context-scope`, `context-boundaries` and `domain-terms` checks, and the bootstrap flow from `kod-host init`.

**Architecture:** one new pure library crate, `kod-domain`, owns the file formats, validation and the diff, plus a small `kod-domain` binary (`validate`, `diff`) for owners and CI. Every other slice consumes it from the crate that already owns the concern: `kod-tracker` (field), `kod-dispatcher` and `kod-host` (required set, admission, snapshot, refresh), `kod-gates` (`inputs-current`, protected paths, advisory checks). No new service, database or network dependency.

## Scope

| Row | Statement | Reason |
|---|---|---|
| IS-1 | A domain model is a small strict file a program can compare. | Entry-by-entry staleness needs a deterministic diff, not a judgement. |
| GAP-1 | No crate reads `docs/domain/`; the workspace has no YAML dependency. | 10a. |
| IS-2 | A ticket naming contexts pins each context's approved model and the context map; an unknown context is refused with the reason. | Spec "Pinned inputs". |
| GAP-2 | `Mapping` has only `requirement_id` and `risk_class` fields (`kod-tracker/src/mapping.rs`); `snapshot stage` links refuse `/` (`kod-host/src/snapshot.rs`). | 10b. |
| IS-3 | A compatible model version stales nothing; a breaking one stales work pinned to the affected contexts only. `inputs-current` accepts a pin whose every newer approved revision is compatible. | Spec "Staleness, entry by entry". |
| GAP-3 | `check_pins` requires the exact current revision (`kod-gates/src/lib.rs`); the manifest has no compatibility record. | 10c. |
| IS-4 | Only a domain ticket's PR may change `docs/domain/**`, and a domain or bootstrap ticket's PR may change nothing else. | Spec "protected path", bootstrap step 4. |
| GAP-4 | Protected paths are one list for every ticket. | 10d. |
| IS-5 | Advisory checks report scope, boundary and term problems on seeded bad PRs. | Spec "Deterministic checks". |
| GAP-5 | None exist. | 10e. |
| IS-6 | A new repo gets its requirements and domain model (G1), then its design (G3), from two bootstrap tickets in that order, not from a person writing specs. | Spec "Bootstrap". |
| GAP-6 | `init` approves a starter scope note (the `scope` link) but asks no intent questions and files no ticket (`kod-host/src/init.rs`). | 10f. |

### Must NOT have
- No model call outside the sandbox: init and the host never draft anything; drafting is a run.
- No agent or approver can mark a breaking diff compatible. The approver may only escalate.
- No change to the meaning of existing manifest fields; additions are optional fields with a safe default.

## File formats (10a)

`docs/domain/context-map.yaml`:

```yaml
version: 1
contexts:
  - id: billing
    subdomain: core          # core | supporting | generic
    owner: alice             # login of the product owner for this context
  - id: notifications
    subdomain: generic
    owner: bob
relationships:
  - upstream: billing        # the supplier, publisher or kernel side
    downstream: notifications
    kind: customer-supplier  # customer-supplier | conformist | anti-corruption-layer | shared-kernel | published-language
shared_paths: [Cargo.toml, Cargo.lock, docs/**]
```

`docs/domain/<context>/model.yaml` is the spec's example plus `version: 1`, including the tactical blocks: per aggregate an optional `repository`, `entities` and `value_objects`, and per context `services` (`id`, `name`, `does`, `uses`). Both are parsed with unknown fields refused, duplicate keys refused, and IDs checked:

- every term, aggregate, invariant and event ID starts with `<context>.`; IDs are unique within their kind;
- the model's `context` equals its directory name and is listed in the map; its `subdomain` equals the map's;
- every map context has a model directory and every model directory is in the map;
- relationship ends are known contexts, not the same context, and a pair appears at most once;
- an `events` entry is `<context>.<Name>` where `Name` is in some aggregate's `events`; each context it `crosses` is known and joined to this one by a relationship;
- `paths` and `shared_paths` are relative globs with no `..`, no leading `/`, and no empty segment; two contexts never list the same path;
- an `avoid` word is not another term's `term` in the same context;
- type names (roots, entities, value objects, repositories, services, commands, events) start with a capital letter, and no two roots, entities, value objects, repositories or services in a context share one;
- a service `uses` only aggregates of its own context.

**Compatibility rules** (the diff reports each change with its entry ID, its kind and the contexts it affects):

| Change | Kind | Affects |
|---|---|---|
| New term, aggregate, event or service; new command, event, entity, value object or repository on an existing aggregate; new context with no relationships | compatible | none |
| Term `term` or `means` changed, or a new `avoid` word | breaking | its context |
| Term `example`, `requirements` changed, or an `avoid` word removed | compatible | none |
| Aggregate `root` or `repository` changed, or a command, event, entity, value object or repository removed from it | breaking | its context |
| Service `name`, `does` or `uses` changed | breaking | its context |
| New invariant on an existing aggregate, or an invariant's `rule` changed or removed | breaking | its context |
| Event gains a context in `crosses`, or gains or loses `replaced_by` | compatible | none |
| A published event (non-empty `crosses`) removed or losing a context in `crosses` | **refused**, unless the old event has `replaced_by` and the same version changes each dropped consumer's model or the map; then breaking | its context and the dropped consumers |
| Any entry removed | breaking | its context |
| Context `paths` or `subdomain` changed, or a context removed | breaking | that context |
| Context `owner` changed | compatible | none |
| Relationship added, removed or its `kind` changed | breaking | the two contexts it joins |
| `shared_paths` changed | breaking | every context |

A diff is compatible when it has no breaking change, and approvable when it has no refused change. The `kod-domain` binary prints the report as JSON; `diff` exits 2 on a breaking diff and 3 on a refused one, so CI can label or fail it.

## Decisions

| | Decision | Why |
|---|---|---|
| D1 | YAML through `serde-saphyr` (pure Rust, panic-free, duplicate keys refused) with `default-features = false, features = ["deserialize"]`. | The spec chose YAML for people; `serde_yaml` is unmaintained, and we only read. |
| D2 | Snapshot links for domain files are `domain/<context>` and `domain/context-map`; the link grammar gains exactly one `domain/` prefix. | Matches the spec's `--doc domain/billing=...` and keeps other links unchanged. |
| D3 | The manifest records, per domain artifact, `compatible_with: [<older revisions>]`, computed by `kod-domain` at `snapshot stage` and cleared by `--breaking`. `check_pins` asks the registry for a link's *acceptable* revisions instead of one current revision. | The decision is made once, by a program, at approval; gates only read it. |
| D4 | Staleness refresh reads the diff's affected contexts and stales only tickets and PRs whose `bounded_context` intersects them; a model diff with no context (map-wide) stales every context-pinned ticket. | Spec: "Only work pinned to those contexts goes stale." |
| D5 | Ticket kind comes from labels: `kod:domain` and `kod:bootstrap`, next to the trigger label. Kind sets the allowed paths (`docs/domain/**`, `docs/**`) enforced in `protected-paths`, and selects the skills. | Labels are already how the dispatcher is triggered; no new tracker field. |
| D6 | Advisory checks are status checks posted as `neutral` on failure, not in the required set, with a config switch to make them required later. | Spec: advisory until the false-positive rate is known. |
| D7 | `context-boundaries` starts with Rust `use`/path parsing by text (crate and module names mapped to context `paths`), TypeScript import paths next. | No compiler dependency on trusted hosts. |
| D9 | (10c) `compatible_with` maps each older revision to the contexts it is *not* acceptable for, the union of the breaking contexts of every diff since it. A model whose own context broke keeps no older revision. Work that names no context accepts none. Refresh needs nothing new: activation invalidates every open head, gates re-run `inputs-current` with the acceptable set, and the status snapshot carries it per link. | One record serves every ticket; per-ticket staleness falls out of the ticket's contexts. A consumer's work pins only its own model and the map, so a change in A's model must never break B on its own; D10 makes that true. |
| D11 | (10d) The domain practices ship as kind briefs appended to the run prompt by the host (`kod-host/briefs/*.md`), not as skills in the product repo: the harness owns them, every product repo gets the same, and a code ticket naming contexts gets the glossary and rework rule. A missing term is a rework request posted as a comment on the ticket, then `finish` as blocked, as for any blocked run. `domain-contract` reads files through the gate App's contents API (`Forge::read`), one file per context. | No new tool or MCP surface; the existing blocked flow carries rework. |
| D12 | (10e) Advisory checks run in `kod-gates` after the required ones, reading the model and changed files at the head through `Forge::read`. A finding is `neutral`; `enforce` in the gates config turns it into `failure` (the ruleset must also list it to block). `context-boundaries` maps crates to contexts by each context's `<dir>/**` paths and the package name in `<dir>/Cargo.toml`, then flags any `crate::` path root in a changed file of another context with no relationship. Anti-corruption layers and TypeScript imports are not checked yet. `domain-terms` compares only names new against the base file. | Text-only parsing keeps the trusted host free of a compiler; false positives stay non-blocking until measured. |
| D10 | Published events are versioned, never broken in place (Steven, 2026-12-01). `diff::compare` reports `refused` changes: removing or dropping a consumer from a published event, unless it is deprecated (`replaced_by`) and the version also changes the dropped consumer's model or the map. Adding a consumer is compatible. Enforced by `snapshot stage` (no approval or `--breaking` overrides it); the domain-ticket gate in 10d and product CI (`kod-domain diff`, exit 3) give the same answer earlier. | Closes the cross-context staleness gap of D9 and keeps published language stable for consumers; internal events can still break their own context. |
| D13 | (10f) The host, not init, files the bootstrap tickets and approves merged documents, so the person runs no command between steps (Steven, 2026-12-01: "I need to run different commands for different steps"). Init asks four intent questions (purpose and users, first goal, off-limits, constraints) into the starter scope note and records the request in `<audit_db>.bootstrap.json`; the host then files G1 and G3 at once. G3 pins `brief` and `domain/context-map`, and admission refuses any ticket whose pinned link isn't active yet, naming it, so G3 can't start before the G1 files are approved. When a bootstrap or domain ticket's PR merges with an approving review from the policy owner or backup, the host stages the brief, design and domain files it changed (from the merge commit, with the PR as the approval reference) and activates them; otherwise it comments on the ticket and approves nothing. Merges before the state file existed are never adopted. | Filing both tickets up front keeps one place (admission) deciding order, and the person's two acts that matter stay theirs: starting a run (the label) and approving (the review and merge). The state file and its "since" time keep an upgrade from re-approving old merges. Leaves for later: the host detecting drift (a stale ruleset, say) and opening PRs or tickets for approval steps. |
| D14 | (follow-up to 10f) The host detects protection drift instead of the owner remembering to regenerate rulesets after an upgrade (10d added `domain-contract`). Every 10 minutes `serve` reads the guard ruleset, the `kod-gates` ruleset and auto-merge with a `metadata: read` token and compares them with `guard_ruleset()`, `kod-gates ruleset` for the App the installed checks are bound to (plus enforced advisory checks), and `gates/repository-settings.json`. It keeps one `kod:drift` tracker issue with each `gh api` fix, closes it when the settings match, and audits each change; `kod-host drift --fix` applies the fixes with the owner's `gh` login after a yes. Enforcement is never compared or changed. | Rulesets are repository settings, not files, so there is nothing for a PR to change, and the App must not hold administration rights over its own guard. One standing issue plus one command keeps the owner's act (an admin applying a protection change) while removing the remembering. |
| D8 | `init` stages its first document as `scope`, not `design` (done in this PR). The design is the G3 bootstrap's output. A host that already activated a `design` starter keeps working (links are names); that starter stays active until the G3 bootstrap's design is staged under the same link. | Requirements and domain come before design in the SDLC (G1 before G3). |

## Execution

| Slice | Scope | Depends on | Exit |
|---|---|---|---|
| **10a** | `kod-domain` crate: formats, validator, diff, `kod-domain validate` and `diff` for owners and product-repo CI. | none | Unit tests for each validation rule and each row of the compatibility table; ordering-insensitive diff; a fixture repo validates. |
| **10b** | Tracker `fields.bounded_context` (optional) and `Issue.contexts`; registry `domain: required|optional`; dispatcher adds `domain/<ctx>` + `domain/context-map` to the required set; unknown context refused with a comment; `snapshot stage` accepts `domain/` links and validates domain files with `kod-domain` before staging. | 10a | A ticket naming an unknown context is refused with the reason; a ticket naming `billing` pins both domain links; `domain: optional` repos without a model still admit. |
| **10c** | `compatible_with` in the manifest, `--breaking` on stage, acceptable-revision lookup in `check_pins` and `kod-status`, context-scoped refresh. | 10b | A compatible model version stales nothing and `inputs-current` still passes; a breaking one stales PRs pinned to that context only. |
| **10d** | `docs/domain/**` protected for code tickets; domain and bootstrap kinds with their allowed paths; domain skills (event storming, glossary, context mapping, aggregate design) in the runner prompt set; rework request on a missing term; a required `domain-contract` gate check that runs `kod_domain::diff::compare` on the PR's base and head `docs/domain/` (D10), so the agent sees a refused change before review. | 10b, 10c | A domain ticket's PR touching code fails `protected-paths`; a code ticket's PR touching `docs/domain/` fails it. |
| **10e** | `context-scope`, `context-boundaries` (Rust), `domain-terms` as advisory checks in `kod-gates`. | 10a, 10b | Each check reports on a seeded bad PR and passes a clean one. |
| **10f** | Init intent questions written into the scope note; the G1 bootstrap ticket (brief, subdomains, glossaries, storming) filed through the tracker; the G3 bootstrap ticket (design, relationships, aggregates) refused at admission until the G1 files are active (D13); host stages `docs/brief.md`, `docs/design.md` and `docs/domain/**` itself after an approved merge. | 10b, 10d | On a fixture repo, init's answers lead to a G1 bootstrap ticket whose admitted run is limited to `docs/` and holds no design; the G3 ticket is refused until the G1 files are active. |

## Phase exit for sub-plan 10

The overview's exit criteria: a domain ticket's draft PR changes only `docs/domain/`; a ticket naming an unknown context is refused; a compatible model version stales nothing and a breaking one stales PRs pinned to that context only; each advisory check reports on a seeded bad PR; on a fixture repo, init's answers lead to a bootstrap draft PR that changes only `docs/` and lists hot spots.
