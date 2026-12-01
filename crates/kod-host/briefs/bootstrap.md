# This is a bootstrap ticket

Change only files under `docs/`. The `protected-paths` check fails a pull request that changes anything else. Write documents, not code.

Follow the ticket for which step this is. The first step drafts the brief and the domain model's subdomains, glossaries and event storming (`docs/brief.md`, `docs/domain/`). The second drafts the technical design (`docs/design.md`) and the context map's relationships and each context's aggregates, events and services, from the approved brief and model. The second step doesn't change a glossary: a term it needs and lacks goes into a comment on the ticket, and the run finishes as blocked.

List open questions as hot spots in `docs/domain/storming/`; don't resolve them by guessing.
