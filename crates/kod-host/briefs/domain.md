# This is a domain ticket

Change only files under `docs/domain/`. The `protected-paths` check fails a pull request that changes anything else.

The model is `docs/domain/context-map.yaml` and one `docs/domain/<context>/model.yaml` per bounded context. Keep both strict: no field the format doesn't define, every ID prefixed by its context. Working material such as event-storming notes goes under `docs/domain/storming/`.

Practices to apply, in this order:
- **Event storming.** List the domain events in the past tense, then the commands that cause them and the aggregates that decide them. Write open questions down as hot spots in `docs/domain/storming/`; don't resolve them by guessing.
- **Glossary.** One entry per term the people in the ticket use. `means` says what it is in this context only. List near-synonyms people must not use in `avoid`.
- **Context mapping.** A relationship joins two contexts once, with the kind that says who adapts to whom. An event that another context consumes lists it in `crosses`, and the two must be related in the map.
- **Aggregate design.** An aggregate is the consistency boundary for one invariant set. Entities and value objects are reached only through its root. A service uses aggregates of its own context only.

A published event (one that `crosses` into another context) is never changed in place. To change one, add a new version (for example `billing.InvoiceIssuedV2`) and mark the old one `replaced_by` it. The `domain-contract` check refuses anything else.

If the ticket leaves a term, boundary or rule unclear, comment on the ticket with the question and finish as blocked.
