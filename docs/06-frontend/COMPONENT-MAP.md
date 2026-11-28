# Frontend component map

- Status: draft, Stage 0 Wave 3
- Owner: Frontend contract owner
- Revision: 1
- Date: 2026-11-28
- Requirements: [human UI](UI-UX-SPEC.md), [screen inventory](SCREENS.md)
- Depends on: [design system](DESIGN-SYSTEM.md), [interaction states](INTERACTION-STATES.md), [OpenAPI](../03-contracts/openapi.yaml)

Component names describe responsibilities for the Stage 9 implementation plan. Generated response types and shared browser adapters support those responsibilities. Domain policy remains in the Hub.

| Component or boundary | Used in | Responsibility and behavior |
| --- | --- | --- |
| Workspace shell | All protected screens | Landmarks, scope switchers, navigation, account, theme and sync status. Show only current authorized route context. The narrow navigation opens a named modal drawer and restores focus to its trigger. |
| Page header and list actions | All lists | Heading, count with explicit known boundary, optional primary action, filter controls and Search. Apply only server-supported filters. Put secondary actions in a labeled disclosure and keep escape/keyboard behavior predictable. |
| Authorized list + pager | Tasks, agents, artifacts, usage, audit and other lists | Native table or list, explicit detail links, visible column titles and empty/loading/error states. Pagination moves forward using the opaque server cursor. Focus stays near the invoking control after Load more and the region announces the added rows. Reset handles on filter or authorization change. |
| Companion detail | Tasks, recovery, Inbox, agents and other records | Read the record from a stable URL and current scope. Wide uses a named page region with a close link. Compact uses a heading, back link and the same record sections. Return focus to the originating record when allowed. |
| Local tab set | Task detail, lineage and related subviews | Use a named tablist with one roving tab stop and independently visible focus and selection. Use Left/Right, Home/End and explicit activation. Keep long tab text readable on narrow screens, using a standard link list if the destinations are separate routes. |
| Status and time | All authorized records | Text + appropriate symbol + semantic color. Independently label state dimensions. Show static UTC and last-confirmed time where needed. Retain state meaning in grayscale and forced colors. |
| Dependency / lineage views | Task Graph and Agents | Toggle hierarchy with button disclosures. Offer keyboard and text equivalents for every disclosed edge and node; preserve dependency direction and relation type. An accessible parent or child link never substitutes for a dependency. |
| Evidence summary and version picker | Task, review, Git, recovery, Knowledge and artifacts | Current/historical version, source and provenance, timestamp, missing role and authorized links. IDs and hashes use monospace and full copy target only under current ACL. Untrusted text is inert. |
| Command form and action confirmation | Task actions, managed process, approval, overrides, membership and other mutations | Current scope/version, effects and reason. Semantics use labeled field sets and modal focus management. Approvals name the exact reviewed object. Pending intent disables duplicate submission. An error is associated with its field or command. |
| Secure secret view | Invitations and credential issuance | Render returned secret once in a controlled, ephemerally held field with explicit copy. Hide the secret on dismissal, auth loss or scope change. Never put it in search, link, event or command telemetry. |
| Connection and operation notice | Workspace shell, command forms, recovery | Distinguish disconnect, syncing, stale data, saved state, unknown state or external confirmation. Use one status announcement per transition. Link to underlying authorized evidence when permitted. |
| File staging and verified download | Artifact and recovery surfaces | Progress for the current stage, then commit the immutable artifact version. Show rejection and next action using typed errors. Downloads target an authorized exact version, become unavailable on access loss and never expose private signed links. |
| Browser API boundary | Shared by all screens | Cookie/session and CSRF handling, generated operation dispatch, typed errors, idempotency intent tracking, snapshot paging, fetch-based SSE and authorization-aware invalidation. A screen cannot bypass this boundary or synthesize authoritative state. |

Keyboard and responsive checks are specified in [visual acceptance criteria](VISUAL-ACCEPTANCE-CRITERIA.md).
