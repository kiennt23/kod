# Threat model: <feature name>

| Field | Value |
| --- | --- |
| Status | Draft |
| Document ID | THREAT-<n> |
| Design | <DESIGN-n link, revision> |
| Data classification | <class> |
| Author | kod (drafted for <requester>) |
| Approver | <security> |
| Approved revision | <filled in by kod from the sign-off> |

## Scope

> What is in and out of this model: components, data, and the design revision it covers.

## Assets

> What an attacker would want: data, credentials, capabilities. With classification.

| Asset | Classification | Where it lives |
| --- | --- | --- |

## Trust boundaries and data flows

> Each place data crosses from one trust level to another. A diagram is best; list each flow too, so threats can refer to it.

| Flow | From | To | Data | Boundary crossed |
| --- | --- | --- | --- | --- |
| F-1 | | | | |

## Threats (STRIDE)

> Go through every flow and component for each STRIDE category: Spoofing, Tampering, Repudiation, Information disclosure, Denial of service, Elevation of privilege. A category with no threat for a flow still gets a line saying why.

| ID | Category | Flow / component | Threat | Likelihood | Impact | Mitigation | Status (open / mitigated / accepted) |
| --- | --- | --- | --- | --- | --- | --- | --- |
| T-1 | | | | | | | |

## Accepted risks

> Each threat left open on purpose, who accepted it, and until when.

## Security requirements for the build

> What the code must do because of this model. Each becomes a test in the test plan.

| ID | Requirement | From threat |
| --- | --- | --- |
| SR-1 | | |

## Open questions

| ID | Question | Who can answer | Answer |
| --- | --- | --- | --- |
| Q-1 | | | |

## Change log

| Revision | Date | Change | By |
| --- | --- | --- | --- |
