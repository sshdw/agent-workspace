# Human UI and navigation

- Status: draft, Stage 0 Wave 3
- Owner: Frontend contract owner
- Revision: 1
- Date: 2026-11-28
- Requirements: [Concept §§35–44](../../AGENT-WORKSPACE-CONCEPT.md), [DEC-002/004/006/008/010/011](../../DECISION-LOG.md), [product flows](../01-product/USER-FLOWS.md)
- Depends on: [REST](../03-contracts/API-SPEC.md), [events](../03-contracts/EVENT-SCHEMA.md), [state machines](../03-contracts/STATE-MACHINES.md), [permissions](../05-reliability-security/PERMISSIONS.md)

## Scope and hierarchy

The React and TypeScript HTTPS SPA gives an authorized human a workspace-wide view, a project view, and a navigable record for each decision. It supports manual coordination with direct clients and optional managed integrations. The Hub owns every transition and permission decision. An adapter failure degrades its own surface and leaves core navigation and manual coordination usable.

| Navigation | Destinations |
| --- | --- |
| Workspace and project switchers | Show the current scope at all widths. Workspace settings apply at workspace level. Project filters operate inside the selected workspace. |
| Work | Overview, Tasks with List and Graph, Reviews with Git evidence, Conflicts & Recovery |
| Team | Agents with Lineage, Inbox with Messages and Subscriptions |
| Library | Knowledge, Artifacts with folders and versions |
| Operations | Usage, Activity with separately restricted Audit, Settings |
| Utilities | Scoped search, synchronization status, theme, account and sign out |

Browser URLs distinguish workspace, project, record and appropriate shareable query state. A selection from a list opens a detail URL, in a companion pane where space permits and as its own view at narrower widths. A pasted URL starts with a fresh access check. Back restores the previous filters, page anchor and focus when still available. Workspace changes abort in-flight reads and streams, dismiss old-scope previews, clear selection and pending visual state, and require a fresh target projection. Preserve only harmless view preferences across workspaces. Keep invite proofs, CSRF, command keys, opaque cursors, sensitive drafts and raw user search text out of normal navigation URLs and analytics. Back or browser restoration must revalidate authority before displaying protected content.

## People and tasks

1. An invited person accepts the invite, signs in through the Hub and chooses an authorized workspace and project. An authorized administrator creates a project, links an existing repository, and sets up membership, explicit grants, scoped credentials and integrations. Account settings display current account and sign out. A freshly issued invite or standalone bearer appears in a one-time secret view with an explicit, user-triggered copy action. After dismissal or loss of delivery, use the approved revoke/rotate/reissue path.
2. A coordinator creates a task with acceptance criteria, priority, dependencies, and requested resources. The task view distinguishes parent/child structure, blocking predecessors, assignment intent, and exclusive ownership. An available eligible worker claims through the shared task operation. Dependency and lock changes show the current authoritative result after conflict checks. The project can function with all orchestrators disabled.
3. A participant follows messages, structured requests and addressed deliveries in Inbox. Reading, delivery receipt and durable processing are distinct. Decision and artifact links open exact permitted versions. Messages, notes, evidence descriptions and attachments render as untrusted input with no execution or permission side effect.
4. A coordinator places a scheduling hold, selects the lease disposition, or clears a hold. If a worker is lost, the interface shows the prior authority, current package status, completeness and safe next action. Process controls belong to the separately authorized managed session view. Restore, reconnect and quota pressure use the same task authority and recovery paths.
5. A worker publishes an immutable result. A coordinator or worker requests review under current rules for that exact result. An eligible independent reviewer records a verdict and evidence. Completion is a distinct authorized command. When a new result supersedes the reviewed result, the old review stays visible as obsolete where permitted.
6. Knowledge and artifacts show current and historical versions. Drafts and proposals require an explicit authorized transition to become active. The usage view works from canonical pools and shows source, freshness and unknown fields. Project Activity and restricted Audit provide independently authorized evidence for decisions and operational changes.

## Navigation and accessibility

- Use a labeled navigation landmark, a skip-to-main link, one page heading and semantic headings for sections. Route changes focus the new main heading and set the document title. Keep active selections findable with text and a visible marker. Use native links for destinations and native buttons for actions.
- Use native HTML tables for tabular reads, with header associations and explicit record links. Use lists for compact records, and a reachable dependency list with the same authorized graph relationships. Tree-style lineage may use nested list disclosures. Use buttons to expand and collapse, with programmatic names and expanded state. Graph pan and zoom have labeled controls when present.
- Local panels that share a view can use manual-activation tabs with a single tab stop, Left/Right and Home/End to move focus, and Enter/Space to activate. Name tab panels and bind selection/programmatic relationships. Route navigation stays ordinary links. A modal makes the rest of the page inert, places focus inside, supports Escape, and restores the trigger or an authorized nearby heading on dismissal.
- Confirm actions with durable or external consequences. Include target, intent, changes, lease or external implications, and a visible reason field when the contract requires one. Place focus on the safe action by default for high-impact commands. Keep the confirmation context attached to its expected revisions.
- Search is a labeled control reachable by keyboard. Apply only server-supported scope, type, and query filters. Disable the search input during revoked access and clear old results. Loading, empty, denied, partial, stale and offline states are defined in [Interaction states](INTERACTION-STATES.md).

## Open dependencies and constraints

| Item | Draft behavior and closure |
| --- | --- |
| Effective actions and capability | Use current server-disclosed facts for applicability, such as a verified operation capability, current resource version and exact authorized lease. An unknown permission cannot become an affirmative access indicator. An otherwise applicable ordinary action can ask Hub for a decision. Restrict high-impact and managed controls to positively established authority and capability. Wave 2 defines no general permission-introspection endpoint. If a required high-impact control cannot be established from current authorized projections, record a contract gap with the contract owner before implementing that control. |
| Counts and review/recovery queues | Use an authorized complete projection only when its data supports the stated metric. Ordinary paginated reads yield counts of loaded rows and a visible scope label. Separate session presence from agent work and account for unknown and overlapping categories. Reviews and Recoveries use task-scoped operations. A workspace-wide queue can project authorized task and event data where complete. A required exact aggregate or global query beyond these contracts needs a change request. |
| Human intervention | No standalone force-release-other-worker operation is defined. An authorized coordinator can use the hold disposition that ends an active lease, or an authorized credential steward can revoke a relevant credential under its policy. An owner-bound release or handoff requires a live fence. External rollback can appear only through an approved action-specific contract and capability with reconciled evidence. The generic external ledger does not dispatch arbitrary rollback. |
| Production evidence | [OQ-004 and OQ-005](../00-governance/OPEN-QUESTIONS.md) govern task/process control and replay. [OQ-007](../00-governance/OPEN-QUESTIONS.md#oq-007--resolve-the-quota-release-evidence-target) governs live quota evidence. Screens and illustrative fixtures describe UX under those contracts. Production acceptance depends on the real implementation and provider evidence. |

[Screen inventory](SCREENS.md) · [Component map](COMPONENT-MAP.md) · [Visual acceptance criteria](VISUAL-ACCEPTANCE-CRITERIA.md)
