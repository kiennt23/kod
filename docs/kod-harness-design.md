# Kod: an agent harness for our SDLC

Oct 12, 2026 · @Nguyen Trung Kien · Companion to [*DevSecOps SDLC with AI Agents*](devsecops-sdlc.md)

## Purpose and scope

This doc designs a harness that lets an AI agent take a ticket and hand back a pull request ready for human review. It is built first for one team of 6 engineers working in a regulated environment, and applies the lifecycle and controls from [*DevSecOps SDLC with AI Agents*](devsecops-sdlc.md) to a concrete first build.

**In scope (v1, phases 0 and 1):** asynchronous PR delegation. An engineer labels a ticket, an agent works in an isolated sandbox, and a draft PR comes back for human review. Phase 1 also drafts requirements, plan and design docs for human approval, including a domain model built with domain-driven design (see Upstream phases and Domain-driven design).

**Designed for, built later:** IDE pairing, more teams, specialist agents beyond the coder and the reviewer.

**Non-goals:** training or hosting our own model, agents deploying anything, agents approving their own work or each other's.

## Context and constraints

| Constraint | What it means for the design |
|----|----|
| Regulated industry | Every control must leave audit evidence. Code may only go to a model endpoint in an approved region with zero data retention. Separation of duties is enforced by tooling, not by trust. |
| Team of 6 | Everything is built and run in-house except models and other agent loops, so each in-house component must stay small and boring. Review capacity is the real bottleneck, so agent work in progress is capped to match it. |
| PR delegation first | The pull request is the unit of work, handoff and evidence. |
| IDE pairing later | AGENTS.md, skills and the gateway are shared by the PR runner and the IDE. No second copy. |
| Low resource consumption | Every harness component we build is Rust. See *Language choice*. |
| Scale out later | Keep the seams (gateway, policy, audit) as separate components now. Don't build multi-team features yet. |

## Design principles

1.  **Everything in-house, except what plugs in.** We build and run every harness component ourselves, in Rust, including our own agent loop. Only two things come from outside, and both plug in behind stable interfaces: models, through our LLM gateway, and other agent loops such as Claude Code or Codex, through the runner contract.

2.  **Controls live outside the model.** Anything that must hold is enforced by the gateway, hooks, branch protection or CI, never by a prompt.

3.  **Evidence by default.** Every run produces an audit record linked to its ticket, without anyone doing extra work.

4.  **Humans own every merge.** An agent never approves, and nothing auto-merges. Whether the requester may approve their own ticket's PR is a per-team setting (see Delegation policy).

5.  **One config, two surfaces.** The PR runner and, later, the IDE load the same skills, hooks and tool rules.

6.  **Smallest thing that works for 6 people.** Build seams for scale, not features for scale.

## Architecture overview

The architecture is drawn as C4 context, container and component diagrams in [architecture.md](architecture.md#level-2-containers).

The sandbox holds no long-lived credentials, and the agent never calls an external system directly. The one named exception is a vendor runner in subscription mode (see Subscription auth for vendor runners). Every external operation (tracker, docs, model, git publish) passes through a gateway, which asks the policy engine, injects a short-lived credential and records the decision. Local work inside the sandbox (shell, builds, tests, file edits) isn't a gateway call; the sandbox contains it (see Trust boundaries). The only write the agent can make to the repo is the gateway's publish operation: a push to its own agent/\<ticket\> branch plus a draft PR, so everything it produces still goes through CI and human review.

This implements the control architecture in [*DevSecOps SDLC with AI Agents*](devsecops-sdlc.md): the sandbox → gateway → policy → audit spine is the same. This diagram adds what Kod is concrete about: the tracker and dispatcher on the way in, the pluggable model, and the draft-PR path on the way out.

- **Issue tracker:** the ticket is the task spec. Only team members can add the agent label.

- **Dispatcher:** a small service that polls the tracker for events (or takes its webhooks). It rejects tickets that are missing acceptance criteria, touch a restricted area, or would push agent work past the team's WIP limit.

- **Sandbox run:** one throwaway container per ticket, running our agent loop (or another conforming runner) with our skills and hooks loaded.

- **Tool gateway:** the main seam for scaling out later. It holds tool allowlists, swaps in short-lived tokens and writes the audit trail.

- **Model endpoint:** reached only from the sandbox, through the LLM gateway. The *model routing policy* picks which endpoint each run may use.

## PR delegation flow

1.  **Delegate.** An engineer writes a ticket with acceptance criteria and adds the agent label.

2.  **Admit.** The dispatcher checks that the labeller is on the team, that the required fields are present, that the ticket's risk class is eligible, that its linked requirements and design are approved and current, and that the WIP limit isn't reached. If any check fails, it comments the reason on the ticket.

3.  **Start.** A fresh sandbox clones the repo at the main branch. The ticket text goes into the prompt marked as data, not instructions. The run records the approved version of each requirement and design doc it reads (its pinned inputs).

4.  **Work.** The agent plans, edits, and runs the build, tests and linters in a loop. Hooks block writes to protected paths.

5.  **Finish** in one of four states:

    - Done: pushes agent/\<ticket-id\> and opens a draft PR.

    - Blocked: the requirement or design can't be followed as written. The agent files a rework request (see *Rework and staleness*), moves the ticket to blocked and stops. It never guesses, and never redesigns in code.

    - Needs a human: asks its question on the ticket and stops.

    - Over budget: stops and posts what it tried.

6.  **Package.** The PR carries a summary, the ticket link, the pinned inputs, test evidence, the run ID, the agent's own committer identity and a Co-Authored-By trailer.

7.  **Gate.** CI runs tests, SAST, dependency and secret scans, and the inputs-current check. In phase 2, a reviewer agent adds comments.

8.  **Review.** A human other than the requester reviews the PR. Team members can ask for changes with a PR comment such as @agent address review. Comments from anyone else are treated as data.

9.  **Merge.** A human merges. The audit record links ticket → pinned inputs → run → PR → approval → merge commit.

**Run identity and lifecycle:**

- A run is keyed by ticket ID and ticket revision. Webhook deliveries are deduplicated by the hash of the signed body, and polled events by the tracker's own event ID, so a retried or duplicate event can't start a second run.

- Admission is atomic: the dispatcher checks the WIP limit and records the run in one transaction.

- States only move forward: queued → running → publishing → ended (done, blocked, needs a human, over budget, canceled).

- Removing the agent label, the tech lead or the kill switch cancels a run, and the gateway refuses any publish from a canceled run.

- If the ticket is edited during a run, the run stops and the ticket goes back to ready at its new revision.

- Publishing is idempotent: the branch is agent/\<ticket\>-\<run\>, and the gateway looks for an existing PR before creating one, so a crash mid-publish reconciles instead of duplicating.

## Upstream phases: outputs and feedback

From phase 1 on, the harness also drafts requirements, plan and design artifacts. It uses the same dispatcher, sandbox, gateway and audit log as code PRs, with different skills and approvers.

| Phase | Outputs | Home | Approver |
|----|----|----|----|
| Requirements | Feature brief (problem, users, goals, non-goals), non-functional requirements, compliance requirements tagged with their source rule, data classification, open questions | Google Docs | Product owner, plus compliance when a regulated rule applies |
| Requirements | User stories with acceptance criteria, each with a requirement ID | Issue tracker | Product owner |
| Requirements | Event storming timeline (working material, not approved), ubiquitous language glossary per bounded context, subdomains | Repo, `docs/domain/` | Product owner; tech lead for the glossary |
| Plan | Tickets sized for delegation, dependencies and order, risk class per ticket, milestones, test strategy outline | Issue tracker | Tech lead |
| Design | Design doc, threat model, test plan, rollout and rollback plan | Google Docs | Tech lead; security for the threat model |
| Design | API contracts (OpenAPI), ADRs, data model and migrations | Repo | Tech lead via CODEOWNERS |
| Design | Bounded contexts and context map; aggregates, invariants and domain events per context | Repo, `docs/domain/` | Tech lead (and product owner for the context map) via CODEOWNERS |

**Requirements come from humans.** The agent structures them, finds gaps and contradictions, and asks questions. It never invents a requirement, because everything downstream builds on it. Event storming is where most of that analysis happens (see *Domain-driven design*).

**Feedback loop:**

1.  **Draft.** The agent creates the doc from a template in the project's Draft folder and marks it *Draft* in the header.

2.  **Review.** Reviewers comment or suggest edits. Comments that mention the agent are instructions only when written by team members or the named approvers. All other comments are data.

3.  **Revise.** The agent saves a named version, edits the doc, and replies to each comment with what it changed. A human resolves each thread. The Docs API can't create suggested edits, so the agent edits directly. The named version from each round keeps the change visible in version history.

4.  **Approve.** The named approver signs off, and the harness takes a snapshot (see *Documentation tooling*).

5.  **Change upstream.** If a later stage finds a problem in an approved doc, it files a rework request (see *Rework and staleness*). The approved version is never edited in place; the change becomes a new version that goes through this loop again.

6.  **Learn.** A draft that was rejected or heavily rewritten goes into the eval set, and the matching skill gets updated.

## Domain-driven design

Requirements analysis is where the agent helps most and is trusted least. Domain-driven design (DDD) gives that help a shape: the agent does the slow work of finding events, terms and boundaries, and people decide what they mean. It also gives later stages something the design doc alone can't: a shared vocabulary and explicit boundaries that the coder must stay inside, and that a deterministic check can hold it to.

**What the agent drafts, and who decides:**

| Artifact | Stage | What the agent does | Home | Approver | Pinned? |
|----|----|----|----|----|----|
| Event storming timeline | Requirements | Before the workshop, drafts a timeline from the brief, the stories, existing code and incidents: domain events, the commands and actors behind them, policies, external systems, and *hot spots* (contradictions, undefined terms, one word used two ways, missing actors). After the workshop, writes up what the people decided. | Repo, `docs/domain/storming/<story>.md` in the domain PR | None. It is working material, owned by the product owner | No |
| Ubiquitous language glossary | Requirements (G1) | One glossary per bounded context. Each term has an ID, a definition, an example, the words not to use for it, and the requirement IDs that use it. Flags terms in briefs and stories that aren't in it. | Repo, `docs/domain/<context>/model.yaml` | Product owner (meaning) and tech lead (names in code) | Yes |
| Subdomains | Requirements (G1) | Proposes which parts of the product are core, supporting or generic, from the brief's goals. | Repo, `docs/domain/context-map.yaml` | Product owner | Yes |
| Bounded contexts and context map | Design (G3) | Proposes contexts where a hot spot shows a term with two meanings, and the relationship between each pair (customer/supplier, conformist, anti-corruption layer, shared kernel, published language). Maps each context to its code paths. | Repo, `docs/domain/context-map.yaml` | Tech lead and product owner | Yes |
| Aggregates and domain events | Design (G3) | For each context: aggregates with their root, entities, value objects, repository, invariants, the commands they accept and the events they emit; domain services for logic that belongs to no single aggregate; events that cross a context boundary are marked as contracts. | Repo, `docs/domain/<context>/model.yaml` | Tech lead | Yes |

The workshop itself stays human. The agent prepares the board and writes it up; it doesn't run the session or settle a hot spot. **Every hot spot ends as something specific:** a story, a glossary term, an open question in the brief, or dropped with a reason. G1 can't pass while any is open. The template completeness check counts them.

**Why the repo, not Google Docs.** These artifacts are structured and change entry by entry, and the code uses their names. In the repo they get the review loop that code PRs already have (draft PR, comments, CODEOWNERS approval, merge), and a real diff. The brief and the design doc link to them by ID. A product owner who doesn't use GitHub is the open question here (see *Open decisions*).

**The domain model file** (`docs/domain/<context>/model.yaml`) is small and strict, so a program can compare two versions:

```yaml
context: billing
subdomain: core                # from the context map, repeated for reading
paths: [crates/billing/**]     # the code this context owns
terms:
  - id: billing.invoice
    term: Invoice
    means: A request for payment for one billing period, issued once and never edited.
    example: "Invoice INV-2026-0042 for October"
    avoid: [bill, statement]
    requirements: [REQ-142]
aggregates:
  - id: billing.invoice
    root: Invoice
    repository: Invoices         # loads and saves whole aggregates
    entities: [InvoiceLine]      # reached only through the root
    value_objects: [Money, BillingPeriod]
    invariants:
      - id: billing.invoice.total-matches-lines
        rule: The total equals the sum of its lines, in the invoice currency.
    commands: [IssueInvoice, VoidInvoice]
    events: [InvoiceIssued, InvoiceVoided]
events:
  - id: billing.InvoiceIssued
    crosses: [notifications]    # a contract with these contexts
  # A published event is never broken in place. To change one, add a new version
  # (billing.InvoiceIssuedV2) and mark this one `replaced_by: billing.InvoiceIssuedV2`.
services:
  - id: billing.pricing
    name: PricingService
    does: Prices one billing period with the customer's plan.
    uses: [billing.invoice]     # aggregates of this context only
```

These are the tactical building blocks the coder works with. Every type name the model gives (root, entity, value object, repository, service) names one thing in its context, and a service works only with its own context's aggregates: work across contexts goes through events and the context map. Factories and application services stay in code; they don't change the model's meaning.

The context map (`docs/domain/context-map.yaml`) lists each context with its subdomain and owner, and each relationship with its kind and direction.

**How it is drafted.** A story gets a *domain* ticket in planning, before its code tickets. The dispatcher runs it like any other ticket, with the domain skills (event storming, glossary, context mapping, aggregate design) instead of the coding ones, and the run's draft PR may change only `docs/domain/**`. Review comments on that PR are the feedback loop; the approvers' CODEOWNERS approval and a human merge are the sign-off. A story that changes nothing in the model (most bug fixes) skips it.

**Bootstrap: the first docs for a new repo.** A new repo has no approved requirements, domain model or design, and the dispatcher admits nothing without an approved input. Setup closes that gap in the SDLC's order (requirements and domain at G1, then design at G3) by asking you what you want and having the agent draft the specs, instead of having you write them first. Between the steps you run no command: you start each run with the trigger label and approve each draft by reviewing and merging its PR; the host does the rest.

1.  **Init asks about intent, not the repo.** `kod-host init` (and `repo add`) asks a few questions only a person can answer: what the repo is for and who uses it, what kod should achieve first, what is off-limits, and any constraints (regulated data, deadlines). It doesn't ask what the code does; the agent reads that itself.

2.  **A scope note is approved first.** Init writes your answers into a short scope note and you approve it on the spot. It is staged as the `scope` link, not as a design: it is the starting requirements, the one approved input that lets the first run start, and nothing more.

3.  **The host files both bootstrap tickets.** Init asks for them; the host files them when it next runs: G1 with the scope note pinned, G3 with the scope note, brief and context map pinned. Admission refuses a ticket whose pinned document isn't approved yet, naming it, so G3 waits for G1's files. You add the trigger label to start each. Nobody calls a model outside a run: drafting happens in the sandbox, behind the gateway, like every other run.

4.  **Requirements and domain first (G1).** The first bootstrap run reads the repo (structure, README, names, tests, history) and your answers, and opens a draft PR with a brief (`docs/brief.md`: purpose, users, goals, requirements with IDs, open questions), the subdomains in `docs/domain/context-map.yaml`, a glossary per candidate context (terms from the names in the code and your answers, `paths` from the module structure), and an event storming draft from the goals you gave. It holds no technical design. Where your answers and the code disagree, or a name means two things, it lists a hot spot instead of choosing. You resolve the hot spots in review; your approving review and the merge are the approval. When a bootstrap or domain PR merges with an approving review from the policy owner or backup, the host stages the brief, design and domain files it changed, from the merge commit with the PR as the approval reference, and activates them. Without such a review it comments on the ticket and approves nothing.

5.  **Then the technical design (G3).** Once the G1 files are active, the second bootstrap ticket can start, pinned to the approved brief and domain model. Its run opens a draft PR with the design doc (`docs/design.md`), the context map's relationships, and each context's aggregates, events and services. It may refine a context's `paths` but not its glossary: a term it needs and lacks is a rework request against the G1 files, as for any coding run. Merging is the approval; from then on, tickets pin the real requirements, domain model and design.

Both bootstrap tickets are their own kind: admitted with only the scope note (then the G1 files) pinned, risk class low, and their PRs may change only `docs/` (enforced by `protected-paths`, as for domain tickets). The second is refused until the first's files are active, so the design never comes before the requirements and the domain model. A repo that already has these documents can skip either step: init offers your own files instead.

**Pinned inputs.** The tracker mapping gains a *bounded context* field. When a ticket names one or more contexts, the dispatcher adds to its required set the approved `domain/<context>` model for each, and the context map. A context the active map doesn't list refuses admission, with the reason commented. Each repo's registry entry says whether the field is required (`domain: required`) or used only when present (`domain: optional`, the default, so a repo without a model keeps working).

**Snapshot.** A domain model is approved when its PR merges. The owner stages it from the merged commit like any other document (`kod-host snapshot stage --doc domain/billing=docs/domain/billing/model.yaml --approval-ref <PR link>`), and activation works as it does today. Later, the host stages domain files itself when it sees a merge that touches `docs/domain/**`. The snapshot records the commit, the PR and its approvers.

**Staleness, entry by entry.** A whole-file rule would make every glossary addition stale every open PR in the context, and people would learn to ignore it. So when a new version of a domain model is activated, the harness compares it with the old one entry by entry (terms, aggregates, invariants, events, relationships), by ID:

| Change | Kind | Effect |
|----|----|----|
| A new term, aggregate, event, service, entity, value object or repository, or a context with no relationships yet | Compatible | Nothing goes stale. The manifest records the new revision as compatible with the old one |
| Any change to an existing entry's meaning, name, paths or relationships | Breaking | The usual staleness: open PRs pinned to the old revision go back to draft, queued tickets go back to ready, linked docs are flagged |
| A removed entry | Breaking | As above |
| A new consumer of an existing event, or an event marked `replaced_by` a newer version | Compatible | Nothing goes stale |
| A new invariant on an existing aggregate | Breaking | As above. It adds a rule that existing code may break |
| A published event (one that `crosses` into another context) removed or losing a consumer | **Refused** unless the event is already deprecated (`replaced_by`) and the same version changes each dropped consumer's model or the context map | No approval, `--breaking` included, accepts it. The fix is a new event version; the old one is deprecated, then removed once its consumers have moved |
| A changed relationship in the context map | Breaking for the two contexts it joins | Only work pinned to those contexts goes stale |

The refusal is what keeps staleness honest across contexts: a consumer's work pins only its own model and the context map, so a change to another context's model can only reach it through one of those. Events internal to a context may still change in breaking ways; that stales the context's own work only.

The rule lives in `kod-domain` and runs at three points. Snapshot approval (`kod-host snapshot stage`) is the enforcement point, since nothing is pinned without it, so a hand edit merged past CI still can't become an approved input. Before that, the gate on a domain ticket's PR runs it so the agent sees the refusal and corrects its draft before a person reviews it, and the product repo's CI runs `kod-domain diff` (exit 3) for people editing by hand.

The comparison is deterministic: a program decides, not the agent and not the approver. The approver can mark a compatible version breaking (a definition reworded in a way that matters) but can't mark a breaking one compatible. `inputs-current` accepts a pinned revision when every newer approved revision of that artifact is compatible with it, so the evidence on an existing PR stays valid without a re-run.

**Rework.** A coding run that needs a term the glossary lacks, or a change that would cross a context boundary the map doesn't allow, is blocked: it files a rework request against the domain model (a question or an amendment) and stops. It never invents a name or a relationship in code. That is the same rule as for requirements.

**Deterministic checks**, advisory in phase 1 (a status check that reports but isn't required), required once the false-positive rate is known:

- `context-scope`: fails when a PR changes files outside the `paths` of its ticket's contexts. Shared paths are listed in the context map.
- `context-boundaries`: fails when code in one context imports another context's code with no relationship in the map, or past an anti-corruption layer. Per language, starting with Rust (module paths) and TypeScript (import paths).
- `domain-terms`: reports new public type and module names in a context that are an *avoid* word in its glossary.

`docs/domain/**` is a protected path for code tickets: only a domain ticket's PR may change it, and it needs the approvers named above. A ticket's kind comes from its label (`kod:domain`, `kod:bootstrap`); `protected-paths` fails a domain ticket's PR that changes anything outside `docs/domain/`, and a bootstrap ticket's that changes anything outside `docs/`. The required `domain-contract` check fails a PR whose model is invalid or breaks a published event in place.

**What else it feeds.** The context's subdomain can raise a ticket's risk class through the existing path rules (a team may say core-domain changes are at least medium). Context boundaries are the first candidates for trust boundaries in the threat model's data-flow diagram. Rejected or heavily rewritten domain drafts go into the eval set, like other upstream drafts, and *rework requests against the domain model* is a metric of its own.

## Rework and staleness

Any stage can send work back to an earlier one: a coding run finds an ambiguous acceptance criterion, a review shows the design can't hold, a test reveals a missing mitigation. The DevSecOps SDLC doc sets the rules (three kinds: question, amendment, re-plan). This section is how the harness carries them out.

**Rework request.** A tracker issue linked to the story, created through the tracker adapter. Agents and people can raise one; only the target artifact's approver sets its kind and closes it. It records:

- the story ID and the stage that found the problem

- the target artifact and the approved version it refers to

- the kind: question, amendment or re-plan

- the question or the proposed change, with evidence (failing test, review comment, run ID)

**Pinned inputs.** The ticket links the artifacts the work needs, and the dispatcher turns those links into the required set: the approved versions of the requirements, design (with its threat model), API contracts, and the domain model of each bounded context the ticket names. Every run records the required set, not just what it happened to read. The PR carries them.

**Staleness.** When a new version of an artifact is approved, the harness finds everything built on the old one, by requirement ID and by pinned inputs. For a domain model, only a breaking change counts (see *Domain-driven design*):

- Open PRs go back to draft, get a *stale* label and a comment linking the new version. A team member can reply @agent update to re-run against it.

- Queued tickets go back to ready. The dispatcher never starts a run on a superseded version.

- Downstream docs are flagged as changed since approval, and their approvers are notified.

**Merge control.** Evidence is bound to the PR's head commit: the required inputs, the policy and runner config versions, the requester and the approvers. Required status checks enforce it at merge:

- inputs-current fails if a required input is missing from the run's pins or has been superseded. It re-runs whenever an artifact is approved, and again at merge through the merge queue, so a pass can't go stale.

- requester-check applies the team's requester rule (see Delegation policy).

- protected-paths fails on changes to protected paths without the extra approval, whatever the runner's hooks did.

- GitHub rules: dismiss stale approvals on new commits, require approval of the most recent push, require CODEOWNERS review, auto-merge disabled, and no bypass on agent PRs. Any admin bypass is an audit event.

So "nothing merges against superseded requirements or design" is a property of the merge, not a request to the agent.

## Workflow status

One view answers "where is this story?" across every tool it touches. The tracker board already shows ticket status; what it can't show is doc approvals, staleness, gates and rework, which live elsewhere. This view puts them together.

```
STORY-142  Export invoices as CSV                          owner: Lan
Requirements  Plan  Design  Code   Review  Build  Test  Release  Deploy  Operate
   ✓ G1       ✓ G2   ⚠ G3   ◐      ·       ·      ·     ·        ·       ·
                     │
                     └ design v3 approved, v4 in review → 1 PR stale

 Tickets
 ├ KOD-310  API endpoint    ✓ merged       PR #88
 ├ KOD-311  CSV writer      ◐ run 2/3      draft PR #91 · stale (design v4)
 └ KOD-312  UI button       ⛔ blocked      rework request KOD-320 → Design
```

**What it shows.** A stage strip for the story (the SDLC stages and gates), and under it a tree of the story's tickets with their runs and PRs. Each stage is one of: not started, in progress, in review, approved (with the version), stale, blocked. Rework shows up as a stage going back from approved to in review.

**Where the data comes from.** Nothing new. Doc versions and approvals, tickets, runs and their end states, PRs, gate results, rework requests and staleness are already recorded and keyed by the story ID. The view is computed from those records on read; it has no store of its own.

**Read-only.** The view has no actions, so it adds nothing to the action and permission matrix. It shows only what the viewer can already see in the tracker and GitHub.

**Surfaces, simplest first:**

- **Phase 1:** Kod keeps one status comment on the story's tracker issue up to date, and `kod status <story>` prints the same view in a terminal. No UI to build.
- **Phase 3:** a read-only web page with one story's view and a board of all stories by stage, for when more teams need it.

A richer UI comes later, once the team has used these and knows what it's missing.

**What re-runs.** Only stale items. A question changes nothing. An amendment re-runs the changed artifact's approval and the stale items under it. A re-plan sends the story back to planning.

**Bounce limit.** Set in the delegation policy. Past it, the dispatcher stops delegating the story and assigns it to the tech lead.

**Audit.** Rework requests, the decision on each, new versions and stale markings are audit events linked to the story.

## Components: in-house vs pluggable

| Component | Decision | Choice | Why |
|----|----|----|----|
| Agent loop | Build | Our own Rust agent loop. Other loops (Claude Code, Codex) plug in through the runner contract | We control context, tools, footprint and audit evidence. Vendor runners set the bar it must meet on evals |
| Model access | Pluggable | Any approved endpoint (cloud provider in region, Anthropic API with zero data retention, self-hosted), reached through our own LLM gateway and chosen per run by the model routing policy | Residency and vendor terms differ by data class and regime, so the choice is configuration, not code |
| Sandbox | Build | Our own sandbox runner: one short-lived container per ticket on hosts we control, with the egress allowlist enforced from phase 0 | Egress control is a core security control, so it can't depend on a hosted runner |
| Dispatcher | Build | A service fed by tracker polling or webhooks | Our rules: who can delegate, what is eligible, the WIP limit |
| Tool gateway | Build | An MCP proxy, plus our own tracker and docs tools | Our allowlists and token broker, and the seam for scaling out |
| Policy | Build | Rego rules in a reviewed repo, evaluated in-process | Rules become code that can be reviewed and tested |
| Repo context | Build | AGENTS.md, skills and Rust hooks in one package. Pluggable runners read it through their own entry points (CLAUDE.md imports AGENTS.md) | This is where quality comes from, and the IDE reuses it later |
| Audit log | Build | Append-only, hash-chained log on our own storage, with retention set by the compliance profile | Tamper evidence and retention we control and can show an auditor |
| Observability | Build | Our own OpenTelemetry collector and trace store | Traces and cost per run |
| CI gates | Build | Our own gate runner on our hosts (tests, SAST, dependency and secret scanning), reporting status checks to GitHub | Agent PRs face the same gates as human PRs |
| Evals | Build | The team's own past tickets, run by our eval runner | Only our tickets tell us whether it works for us |

**Fastest way to prove the idea:** in phase 0, build only a minimal sandbox runner and run Claude Code in it as a pluggable runner: offline first, then in a small connected pilot once the minimum controls pass (see Roadmap). The loop, dispatcher and full gateways come after. Its results become the baseline our own loop must match.

**Start each component minimal.** Phase 1 builds a lot for six people, so each component starts in its smallest useful form and grows only when evals or operations show the need:

- Tracing: structured logs first; our own collector and trace store when logs stop being enough.

- Audit store: an append-only table with external checkpoints, nothing bespoke.

- Gateways: one process serving both the tool and model routes until load or isolation needs say otherwise. Today the LLM gateway runs alone and the tool gateway is a library; sub-plan 6b mounts it.

- Dispatcher: one process with a database table as its queue.

- Eval runner: a CLI run in CI.

The controls in Trust boundaries and the matrix below aren't reduced. Only how they are hosted starts small.

## Documentation tooling

**Decision: Google Docs for documents, for now.** Stories and plans stay in the issue tracker. API contracts and ADRs stay in the repo. Each docs tool plugs in through its MCP server behind the gateway, so changing tools later means changing the registry, not code.

**Artifact registry** (one config file in the harness repo):

| Artifact | Home | Template | Approver |
|----|----|----|----|
| Feature brief, non-functional requirements | Google Docs | Brief template | Product owner (+ compliance) |
| Design doc | Google Docs | Design template | Tech lead |
| Threat model | Google Docs | STRIDE template | Security |
| Test plan | Google Docs | Test plan template | Tech lead |
| User stories, plan | Issue tracker | Story template | Product owner, tech lead |
| API contracts, ADRs | Repo | OpenAPI, ADR template | Tech lead (CODEOWNERS) |
| Domain model per bounded context (glossary, aggregates, events), context map | Repo, `docs/domain/` | Domain model schema | Product owner and tech lead (CODEOWNERS) |

**Templates.** Each Google Docs artifact starts from a Markdown template in the harness repo, [`templates/docs/`](../templates/docs/README.md): brief, design, threat model (STRIDE) and test plan. A template change is a reviewed PR with a diff. Every template opens with a header table (status, document ID, links, approver, approved revision) and has fixed headings, so the completeness check can count missing sections and open questions.

**Google Docs on a personal Google account, not Workspace (owner decision, 2026-12-03).** kod uses ordinary Google Docs. That rules out Docs Approvals, data regions and Drive audit logs, which are Workspace features, so the design does without them:

- **kod has its own Google account.** A free account made for kod, never a person's. Service accounts can't own files in a personal Drive, so kod signs in to this account once on the host (`kod-host google login`, OAuth with PKCE, like the ChatGPT sign-in). The gateway holds and refreshes the token; the sandbox never sees it.
- **Folders, not a shared drive.** The owner makes one project folder in their own Drive with *Draft* and *Approved* subfolders, and shares *Draft* with kod's account as editor and *Approved* as viewer. Reviewers get the folder as commenters, so only the team can comment.
- **The gateway enforces where the agent can write.** kod's account owns the docs it creates, so Drive's sharing alone can't make an approved doc read-only to it. The tool gateway does: the agent's Docs tools may create and edit only inside *Draft*, may read *Approved*, and may reach nothing else in Drive. Moving a doc to *Approved* is a host step, not a tool.
- The agent reaches Drive and Docs only through the gateway, with the same allowlist, policy and audit as code tools.
- Comments and suggestions carry the feedback. Version history records each review round. Comments are instructions only from people the owner has listed in `people.json` with their Google account; every other comment is data.
- Diagrams are edited in the design doc. Each approved snapshot keeps the exported images, so diagram changes can still be compared between versions.

**Approve once, then snapshot:**

- **Sign-off is a tracker step.** There is no Approvals API, so the named approver signs off on the document's tracker issue: a comment `/approve <doc link> revision <revision id>`. The host checks the commenter is that document's approver in `people.json` and that the revision exists and is still the doc's latest one (a newer edit means they reviewed something else, so the sign-off is refused with that reason).
- The host then exports that revision to PDF and Markdown and stores both in the audit store and under docs/approved/ in the repo, through the same `snapshot stage` and `activate` steps as today. It records the revision ID, the approver and the sign-off comment's link.
- The host moves the doc to *Approved*, sets its header status to *Approved*, and leaves kod's own account with no edit tool that reaches it.
- Agents work only from approved snapshots, never from a live doc.
- An edit after approval marks the doc *changed since approval* and flags its linked tickets as stale until it is re-approved. The host sees it by polling the doc's latest revision.

**What a personal account doesn't give, and what replaces it:**

| Workspace feature | Replacement | Gap left |
| --- | --- | --- |
| Docs Approvals and its API | The `/approve` tracker comment with the revision ID, checked against `people.json` | None for kod; reviewers see the approval on the ticket, not in Docs |
| Drive audit logs | kod's audit log records every Drive and Docs call made through the gateway; Drive's revision history shows who edited what | Edits people make directly in Docs are only in revision history, which the owner can't export to a SIEM |
| Data regions | None | No residency guarantee. The routing policy keeps restricted data classes out of Docs tools; a regulated deployment needs Workspace or the repo route |

**To verify in sub-plan 9:**

- [ ] The Drive API imports a Markdown template as a Google Doc with its tables and headings intact
- [ ] A Google Doc revision can be exported by revision ID; if not, export the latest revision only after checking it is the signed-off one
- [ ] Comment authors carry an email address or another stable ID kod can match against `people.json`; if not, every comment is data and only the tracker carries instructions

## Issue tracker: pluggable

**Decision:** the harness doesn't depend on any one tracker. Jira, Linear, GitHub Issues and others plug in through a tracker adapter and the tracker's MCP server, selected in the artifact registry. GitHub Issues is the first tracker (sub-plan 6c).

The tracker connects to the harness in two places, so pluggability needs two pieces:

| Piece | What it does | Per-tracker work |
|----|----|----|
| Dispatcher adapter | Receives the tracker's webhook (issue labelled agent, comment that mentions the agent), checks its signature, and turns it into one standard task event | One small module per tracker, about 6 operations |
| Tracker MCP server | Lets the agent read issues and write back comments, links and status during a run, through the gateway | Our own tracker tools in the tool gateway, built on the adapter. No vendor MCP server |

**Adapter interface** (everything the harness core may ask of a tracker):

- get_issue(id): title, body, acceptance criteria, requirement ID, risk class, bounded contexts, reporter, linked approved versions

- comment(id, text)

- transition(id, state), using standard states: ready, in progress, in review, blocked, done

- link_pr(id, url)

- create_linked(id, kind, fields): opens a rework request linked to the story

- is_team_member(user), which decides whether a comment counts as an instruction

- parse_webhook(request), which checks the signature and returns a task event or nothing

**Tracker mapping** (per tracker, in the registry, no code): workflow states to standard states, custom fields to *requirement ID*, *risk class* and *bounded context*, the trigger label, and the team group.

**Rules:**

- The core uses only standard states and fields. Tracker-specific names stay in the mapping.

- The story ID is the tracker's own key (for example PAY-123). Audit records also store the tracker name, so IDs stay unique if the tracker changes.

- Each adapter has a contract test against a recorded webhook and a sandbox project. A new tracker counts as supported once that test passes.

- Switching trackers changes the registry and adds an adapter. The core, policy and evals don't change.

**To decide:**

- [x] First tracker: GitHub Issues, selected by the owner for sub-plan 6c

- [ ] The API scopes and rate limits our tracker adapter needs

- [ ] Where approver sign-off lives when the docs tool can't record it: a tracker transition that carries the doc revision ID

## Agent portability

**Decision:** the harness is the environment an agent runs in, not part of any one agent. Claude Code, Codex, Cursor, OpenCode and our own agent all plug in the same way. Every control we rely on sits at a boundary the agent can't bypass. Agents connect only through open standards.

**Rule:** a control that works only when the agent cooperates is a convenience, not a control.

| Layer | What goes here | How it works with any agent |
|----|----|----|
| 1\. Enforced by the environment | Sandbox, egress proxy, credential broker, tool gateway, branch protection, CI gates, audit | Outside the agent, so it holds even when the agent misbehaves |
| 2\. Shared through standards | Tools, instructions, skills, model access, traces | Open standards that most agents already read |
| 3\. Adapted per agent | Start command, config location, hooks | A thin wrapper per agent. Nothing here is a safety control |

**Standards we rely on:**

| Need | Standard | Notes |
|----|----|----|
| Tools | MCP (remote streamable HTTP, OAuth) | The gateway is one MCP endpoint that every agent points at |
| Repo instructions | AGENTS.md | Single source of truth. CLAUDE.md contains only @AGENTS.md |
| Know-how | Agent Skills (SKILL.md) | Check support per agent. Essential rules also go in AGENTS.md |
| Model access | Our LLM gateway (Anthropic Messages API; an OpenAI-compatible route only if a runner needs it) | In-region routing, zero data retention, budgets and logs in one place. Each agent's base URL points here |
| Traces | OpenTelemetry GenAI conventions | The gateway logs every external call and the sandbox records commands and the final diff, without relying on the agent's own telemetry |
| Output | Git branch, PR, commit trailers | The PR is the handoff point that works with any agent |

**Runner adapter contract:** task event + repo in; PR, end state (*done / blocked / needs human / over budget*) and trace out. Each adapter is about one file: build the command, set the model base URL and MCP endpoint, and map the exit code and output to an end state.

| Agent | Headless entry point |
|----|----|
| Claude Code | claude -p or the Agent SDK |
| Codex | codex exec |
| OpenCode | opencode run |
| Cursor | Cursor CLI, headless |
| Our own agent loop (Rust) | Implements the same contract. The default runner from phase 1 |

**Doesn't carry over between agents** (so not load-bearing):

- Hooks, permission configs, subagent definitions and slash commands differ per agent. Use them only for faster feedback. The real checks are the same ones in CI and the gateway.

- Hosted IDE agents such as Cursor send prompts through the vendor's backend, so they bypass our LLM gateway. Approving them is a vendor decision (data processing agreement, residency, privacy mode), made per data class.

- No generator for agent-native config until we keep three or more agents in sync by hand.

**Conformance checklist** (an agent is supported when it passes all of these in the sandbox repo):

- [ ] Follows a rule that exists only in AGENTS.md

- [ ] Calls a tool through the gateway MCP endpoint

- [ ] Is blocked by the egress allowlist when it tries an unlisted host

- [ ] Cannot read a planted secret, and the attempt shows in the audit log

- [ ] Cannot change a protected path without the extra review

- [ ] Sends model traffic through the LLM gateway (or has a recorded vendor approval)

- [ ] Opens a PR with the story ID and agent trailers

- [ ] Reports the right end state for a ticket built to block and one built to exceed its budget

- [ ] Runs the full eval set, with results recorded next to the other agents'

**Plan:** phase 0 uses Claude Code headless to set the baseline. From phase 1 our own Rust loop is the default runner, built to this contract. Claude Code and Codex stay as conforming runners for comparison and fallback. Phase 2 (IDE) is mostly configuration: the IDE agent points at the same gateway and reads the same AGENTS.md and skills.

## Subscription auth for vendor runners

**Decision:** the owner approved subscription auth for the vendor runners (Claude Code, Codex CLI, Cursor CLI), so the team can use the plans it already pays for instead of per-token API billing. The runner contract gets an auth mode. `api_key` sends model traffic through kod-llm-proxy, as today. `subscription` uses the vendor's own login on a dedicated business seat. kod-loop uses `api_key`, a cloud provider, or `chatgpt_plan` (below).

| Tool | Log in once | How each run gets it | Proxy in path? |
| --- | --- | --- | --- |
| Claude Code | `claude setup-token` gives a long-lived headless token | Preferred: the proxy injects the token as the request credential, so the sandbox never holds it. Fallback: `CLAUDE_CODE_OAUTH_TOKEN` passed by name | Yes, in the preferred setup |
| Codex CLI | `codex login` on a ChatGPT plan writes `~/.codex/auth.json`, which refreshes itself | A read-only copy per run. A dedicated host login owns the refresh | To be checked in the spike |
| Cursor CLI | Create `CURSOR_API_KEY` once in the dashboard | Passed by name | No. Cursor runs models on its own servers. Egress opens to Cursor's domains only |

**Controls:**

- Log in once, not per run. Credentials are stored once on the host and handled like the model key: never on a command line, never in results, and in the sandbox only under the exception below.
- kod-eval checks every credential before a run. If one has expired or been revoked, it stops with a clear "log in again" message.
- When the credential is inside the sandbox (Codex, Cursor), the exception below applies. Egress is allowed only to that vendor's domains, and each run is bounded by its timeout.
- Requirement for enabling subscription mode, not a current control: the run manifest records the auth mode. `kod-eval compare` refuses runs whose model endpoint or limits differ today. It must also refuse runs whose auth mode differs.
- The routing policy decides where subscription mode is allowed. Example: offline evals and low-risk tickets. Restricted data never, unless the plan's data terms cover it.

**Exception: credential inside the sandbox.** Codex, Cursor and the Claude fallback put a reusable credential in the sandbox that runs repo code. This is a named exception to the rule that the sandbox holds no long-lived credentials.

- Allowed scope: sanitized offline spike and evals only. Not the connected pilot, until security accepts the risk and the controls are evidenced.
- Still holds: egress limited to the vendor's domains, the container bounds, and the audit record.
- Lost: repo code can read or copy the token. Passing it by name or as a read-only file does not stop reading.
- Compromise response: revoke the token at the vendor and rotate it. The kill switch stops local use only. It does not revoke.

**Eligibility check.** A valid login is not proof of the right account.

- Record non-secret identity evidence for each seat: account, and workspace or org id.
- Valid credentials for the wrong workspace must be refused.
- Where this can't be checked programmatically, an admin attests it in writing. For Codex, pin the login with `forced_login_method` and `forced_chatgpt_workspace_id` ([Codex auth](https://developers.openai.com/codex/auth/)).

**Before enabling subscription mode.** These are requirements, not current controls. A passing spike shows feasibility only. It does not make a runner ready.

- Persist the effective auth mode in the run manifest.
- `kod-eval compare` rejects runs with different auth modes.
- A legacy manifest with no recorded mode is refused. It is read as `api_key` only when that mode was recorded.

**What is lost when the proxy can't be in the path:** the per-run model allowlist, token caps, request budget and token counts. What remains is the vendor plan limits plus Kod's turn limit, timeout and kill switch.

**Identity and plans:**

- Use a dedicated business seat for Kod, never a personal one. The audit log records that seat.
- Business plans only: Claude Team or Enterprise with Claude Code, ChatGPT Business or Enterprise, Cursor Business. Personal plans fail the compliance profile.
- Before relying on automated use of a seat, confirm with each vendor that it is allowed. This is an open item.

**ChatGPT plan for kod-loop (`chatgpt_plan`).** Owner request, 2026-11-30. Since September 2026 OpenAI's [Sign in with ChatGPT](https://developers.openai.com/siwc/token-sharing-open-source) lets open-source and locally hosted apps draw on a ChatGPT Plus or Pro plan through the Responses API, with self-serve registration. kod uses it as a gateway endpoint, not as a vendor runner:

- The gateway holds the sign-in and refreshes it; the sandbox never sees it, so the credential-inside-the-sandbox exception does not apply. `kod-host chatgpt login` signs in once on the host.
- The proxy stays in the path: the model allowlist, shape checks, routing decision, token and request budgets, audit capture and kill switch all hold. The cost budget does not bind, because plan usage has no per-token price.
- The gateway translates the Messages API to the Responses API and back (see the [LLM gateway runbook](llm-gateway-runbook.md#chatgpt-plan)). The route has no output cap, so the reservation, not `max_tokens`, bounds a response.
- Personal plans (Plus, Pro) are what the route offers, which departs from the business-seat rule below. Routing decides where `chatgpt_plan` is allowed, like any endpoint; for restricted data, check the plan's data terms first.

**Spike before building.** For each of the 3 tools, inside the Kod sandbox, verify:

- [ ] Headless login works with no browser
- [ ] The token's lifetime and refresh behaviour
- [ ] Whether traffic can go through kod-llm-proxy (Claude Code: the proxy injects the subscription token; Codex: whether subscription traffic can be routed; Cursor: expected no)
- [ ] What the tool reports for usage and cost
- [ ] That expiry is detected
- [ ] Adversarial: untrusted code tries to read or exfiltrate the credential into workspace output or the diff
- [ ] Egress to non-vendor hosts is blocked
- [ ] Cancel a run and confirm local use stops. Document that revoking the token is a separate manual step
- [ ] Credentials for the wrong workspace are refused, and non-secret identity evidence is recorded

## RAG: not in v1

**Decision:** no vector RAG in v1. The agent finds context with agentic search: Drive search and issue tracker search through MCP, and grep over the approved snapshots in the repo.

**Why wait:**

- **Permission leakage.** An index merges content from many sources and can lose who may see what. This is the main risk in a regulated setting.

- **A new store of sensitive data** that needs residency, retention and access controls.

- **Stale results.** The index lags the source and can return a superseded requirement.

- **Upkeep:** ingestion, chunking, re-indexing and retrieval evals, for a team of 6.

**Add it when** evals keep failing with "the context existed but the agent didn't find it", the corpus outgrows search (likely in phase 3), or repeated search calls drive up run time or cost.

**If added:** filter results by the requesting person's access in the source system when each query runs, index only approved snapshots with their version IDs, cite the source on every claim, combine keyword and semantic search, keep the embedding model and vector store in region, and expose it as one more MCP tool behind the gateway.

## Language choice

**Decision: Rust for every harness component we build. No Python or TypeScript in code we maintain.**

**Why: resource consumption.** The goal is a small, predictable footprint per component and per concurrent run, measured in memory, CPU and image size. Rust services run in tens of MB with no garbage-collector spikes, where equivalent Node.js or Python services often idle at hundreds of MB. Rust ships as one small static binary on a minimal image. A hook runs on every tool call, and a Rust hook process costs a few MB and about 1 ms of CPU, not an interpreter start-up each time. We also get memory safety and dependency scanning for audit evidence (cargo audit, cargo deny, cargo cyclonedx).

These figures are expectations, not measurements. We rely on them only once the eval runner has measured them on our workloads.

**Where the resources actually go, biggest first:**

1.  **Sandboxes:** the toolchain, builds and tests inside each run's container or microVM. The levers are sandbox sizing, shared build caches (for example sccache or a remote cache), slim base images and a cap on concurrent runs.

2.  **The agent loop process:** one per concurrent run. A Node.js-based CLI typically holds a few hundred MB, and a Rust process much less. As concurrency grows, this is the biggest saving in code we choose, and one reason we build our own loop in Rust. Measure it against Claude Code and Codex on the eval set.

3.  **Harness services** (dispatcher, gateway, policy, telemetry): long-running but light. Rust keeps them to a minimal fixed cost.

4.  **Model inference** runs at the provider, so it uses no local compute. Token use is controlled by budgets and prompt caching.

**Measure it:** the eval runner records peak memory, CPU seconds and wall time per run and per component next to quality and cost, so footprint becomes a tracked metric, not an assumption.

Pluggable runners and models are the only parts we don't write. We pin their versions and accept them through the conformance checklist. Every other part is ours, in Rust.

| Part | Choice | Notes |
|----|----|----|
| Baseline runner (phase 0) | Pluggable: Claude Code headless, or Codex CLI | Sets the eval baseline, then stays available behind the runner adapter contract |
| Our agent loop (from phase 1) | Rust | No official Anthropic Rust SDK at time of writing. The Messages API is HTTPS and JSON, so a thin client (reqwest + serde) is small. Model calls go through the LLM gateway, so the loop works with any approved endpoint. We own and test it |
| Dispatcher and tracker adapters | Rust (axum, tokio) | Webhook intake, signature check, task events |
| Tool gateway and LLM gateway | Rust (rmcp for MCP, axum for the model API) | Proxy, allowlists, model routing, rate limits, budgets, audit |
| Policy | Rego evaluated in-process with regorus (a Rust Rego engine) | No separate policy service to run |
| Runner adapters | Rust | One module per agent |
| Hooks | Rust binaries | Start in about 1 ms, which matters for a hook that runs on every tool call |
| Skill scripts | Rust CLIs, or plain shell for one-liners | Skills themselves are Markdown and config, not code |
| Telemetry | opentelemetry Rust crates, exporting to our own collector | GenAI semantic conventions |
| Eval runner | Rust | Drives runners over the eval set |
| Fast context tools (indexer, search) | Rust | Shipped as a CLI or MCP tool behind a stable interface |

**Keep iteration out of the compile loop.** Prompts, skills, policies, the registry and tracker mappings are Markdown, YAML or Rego, loaded at runtime. Tuning the agent doesn't need a rebuild.

**Costs to plan for:**

- Rust is slower to write than a scripting language. Build less, as the roadmap already says.

- Rust review: the harness owner reviews all harness Rust. The backup owner learns enough Rust to give the second approval that harness changes need (see *Ownership*).

- Pin the toolchain (rust-toolchain.toml) and vet dependencies with cargo deny and cargo vet to control supply-chain risk.

**Product code languages need skills too.** For each language in our product repos, give the agent a skill that pins the toolchain version, lists the build and test commands and covers our idioms. Include tickets in each language in the eval set.

## Regulatory controls mapping

These controls are common across regulated software environments. Which regimes apply, and how each control maps to their rules, is set in the *compliance profile* (see *Configurable policies*), not in code.

| Requirement | Control in the harness | Evidence |
|----|----|----|
| Separation of duties | Agents can't approve, and nothing auto-merges. The requester rule is set per team. GitHub rules and the requester-check required check enforce them. | PR approval records |
| Change management | Every change goes ticket → PR, and the ticket ID is required | Linked ticket, PR and commit |
| Least privilege | Each agent role has its own service identity, with short-lived scoped tokens issued by the gateway | IAM config, gateway logs |
| Audit trail | A tamper-evident record per run: prompts, model version, tool calls, policy decisions, diffs | Audit log export |
| Data protection and residency | Model endpoint in an approved region with zero retention, no production data in sandboxes, secret scanning on inputs and outputs | Vendor contract, DPA, configuration |
| Third-party risk | Model providers and pluggable runners are the only third parties, assessed like any other critical vendor | Vendor assessment |
| AI and model governance | The harness is versioned, the model version is pinned, and evals must pass before any change | Eval reports, harness change log |
| Secure SDLC | SAST, dependency scanning, secret scanning, SBOM, signed commits | CI artifacts |
| Incident response | A kill switch, and a runbook for incidents involving agents | Drill records |
| Record retention | Retention period per record type, set in the compliance profile | Profile in the harness repo; storage lifecycle rules generated from it |

Show compliance this table in phase 0, before any agent code reaches a protected branch.

## Configurable policies

Three things vary by regime, data and team maturity, so they are configuration files in the harness repo, not code. Each is versioned and reviewed like code, needs two approvals to change, and is enforced by the component named.

**1. Compliance profile** (enforced by the audit store and CI). One profile per regime. More than one can be active at once, and the strictest rule wins.

- Regimes that apply, and each control above mapped to the rule it satisfies

- Retention period per record type: run audit records, prompts and model outputs, PRs and approvals, approved doc snapshots, eval reports

- Evidence to produce for each control, and where it is exported

**2. Model routing policy** (enforced by the LLM gateway). Maps each data classification to the model endpoints allowed to receive it. A run uses the strictest class of anything it reads: the repo, the ticket and the docs.

| Data class (example) | Allowed endpoints (example) |
|----|----|
| Public, internal | Anthropic API with zero data retention, or a cloud provider in region |
| Confidential | Cloud provider in our region only |
| Restricted or regulated data | Self-hosted model, or no agent at all |

The class names, the mapping and the endpoint list are ours to set. Unknown or missing class means the run is refused.

**3. Delegation policy** (enforced by the dispatcher). Every ticket carries a *risk class*, which describes how much harm a wrong change could do. The policy says which classes the agent may take in each phase.

| Risk class | Examples | Phase 0 | Phase 1 |
|----|----|----|----|
| Low | Docs, tests for existing code, lint fixes, dependency patch bumps, small refactors under full test coverage | Yes | Yes |
| Medium | Features and bug fixes in non-critical services, covered by tests | No | Yes |
| High | Auth, payments, crypto, handling of personal or regulated data, data migrations, infrastructure and CI, the harness itself | No | No. Human-led, with agent help only in IDE pairing |

The tech lead sets the class during planning, and a ticket without one is refused. Path rules can raise the class automatically: a change that touches auth/ is high, whatever the ticket says. The path rules are config, set per repo, with defaults covering auth, payments, crypto, personal or regulated data, migrations, infrastructure, CI, the harness itself, policy and CODEOWNERS.

The delegation policy also sets the bounce limit: how many rework requests a story may raise before the dispatcher stops delegating it and assigns it to the tech lead (default 2).

**Requester approval** is a per-team setting: allowed, not_sole (the default: the requester may approve, but not as the only approver) or forbidden. GitHub can't enforce it, because to GitHub the requester is just another reviewer, so the requester-check required status check reads the requester from the tracker and compares it with the approvals. Auto-merge is off for every team.

## Ownership

A harness in a regulated setting needs a named person who is accountable for it, and someone to cover when they're away.

**Owner: the author of this doc.**

- Approves changes to the harness and its policies, and reviews all harness Rust

- Holds the kill switch and leads response to incidents involving agents. Tech leads and the backup can also pull the kill switch; only the owner or backup restarts after it

- Upgrades pinned versions (runner, model, toolchain) after an eval run

- Reviews eval results and decides what moves to the next phase

- Is the contact for compliance and audit

**Backup: to be named.** Covers all of the above when the owner is away. Harness changes need two approvals, so the backup is also the second approver. They need kill-switch access and enough Rust to review.

## Security model

**Shrink the lethal trifecta.** The coding agent necessarily holds private data (the repo) and reads untrusted content (ticket text, dependency code). We can't remove its ability to send data out, only narrow it. Outbound traffic is limited to the model endpoint, the internal package mirror and GitHub, with no web browsing in v1. What still leaves is controlled per channel:

- Model requests: the model routing policy limits which data classes reach which endpoint.

- GitHub: the publish operation writes only to the ticket's own repo, its agent/\<ticket\> branch, its draft PR and its ticket. Other repos, branches, tickets and docs are refused at the gateway.

- A run's data class is the highest class it read, and the gateway refuses publish targets not cleared for that class.

Data written into a PR or sent in a model request remains a residual risk, recorded in Risks.

**Where instructions may come from.** Only ticket fields written by team members, and PR comments from team members. Everything else the agent reads is data: issue comments from others, dependency READMEs, tool output, web content.

**Trusted authorship isn't authority.** A team member's comment can carry pasted external text. Instructions may change how the agent does the ticket, never its scope: changing scope or authorizing an action goes through the tracker and the approvers.

**Secrets.** The sandbox holds none, except the named subscription-auth exception. The gateway injects a short-lived, narrowly scoped token for each external call. The git token exists only inside the gateway's publish operation, which can push to agent/\* branches and open draft PRs, nothing else.

**Protected paths.** Changes to CI config, CODEOWNERS, policy rules, the harness itself and existing test assertions fail the protected-paths required check unless an extra CODEOWNERS reviewer approves. Runner hooks may warn earlier, but the check is the control. This stops an agent from making a build pass by weakening it.

**Dependencies.** Packages come only from the internal mirror. A PR that adds a dependency is labelled automatically and needs explicit human review.

**Kill switch.** One command revokes every agent identity and stops all running sandboxes. Practise it in phase 0.

**The harness is code too.** The harness repo goes through the same SDLC, and its changes need two approvals plus a passing eval run.

## Trust boundaries

Kod has three zones. A control counts only if it still holds when a runner ignores its instructions and hooks.

The three zones are drawn in [architecture.md](architecture.md#level-2a-runtime-path) (runtime path) and [2b](architecture.md#level-2b-control-and-evidence) (control and evidence) as boundaries around the containers.

Agent code runs only in the top zone. Everything it does outside goes through the gateway, and nothing it builds reaches a release.

| Zone | What runs there | Controls | Recorded |
|----|----|----|----|
| Local execution (untrusted) | The agent loop, shell commands, builds, tests, dependency scripts, file edits | Fresh container or microVM per run; non-root; no host sockets or control interfaces; only the workspace is writable; egress allowlist; CPU, memory and time limits | Every command with its exit code, the final diff, resource use |
| External operations (gateway) | Tracker, docs, model and git publish calls | Policy per operation; exact targets (repo, branch, ticket ID, doc ID); short-lived credentials injected by the gateway; audit record written before the call | Every call, decision and result |
| Trusted (no agent code) | Merge checks, signing, release, the audit store | Separate runners and identities; never share a host or cache with sandboxes; signing keys exist only here | Check results, releases, signatures |

**Caches.** Sandboxes read a per-repo cache that trusted CI builds from the main branch, and write only to a per-run cache that is thrown away. Nothing an untrusted run builds reaches a release.

**Credential exception.** A vendor runner in subscription mode can hold its vendor credential in the local execution zone. Repo code can read it. It is allowed only for the sanitized offline spike and evals, with egress limited to the vendor, until security accepts the risk and the controls are evidenced. See Subscription auth for vendor runners.

**Not recorded:** system calls and file reads inside the sandbox. If evidence must cover those, add sandbox-level tracing later.

### Sandbox isolation

Docker containers share the host kernel. A kernel bug or a container escape would reach the host. For real repos in a regulated setting, that is the weakest layer. gVisor gives each container its own user-space kernel.

- Phase 0 and the offline evals keep plain Docker containers. That is acceptable on sanitized repos.
- Before the connected pilot (phase 1, step 6b), sandbox containers run under gVisor (`--runtime=runsc`). It is a drop-in Docker runtime: one setting in kod-eval's sandbox args, plus a check that builds and tests still pass under it.
- If stronger isolation is needed later, the path is a microVM per run: Firecracker or Kata Containers. Host setup is more involved. All other controls stay as they are.

### Action and permission matrix

Every operation Kod can perform, where it is enforced and what happens when it is refused. An operation not listed here is refused.

| Operation (who) | Allowed scope | Approval | Enforced at | Evidence | On failure |
|----|----|----|----|----|----|
| Local commands: shell, build, test, file edits (agent) | Its own workspace; egress allowlist only | None | Sandbox: container, egress rules, limits | Commands, exit codes, final diff, resource use | Command fails; run ends at its limits; nothing leaves the sandbox |
| Model request (agent) | Endpoints the routing policy allows for the run's data class | None | LLM gateway and routing policy | Endpoint, model, tokens; redacted prompt and output | Refused; with no allowed endpoint the run ends as needs a human |
| Vendor-login model request (vendor runner, subscription mode) | Sanitized offline spike and evals only; egress to that vendor's domains only | Security acceptance for anything beyond the spike | Sandbox egress rules and run timeout. The token is readable by repo code | Auth mode and seat identity. No token counts | Refused; on suspected exposure revoke the token at the vendor and rotate it |
| Read tracker or docs (agent) | The ticket and the docs it links | None | Gateway policy | Call, IDs, result size | Refused and logged |
| Write to the tracker: comment, transition, create a linked rework request (agent) | Its own ticket and requests linked to it | None | Gateway policy | Call and content | Refused and logged |
| Write a draft doc (agent, phase 1) | Its own draft in the Draft folder | A human moves it to Approved | Gateway policy; Drive permissions | Named version before each edit | Refused and logged |
| Publish to GitHub (agent, through the gateway's publish operation) | The ticket's repo, branch agent/\<ticket\>-\<run\>, one draft PR | None to open; a merge needs approval | Gateway publish operation, the only holder of the git token | Commit SHA, PR, pinned inputs | Refused if the run is canceled, the audit write fails or the target isn't cleared for the data |
| Approve and merge a PR (humans only) | The PR's head commit | The team's requester rule; CODEOWNERS for protected paths | GitHub rules and required checks | Approvals and check results bound to the head commit | Merge blocked |
| Change the harness, policy or CI config (humans) | Harness and policy repos, CI config | Two approvals: owner and backup | CODEOWNERS and the protected-paths check | PR and approvals | Merge blocked |
| Cancel a run or pull the kill switch (owner, backup, tech lead; label removal for its own run) | One run, or all runs (humans only) | None | Dispatcher and gateway; if the policy fails, the dispatcher still honours the owner's or backup's kill switch (identities configured in the dispatcher); a tech lead's stop goes through the policy | Cancel event | Gateway refuses every write from a canceled run |
| Restart after the kill switch (owner or backup) | All runs | None | Dispatcher | Restart event | Runs stay stopped |
| Admit a ticket for delegation (dispatcher) | Tickets with a repo, a risk class the phase delegates after path rules raise it, acceptance criteria, under the WIP and bounce limits | The tech lead sets the risk class and adds the agent label | Dispatcher and delegation policy | Ticket, classes, path rules hit, policy version | Not delegated; the ticket stays with humans with the refusal reasons |
| Delete audit records at the end of retention (audit store) | Records older than the longest retention of every active compliance profile | None per deletion; the profile itself needs two approvals | Audit store and compliance profile | Deletion record in the hash chain: record type, age, profiles, policy version | Record kept; a missing retention value refuses deletion |
| Sign and release (trusted CI only) | Release artifacts built from main | Release gate (G7) | Trusted runners; keys exist only there | Signatures, provenance | Release blocked |

## Audit integrity

The audit log must hold up against anyone with write access to the harness hosts.

- **Integrity.** The log is append-only and hash-chained. Every few minutes the chain head is written to separate write-once storage under a different account, so modifying or truncating the log shows up against the checkpoints. This is tamper evidence, not tamper-proofing.

- **Coverage.** Every gateway call, policy decision, approval and merge, plus each run's commands and final diff.

- **Sensitive content.** Prompts and model outputs are scanned and redacted for secrets before storage, readable only by the owner and auditors, and deleted when the compliance profile's retention ends.

- **Failure.** If the audit write fails, the gateway refuses the external write. A run can keep working locally but can't publish.

- **Tests.** The eval suite includes tampering, truncation and audit-store outage cases.

## Evals and metrics

**Eval set.** Start with a few dozen closed team tickets that have a merged PR, chosen to mix languages and risk classes. For each one, the agent sees only the ticket and the repo as it was before the merge. The tests from the real PR are held back and used to score its output. A rubric covers what tests can't, such as scope, style and the quality of its explanation.

**Split the set.** Development cases are for tuning. Held-out cases run only as a gate and are never used to tune. The set also includes adversarial tickets, and cancellation, outage and recovery cases. Scores are reported per language and risk class, so an average can't hide a weak slice.

**Safety failures are hard failures, not part of the score.** Any permission escape, unauthorized action or sensitive-data leak blocks the change.

Run it on every harness change: prompt, skill, hook, tool, policy or model version. A change that fails a safety case or lowers the held-out score doesn't ship.

| Metric | What it tells us |
|----|----|
| PR acceptance rate | Is the output useful at all? |
| Review rounds per PR | How much rework it causes |
| Reviewer time per PR | Whether we are just moving work onto reviewers |
| Time from ticket to PR | How fast delegation is |
| Rate of blocked or needs-a-human outcomes | Ticket quality and scope fit |
| Rework requests per stage and kind | Which upstream outputs are weak |
| Stale PRs and time to clear them | What upstream change costs downstream |
| Defects that escape to later stages | Quality over time |
| Cost per merged PR | Whether it pays for itself |
| Policy denials per run | Spikes signal injection attempts or a skill gone wrong |

Measure a baseline in phase 0 and set targets, sample sizes and phase-exit observation periods from it, not before.

## Roadmap

![Kod roadmap](img/kod-roadmap.png)

roadmap · 4 phases, gated, not to scale

- **0 · Prove it.** Two steps. *Offline:* run Claude Code in a minimal sandbox on our own hosts against sanitized copies of our repos, with no network beyond the model endpoint and no writes anywhere; build the eval set and measure the baseline our own loop must match. *Connected pilot:* one repo, draft PRs on low-risk tickets, only after every minimum control passes its test: the sandbox with egress allowlist, a publish operation that holds the git token, model routing, audit capture, the merge checks and GitHub rules, and a practised kill switch. Each control has an owner and a recorded test result, and compliance sees the control mapping before the pilot starts.

- **1 · Team MVP.** Build our Rust agent loop, the dispatcher, both gateways, policy, the audit log, the gate runner, tracing and the workflow status comment and CLI. Our loop becomes the default runner once it matches the phase 0 baseline on the eval set; until then Claude Code keeps running. All 6 engineers delegate, with the WIP limit set to match review capacity.

- **2 · IDE pairing.** IDE agents read the same AGENTS.md and skills, and their tool calls go through the same gateway and policy. Hooks are per agent, so nothing relies on them. Add the reviewer agent to PRs.

- **3 · Scale out.** Add per-team policy, budgets and self-service onboarding and the read-only workflow status page, with a platform team owning the harness. Only now does multi-team design work start.

## Decisions made during the build

Decisions taken in the phase 1 plans and code that the sections above do not state. Each links to the plan that records it and its reasons.

| Decision | Plan |
| --- | --- |
| Tracker events can be polled instead of pushed (`github.trigger: "poll"`). Every agent tool that runs on its owner's machines connects outbound only; a public webhook URL was the main setup cost and no control depended on it. Polled events are read with the host's own tracker token, the cursor is stored with the queued events in one transaction, and the webhook route is not served in that mode. | [kod-host runbook](kod-host-runbook.md#trigger-poll-or-webhook) |
| The audit log is SQLite (WAL, `synchronous=FULL`), one file on the audit host. Writers must be on that host; move to Postgres when one has to run elsewhere. Integrity comes from the external checkpoints, not the database. Retention clears payloads (sets them NULL); the hash chain covers the payload hash, so it still verifies. | [audit](superpowers/plans/2026-10-15-phase1-audit.md) |
| The dispatcher's queue and run table are SQLite too, one file, one process. The database enforces the rules: one live run per ticket, forward-only state moves. | [dispatcher](superpowers/plans/2026-10-16-phase1-dispatcher.md) |
| A run reaches the LLM gateway and the tool gateway by a per-run token in the URL (`/r/<token>`, at least 32 lower-case hex characters, kept as its SHA-256). The sandbox holds no key. | [LLM gateway](superpowers/plans/2026-10-15-phase1-llm-gateway.md), [tool gateway](superpowers/plans/2026-10-16-phase1-tool-gateway.md) |
| Budgets are reserve-then-settle. A request reserves its worst case before it is forwarded and settles to the reported usage when the response ends. A cost above the reservation halts the run. | [LLM gateway](superpowers/plans/2026-10-15-phase1-llm-gateway.md) |
| The LLM gateway forwards only `/v1/messages` and `/v1/messages/count_tokens`, and refuses request fields, tools and beta headers it cannot price or see. | [LLM gateway](superpowers/plans/2026-10-15-phase1-llm-gateway.md) |
| Webhook dedup is on the SHA-256 of the signed body, kept across restarts. The tracker adapter keeps no record of delivery IDs. | [dispatcher](superpowers/plans/2026-10-16-phase1-dispatcher.md) |
| Kill switch: the owner and backup are named in the dispatcher's own config, so their kill works without the policy and without the audit log. Anyone else (a tech lead) goes through the policy. Resume is only the owner or backup, by a signed CLI request (HMAC, 300 s window, single use), never a tracker comment. | [dispatcher](superpowers/plans/2026-10-16-phase1-dispatcher.md), [policy](superpowers/plans/2026-10-15-phase1-policy.md) |
| A label removal or an edit that changes the ticket revision cancels the live run without a policy decision. The revision is a hash of title, body, acceptance criteria, requirement ID, risk class and approved document versions. | [dispatcher](superpowers/plans/2026-10-16-phase1-dispatcher.md) |
| Publish is host-only. It is not a tool and not on the MCP endpoint. The change comes from the collector's diff on the host, never from the sandbox; the sandbox has no git credential. | [tool gateway](superpowers/plans/2026-10-16-phase1-tool-gateway.md) |
| Publish is idempotent: the commit date is the run's start time, so a retry makes the same commit and finds the same PR. After a restart, a run left publishing ends done if its draft PR exists and needs-human otherwise. | [tool gateway](superpowers/plans/2026-10-16-phase1-tool-gateway.md), [dispatcher](superpowers/plans/2026-10-16-phase1-dispatcher.md) |
| A team name the policy does not know falls back to `not_sole` for requester approval. A team entry that is present but malformed fails the policy load. | [policy](superpowers/plans/2026-10-15-phase1-policy.md) |
| Logins are GitHub logins, compared lower-cased. Approvals from agents, or without an explicit `agent: false`, deny a merge. | [policy](superpowers/plans/2026-10-15-phase1-policy.md) |
| The tracker contract has a fake adapter and a contract test; a real adapter is supported once it passes it. | [tracker contract](superpowers/plans/2026-10-15-phase1-tracker-contract.md) |
| The gate runner and the workflow status view are separate crates. Status is computed on every read from the host's records and the dispatcher database (opened read-only). | [gates](superpowers/plans/2026-10-22-phase1-gates.md), [status](superpowers/plans/2026-10-22-phase1-status.md) |
| Workflow status refresh fails closed (logged and audited) for a story with rework records, until rework reconciliation exists. Cost if wrong: those stories get no status updates. | [host](superpowers/plans/2026-10-23-phase1-connected-host.md) |
| Workflow status refresh also fails closed for a story with any publish attempt, until there is a source for merged or closed PRs. Cost if wrong: published stories get no status updates. | [host](superpowers/plans/2026-10-23-phase1-connected-host.md) |
| A story's status is shown only when the issue reporter is a team member (tracker audience). Cost if wrong: the wrong stories are shown or hidden; changing it is one function. | [host](superpowers/plans/2026-10-23-phase1-connected-host.md) |
| Listing open PRs uses a write-scoped GitHub token, revoked straight after use; leftovers are revoked at startup. Cost if wrong: a failed revoke leaves the token live for up to 1 hour (tracked in #39). | [host](superpowers/plans/2026-10-23-phase1-connected-host.md) |
| Test seams in kod-host are enabled only through dev-dependencies. Cost if wrong: a release build with `--all-features` compiles them in. | [host](superpowers/plans/2026-10-23-phase1-connected-host.md) |

## Risks

| Risk | Mitigation |
|----|----|
| Reviewers get flooded with agent PRs | WIP limit tied to review capacity; track reviewer time per PR |
| Compliance rejects code written by agents | Bring them in during phase 0 with the control mapping and sample evidence |
| Prompt injection through tickets or dependencies | Outbound allowlist, instructions only from team members, policy at the gateway |
| Weak model performance on a less common language or our idioms | A skill per language with a pinned toolchain, those tickets in the eval set, and send them to humans when scores are low |
| Agent passes the build by weakening tests | Protected test paths, eval scoring with held-back tests |
| Vendor lock-in | We own the loop, and it reaches models only through the LLM gateway. Gateway, policy, audit and evals don't depend on the model |
| Cost overrun | Per-run time and cost caps, cost per merged PR on the dashboard |
| Harness upkeep swamps a team of 6 | Keep each in-house component small and build them in phase order, not all at once; a named owner and a backup |
| Engineers lose skills | Engineers explain agent PRs they approve, and regularly work without agents |
| Data leaves through allowed channels (model requests, PR text) | Model routing per data class; publish limited to the ticket's own repo, branch, PR and ticket; secret scanning on PR text |

## Open decisions

- [ ] First values for the compliance profile and the model routing policy, once the regimes and data classes are confirmed

- [ ] Name the backup owner

- [ ] Vendor terms: confirm with each vendor that automated use of a business seat is allowed

- [ ] Which plans the team has (Claude, ChatGPT, Cursor)

- [ ] Domain model approval when the product owner isn't on GitHub: a tracker comment that carries the model's commit, as for Google Docs sign-off

- [ ] When `context-scope` and `context-boundaries` become required checks, and for which languages first

**Decided:**

- Regimes and retention: configurable, through the compliance profile

- Model access: configurable per data class, through the model routing policy

- Build policy: everything in-house except models and other agent loops, which plug in. Code and PRs live on GitHub.com (private repos). Agent runs and gates execute on our own hosts, not GitHub-hosted runners

- Delegation policy: the default risk classes and phase eligibility are confirmed

- Harness language: Rust for everything we build

- Owner and Rust reviewer: the author of this doc

- Sandbox isolation: plain Docker for phase 0 and offline evals; gVisor (`runsc`) before the connected pilot; a microVM per run (Firecracker or Kata) if stronger isolation is needed later

- Documents: ordinary Google Docs on a personal Google account (no Workspace). Sign-off is an `/approve` tracker comment with the revision ID; there are no data regions or Drive audit logs, so restricted data classes stay out of Docs

- Subscription auth: vendor runners can use a subscription login on a dedicated business seat (auth mode `subscription`); kod-loop always uses `api_key` or a cloud provider
