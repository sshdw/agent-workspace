# TASK-09-HUMAN-UI — Web SPA workflows and realtime UX

Status **Draft** · Owner **Participant 2 (UI implementer)** · Revision **1** · 2026-11-28  
Stage **9** · [Registry](../TASK-REGISTRY.md) · [Test strategy](../TEST-STRATEGY.md) · [Acceptance matrix](../ACCEPTANCE-CRITERIA.md)

- **Requirements** — REQ-01–03, REQ-14–15 · [Concept §§35, 38–39](../../../AGENT-WORKSPACE-CONCEPT.md) · DEC-004/010 · E2E-16 (UI surfaces) / E2E-22
- **Dependencies** — [TASK-07-USAGE](TASK-07-USAGE.md), [TASK-08-GIT-REVIEWS](TASK-08-GIT-REVIEWS.md); [UI-UX spec](../../06-frontend/UI-UX-SPEC.md), [design system](../../06-frontend/DESIGN-SYSTEM.md), [screens](../../06-frontend/SCREENS.md), [interaction states](../../06-frontend/INTERACTION-STATES.md), [component map](../../06-frontend/COMPONENT-MAP.md), [OpenAPI](../../03-contracts/openapi.yaml).
- **Objective** — Deliver accessible Human UI for workspace operations, task graph, usage, recovery, and permission-denied truthfulness on the approved design system.
- **Scope** — Routes in SCREENS, generated API client, TanStack Query caches, SSE reconnect/resync, task graph (React Flow), usage dashboard with stale/unknown states, review and override flows, visual acceptance targets.
- **Non-goals** — Backend domain logic duplication; mocking quota as healthy when OQ-007 blocks live evidence; offline-first without contract support.
- **Target files** — Planned under [repository layout](../../02-architecture/REPOSITORY-STRUCTURE.md). `apps/web/package.json`, `apps/web/vite.config.ts`, `apps/web/src/{main.tsx,routes.tsx,api/}`, `apps/web/src/screens/**`, `apps/web/src/components/**`, `apps/web/src/hooks/{useEventStream.ts,usePermissions.ts}`, `apps/web/tests/**`, `apps/web/e2e/**` (browser tests when toolchain approved).
- **Inputs / outputs** — Consume OpenAPI operations and event types; render states in INTERACTION-STATES; never bypass server ACL client-side only.
- **References** — [React Router 8.5.3](https://registry.npmjs.org/react-router/8.5.3), [TanStack Query 5.108.4](https://registry.npmjs.org/@tanstack/react-query/5.108.4), [React Flow 13.0.3](https://registry.npmjs.org/@xyflow/react/13.0.3) per [TECH-STACK.md](../../02-architecture/TECH-STACK.md).
- **Implementation plan** — Scaffold app shell and auth shell; implement high-traffic screens (inbox, task detail, graph, usage, settings); wire SSE with snapshot/cursor rules from TASK-05; add Vitest/RTL unit tests; browser e2e for permission and resync paths.
- **Edge cases** — Cursor expiry mid-screen, role downgrade during session, insufficient permission on deep link, graph size warning threshold, usage widget with null windows, pause/hold UI when OQ-004 semantics apply, CSP-safe markdown.
- **Tests** — Proposed product commands; `NOT_RUN` in Stage 0. `npm run typecheck`, `npm test`, `npm run build` in `apps/web`. Browser E2E for E2E-16/22 per [VISUAL-ACCEPTANCE-CRITERIA.md](../../06-frontend/VISUAL-ACCEPTANCE-CRITERIA.md). Full Usage live display blocked on OQ-007 for E2E-25-linked views — show limitation banners honestly.
- **Acceptance** — Browser surfaces required by E2E-16/22 pass visual and interaction criteria; full E2E-16 authorization isolation remains co-owned with [TASK-02-IDENTITY](TASK-02-IDENTITY.md) per traceability. E2E-22 process-control feedback matches capability contract. Visual criteria PASS on committed reference frames before release tag.
- **Review** — Independent visual QA on real build frames; security review for XSS/CSRF surfaces; no fabricated telemetry in UI.
- **Evidence** — Vite fixture bundle size in TECH-STACK; product UI `NOT_RUN`.
- **Open questions** — OQ-004 pause UX must match approved state machine before advertising control affordances.