# Document templates

The starting point for each upstream document kod drafts (sub-plan 9). The agent creates a Google Doc from one of these in the project's *Draft* folder, fills it in, and keeps every heading. Markdown here, so a template change gets a normal reviewed PR and a diff; the Drive API imports Markdown as a Google Doc.

| Template | Document | Approver |
| --- | --- | --- |
| [brief.md](brief.md) | Feature brief and non-functional requirements | Product owner (+ compliance when a regulated rule applies) |
| [design.md](design.md) | Design doc, with rollout and rollback | Tech lead |
| [threat-model.md](threat-model.md) | Threat model (STRIDE) | Security |
| [test-plan.md](test-plan.md) | Test plan | Tech lead |

Rules for every template:

- **The header table stays first.** kod reads the status, document ID and links from it. `Status` is `Draft` until the approver signs off; kod never writes `Approved` itself.
- **Keep every heading, in order.** The completeness check looks for each one. A section with nothing to say gets `None` and one line on why, never an empty section.
- **IDs are stable.** Requirements are `R-<n>`, open questions `Q-<n>`, threats `T-<n>`, test cases `TC-<n>`. Never renumber; strike a dropped item through and say why.
- **Words from the glossary.** Domain terms come from `docs/domain/<context>/model.yaml`. A term that isn't there is an open question, not a new word.
- **No invented requirements.** The agent structures what people said and asks about gaps. Anything it can't trace to a person, a ticket or a source rule goes under *Open questions*.
- Lines in `> ` quote blocks are guidance for the author. Delete them as each section is filled in.
