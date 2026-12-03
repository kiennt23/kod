# Design: <feature name>

| Field | Value |
| --- | --- |
| Status | Draft |
| Document ID | DESIGN-<n> |
| Brief | <BRIEF-n link, approved revision> |
| Bounded contexts | <context ids> |
| Domain model | <docs/domain/... paths and the versions this design is built on> |
| Threat model | <THREAT-n link> |
| Test plan | <TEST-n link> |
| Author | kod (drafted for <requester>) |
| Approver | <tech lead> |
| Approved revision | <filled in by kod from the sign-off> |

## Summary

> Three to five sentences: what we're building and the main choice we made.

## Requirements covered

> Every R-, NFR- and C- ID from the brief, and where in this design it is met. A requirement this design doesn't meet is listed with the reason.

| Requirement | Met by |
| --- | --- |
| R-1 | |

## Context

> The system as it is now, the parts this changes, and the context map relationships involved (customer/supplier, conformist, anti-corruption layer, shared kernel, published language).

## Design

> Components, responsibilities and how they talk. Diagrams go here; each approved snapshot keeps the exported images. Aggregates, invariants and events belong in the domain model files; refer to them by ID instead of repeating them.

## Data

> New or changed data: schema, migrations, retention, classification. Migrations must be reversible or say why not.

## Interfaces

> APIs and events, new or changed. Link the OpenAPI file or the published event and its version. Breaking changes need a new version, never an in-place change.

## Alternatives considered

> At least one real alternative, and why we didn't pick it.

| Option | Pros | Cons | Why not |
| --- | --- | --- | --- |

## Security and privacy

> Summary only; the threat model has the detail. Data flows that cross a trust boundary, secrets, and who can do what.

## Observability

> Logs, metrics, traces and alerts that show it works and show when it doesn't.

## Rollout

> Steps, feature flags, order of deploys, who is told. What we watch at each step and the number that stops the rollout.

## Rollback

> How to undo each step, how long it takes, and what data can't be rolled back.

## Risks

| Risk | Likelihood | Impact | Mitigation |
| --- | --- | --- | --- |

## Open questions

| ID | Question | Who can answer | Answer |
| --- | --- | --- | --- |
| Q-1 | | | |

## Change log

| Revision | Date | Change | By |
| --- | --- | --- | --- |
