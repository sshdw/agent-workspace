# Layout wireframes

- Status: draft, Stage 0 Wave 3
- Owner: Frontend contract owner
- Revision: 1
- Date: 2026-11-28
- Requirements: [human UI](../UI-UX-SPEC.md), [screen inventory](../SCREENS.md)
- Depends on: [design system](../DESIGN-SYSTEM.md), [interaction states](../INTERACTION-STATES.md)

## Workspace and record

```text
Wide with a selected record
┌──────────────────┬─────────────────────────────────────────┬───────────────────────┐
│ Product          │ Scoped search                           │ Sync • Account        │
├──────────────────┼─────────────────────────────────────────┼───────────────────────┤
│ Workspace        │ Page heading              Primary action│ Named record          │
│ Project          │ View switcher • Filters • Clear          │ State + provenance    │
│                  ├─────────────────────────────────────────┤ Local detail tabs     │
│ Work             │ Meaningful column labels                ├───────────────────────┤
│ Team             │ Row link • state • owner • updated       │ Summary and reason    │
│ Library          │ Selected row • state • owner • updated  │ Evidence and versions │
│ Operations       │ More authorized records                 │ Authorized next action│
└──────────────────┴─────────────────────────────────────────┴───────────────────────┘

Narrow detail view
┌──────────────────────────────────────────────┐
│ Navigation         Project            Search │
│ Back to parent                 Sync as of … │
│ Record title                                 │
│ State and currently authorized provenance    │
│ Local detail tabs                            │
│ Notice and relevant action                   │
│ Summary with labeled values                  │
│ Evidence, versions and authorized references  │
│ Command or alternative                        │
└──────────────────────────────────────────────┘
```

At narrow widths a list row reads title, status, labeled values and next link in document order. The heading of a detail route names the record and sits after a backlink to the filtered list. A wide companion pane adds a close button with an explicit accessible name. Use the same content and authorized state at either width.

## Main content by destination

| Route | Top to bottom | Narrow and state branches |
| --- | --- | --- |
| Sign-in, invitation, bootstrap | Hub identity, form heading, labeled fields, status/errors, submit. Invite shows authorized enrollment context after proof check. | Single-column form. Generic rejection and invitation recovery. Return from reauthentication only after scope recheck. |
| Overview | Workspace/project heading, synchronization and observation scope, metrics, ready work, review queue, exceptions. | Metrics wrap with labels. Each section can show independent loading, empty, partial or unavailable state. |
| Tasks and Graph | View switcher, state and agent filters, dedicated new-task action, table or graph and text relationship list. Task detail shows description/acceptance, dependencies, assignment, ownership, result, recovery and activity sections. | Full record routes. Graph region offers fit/reset and textual edges. Edit dependencies opens a dedicated form and summarizes any cycle error. |
| Conflicts and Recovery | Conflicts or recovery list, selected record, protection and exact scope or package/status completeness, evidence and limitations, disposition and command. | State and completeness stack. Show unknown effects near the top, followed by confirmed evidence, known gaps and applicable action. |
| Reviews and Git | Review queue, exact result/version, criteria/evidence, reviewer eligibility, verdict, linked Git refs/operations. | Review form below the result and criteria. Link out from reported or verified evidence only when permitted. Show old review as obsolete. |
| Agents and Lineage | Agent list with labeled independent states, lineage disclosure tree, session details and negotiated capability evidence. Managed control form under exact session or configured launch target. | Nested lists and route-level details preserve keyboard navigation and hierarchy. Unsupported service displays coordination actions only where authorized. |
| Inbox, Messages, Subscriptions | Delivery list, selected object and state dimensions, authorized processing control. Messages show thread scope, items and composer. Subscription form shows target and categories. | Detail has direct back link. Hidden objects render a generic placeholder. Compose uses a named recipient selector and error summary. |
| Knowledge | Kind and status, details, active version and sources, history selector, proposal or approval form. | Show current status near heading and historical status in selected version. Predecessor links are explicit where visible. |
| Artifacts | Folder path, artifact rows and versions. Upload flow shows selection, validation, staging, publication and result. Version detail shows metadata and accessible content actions. | Stack folder and version rows with labels. A failed or expired private upload never appears in published list. |
| Usage | Pool rows, status/freshness, source, measurement/window, permitted owner and linked agents, observation detail, budgets, alerts. | Render one stacked record per pool with explicit observation and source times, identified windows and unknown fields. |
| Activity and Audit | Filters, timestamp, actor/action, target, provenance, outcome and allowed links. Audit shows export and dead-letter cases only within scope. | Stack time, event and reason in document order, preserving separate status and redaction. |
| Settings and search | Settings opens workspace, projects, members, credentials, integrations and appearance. Search shows labeled scoped term/filter, result type, title and safe snippet. | Dedicated settings sections, one-time secret reveal and secure confirmation. Search results retain scope and open detail through a fresh check. |

## Confirmation and failure

```text
┌────────────────────────────────────────────────────┐
│ Verb + exact visible target                         │
│ Current version or ownership                        │
│ Effect on task, scope, evidence or external process │
│ Required reason                                     │
│ [ Reason input                                    ] │
│ Local status or error                               │
│                              [Cancel] [Confirm verb]│
└────────────────────────────────────────────────────┘
```

Place keyboard focus in the dialog and return it on dismissal. On a version change revalidate the intended action instead of replacing the version in the open dialog. Reconnect keeps global sync status available. Session or workspace loss removes the record, form, modal, previews and protected references and moves focus to the safe entry view.

[Visual mockups](../mockups/README.md)
