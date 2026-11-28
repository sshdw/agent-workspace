# Requirement traceability

- Status: draft Stage 0 trace
- Owner: Stage 0 architecture owner
- Revision: 1
- Date: 2026-11-27
- Requirements: [Canonical concept](../../AGENT-WORKSPACE-CONCEPT.md), [feature registry](../01-product/FEATURE-REGISTRY.md)

The concept controls normative scope and scenario text. These rows identify a primary contract or governance entry point for every numbered section. Related consumers and secondary gates are reachable through the linked sources.

| Concept section | Requirement topic | Primary Stage 0 source |
| --- | --- | --- |
| 00 | How to Read and Use This Document During Development | [Change control and product boundaries](../00-governance/CHANGE-CONTROL.md) |
| 01 | Idea and Problem | [Change control and product boundaries](../00-governance/CHANGE-CONTROL.md) |
| 02 | Target Audience and Product Boundaries | [Change control and product boundaries](../00-governance/CHANGE-CONTROL.md) |
| 03 | Core Model and Sources of Truth | [System authority and invariants](../02-architecture/SYSTEM-ARCHITECTURE.md) |
| 04 | Architectural Invariants | [System authority and invariants](../02-architecture/SYSTEM-ARCHITECTURE.md) |
| 05 | Vendor-Neutral Architecture | [Transport and client evidence](../04-integrations/PROVIDER-COMPATIBILITY.md) |
| 06 | Capability Negotiation and Integration Levels | [Transport and client evidence](../04-integrations/PROVIDER-COMPATIBILITY.md) |
| 07 | Agent, Session, Adapter, and Runner | [Transport and client evidence](../04-integrations/PROVIDER-COMPATIBILITY.md) |
| 08 | Potential Integration Matrix | [Transport and client evidence](../04-integrations/PROVIDER-COMPATIBILITY.md) |
| 09 | Workspace and Human Membership | [Workspace membership and Registry](../03-contracts/DATA-MODEL.md) |
| 10 | Agent Registry, Presence, and Lineage | [Workspace membership and Registry](../03-contracts/DATA-MODEL.md) |
| 11 | Subagents | [Workspace membership and Registry](../03-contracts/DATA-MODEL.md) |
| 12 | Task Graph and Task Model | [Task transitions, graph, and acquisition](../03-contracts/STATE-MACHINES.md) |
| 13 | Unified Task State Machine | [Task transitions, graph, and acquisition](../03-contracts/STATE-MACHINES.md) |
| 14 | Assignment, Claim, Handoff, and Scheduler | [Task transitions, graph, and acquisition](../03-contracts/STATE-MACHINES.md) |
| 15 | Resource Ownership and Conflict Prevention | [Resource ownership and overlap](../02-architecture/ADR/ADR-0004-DOMAIN-BOUNDARIES.md) |
| 16 | Structured Communication, Chat, and Agent Inbox | [Inbox, messages and subscriptions](../03-contracts/EVENT-SCHEMA.md) |
| 17 | Mentions and Subscriptions | [Inbox, messages and subscriptions](../03-contracts/EVENT-SCHEMA.md) |
| 18 | Knowledge Base and Decision Rationale | [Knowledge, artifacts and context](../03-contracts/DATA-MODEL.md) |
| 19 | Files, Folders, and Artifact Storage | [Knowledge, artifacts and context](../03-contracts/DATA-MODEL.md) |
| 20 | Context Management and Two Levels of Memory | [Knowledge, artifacts and context](../03-contracts/DATA-MODEL.md) |
| 21 | Reviews and Quality Gates | [Review, Git evidence and audit](../03-contracts/API-SPEC.md) |
| 22 | Git Integration | [Review, Git evidence and audit](../03-contracts/API-SPEC.md) |
| 23 | Timeline, Audit Log, and Agent Blame | [Review, Git evidence and audit](../03-contracts/API-SPEC.md) |
| 24 | Durable State and Failure Model | [Durability, checkpoint and recovery](../05-reliability-security/RECOVERY-SPEC.md) |
| 25 | Checkpoints / Durable Task State | [Durability, checkpoint and recovery](../05-reliability-security/RECOVERY-SPEC.md) |
| 26 | Leases, Heartbeats, and Fencing | [Durability, checkpoint and recovery](../05-reliability-security/RECOVERY-SPEC.md) |
| 27 | Recovery Package and Reassignment | [Durability, checkpoint and recovery](../05-reliability-security/RECOVERY-SPEC.md) |
| 28 | Durable Queue / Event Bus | [Ordered replay, idempotency and uncertainty](../05-reliability-security/CONCURRENCY-SPEC.md) |
| 29 | Idempotency, Concurrency, and External Side Effects | [Ordered replay, idempotency and uncertainty](../05-reliability-security/CONCURRENCY-SPEC.md) |
| 30 | Why Quotas Matter and What We Observe | [Usage, quota and freshness](../04-integrations/PROVIDER-COMPATIBILITY.md) |
| 31 | Quota Pool, Accounts, and Inheritance | [Usage, quota and freshness](../04-integrations/PROVIDER-COMPATIBILITY.md) |
| 32 | Normalized Usage Observation | [Usage, quota and freshness](../04-integrations/PROVIDER-COMPATIBILITY.md) |
| 33 | Sources, Collection, and Privacy | [Usage, quota and freshness](../04-integrations/PROVIDER-COMPATIBILITY.md) |
| 34 | Quota-aware Scheduling, Notifications, and Handoff | [Usage, quota and freshness](../04-integrations/PROVIDER-COMPATIBILITY.md) |
| 35 | Usage Dashboard | [Usage, quota and freshness](../04-integrations/PROVIDER-COMPATIBILITY.md) |
| 36 | Hybrid Orchestration | [Optional orchestration and assistants](../01-product/NON-GOALS.md) |
| 37 | Workspace Assistant / Maintenance | [Optional orchestration and assistants](../01-product/NON-GOALS.md) |
| 38 | Human controls and UX | [Human workflows and action feedback](../01-product/USER-FLOWS.md) |
| 39 | Identity, permissions, ACLs, and isolation | [Authorization and threat boundaries](../05-reliability-security/THREAT-MODEL.md) |
| 40 | Threat model and untrusted content | [Authorization and threat boundaries](../05-reliability-security/THREAT-MODEL.md) |
| 41 | Hub and module boundaries | [Module ownership](../02-architecture/MODULE-BOUNDARIES.md) |
| 42 | API, persistence, and networking contracts | [Wire contract](../03-contracts/API-SPEC.md) |
| 43 | Deployment, observability, backups, and operations | [Operations baseline](../08-operations/DEPLOYMENT.md) (see also [backup/restore](../05-reliability-security/BACKUP-RESTORE.md), [observability](../08-operations/OBSERVABILITY.md), [SLO](../08-operations/SLO-CAPACITY.md), [runbooks](../08-operations/RUNBOOKS.md), [release checklist](../08-operations/RELEASE-CHECKLIST.md), [incident response](../08-operations/INCIDENT-RESPONSE.md)) |
| 44 | Production-ready definition of done and release gates | [First-release scope and all E2E gates](../01-product/RELEASE-SCOPE.md) |
| 45 | Roles and order of work | [Handoff, documentation and delivery rules](../00-governance/DOC-INDEX.md) |
| 46 | Documentation structure before implementation | [Handoff, documentation and delivery rules](../00-governance/DOC-INDEX.md) |
| 47 | Implementation task requirements | [Handoff, documentation and delivery rules](../00-governance/DOC-INDEX.md) |
| 48 | Reusing code and ideas from existing projects | [OSS evidence and adaptation](../04-integrations/REFERENCE-IMPLEMENTATIONS.md) |
| 49 | Mandatory rules for evidence and implementation | [Evidence rules and staged delivery](../00-governance/CHANGE-CONTROL.md) |
| 50 | Dependency-ordered implementation plan | [Evidence rules and staged delivery](../00-governance/CHANGE-CONTROL.md) |
| 51 | Product non-goals | [Non-goals](../01-product/NON-GOALS.md) |
| 52 | Open decisions requiring explicit approval | [Open decisions and disposition](../00-governance/OPEN-QUESTIONS.md) |
| 53 | Product success criteria | [Success measures, traceability and overall scope](../01-product/RELEASE-SCOPE.md) |
| 54 | Traceability to the original concept | [Success measures, traceability and overall scope](../01-product/RELEASE-SCOPE.md) |
| 55 | Final formula | [Success measures, traceability and overall scope](../01-product/RELEASE-SCOPE.md) |

## First-release acceptance trace

Stage 0 does not assert product acceptance. Package IDs below are reserved for the Wave 4 task registry and connect acceptance tests to their primary implementation owner. Stage 0 fixture and verification evidence is collected separately.

| Acceptance ID | Feature IDs | Implementation package | Product evidence state |
| --- | --- | --- | --- |
| E2E-01 | REQ-01, REQ-04 | TASK-10-INTEGRATION | Pending product execution |
| E2E-02 | REQ-02, REQ-03, REQ-15 | TASK-03-GATEWAY | Pending product execution |
| E2E-03 | REQ-03, REQ-04, REQ-13 | TASK-03-GATEWAY | Pending product execution |
| E2E-04 | REQ-05 | TASK-04-COORDINATION | Pending product execution |
| E2E-05 | REQ-05 | TASK-04-COORDINATION | Pending product execution |
| E2E-06 | REQ-06, REQ-12 | TASK-04-COORDINATION | Pending product execution |
| E2E-07 | REQ-05, REQ-11 | TASK-05-RELIABILITY | Pending product execution |
| E2E-08 | REQ-09, REQ-11 | TASK-05-RELIABILITY | Pending product execution |
| E2E-09 | REQ-07, REQ-11 | TASK-05-RELIABILITY | Pending product execution |
| E2E-10 | REQ-11, REQ-12 | TASK-08-GIT-REVIEWS | Pending product execution |
| E2E-11 | REQ-04, REQ-07 | TASK-05-RELIABILITY | Pending product execution |
| E2E-12 | REQ-03, REQ-09, REQ-15 | TASK-02-IDENTITY | Pending product execution |
| E2E-13 | REQ-08 | TASK-06-KNOWLEDGE-ARTIFACTS | Pending product execution |
| E2E-14 | REQ-13 | TASK-07-USAGE | Pending product execution |
| E2E-15 | REQ-05, REQ-11, REQ-13 | TASK-07-USAGE | Pending product execution |
| E2E-16 | REQ-01, REQ-02, REQ-15 | TASK-02-IDENTITY | Pending product execution |
| E2E-17 | REQ-02, REQ-08, REQ-15 | TASK-06-KNOWLEDGE-ARTIFACTS | Pending product execution |
| E2E-18 | REQ-10, REQ-14 | TASK-08-GIT-REVIEWS | Pending product execution |
| E2E-19 | REQ-07, REQ-11, REQ-16 | TASK-05-RELIABILITY | Pending product execution |
| E2E-20 | REQ-09, REQ-11, REQ-16 | TASK-11-PRODUCTION-VALIDATION | Pending product execution |
| E2E-21 | REQ-05, REQ-14 | TASK-10-INTEGRATION | Pending product execution |
| E2E-22 | REQ-03, REQ-14 | TASK-09-HUMAN-UI | Pending product execution |
| E2E-23 | REQ-04, REQ-16 | TASK-10-INTEGRATION | Pending product execution |
| E2E-24 | REQ-09, REQ-16 | TASK-06-KNOWLEDGE-ARTIFACTS | Pending product execution |
| E2E-25 | REQ-13 | TASK-07-USAGE | Blocked on product path (OQ-007 product gates); Antigravity live windows observed Stage 0 only |
