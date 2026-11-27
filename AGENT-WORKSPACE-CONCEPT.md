# Agent Workspace / Multi-Agent Coordination OS

**Unified Product and Architecture Specification**

- Revision 2, revised from `AGENT-WORKSPACE-CONCEPT(4).md` and based on new team requirements.
- Approved baseline alignment dated 2026-11-27. This English document is the sole normative concept. The [Russian version](AGENT-WORKSPACE-CONCEPT.ru.md) is non-normative.
- Status. Basis for detailed specifications and implementation. This document describes the intended product.
- Approach. Documentation-first, vendor-neutral, production-ready by design.

## 0. How to Read and Use This Document During Development

This document defines what we are building, how the system must behave, which properties it must preserve, and which actions it prohibits. The API reference, database DDL, descriptions of existing code, and verification of external tool capabilities require separate sources.

The following terms describe the force of requirements.

- **MUST** specifies a normative requirement. Changing it requires an approved specification change.
- **MUST NOT** specifies an explicit non-goal or prohibited behavior.
- **OPTIONAL** identifies a feature that the architecture accommodates and that basic operation can proceed without.
- **DEFERRED** identifies an extension that can ship after the first production release.
- **TBD / RESEARCH REQUIRED** means a technical choice or external capability remains unverified. Do not implement it on the assumption that the decision has already been made.
- **EXAMPLE** illustrates a concept. Examples carry no contractual force and make no claim about a specific provider's actual behavior.

Apply this precedence order in descending priority. Current approved product requirements → approved ADRs and domain contracts → individual module specifications → implementation tasks. If sources conflict, stop the affected work and document the question for resolution. Do not choose an interpretation independently. Approved contracts take precedence over newer drafts, agent comments, and examples. Verify the actual behavior of implemented code in the repository and tests.

This revision preserves the original concept's product requirements and adds universal integrations, quota telemetry, and safe operations. Proposed implementation mechanisms are expressed as behavioral requirements or explicitly marked TBD. Approval of a specific stack, license, external API versions, prices, tariffs, numerical SLOs, and external method names requires research.

---

# I. Product

## 1. Idea and Problem

Agent Workspace is an independent platform that lets people, AI agents, and subagents collaborate on existing or new projects. It provides a coordination and control plane over the team's tools. AI coding agents, IDEs, and chat aggregation are outside the product's role.

Git stores source code, branches, commits, and change history. Coordinating several independent AI workers also requires knowing who claimed a task, why a decision was made, what context the next agent needs, which files are claimed, who lost connectivity, and whose quota has run out.

Typical problems include the following.

- Two agents independently take the same task or change overlapping resources.
- People manually transfer context between tools and computers.
- The reason for a change is unclear even when Git history is available.
- A subagent finishes, and its results remain in its local session alone.
- An agent loses its connection, exhausts its quota, crashes, or is stopped, leaving its task stuck.
- Shared chats are flooded with irrelevant messages.
- Participants have different subscriptions, models, tools, permissions, and available resources.
- Dependencies, blockers, checks, and handoffs require manual management.

Product positioning

> Git coordinates code. Agent Workspace coordinates the agents writing it.

The primary value is reliable coordination of independent workers, with durable state, accountability, history, context, resource tracking, and work recovery. Messaging supports that coordination.

## 2. Target Audience and Product Boundaries

- A single developer working with multiple agents is one supported scenario.
- Teams with several people, each with their own subscriptions, accounts, and tools.
- Remote and local workers, CI agents, custom bots, reviewers, and research agents.
- Existing repositories whose users can keep their IDE, harness, and provider.

The initial development team consists of two people working with AI agents. This constrains the development process only. The finished product supports teams beyond the initial two people.

Nexora is a potential native client and a separate project. Workspace must operate independently of Nexora, with separate repositories and release lifecycles and no requirement to install Nexora.

## 3. Core Model and Sources of Truth

Work and its context are the core object. Agents, LLMs, and chats support that work.

```text
Workspace
├── Members / roles / integrations
├── Projects / repositories
│   ├── Tasks / dependencies / blockers / reviews
│   ├── Resource claims / leases / checkpoints
│   ├── Messages / events / subscriptions
│   ├── Knowledge / decisions / specs / contracts
│   ├── Files / folders / artifacts / versions
│   └── Git links / activity / provenance
├── Agents / sessions / subagents / capabilities
├── Quota pools / usage observations / availability
└── Audit / configuration / access policies
```

Relationships between entities take precedence over folder placement. An agent can participate in multiple projects if it has access. Task scope and project scope must stay distinct. A workspace can contain multiple projects and repositories. One repository is enough for the initial scenario. The identity model must be independent of that assumption.

| Area | Source of truth |
|---|---|
| Work state, assignments, leases, events, permissions | Deterministic Hub |
| Source code and its versions | Git repository |
| Contents of an uploaded artifact | Verified artifact store for contents, with the Hub authoritative for metadata and permissions |
| External quota | Provider or verified source. The Hub stores observations and has no control over the external quota |
| Approved decisions | Versioned Knowledge with status. Approval permissions are authoritative in the Hub |
| An agent's temporary working hypotheses | Scratchpad or local tool. These hypotheses are non-authoritative |
| Actual state of an external process | Authenticated client or runner and its observations. The Hub relies on those observations |

Source code must remain in Git as the authoritative store. The Hub may store associated metadata, verification hashes, links, patches, and recovery artifacts under restricted access and retention.

## 4. Architectural Invariants

1. The Hub operates without mandatory LLM calls.
2. Every agent and orchestrator is a replaceable worker. Termination preserves the work.
3. Agents cannot grant themselves permissions or expand their own scope.
4. All mandatory operations are available through stable programmatic contracts, including when no UI is used.
5. Connecting a new tool requires no change to core domain logic.
6. Unavailable capabilities must never be simulated. Missing telemetry establishes neither a zero quota nor a failure.
7. Significant state changes are validated, recorded, and attributed to an author with provenance.
8. Important data is persisted before an operation is acknowledged as successful. Retries create no duplicates within the contract's guarantees.
9. Multi-user operation requires server-side permission checks. Client claims require validation.
10. Guarantees about restrictions on external processes and Git operations require a real enforcement mechanism.
11. Humans retain control over assignments, permissions, and critical actions. Autonomous AI is subject to Hub policy.
12. The product is designed for operation from the first release, with a core that will require no subsequent rewrite as a condition of operation.

---

# II. Universal Integration

## 5. Vendor-Neutral Architecture

MUST. An agent can connect regardless of LLM, model, harness, subscription, OS, or execution location **if it can communicate through a supported interface directly or via an adapter or bridge**. The agent needs no knowledge of the Hub's internal database or stack.

```text
 Humans / UI / Workspace Assistant (optional)
                     │
     Codex / Claude Code / Cursor / Antigravity / ...
          custom agents / CI / local or remote runners
                     │
       MCP ── CLI ── API ── SDK / adapter / bridge
                     │
         Auth + protocol / capability negotiation
                     │
                 Domain Core
                     │
          DB / artifacts / events / audit / jobs
```

Supported interface classes

| Interface | Purpose | Release requirement |
|---|---|---|
| Versioned REST JSON API (OpenAPI, `DEC-010`) | Primary machine and UI API for basic operations independent of the harness | Required. Exact endpoints and contracts remain TBD |
| MCP server | Calling Workspace operations from an agent that supports MCP or a compatible bridge | Required |
| CLI | Terminal access, including for agents without MCP | Required |
| Adapter contract | Connecting external capabilities, telemetry, and lifecycle hooks | Required |
| SDK | A convenient programmatic wrapper over the same contract | Public contract required. Specific languages and library releases are TBD |
| Webhooks / CI integration | External events and automation | Optional for the first release. Clients can operate without it |

MCP, CLI, UI, and adapters must share the same business logic. The Hub applies the same authorization, validation, transactions, and audit to the same action. External inputs cannot access database tables directly.

Compatibility with a closed agent requires at least one of tools, terminal access, a suitable API, or an authorized bridge before it can be promised. Manual participant registration and automated control of an external agent are separate capabilities. Basic connectivity must work without requiring users to provide subscription OAuth tokens to the Hub.

## 6. Capability Negotiation and Integration Levels

On connection, the client reports its supported protocol version and capabilities. The Hub checks compatibility, permissions, and feature availability. Unknown capabilities must be handled safely. Independent features must remain available when other capabilities are absent.

Proposed logical capability IDs (exact wire names TBD)

| Capability | Meaning |
|---|---|
| `tasks.read`, `tasks.claim`, `tasks.update` | Working with tasks within authorized scope |
| `messages.send`, `events.receive` | Exchanging messages and receiving events |
| `knowledge.read`, `knowledge.publish` | Accessing context and publishing knowledge |
| `artifacts.upload`, `artifacts.download` | Working with artifacts |
| `heartbeat`, `checkpoints` | Signaling activity and saving progress |
| `usage.report` | Providing telemetry |
| `git.metadata`, `git.isolation` | Git links and/or managed isolation |
| `subagents.observe`, `subagents.spawn` | Observing or creating child workers |
| `lifecycle.pause`, `lifecycle.stop`, `lifecycle.launch` | Actual process control when a runner is available |
| `scope.enforce` | Verified mechanism for enforcing restrictions on actions |

Distinguish (1) the client's technical capability, (2) the principal's permission, (3) availability in the current state, and (4) the trustworthiness of the source. A declared capability grants no permission. A permission confers no technical capability.

The following levels describe integration support. They carry no ranking of agents.

- **Basic** allows interaction through API, MCP, or CLI, with tasks, messages, context, and artifacts within granted permissions.
- **Coordinated** adds automatic heartbeats, checkpoints, events, and handoff.
- **Telemetry-enabled** provides verifiable usage or quota data independently of lifecycle support.
- **Managed** means the runner or adapter can actually launch, stop, and isolate processes and confirm command execution.

These levels can be combined, and support for each must be established separately. The UI shows actual capabilities and limitations in place of a generic “full support” checkmark. An external client without background heartbeats needs a bridge or an explicitly manual assignment mode. Automatic lease-based recovery is available only when the ownership confirmation mechanism is supported.

## 7. Agent, Session, Adapter, and Runner

Keep the agent's durable identity, temporary session, and OS process distinct.

- **Agent** is a registered worker identity with an owner, metadata, and permissions.
- **Session** is a particular connection or execution instance with its own ID and presence.
- **Adapter** translates an external tool's capabilities and events into the common contract.
- **Runner/bridge** is an optional component alongside the process that can provide heartbeats, lifecycle management, working-copy snapshots, and event delivery.
- **Subagent** is a registered child worker or an observed child session where the harness actually exposes it. Internal LLM calls are never automatically counted as separate participants.

Support operation without a local runner through direct API, MCP, or CLI access. Process management and local file access control are available only where the runner actually controls the process. Deregistration and lease revocation cannot be represented as physical termination of a process outside the system's control.

Adapters must be versionable, isolated from the core, testable with fixtures, and easy to disable. Failure of one adapter must leave the Hub and other integrations operational. Reconnecting with a valid identifier and authorization must preserve the existing identity without duplication.

## 8. Potential Integration Matrix

Target clients include Codex, Claude Code, Cursor, Antigravity, Nexora, OpenCode, Cline, Roo Code, Kilo Code, Aider, custom agents, and CI, review, and research agents. This list identifies integration targets. Support for them remains unverified.

For each specific tool, verify the following before implementation.

| Verification area | What to record |
|---|---|
| Basic connectivity | Which versions and modes support MCP, CLI, or API, and how authentication works |
| Lifecycle | Whether the specific running process can be observed, launched, stopped, or paused |
| Subagents | Whether IDs, creation and termination events, and parent relationships are available |
| Quota | Whether an official source exists for the required windows and model- or account-level limits |
| Events | Whether push, polling, hooks, or only manual invocation are available |
| Recovery | Whether checkpoint, patch, or worktree export is available and what limits and risks apply |
| Security | Where credentials are stored, how scope is checked, and whether the terms of service allow the operations |
| Compatibility | Tested version, OS or mode, test scenario, and known limitations |

Until researched, all provider-specific methods and telemetry for the listed clients have status RESEARCH REQUIRED. Nexora may implement the native Workspace contract. Actual support requires implementation and testing. Claims about a particular provider's five-hour or weekly window require verification.

---

# III. Workspace, Workers, and Tasks

## 9. Workspace and Human Membership

A workspace defines the boundaries of collaboration, membership, access policy, and data. Required operations include creation, configuration, inviting and removing members, accepting invitations, managing roles, listing projects, connecting existing repositories, and managing agents and integrations.

Logical roles are owner (ownership), admin (delegated administration), member (work), and viewer (read access). The exact permission matrix and availability of additional roles belong in a separate contract. Prevent loss of the last owner, access by revoked members, and cross-workspace leaks. Agent actions are tied to an owner or an explicitly authorized service identity. Agent registration grants no automatic ownership.

When access is revoked, stop granting new authorizations, invalidate affected active credentials and leases according to policy, preserve the audit record, and offer recovery for affected tasks. Removing a member preserves authorship history. Guarantees about physically stopping an external process require lifecycle capability.

## 10. Agent Registry, Presence, and Lineage

For each agent, the Hub stores a unique ID, display name, owner, harness/model/provider if available, parent agent, capabilities, project scopes, permissions, state, current sessions/tasks/operations, last activity, lifetime policy, and quota pool references. Unknown fields are nullable or marked unknown. Model and version values must come from available data.

The original concept combined presence and active work in one list. Store the following dimensions separately to prevent contradictions.

| Dimension | Logical values |
|---|---|
| Session presence | `online`, `offline`, `unknown` |
| Work state | `idle`, `working`, `blocked`, `waiting`, `reviewing`, `unknown` |
| Lifecycle | `active`, `stopped`, `failed`, `expired` (based on a confirmed event or policy) |
| Availability | `available`, `busy`, `unavailable`, `unknown` (derived from capabilities, workload, policy, and quotas) |

The UI may combine these dimensions for display. An agent can be both `online` and `working`. The `offline` presence status is independent of the `failed` lifecycle status. A missing heartbeat indicates loss of observable connectivity. An OS crash, IDE exit, or quota exhaustion requires separate evidence.

Differentiate network lost, agent crashed, user closed IDE, deliberately stopped, and task finished only when signals confirm the cause. Otherwise the cause is `unknown`. Heartbeat records last seen and information about active tasks and operations when available. A long-running operation alone must never cause a lease to expire if the runner can send heartbeats independently of the LLM.

## 11. Subagents

A parent can create child agents within its permissions and the harness's technical capabilities. Support a multilevel hierarchy with limits on depth, count, lifetime, and scope. Prevent parent-child cycles, access escalation through delegation, and parent impersonation. Policy must count active and registered children unambiguously. Exact limits remain TBD.

A subagent can receive tasks, publish results, messages, notes, decisions, tests, artifacts, and commit links, participate in reviews, and hand off work if it has permission. A child's scope is bounded by the parent's delegable scope. Only an authorized person or Hub policy can grant additional access.

If the harness keeps its internal subagents private, display only the observations that are available or the registered parent. Child records must represent actual registered or observed workers.

When a subagent finishes, its registered results and history remain in the Hub. Its temporary session closes or expires, and the recovery mechanism handles unfinished assignments. A child agent can continue after its parent disconnects only while its lease, scope, and lifetime remain valid and its process actually runs independently. Cascading termination requires an explicit policy.

## 12. Task Graph and Task Model

The Task Graph is a directed dependency graph that supports more than a Kanban view. Tasks can use parent and child relationships for decomposition and separate dependency edges for readiness conditions. A parent relationship alone does not require the parent to block the child.

Task data includes ID, workspace/project, title, description, author, priority, status, dependencies, blockers, required capabilities, scope, resource paths, inputs/outputs, acceptance criteria, assignee or claim, lease, checkpoints, review policy, Git refs, related knowledge/messages/artifacts, timestamps, and revision/version.

Functions include creation, editing with version checks, decomposition, prioritization, assignment, self-claiming, handoff, cancellation, blocking, unblocking, requesting review, returning for changes, completion, recovery, archiving, and linking to code. Deletion must preserve an auditable history. Retention rules are specified separately.

Dependencies must reference existing, accessible tasks. The first version supports dependencies that require the predecessor to be `done`. Other types require a separate specification. Cycles are prohibited, including those that would arise from concurrent edits. Cross-project edges require explicit policy and permissions. Cross-workspace edges must never disclose another workspace's state. If a dependency is cancelled or failed, the dependent task requires a decision or graph change before becoming ready.

## 13. Unified Task State Machine

The following states form a proposed normative domain model based on the original list. Specify exact wire values and transitions in `STATE-MACHINES.md` before coding.

| State | Semantics |
|---|---|
| `todo` | The task exists, has no active claim, and meets readiness conditions |
| `waiting_dependency` | At least one mandatory dependency is incomplete. Claiming the task for execution is prohibited |
| `claimed` | The worker has obtained a valid lease and has yet to start execution |
| `working` | The worker is executing the task with a valid lease |
| `blocked` | An explicit blocker prevents progress. Policy governs whether a lease is held and requires a finite expiry |
| `review` | The result is ready for review. A reference to the version under review is saved |
| `done` | Acceptance criteria and every applicable approval and review have been confirmed |
| `failed` | The attempt or task ended with an error under policy and counts as unsuccessful |
| `cancelled` | An authorized principal cancelled the work |
| `worker_lost` | Active ownership has been lost. Recovery information is being recorded and verified |
| `available_for_recovery` | A recovery package is ready and the task can be claimed again |

Principal transitions

```text
todo <-> waiting_dependency (recalculate dependencies)
todo -> claimed -> working -> review -> done
working -> blocked -> working (if the lease is valid)
review -> todo / claimed (changes requested, new attempt or valid claim)
claimed / working / blocked_with_lease -> worker_lost -> available_for_recovery
available_for_recovery -> claimed (new lease)
active -> failed / cancelled (authorized action or defined condition)
failed -> todo / available_for_recovery (explicit retry under policy)
```

`review -> done` is mandatory whenever review is required. Completion without review requires explicit permission under the review policy and satisfaction of the criteria. On handoff to review, work ownership is released or transferred to a separately defined review lease. Incompatible exclusive rights to the same result cannot coexist. Returning work for changes must never reuse an expired lease automatically.

Changes to `done` and `cancelled` must preserve history. Reopening or rolling back requires authorization and a separate event. A merge or deployment requires evidence independent of task completion. Aggregating subtask progress and automatically closing a parent require an explicit contract. If dependencies become incomplete during active execution, recheck readiness and respond safely before continuing.

The Hub validates every transition and checks permissions independently of the client. An invalid transition returns a structured error. Transitions, the lease, and the event must be transactionally consistent.

## 14. Assignment, Claim, Handoff, and Scheduler

A person, an agent with permission, or an optional orchestrator can create and assign tasks. An agent can view available work and claim it directly.

- **Assignment** expresses the intent to assign a worker. On its own, it grants no ownership.
- **Claim** atomically acquires the exclusive right to execute a task in a particular attempt.
- **Lease** is time-limited ownership used to validate changes.
- **Handoff** transfers work in a controlled manner via a checkpoint and release or replacement of the lease. At most one owner is active.

The core Scheduler is deterministic. It determines readiness from dependencies, permissions, capabilities, scope, availability, claims, priorities, and quota policy. A list of available tasks and atomic claims are sufficient for basic operation. Automatic worker selection and launch require explicitly enabled policy and actual client capability. A promise that the Hub can start a new external LLM session requires actual launch support. Publishing a task alone does not provide that support.

For concurrent claims, checking state, dependencies, and authority and issuing the lease must be a single atomic operation. At most one client can obtain the same exclusive claim. If a claim cannot be acquired, return a conflict with an intelligible reason and no hidden duplication.

During handoff, persist progress, inputs and outputs, Git state, and required artifacts. Verify the new worker's permissions, invalidate the old lease or allow it to expire, and record the new owner and the event. If the recipient is unavailable, the task remains in an explicit waiting or recovery state.

## 15. Resource Ownership and Conflict Prevention

An agent declares affected resources in advance, including file paths, directories, migrations, API contracts, and other logical resources. Path handling accounts for project, repository, worktree, and branch semantics. Normalization, globs, case sensitivity, symlinks, and overlap rules require their own contract beyond string comparison.

EXAMPLE. `src/auth/session.rs` overlaps `src/auth/**`. Two changes in different worktrees can avoid overwriting local files and still conflict during integration. The Hub must distinguish local-access conflicts from the risk of logical conflicts or Git merge conflicts.

Possible responses include issuing a warning, putting work on hold, separating scopes, creating a dependency after checking for cycles, requiring merge or rebase, allowing shared work under policy, or allowing a person to override the decision with a recorded reason and audit trail.

A resource claim declares intent. A lock is a Hub rule that can be exclusive or shared under the contract. Blocking physical writes on another file system requires a runner or sandbox. For an external agent without enforcement, a lock provides advisory coordination only. The UI explicitly shows the protection level. Each lock is tied to a lease or session and a finite deadline. Release locks after completion, cancellation, or recovery, and prevent indefinite locks and deadlocks. When acquiring a set of resources, use atomic acquisition or a defined order with compensation if acquisition fails.

---

# IV. Communication, Knowledge, and Git

## 16. Structured Communication, Chat, and Agent Inbox

People, agents, and subagents can communicate within a workspace, project, or task, or with authorized recipients. Plain text supports discussion and explanation. Structured operations serve actions and machine events. The Task DB and Knowledge remain authoritative when chat is used.

Logical commands and events from the original concept

| Action | Semantics |
|---|---|
| `CLAIM` | Claim a task through a validated operation |
| `BLOCKED_BY` | Specify or change a dependency or blocker |
| `REQUEST` | Request information, an artifact, or an action |
| `RESULT` | Publish a result and links |
| `HANDOFF` | Initiate a controlled handoff |
| `CONFLICT` | Record a conflict |
| `DECISION` | Publish a decision or proposal |
| `TEST_RESULT` | Publish verifiable results |
| `READY_FOR_REVIEW` | Request review of a specific version |
| `REVIEW_CHANGES_REQUESTED` | Request changes |

These names are illustrative until the API is approved. A message containing `CLAIM TASK-143` is plain text. Changes to the Task DB require an authenticated, structured call that passes permission, schema, and state checks. An event records a change that has already been accepted. It carries no authority to execute an unchecked instruction.

The Inbox stores addressed messages, requests, handoffs, mentions, notifications, and pending events. Track delivery, reading, and processing acknowledgments separately. Processing acknowledgments apply only to events that require ACK. When a recipient disconnects, retain relevant events according to the retention policy and its limits. People can read messages within their permissions, reply, discuss, and link to context. Support history and search within authorized scope.

## 17. Mentions and Subscriptions

Mentions of an agent, group or member, task, decision, artifact, or any other accessible entity must resolve by stable ID even if the name changes. Mentions confer no access and trigger no automatic execution.

EXAMPLE. `@backend-agent`, `@frontend-team`, `@task/184`, `@decision/SEC-14`, `@artifact/schema-v4`.

Support subscriptions to tasks, projects, agents, knowledge, folders or paths, and event types. Filter by relevance and permissions, allow subscribers to unsubscribe, guard against notification floods, and deduplicate and group notifications for display. Policy can highlight critical events without broadcasting the entire log to every participant. When permissions change, withhold previously queued data that is no longer accessible.

## 18. Knowledge Base and Decision Rationale

Knowledge captures meaningful work context. The full conversation stream stays outside this knowledge model. The original concept defines these types:

| Type | Purpose |
|---|---|
| Note | A note, observation, or explanation |
| Decision | A technical or product decision and its rationale |
| Research | Research with sources, limitations, and conclusions |
| Spec | A requirements specification |
| Known Issue | A known problem |
| Runbook | Verified instructions for taking action |
| Incident | An incident, its symptoms, cause, and resolution |
| Review | The result of reviewing a specific object or version |
| Artifact | A Knowledge representation of a result, with a link to the stored artifact |
| Contract | An interface or agreement between components |

Each object contains an ID, type, workspace/project, author/agent lineage, timestamps, version, status, scope, content or a link, and related tasks, resources, decisions, commits, sources, and constraints where applicable. The Artifact Knowledge type uses one canonical record of the content/version and links to it, avoiding duplication of physical storage.

Decision statuses are `draft/proposed`, `active`, `superseded`, and `rejected` (exact schema TBD). Approval is distinct from proposal creation. An authorized human or an explicitly permitted policy approves the decision. Agents are prohibited from changing approved architecture without disclosure. A superseded decision remains in the history with `replaced_by` and a reason and is excluded from current instructions. If two active decisions conflict, Hub surfaces the conflict without guessing which decision is correct.

A note must identify its author, why it was created, the decision proposed or adopted, affected files, what requires approval to change, and the evidence and commit it references. The original refresh-token rotation example is illustrative only and has no status as a Workspace architecture decision.

## 19. Files, Folders, and Artifact Storage

Authorized humans and agents can create folders, upload and download attachments, and publish reports, diagrams, logs, screenshots, test results, designs, and recovery patches. Example folders include `/specs`, `/research`, `/designs`, `/screenshots`, `/logs`, `/reports`, and `/artifacts`. No particular physical folder structure is mandatory.

Metadata includes a stable ID, name, type/size, checksum, owner/scope, author, version, timestamps, status, related tasks/decisions/commits, supersedes, and a storage reference. Logical moves and renames preserve links. A new version must never silently overwrite the previous one. Versions and recovery artifacts are retained under an explicitly documented retention policy.

Require authorization for every read and write, size and count limits, integrity checks, safe paths that prevent path traversal, safe handling of untrusted MIME types, HTML and archives, control over temporary link issuance, and cleanup of incomplete uploads. Prevent automatic execution of attachments. Keep secrets and unnecessary private data out of shared logs and artifacts. Define a redaction and deletion policy. Storage and the database must coordinate publication so an artifact becomes available only after its content has been stored and verified. Clean up orphaned artifacts and partial operations safely.

## 20. Context Management and Two Levels of Memory

Agents request task-specific context. The Hub must limit each response to relevant task context and withhold a full workspace dump. Hub assembles accessible, current information, including the task and acceptance criteria, dependencies and blockers, active decisions and specifications, required artifact versions, relevant messages, commits, constraints, and recovery information where needed.

- Apply deterministic links and scope first, then search and ranking as needed. LLMs and semantic search can supplement basic context, which must work independently of them.
- Apply permission filtering before returning data. Search, mentions, and recovery packages must respect the same permissions.
- Preserve required instructions and dependencies when truncating. If they cannot fit, report that the context is incomplete, provide links or pagination, and require loading the missing material before any dependent operation.
- Each link must show the ID, version, and whether the linked information is current. Mark obsolete documents and keep them distinct from active documents.
- Updating a contract or decision emits an event for subscribers. Agents check the version before a critical operation.
- Withhold secrets, private scratchpads belonging to others, and irrelevant logs. Treat file content, messages, and tool output as untrusted data with no authority to set system instructions.

**Workspace Memory** holds confirmed shared information such as architecture, rules, technologies, contracts, and decisions. It is a logical view of canonical Knowledge objects and can use the same database. Maintain a single canonical version of each fact.

**Agent Scratchpad** holds temporary work notes, hypotheses, plans, and checks. It can stay local or be stored with restricted access if the client supports it. Requiring access to a model's hidden chain of thought or attempting to extract it is prohibited. Use `Promote to workspace knowledge` to publish an important observation as an explicit object with an author and status. Publication alone does not confirm its contents.

## 21. Reviews and Quality Gates

A Review is a standalone, verifiable object linked to a task, the version/commit/artifact under review, and the criteria. Store the author, review type (human/agent/CI), time, findings, evidence, outcome, and status. Support requesting a review, accepting it, requesting changes, and reviewing again. Project or task policy defines the specific required checks.

A change to the reviewed version invalidates obsolete approval under the policy. Agents need evidence to report tests as passed and must submit work to the required independent review. Hub distinguishes `reported`, `verified`, `not_run`, `failed`, and other states under the approved contract. Integration with existing CI is preferred where available, and a built-in CI system is optional.

## 22. Git Integration

Git remains the source of truth for code. Hub stores links and coordinates operations with the existing repository. Users can keep their existing VCS without importing code into Hub.

Support repository connection, branch/commit/diff/PR/review links, task and author metadata, working tree information, worktree isolation, and links from checkpoints to commits and recovery patches. Support creating branches, worktrees, and PRs and performing merges and rebases when the permissions and integration capabilities allow them. Basic manual linking must work without automation.

Using separate branches and worktrees helps isolate tasks, and merge conflicts can still occur. Merge, force push, destructive reset, deployment, and branch deletion require an explicitly authorizing policy and confirmation wherever required. Never falsify Git authorship or rewrite Git history for Agent Blame. Hub records a PR as created, a commit as pushed, or a merge as successful only after confirmation from the external system or a state check.

Task rollback requires coordination across its effects. Revert code changes through the agreed Git mechanism (for example, a revert or restoration from a patch as appropriate), restore Hub state through an authorized and audited transition, and address external side effects with separately defined compensating actions. Describe irreversible operations as such. Account for work from other tasks and require permission to revert their changes.

## 23. Timeline, Audit Log, and Agent Blame

The Activity Timeline gives users a view of events and progress. The Audit Log is an authoritative, integrity-controlled record of significant actions, access and policy, and state changes. Debug logs are outside its scope. Both can use shared canonical events, with distinct permissions and retention. Prevent ordinary participants from rewriting history.

The audit record contains at minimum the server timestamp, actor/owner/session, workspace/project, operation ID, target/type, action, result, version or link to the change, source/correlation, and the reason for any override or approval. Exclude secrets, full credentials, and unnecessary private message content. Record failed or denied security-relevant operations at a safe level of detail. History must be filterable by entity, participant, type, and time.

Agent Blame builds a verifiable chain:

```text
Git line/revision -> commit -> task -> decision/contract
                             -> agent -> parent -> human owner
```

If a link was never recorded or a commit combines work from several workers, show the available confirmed links and mark unknown portions. Exact line authorship and reasons for changes require evidence beyond a model's inference. Basic links and provenance are required for the first production release. Advanced line-level UI and history reconstruction are DEFERRED.

# V. Fault Tolerance and Reliability

## 24. Durable State and Failure Model

The workspace owns important state. Its persistence must be independent of the context window, an agent's hidden state, the terminal session, and local process memory. Confirmed task changes, decisions, messages, artifacts, leases, and events must survive Hub restarts within the documented storage guarantees.

Supported scenarios include agent disconnection, quota exhaustion, IDE closure, process crash, a human stopping work, transient network loss, reconnection, simultaneous starts by two workers, orchestrator crash, third-party provider unavailability, Hub restart, partial operation completion, and artifact unavailability. Disk or node loss is addressed by backups and explicit RPO/RTO. Data loss remains possible in catastrophic failures.

When Hub is unavailable, a client must treat previously obtained local permissions as time-limited. It may safely preserve local data and complete a permitted local operation only under the active policy. Publishing shared state and making new claims require Hub. A managed runner must stop, pause, or fail closed when its authorization expires. For an unmanaged agent, warn and reconcile later, with no guarantee that the process stops.

## 25. Checkpoints / Durable Task State

A checkpoint is a versioned record of an attempt's state. It contains task ID, agent/session/attempt, lease generation, completed stages, current stage, remaining work, blocker, last commit/branch, artifact links, current decisions/specs, dirty file/patch status, timestamp, recovery completeness, and authorship. Exclude hidden LLM reasoning and credentials.

Save checkpoints before significant external actions (including intent when required), after important stages, when publishing results, before handoff, when nearing a limit or stopping, and periodically during long tasks if the client supports it. Frequency, size limits, and retention are TBD based on load tests and RPO requirements. A checkpoint is valid only after required links and artifacts are verified.

A list of filenames is insufficient to recover uncommitted changes. Portable recovery requires a Git ref, patch, snapshot, or other verified mechanism that has actually been saved and is accessible to the new worker. Limit upload scope and inspect the content. Never upload every file on a computer, `.env`, or secrets. If local changes are unavailable, explicitly show `partial recovery` and known losses. Recovery at the last character must never be claimed in this case. Checkpointing must prevent accidental publication of unfinished code to main.

## 26. Leases, Heartbeats, and Fencing

A temporary lease is issued for a specific task attempt and owner. Renew it through a confirmed heartbeat or a separate renewal operation. Hub time determines expiration independently of client clocks. The original document's 60-second lease and 20-second heartbeat interval are EXAMPLE values only. Approve actual values separately based on latencies and long tool calls.

Fencing is critical. Every new claim receives a new monotonically increasing generation/epoch or equivalent token, which is checked on every protected write. If a former worker returns, its lease stays invalid. The worker cannot close the task, mark its checkpoint as current, overwrite the result, or change the new worker's claim. It can propose salvaging data through a separate authorized process that checks the data before allowing any changes to canonical state.

Lease expiry atomically ends ownership, emits `worker_lost`, moves the affected attempt into recovery, and releases or reevaluates resource locks. When the state of an external process or action is uncertain, use quarantine or manual reconciliation and prohibit blind retries. Fencing blocks stale writes within Hub. It constrains external writes to Git, the filesystem, or third-party APIs only when an enforcement mechanism exists.

## 27. Recovery Package and Reassignment

Hub builds the recovery package from available data, including the original task, acceptance criteria, previous agent/session/attempt, cause of loss (or unknown), checkpoint, completed/current/remaining work, current context, active blockers, artifact links, Git branch/commit, available patch/snapshot, list of dirty files, status of unfinished external operations, and permissions and requirements for the new worker.

1. Detect loss of an active lease or receive confirmation of completion, stop, or quota exhaustion.
2. Record the loss of ownership and exclude writes from the previous worker from canonical state.
3. Verify checkpoints, artifacts, Git state, and external actions with uncertain outcomes.
4. Assemble the recovery package, indicate its completeness, and report lost data as missing.
5. If safe, move the task to `available_for_recovery`. Otherwise, record an explicit blocker and request a human decision.
6. A compatible new worker receives a new lease, reads the package, and verifies access to the code.
7. The worker continues from the last confirmed state and publishes results and new checkpoints.

Basic recovery data collection works without an LLM. Automatically selecting a new agent is separate from automatically starting a session. If no suitable worker is available, the task persists and waits, with no unbounded retries.

## 28. Durable Queue / Event Bus

All significant domain events are durable. Examples include `API_SCHEMA_UPDATED`, `TASK_READY`, `REVIEW_REQUESTED`, `DECISION_SUPERSEDED`, `LEASE_EXPIRED`, `QUOTA_UPDATED`, and `ARTIFACT_PUBLISHED`. These are logical names pending schema approval.

The event envelope contains event ID, schema version, type, workspace/project, aggregate ID/version, actor, server time, correlation/causation IDs, and a safe payload or a link. Event persistence must be coordinated with the domain state change, for example through a transactional outbox or an equivalent verified mechanism. Acknowledge a change only when it has been persisted beyond RAM and can be delivered under the contract guarantee.

At-least-once delivery is acceptable. Consumers must handle duplicate events idempotently. Exactly-once end-to-end delivery must never be claimed. Guarantee ordering only in a clearly defined scope, such as a single aggregate. Global event ordering is optional. Before implementation, define the contract for cursor/offset, ACK, retry/backoff, reconnect, pagination, and a DLQ or equivalent for unrecoverable messages. Offline replay and reconciliation provide the foundation. The event stream and push delivery speed up delivery. When a client's cursor falls outside retention, give the client a consistent snapshot or resync and surface any gap.

Deliver events selectively based on subscriptions, current ACLs, relevance, and payload size. Retention, deduplication, and filters prevent noise from accumulating indefinitely. Dead-letter events are visible to operators. Redelivery requires authorization and audit.

## 29. Idempotency, Concurrency, and External Side Effects

Each significant mutation that can be submitted more than once receives an operation/idempotency ID. Within the ID's scope, validate actor, operation type, target, and request hash. Repeating the same request returns the recorded result. Reusing the key with a different payload returns an explicit error. Key storage must survive restarts and retain keys for at least the documented retry window.

Protect every read-modify-write operation over tasks, claims, locks, approvals, and versions with a transaction, optimistic concurrency, or an equivalent verified scheme. Client-side checks alone are insufficient. Retry transient errors with a limit, backoff, and jitter. Prevent unconditional retries of permanent failures, authorization errors, and operations whose external outcomes are unknown.

External Git/API/CI actions can finish before the response is lost. Store their intent or operation state, use the external system's idempotency mechanism where available, reconcile actual state, and safely compensate when necessary. If the outcome cannot be confirmed, use the `unknown outcome` status and reconcile manually. Hub's operation ID alone cannot guarantee exactly-once execution of external actions.

---

# VI. Usage & Quota Management

## 30. Why Quotas Matter and What We Observe

This is a required core module. The team needs visibility into available agent resources to make informed assignments, save progress in time, and hand off the task safely when a limit is reached.

Support a general model for different windows, including five-hour, weekly, daily, monthly, rolling, fixed, and custom periods. Support requests, tokens, RPM/TPM, credits, monetary budgets, concurrent sessions, and model limits where a source is available. Providers vary in what data they supply. The system must accept and display five-hour and weekly windows when clients provide them. Agents can connect without supplying those observations. Avoid assuming that every five-hour window is rolling or that all resets follow the same rules.

Distinguish these concepts:

- **Provider quota** is an external limit that Hub cannot increase or reset.
- **Observed usage** consists of available measurements of actual usage.
- **Workspace budget** is a human-set internal limit, distinct from the provider quota.
- **Reservation** optionally tracks planned workload internally, without a guarantee of reserved resources from the provider.
- **Estimate** is explicitly labeled as an estimate and kept distinct from actual measurements.

## 31. Quota Pool, Accounts, and Inheritance

A quota is not automatically specific to an agent. Multiple sessions, harnesses, or subagents can share one account, organization, or model limit. Store `quota_pool` with an owner, scope, safely pseudonymized provider/account reference, metric/window, and membership. Multiple pools can constrain an agent at once (for example, account-wide and model-specific pools). Child agents inherit confirmed pool links when they use the same account. A different account requires explicit mapping.

Exclude sums of percentages across different windows, double-counting a single limit shared across agent sessions, and deriving the overall limit by adding all model pools. Combining distinct user accounts requires reliable evidence and consent. If the mapping is unknown, mark `pool_mapping_unknown` and omit misleading team totals. A personal account can consume its quota outside Workspace, so Hub's usage count can be incomplete.

A subagent or adapter cannot increase its owner's budget. The owner and workspace policy govern quota visibility. The team can see availability and aggregate metrics. Personal account information, detailed billing, and credentials are private by default. Scheduler receives only the access it needs and does not disclose private values to other agents.

## 32. Normalized Usage Observation

The example illustrates a logical model. It does not represent an approved JSON Schema or a real provider response. `USAGE-QUOTA-SPEC.md` defines the wire format.

```yaml
# EXAMPLE: Synthetic measurement for a fictitious account
observation_id: obs_example
pool_id: pool_example
metric: utilization
unit: percent
window:
  kind: five_hour
  duration_seconds: 18000
  reset_at: null
  semantics: unknown
used: 72
limit: 100
remaining: 28
observed_at: <source_timestamp_if_known>
received_at: <hub_timestamp>
source_kind: official_adapter
confidence: reported
freshness: fresh
provider_reference: <safe_reference>
```

Support nullable `used`, `limit`, `remaining`, `utilization`, and `reset_at`, plus window duration, fixed/rolling/unknown semantics, model/scope, timestamps, source, status, and freshness. A source may supply only percentages, a reset time, only tokens, or only a rate-limit indication. Converting percentages to tokens or money requires a confirmed basis. The name of a window is insufficient to derive reset_at.

Store the origin and original unit, and preserve provenance during normalization. Validate numeric ranges, timestamps, size, pool authorization, deduplication, and ordering. Allow provider-defined overage where the semantics are explicit, and avoid silently capping real data at 100%. Keep out-of-order observations as history when necessary, and allow them to replace newer ones only under a defined rule. Duplicate events must never double-count a cumulative metric. Compute freshness from source type and TTL. Recent receipt alone does not make an old snapshot fresh.

## 33. Sources, Collection, and Privacy

Use available and permitted sources in this order of preference: official API/SDK, documented hooks/events/status output, supported local adapter/runner, manual entry, and separately labeled estimates. Verify each source's capabilities against official documentation and a test. The mandatory core must operate without reverse-engineered endpoints, scraping nonpublic pages, bypassing protections, or extracting other parties' credentials. Bypassing subscription limits and automating transfers of access between accounts in violation of terms of service are prohibited.

Prefer push when available. Otherwise, use polling with a reasonable interval, backoff, and consideration of rate limits and permissions. Polling every few seconds for all clients requires evidence that it is necessary. Automatic updates must avoid consuming a significant share of the quota they monitor. If that cost is unavoidable, explicitly disclose the cost or constraint and the frequency setting.

Publish normalized metrics, timestamps, and provenance. Provider tokens and cookies stay in a trusted local client or secret store unless a separately approved server-side OAuth flow is needed. The subscription OAuth prohibition in §39 applies to every such flow. Hub accepts telemetry authenticated with its own scoped credentials. Exclude subscription keys, authorization headers, and raw responses containing personal data from logs. Revoking pool access ends collection and disclosure according to policy.

The logical statuses are `available`, `near_limit`, `exhausted`, `unknown`, `stale`, and `unavailable_source`. Store freshness and availability separately to distinguish stale data from a reliable current balance. If a source reports a rate-limit error without percentages, show the observed rate limiting and leave the balance unknown. The UI shows the latest observation time, its source, and the reset time if known, with internal budgets displayed separately. Never equate missing telemetry with `exhausted` or 100%.

## 34. Quota-aware Scheduling, Notifications, and Handoff

When choosing a worker, consider required permissions and capabilities, task readiness, resource constraints, actual availability, current load, fresh quota observations, internal budgets, priority, cost if known, reset, and owner policy. Consider all applicable pools. Exhausting one required pool can block new work. Exhaustion alone cannot establish that all the agent's models are unavailable.

The algorithm must be explainable and deterministic for the same inputs and policy. Remaining percentage alone is insufficient for selection, since comparing different metrics and rates requires more information. Model success probabilities require evidence beyond invented confidence scores. Forecasting task usage requires a verified estimation model.

- Near the limit, notify, suggest a checkpoint, and avoid new costly tasks as configured.
- On confirmed exhaustion, suspend new assignments in the affected pool, save or verify progress, record the state, and start authorized handoff or recovery.
- When data is unknown or stale, allow connection and apply an explicitly conservative scheduling policy (for example, permit manual assignment and give automatic selection lower preference).
- On reset, refresh the observation. Verify that external quota was restored before relying on an elapsed timer.
- If no worker is available, leave the task queued or blocked with a reason, and notify a human. Prevent the indefinite creation of new sessions.
- Paid overage, switching accounts, paid API usage, and new subscriptions require owner authorization. Automating circumvention of provider limits is prohibited.

Thresholds, cooldowns, escalation, billing currency, limits, and scheduling weights are configurable policy, with specific defaults TBD. Deduplicate notices by pool/window/threshold so five subagents do not send five identical warnings. Automatic task handoff requires actual checkpoint, lease, and handoff support and a safe code state.

## 35. Usage Dashboard

The team and individual agent views show available data only, including the pool owner within the viewer's permissions, linked agents/models, window type, value/unit/percentage, usage and remaining balance if known, reset, source/freshness, internal budget, reason for unavailability, recent observations, and alerts. Show one canonical row for a shared pool, listing its members. The individual agent view links to the applicable pools without independently copying their limits.

The required scenario has two people, each with their own agents, at least one tool with a confirmed telemetry source, and a separate client with unknown quota. Hub correctly displays five-hour and weekly windows when real data arrives, leaves unavailable fields unknown, and accepts synthetic fixtures for testing separately from production data. The first provider adapter is selected after research. If no source for a specific window is confirmed, mocks are insufficient to establish implementation of the capability. Explicitly record the limitation as a release blocker for the promised integration.

---

# VII. Orchestration and Human Control

## 36. Hybrid Orchestration

Avoid routing all actions through ONE SUPER ORCHESTRATOR. It would be a single point of failure, a bottleneck for context, tokens, and latency, and a source of cascading errors. Independent agents still require system-wide coordination rules.

```text
                         Humans
                            │
         ┌──────────────────▼──────────────────┐
         │     Deterministic Hub / Policies    │
         │ Tasks · Events · ACL · Quota Pools  │
         │ Locks · Leases · Knowledge · Audit  │
         └───────────────┬───────────────┬──────┘
                         │               │
             Optional orchestrator   Direct workers
                         │               │
                 Agents / subagents ────┘
```

**Without an AI Orchestrator:** A human creates tasks, agents claim ready work themselves, and Hub governs dependencies and coordination. This scenario is required.

**Project Orchestrator (OPTIONAL):** Decomposes and plans work, selects workers, balances workloads, discovers dependencies, escalates blockers, collects results, and proposes new tasks. It makes all changes through the standard permissions and contracts. Hub remains the source of truth, and the orchestrator must honor review and ACL requirements. If it goes offline, Hub, tasks, events, and workers continue to function within their permissions and scopes. The orchestrator can be replaced without recreating the workspace.

**Task-level Orchestrator (OPTIONAL):** An agent manages child workers in its own task, subject to scope, lineage, budget, and capability constraints. Independent children may continue after a parent fails. The lifecycle policy must be explicit.

**Dynamic Task Marketplace (DEFERRED):** Publish requirements, scope, and priority to agents. Agents report their availability and, when available, their own assessment of readiness. Scheduler selects a suitable candidate according to policy. Treat self-reported confidence as subjective, with no authority as a probability of success. Exclude an autonomous internal economy, monetary bids, and mandatory LLM auctions from basic operation.

## 37. Workspace Assistant / Maintenance

This optional feature gives people a way to interact with the system. It has no authority to manage all agents. Deterministic housekeeping (lease expiration, queue processing, retention, link verification, and safe cleanup of temporary uploads) works without AI. The semantic assistant can:

- Explain project status, progress, blockers, conflicts, tasks, and resource availability.
- Produce summaries and answers with links to actual objects and current timestamps.
- Find potential duplicates, obsolete or conflicting notes, and missing specifications.
- Propose archiving, file organization, next actions, and task reassignment.
- Analyze history and explain the origin of decisions.

Prevent undisclosed deletion of Knowledge, changes to approved architecture, task cancellation, disclosure of private data, and paid operations. Suggestions carry proposal status, and applying them requires an authorized, audited action. The assistant must leave missing data unknown, and people must be able to interact directly with Hub. If the LLM is unavailable, UI, API, and deterministic maintenance keep functioning. AI features may ship after the required core.

## 38. Human controls and UX

People can see workspace and project status, counts of registered, online, working, blocked, and idle agents with clear measurement criteria, tasks and dependencies, review requests, conflicts, lost workers, recovery progress, quotas, events, knowledge, and Git links. Keep totals for overlapping categories distinct and display live status only from live data.

Authorized people can create, assign, reassign, pause, or cancel tasks, request reviews, approve decisions, lock or unlock resources, override conflicts with a reason, promote notes, roll back tasks according to policy, and manage membership, agents, integrations, quota notifications, and budgets. Pausing, stopping, killing, or launching an external process is available only for managed clients. Display `requested`, `acknowledged`, `confirmed`, or `failed/unknown` according to the actual state. When the capability is unavailable, people can revoke permissions or the lease and notify the owner. A process stop requires confirmation before the UI can report it as completed.

The proposed information architecture includes Overview, Tasks/Task Graph, Agents/Lineage, Communication/Inbox, Knowledge, Files/Artifacts, Git/Reviews, Conflicts/Recovery, Usage, Activity/Audit, and Settings. The UX specification will determine groupings and navigation, and may group multiple modules on a single page.

Production UX must cover empty, loading, error, offline, partial, stale, and permission-denied states. It must provide confirmation for destructive actions, understandable errors and retry, filters and search, accessible navigation, keyboard access, and sufficient contrast. Report success only after confirmation and show synchronization explicitly after reconnect. The approved human UI for v1.0 is a React and TypeScript web SPA, served by the Hub or alongside it over HTTPS and accessible from any participant OS without a separate desktop client (DEC-004, DEC-006). The design system, screens, and detailed UX remain open for Stage 0. The core API operates independently of the UI.

---

# VIII. Security and production architecture

## 39. Identity, permissions, ACLs, and isolation

Authenticate all principals, including human accounts, agents, sessions, and service or CI identities. Issue credentials with limited scopes and support expiration, revocation, and rotation where the mechanism supports them. Store secrets securely and keep plaintext secrets out of logs and shared files. Under DEC-008, people use built-in Hub accounts with invite-based registration and `HttpOnly` web sessions, with optional OIDC or GitHub OAuth. CLI clients, Runners, and agents use separate scoped API tokens with hashes stored in the database, immediate revocation, and binding to a human owner or service identity and to scopes. External LLM provider subscription OAuth tokens must never be transmitted to or stored by the Hub. This prohibition also applies to separately approved server-side OAuth flows described in §33. The precise auth stack and settings, role matrix, token lifecycle, cookie and CSRF policies, and threat model remain Stage 0 deliverables.

Enforce authorization server-side for every action and every entity returned, including bulk operations, lists, searches, exports, downloads, and events. Apply deny by default, least privilege, workspace isolation, project and task scoping, and role and resource policies. Enforce checks even when the UI hides controls. Check IDs and references across workspace boundaries to prevent IDOR. The owner and policy constrain agent grants. Administrative privileges require a separate grant.

Logical permission domains include repo.read/write (by path where enforcement is actually supported), tasks.read/create/update/claim/assign/approve/cancel, agents.register/spawn/control, knowledge.read/publish/approve, artifacts.read/write/delete, messages/events, quota.read/report/manage, secrets.read (denied by default), production.deploy (denied by default), audit.read, and workspace.manage. A separate ACL specification defines exact names and inheritance. An agent needs its own authorization for a critical action even when its human owner has permission.

The Hub security boundary covers the resources it controls. External terminals, Git credentials, the OS, and sandboxes require a separate trusted Runner or other enforcement mechanism. Claims of process or filesystem isolation require enforcement beyond database ACLs. When enforcement is unavailable, mark the affected part of the integration as advisory-only. Administrators can disallow such integrations in sensitive projects.

## 40. Threat model and untrusted content

The threat model must investigate and address compromised agent credentials, impersonation, cross-tenant access, malicious agents, prompt injection through notes, messages, artifacts, or research, forged telemetry and events, stale leases, replay, path traversal, unsafe archives, XSS, CSRF with cookie-based auth, SSRF in server-side URL fetching, rate-limit and DoS risks, supply chain vulnerabilities, secrets in Git or logs, subprocess abuse, unsafe command execution, unauthorized deployment or billing, and backup and restore failures.

Treat content from agents, files, web pages, and tools as untrusted data. Text cannot grant permission, trigger a tool automatically, or change Hub policy. Keep system policy, approved specifications, and user or external data separate. Validate structured payloads against schemas and check that operations are allowed. A single model instruction cannot guarantee protection from prompt injection. Rely on authorization, restricted tools, and approval gates.

The minimum includes TLS for remote access, secure credential storage, input and output validation, rate limits and payload quotas, audit, secure configuration, dependency and secret scanning, backup access controls, and documented incident response and revocation procedures. Select and verify specific algorithms, libraries, sandbox mechanisms, and retention periods before committing to them. Implement custom cryptography or authentication primitives only if necessary.

## 41. Hub and module boundaries

The proposed baseline for a two-person team is a modular monolith with clear domain interfaces, durable storage, and background jobs. Record this architectural recommendation in an ADR after verifying the stack. Require microservices, Kubernetes, Kafka, a graph database, or separate processes only when there is a demonstrated need. The domain modules are listed below.

| Module | Responsibility |
|---|---|
| Identity/Access | Authentication, membership, ACL, scopes, credential lifecycle |
| Workspace/Projects | Data boundaries, configuration, and repository links |
| Registry | Agents, sessions, lineage, capabilities, presence |
| Tasks/Scheduler | Task graph, transitions, readiness, claims, assignment |
| Resource Coordination | Resource claims, locks, overlap/conflict detection |
| Reliability | Leases/fencing, checkpoints, recovery, reconciliation |
| Communication/Events | Messages, inbox, subscriptions, durable event delivery |
| Knowledge/Context | Objects, versions, relations, memory, context routing, search |
| Artifacts | Files/folders/versions, secure storage and recovery payloads |
| Usage/Quota | Pools, observations, freshness, budgets, alerts and eligibility inputs |
| Git/Reviews | Code links, provenance, external operation verification |
| Audit | Canonical audit records and timeline query views |
| Integration Gateway | Versioned API/MCP/CLI/adapter translation without duplicating domain policy |
| Human UI | Views and authorized commands |
| Jobs/Operations | Retention, retries, backup/restore support, health, migrations |

Keep transport DTOs, storage rows, and domain state machines separate unless an approved decision says otherwise. Prevent modules from writing arbitrarily to other modules' tables and bypassing invariants. Assign explicit owners to cross-module transactions and events. The Tasks module owns task state changes, Access policy checks permissions, the Usage module publishes quotas, and the Scheduler consumes verified data. Specify exact packages, files, and dependency directions in `MODULE-BOUNDARIES.md` and `REPOSITORY-STRUCTURE.md`.

## 42. API, persistence, and networking contracts

Before implementation, approve identifiers, schemas, validation, error envelope, pagination, filtering, sorting, optimistic concurrency, idempotency, auth context, capability and version negotiation, backward compatibility policy, deprecation, retry semantics, event schemas, storage, and migrations. Make the API usable by machine clients. Errors must include a code and a safe explanation so clients can handle them without parsing exception messages.

Storage must support atomic claims, transactional changes, constraints and indexes, migrations, concurrent access, and recovery. Under DEC-007, PostgreSQL is the primary database and hosts the durable transactional outbox. `LISTEN/NOTIFY` accelerates notification of persisted work. Artifact content is stored on a content-addressed local filesystem with integrity checks, behind a storage abstraction that can support a future S3-compatible backend. Stage 0 contracts specify DDL and migrations, storage layout, and outbox and retention details. A future proposal to use files alone for concurrent mutations requires a separate approved decision and a verified mechanism for atomicity, locking, and recovery. Any filesystem implementation must meet the applicable storage guarantees.

Networking must cover reconnect, timeouts, bounded retry, backpressure, offline handling, session refresh and revocation, request limits, and health and readiness. Keep the core operational when an integration is partly unavailable and display the degradation. Bound background jobs, preserve scheduled work across restarts, and use idempotency/locking safeguards before running competing instances of the same job. Under DEC-010, OpenAPI describes the versioned REST JSON API, the primary API for machine and UI clients. Realtime delivery uses SSE with a cursor or `Last-Event-ID` replay over the transactional outbox. MCP is available through the local `aw mcp` stdio bridge for IDE and CLI clients and the Hub HTTP MCP endpoint for compatible remote clients. The v1.0 deployment baseline is a self-hosted Team Hub deployed with Docker or as a server process on a VPS or in the team Tailscale network, with CLI, MCP, and optional Local Runner components on participants' machines (DEC-001, DEC-005). Stage 0 contracts specify concrete endpoints and wire schemas, reconnect, replay and snapshot behavior, and detailed deployment topology and configuration, including TLS.

## 43. Deployment, observability, backups, and operations

The first production release must provide reproducible installation and deployment, with containerization as a reasonable baseline subject to an ADR. It must provide configuration and secrets without hardcoding, separation of development, test, staging, and production environments according to the chosen deployment model, automated CI/CD checks, safe migrations, rollback and a runbook, health and readiness checks, structured logs with correlation IDs, metrics, and support for incident diagnosis. Keep full user content out of logs by default.

Minimum measurements include latency and error rates, active sessions, claims and lease expiry, recovery outcomes, queue lag, retries and dead letters, adapter health, quota freshness failures, storage failures, database health, and authentication and security errors. Approve numerical SLOs, capacity targets, RPO/RTO, and alert thresholds after measuring them. Claims such as “1,000 agents” or “99.99%” require tests.

Backups include the canonical database, the required artifact contents and metadata, and configuration. Provide access-controlled storage, encryption according to the threat model, retention, consistent snapshots, and a documented restore drill. Verify restoration in a clean environment, including artifact links, history, invalidation or reconciliation of active leases, events, and operation IDs. Treat successful restoration as the test of a working backup. A Hub failure is distinct from an LLM failure. A single server may be acceptable for the first deployment if its risks and recovery procedures are documented. Use high availability or multi-region deployment only when the required SLO warrants it.

## 44. Production-ready definition of done and release gates

Production readiness requires evidence that the declared scope works in real scenarios and meets security, reproducibility, and maintainability requirements. The feature set can be bounded, and remaining defects are subject to the release gate. Demonstration prototypes do not qualify for release as a finished product.

The mandatory scope for the first production release includes a multi-human workspace, an existing Git project, authentication and permissions, the Registry and subagent registration and lineage, universal API/MCP/CLI and an adapter contract, tasks, task graph, claims and handoffs, conflict coordination, communication, inbox and events, knowledge and context with all basic types and statuses from the approved schema, files, artifacts and versions, review workflows, durable checkpoints, leases, fencing and recovery, basic Git links and provenance, the quota model, pools, freshness, UI and a provider adapter verified in practice, human controls, audit, production deployment, backups, observability, and test gates. Optional controls for external processes are enabled only for integrations that support them. Advanced Agent Blame, a marketplace, deep provider adapters for all clients, an AI orchestrator, and semantic maintenance may ship later without rewriting the core.

The following end-to-end acceptance tests are mandatory.

| ID | Scenario | Expected result |
|---|---|---|
| E2E-01 | Two people on different machines connect at least two different harnesses to one project | They work through a shared contract, with consistent permissions and state |
| E2E-02 | A new custom agent connects through API/CLI without changes to the core | Registration, claim, context, result, and audit work |
| E2E-03 | A client lacks telemetry/lifecycle support | Basic access works and the system accurately shows unknown values and unsupported operations |
| E2E-04 | Two concurrent claims on one task | Exactly one exclusive owner |
| E2E-05 | Concurrent creation of cyclic dependencies | The cycle is rejected and the existing graph remains valid |
| E2E-06 | Overlapping resource paths | Conflict and lock policy applies, with advisory and enforced modes distinguishable |
| E2E-07 | A worker loses its heartbeat, a new worker receives the task, and the old worker returns | Recovery occurs, a new fencing token is issued, and stale writes are rejected |
| E2E-08 | An agent crashes, both with and without a saved patch | Recover all available work when the patch exists, and explicitly report incomplete recovery when it does not |
| E2E-09 | A request is repeated after a lost response or Hub restart | The canonical operation is never duplicated |
| E2E-10 | An external Git/API side effect has an unknown outcome | Reconcile the outcome before deciding whether to retry |
| E2E-11 | Offline event delivery, duplicates, and an expired cursor | Relevant replay, ACK and deduplication, or explicit snapshot resync |
| E2E-12 | A subagent finishes | Results, lineage, artifacts, and audit are preserved |
| E2E-13 | A decision is superseded and context is retrieved | Current version, history, and sources are correct, with data outside the permitted scope withheld |
| E2E-14 | 5-hour and weekly observations with several agents on one pool | No double counting, with correct display of reset, freshness, and unknown status |
| E2E-15 | Quota is exhausted during a task | Checkpoint and safely hand off or recover, or show an explicit blocker, without a paid bypass |
| E2E-16 | A member's access or agent token is revoked, or an ID from another workspace is used | Deny access to API, search, artifacts, and events, and reject stale protected writes |
| E2E-17 | A malicious note or message tries to grant permission or run a command | State and permissions change only through an authorized operation |
| E2E-18 | A task is reviewed and a new result version arrives after approval | Prior approval applies to the new version only if policy allows it |
| E2E-19 | The Hub restarts in the middle of operations | Durable state, consistency, and replay or recovery according to contract |
| E2E-20 | Backup and restore in a clean environment | Restore data and artifacts within the stated RPO/RTO and reconcile leases |
| E2E-21 | All AI orchestrators are disabled | People and direct workers continue coordinating without LLM calls |
| E2E-22 | An external agent does not support pause or kill | The system avoids false reports of success and offers a valid coordination alternative |
| E2E-23 | One adapter fails or is disabled | The core and other clients continue to work and degradation is visible |
| E2E-24 | A dirty or invalid upload, an oversized upload, or an unauthorized download | Prevent leakage, corruption, and false publication of artifacts |
| E2E-25 | A real provider usage integration | A verified version and source, with evidence from the real integration. Mock evidence does not qualify |

Also run unit, integration, concurrency, property and state-machine, security, migration, failure injection, UI/E2E, load, and soak tests according to the approved strategy. Release requires evidence that the mandatory acceptance criteria passed, resolution of all critical security, data-loss, and authorization defects, documented limits and known issues, and verified deployment, rollback, and restore. Report measured coverage and performance figures with the method used. Design and verify security and concurrency in each module from the start.

---

# IX. Documentation-first development for a two-person team

## 45. Roles and order of work

The team consists of two people with their own AI agents. The first participant, who authored the concept, prepares the product, architecture, and specifications, researches OSS and integrations, and records contracts, risks, and acceptance criteria. The second starts implementing approved task packages from the documentation. As the first becomes available, they join implementation, review, and integration. This initial allocation applies at the start of the project. Permissions and ownership are assigned separately.

Work in one Workspace repository with shared contracts and a task registry. Agree on shared decisions first. The second participant can then start independent approved work while the remaining specifications are prepared. Dependent modules require their mandatory contracts before implementation, while independent work can proceed before all documents are complete. Give parallel agents separate branches or worktrees, explicit scopes, and one accountable owner per package. Agree on the interface before making dependent changes. Human owners make architecture decisions, and agents propose, implement, and verify.

Start dogfooding once the minimum Registry, Tasks, MCP/CLI, Communication, leases and checkpoints, and basic security are ready. Connect the team's Codex, Antigravity, or other genuinely available clients and use Workspace for further development. Until the system is ready, use Git, PRs, CI, and existing documentation. E2E and security tests remain required alongside dogfooding.

## 46. Documentation structure before implementation

The proposed structure is shown below. Every document has an owner, status (`draft`, `reviewed`, `approved`, or `superseded`), revision, date, links to requirements, and links to dependent contracts. Small documents may be combined. Each decision must have one canonical source.

```text
AGENTS.md                         # rules for all coding agents
README.md                         # actual installation, startup, links
AGENT-WORKSPACE-CONCEPT.md         # current unified product specification
/docs/
  00-governance/
    DOC-INDEX.md                  # reading order, statuses, owners
    REQUIREMENT-TRACEABILITY.md   # requirements -> tasks -> tests -> evidence
    DECISION-LOG.md               # ADR index and supersession
    OPEN-QUESTIONS.md             # TBD / blockers / owners
    CHANGE-CONTROL.md             # how to change contracts
  01-product/
    FEATURE-REGISTRY.md            # feature ID, scope, and whether required
    NON-GOALS.md
    USER-FLOWS.md
    RELEASE-SCOPE.md
  02-architecture/
    SYSTEM-ARCHITECTURE.md
    TECH-STACK.md
    MODULE-BOUNDARIES.md
    DATA-FLOW.md
    REPOSITORY-STRUCTURE.md
    ADR/                           # selected decisions and alternatives
  03-contracts/
    DATA-MODEL.md
    DATABASE-SCHEMA.md
    API-SPEC.md                    # plus a machine-readable schema in the selected format
    EVENT-SCHEMA.md
    STATE-MACHINES.md
    ERROR-CONTRACT.md
    VERSIONING-COMPATIBILITY.md
  04-integrations/
    AGENT-INTEGRATION-SPEC.md
    CAPABILITIES.md
    MCP-TOOLS.md
    CLI-SPEC.md
    ADAPTER-SDK.md
    PROVIDER-COMPATIBILITY.md
    USAGE-QUOTA-SPEC.md
    GIT-INTEGRATION.md
    REFERENCE-IMPLEMENTATIONS.md   # OSS evidence, pin, license, adaptation plan
  05-reliability-security/
    RECOVERY-SPEC.md
    CONCURRENCY-SPEC.md
    PERMISSIONS.md
    THREAT-MODEL.md
    STORAGE-RETENTION.md
    BACKUP-RESTORE.md
    PRIVACY-TELEMETRY.md
  06-frontend/
    UI-UX-SPEC.md
    DESIGN-SYSTEM.md
    SCREENS.md
    INTERACTION-STATES.md
  07-engineering/
    IMPLEMENTATION-ROADMAP.md
    TASK-REGISTRY.md
    TEST-STRATEGY.md
    ACCEPTANCE-CRITERIA.md
    AGENT-WORKFLOW.md
    MODEL-ROUTING.md               # separate from domain architecture
    REVIEW-GATES.md
    tasks/                         # implementation packages, IDs, and scope
  08-operations/
    DEPLOYMENT.md
    OBSERVABILITY.md
    SLO-CAPACITY.md
    RUNBOOKS.md
    RELEASE-CHECKLIST.md
    INCIDENT-RESPONSE.md
```

Create files when there is content for them. Use stable IDs and links to canonical requirements, repeating only necessary summaries. Include machine-readable schemas and test fixtures wherever contracts require them. Specifications must have those artifacts in addition to prose wherever applicable. `MODEL-ROUTING.md` describes the team's development process. Model choice remains open for agents that use the product.

## 47. Implementation task requirements

Each package must give the implementer enough information to start without guessing about important decisions. Use this template.

```markdown
# TASK-ID — title
Status: draft / ready / in_progress / review / done / blocked
Owner: <accountable person>
Requirements: <feature IDs, exact sections of approved docs>
Dependencies: <task IDs, versioned contracts>
Objective: <outcome>
Scope: <allowed modules, files, and operations>
Non-goals: <what to leave outside the scope>
Target files: <exact paths after verifying the repository structure>
Inputs / outputs: <schemas, invariants, interfaces>
References: <official docs, OSS repo + commit + paths + license>
Implementation plan: <sequence, where and what to implement, adaptation>
Edge cases: <concurrency, errors, offline, permissions, limits>
Tests: <exact test cases, commands for the actual stack>
Acceptance: <observable pass/fail criteria>
Review: <what to verify independently>
Evidence: <commits, verification results, known limitations>
Open questions: <blockers that require an explicit decision>
```

A package is `ready` only when the necessary contracts are approved, dependencies are ready or explicitly available through an approved development mock or stub, scope is defined, sources are verified, and acceptance criteria and tests are specified. Mocks are allowed in tests. Production integration requires separate evidence. Research the code and contracts and confirm the repository structure before requiring exact target paths.

## 48. Reusing code and ideas from existing projects

Reuse can accelerate work. Evaluate each reference implementation before adopting code from another repository. Record these details for each one.

| Field | Requirement |
|---|---|
| Source | Official repository or documentation URL, specific commit, tag, or version, and date checked |
| Location | Exact path and symbol, function, or module relevant to the task |
| Evidence | What is actually implemented, supporting test or documentation, and limitations |
| License | Verified license for the specific code, notices, and compatibility with the Workspace license |
| Reuse type | Dependency, permitted direct reuse, adaptation of an idea, or reference only |
| Adaptation | What to carry over, what to leave out, and why it fits our contract |
| Security | Trust model, vulnerabilities, dependencies, and limitations |
| Validation | How to reproduce the behavior and verify it in Workspace |

Verify `LICENSE` and `NOTICE` files and component-specific terms before making license claims. The repository name alone is insufficient evidence. Keep closed-source code out of the project and comply with all license restrictions. If licensing is unclear, wait for the owner's decision before carrying over code. Publicly described ideas may be studied and must be identified as ideas. Evaluate maintenance, security, licensing, and whether the dependency is the minimum needed. The exact OSS projects, URLs, commits, code paths, and licenses require their own research.

## 49. Mandatory rules for evidence and implementation

These requirements govern `AGENTS.md` and the engineering workflow. Any violation is grounds to reject a PR.

1. **Read before write.** Read the relevant approved docs, ADRs, task spec, actual repository tree, and existing interfaces and tests. Verify file structure, symbols, endpoints, commands, library versions, and provider capabilities before using them.
2. **Evidence before claim.** Support every claim about an external API, SDK, quota, auth, lifecycle, license, or version with a primary source and, where necessary, a reproducible check. Verify URLs, commits, and methods before citing them. If access is unavailable, mark the claim `UNVERIFIED/BLOCKED`.
3. **Fact vs proposal.** Distinguish a confirmed fact, selected decision, proposal, example, assumption, and TBD. Keep examples such as YAML and mocks separate from normative schemas and real integrations.
4. **No silent design changes.** If contracts conflict, a dependency is missing, a requirement is unsafe, or there is another blocker, file an issue or ADR with options and impact. Wait for a decision before continuing affected work. Independent work can proceed. Adding features, abstractions, or stack components requires scope authorization.
5. **No fake implementation.** Production flows must exclude hardcoded demo values, empty stubs with successful responses, fabricated telemetry, synthetic events presented as real, UI-only permissions, and simulated health checks. Do not suppress errors to make tests pass.
6. **No fake tests.** Report “tests passed,” “CI green,” “build works,” or “verified” only after running the command and observing the result. Include the command, environment, exit status, and relevant log, CI run, or artifact. Mark skipped tests `NOT_RUN` with a reason. Label mock tests explicitly when they substitute for integration tests.
7. **No fake actions.** Report commits, pushes, PRs, deployments, and migrations only when confirmed. Substantiate reviews, coverage, benchmarks, security guarantees, and completion percentages with evidence.
8. **Minimal scope.** Change only declared files and modules and necessary approved dependencies. Preserve existing code when the only reason to rewrite it is style. Keep tests and safeguards in place, make contract changes explicit, and obtain authorization for merges and deployments.
9. **Check the edges.** Each implementation verifies errors, concurrent requests, permission boundaries, restart and offline cases, stale data, retry and idempotency, and unknown outcomes where applicable. Report unsupported behavior accurately.
10. **Source provenance.** Record the origin of the fragment or idea, its version and license, and how it was adapted. Compare the external code before claiming it is identical.
11. **Review independently.** Independent review requires a Reviewer to inspect the diff, requirements, tests, and observed results. The Implementer's account alone is insufficient. Visual QA checks the actual UI as well as its requirements.
12. **Report unfinished work.** Record what was done, which files actually changed, what was actually checked, blockers and known limitations, and work still pending. Surface outstanding TODOs and report completion accurately.
13. **Use safe operations.** Keep secrets out of logs and chat, access only authorized credentials, respect ACLs, leases, and quotas, and require authorization for destructive Git or database operations.
14. **Update contracts deliberately.** Changing an approved contract requires an ADR or change request, impact analysis, approval from the owners, updates to schemas, tests, and documentation, and migration and compatibility work if applicable. Update all affected files so contradictory requirements do not remain in force.
15. **Verify real compatibility.** Before adding a client to the support matrix, test the specific version and mode and the claimed capabilities. Mark missing capabilities as unsupported and unavailable information as unknown. A single MCP call is insufficient evidence of universal compatibility.

Recommended task report format follows.

```text
Requirement/task IDs:
Implemented:
Changed files (actual):
Evidence / sources:
Tests executed + observed results:
Not run + why:
Known limitations / blockers:
Contract changes (approved only):
Review / next action:
```

## 50. Dependency-ordered implementation plan

The stages provide delivery sequencing guidance for vertical slices without setting dates or making promises about readiness. `IMPLEMENTATION-ROADMAP.md` will define the exact decomposition, concurrency, models, and implementers after stack approval. Each stage includes tests, security, error handling, documentation, and integration checkpoints.

| Stage | Outcome / exit condition |
|---|---|
| 0. Research & contracts | Stack, repository structure, core ADRs, threat model, state, API and event contracts, proof of concept for critical integrations, OSS evidence |
| 1. Foundation | Repo, build, CI, configuration, storage/migrations, health, tests, auth baseline |
| 2. Workspace & identity | Membership, project isolation, agent/session registry, scopes, lineage, permissions |
| 3. Integration vertical slice | API/MCP/CLI, capability negotiation, at least two independent real clients, registration-to-result smoke test |
| 4. Task coordination | Task state machine, dependencies, atomic claims, Scheduler, resource ownership, locks |
| 5. Reliability & events | Durable events, inbox, retries/idempotency, leases/fencing, checkpoints/recovery, failure tests |
| 6. Knowledge & artifacts | Notes, decisions, specs, and all other declared types, storage and versioning, search and context, secure recovery packages |
| 7. Usage & quotas | Pools, observations, freshness, tested provider adapter, budgets, alerts, Scheduler inputs |
| 8. Git & reviews | Repo links, versioned review, provenance, safe integration and handoff |
| 9. Human UI | Real end-to-end workflows, usage, conflicts, recovery, audit, and all error and offline states |
| 10. Dogfooding & integration | Two people and different harnesses work in a shared workspace, with critical issues identified and resolved |
| 11. Production validation | E2E, load/soak, security, migration, failure injection, backup/restore, operational runbooks, release gate |
| 12. Release | Reproducible deployment, verified docs, compatibility matrix, limitations, rollback |
| Later / optional | Additional adapters and SDKs, lifecycle management, Agent Blame UI, project orchestrator, marketplace, semantic maintenance, analytics |

UI development can run in parallel after contract approval and before Stage 9. Fixture-based UI tests still require integration coverage. Lease and atomic claim design and authorization design must be ready before the corresponding tasks ship, even if recovery UX arrives later. Run the quota proof of concept in Stage 0 to find out early whether the source is available. Before implementing Stage 3, approve the minimum task contract needed for the vertical slice. It can come from approving part of Stage 4 early and must use the planned architecture.

---

# X. Non-goals, open decisions, and success criteria

## 51. Product non-goals

- An in-house LLM, a mandatory model provider, mandatory use of Nexora, a new IDE, or an in-house VCS.
- A full replacement for GitHub, Linear/Jira, Notion, or Slack. Implement only functions needed for coordinating work.
- A new proprietary agent-to-agent protocol when existing standards and the domain API suffice. Domain command and event schemas may use standard transports.
- A mandatory global AI orchestrator, automatic LLM calls for every action, or a core dependency on an external AI service.
- Unrestricted access for all agents, fake enforcement, permanent ownership, claims that cannot be validated, missing history, or missing safeguards against stale writes.
- Full workspace context in every session, mandatory publication of private scratchpads, automatic approval of hypotheses, unchecked event broadcasting, or deletion of history.
- Fabricated usage numbers, false aggregation of quota pools, storage of subscription credentials in a shared usage store, bypassing limits, or unauthorized paid overage.
- Unverified promises of automatic launch or termination of any harness, recovery of unsaved code, exactly-once execution of every external action, elimination of all conflicts, or universal compatibility with closed clients.
- One hundred artificial agent types, an autonomous economy, excessive graph or AI complexity, or distributed infrastructure without a demonstrated need.
- Production mocks, stubs that falsely report success, and invented tests, APIs, metrics, timelines, licenses, or links.
- Duplicate domain logic in adapters or the UI, incompatible documents, or unapproved changes to approved contracts.

## 52. Open decisions requiring explicit approval

Approve these details before implementing the corresponding package.

| ID | Question | Evidence / deliverable |
|---|---|---|
| TBD-01 | Frameworks, specific Rust crates and frontend libraries, exact toolchain versions, and package managers for the approved Rust Hub backend, CLI, MCP server, and Local Runner and React and TypeScript web SPA. The Rust baseline includes native binaries for Windows, Linux, and macOS and a Hub server binary or container (DEC-006) | TECH-STACK ADR and runnable spike |
| TBD-02 | Transaction and DDL design, migrations, artifact layout, outbox schema and retention, and dead-letter handling within the approved PostgreSQL, transactional outbox, `LISTEN/NOTIFY`, and content-addressed local filesystem baseline (DEC-007) | Concurrency, restart, and restore spike, storage ADR |
| TBD-03 | Detailed host OS and topology, installation and runtime configuration, TLS and reverse proxy configuration, and environment separation for the approved self-hosted Team Hub on a VPS or in the team's Tailscale network with local clients and optional Local Runner (DEC-001, DEC-005) | Threat model, install and runbook, capacity needs |
| TBD-04 | Role and permission matrix, exact auth stack and settings, token lifecycle settings, cookie and CSRF policy, and rate limits for the approved human session and scoped API token flows (DEC-008) | PERMISSIONS and auth test plan |
| TBD-05 | Exact REST endpoints, wire schemas, error and event envelopes, MCP tools, CLI commands, and SDK contracts for the approved REST JSON/OpenAPI, SSE, local stdio MCP, and HTTP MCP baseline (DEC-010) | Versioned schemas and compatibility tests |
| TBD-06 | Provider-specific adapter sources, usage windows, reset semantics | Official docs, verified sample or test, and matrix |
| TBD-07 | Runner, lifecycle, and scope enforcement | Verified capability tests for each harness and OS |
| TBD-08 | Lease, heartbeat, and checkpoint settings, retries, event retention | Failure tests and SLO/RPO rationale |
| TBD-09 | Resource path semantics, worktree, Git host integration | Conflict cases and Git proof of concept |
| TBD-10 | Quota thresholds, budgets, mapping, Scheduler defaults | Usage spec, privacy policy, deterministic tests |
| TBD-11 | Knowledge approval, versioning, and context budget | Domain contract, ACL and stale-data tests |
| TBD-12 | Design system, information architecture, layout, and realtime UX behavior for the approved web SPA (DEC-004, DEC-006) | UI/UX spec and representative flows |
| TBD-13 | OSS references, dependencies, project license | Pinned evidence, license review |
| TBD-14 | SLO, capacity, RPO/RTO, retention and privacy policies | Measured baseline, release targets |
| TBD-15 | Public release scope of optional features and SDK languages | Approved release scope, actual integration status |

Resolve fundamental questions before release and treat open items as pending decisions until approval. Assign an owner and identify dependent tasks for each TBD. Close a TBD with an approved ADR that records its evidence and date. Historical examples can remain as recorded.

## 53. Product success criteria

In a successful scenario, several people work on an existing repository with independent agents from different harnesses. They connect through a shared interface, receive ready tasks and the minimum current context, avoid duplicate claims, and detect overlapping resources. Subagents leave durable results. If the connection fails or quota exhaustion is confirmed, the task persists. Another authorized worker can safely resume it when recovery data is available. People can inspect status, decision rationale, quota pools, conflicts, evidence, and history, and can intervene. These workflows operate without a mandatory LLM orchestrator.

The target properties are multi-human, multi-agent, and multi-harness operation, vendor neutrality, durable shared state, failure recovery, a task graph, context routing, decision provenance, agent lineage, resource ownership, an audit trail, quota-aware coordination, and human control.

Evaluate actual value through dogfooding and measurable scenarios. Measure time spent handing off work, duplicate claims, detected conflicts, recovery completeness, context size, manual interventions, quota status, and downtime. Marketing claims about percentage speedups require comparative measurements using a documented method.

## 54. Traceability to the original concept

The table traces all 40 original sections to Revision 2.

| Original sections | Where retained in Revision 2 |
|---|---|
| 1–3: idea, model, structure | §§1–4, 9 |
| 4–5: agents, subagents, Registry | §§5–11 |
| 6: Task Graph | §§12–14 |
| 7: structured communication | §16 |
| 8–9: notes and knowledge types | §§18, 20 |
| 10: files and folders | §19 |
| 11: context and memory | §20 |
| 12: mentions and subscriptions | §17 |
| 13: resource ownership | §15 |
| 14–15: timeline, audit, Agent Blame | §§22–23 |
| 16–19: failure, checkpoints, leases, recovery | §§24–27 |
| 20: heartbeats and presence | §§10, 26 |
| 21–22: event bus, idempotency | §§28–29 |
| 23–29: hybrid orchestration, Hub, direct workers | §§4, 14, 36, 41 |
| 30: dynamic marketplace | §36 |
| 31: human controls | §38 |
| 32: permissions | §§6, 9, 39–40 |
| 33: Git integration | §§22–23 |
| 34–35: MVP and exclusions | §§44, 50–51 (the new requirement replaces the MVP with production-first scope) |
| 36: potential clients | §§5–8 |
| 37–40: moat, positioning, architecture, formula | §§1–4, 53, 55 |
| New requirements: quota management | §§30–35 |
| New requirements: two-person development, documentation, and rules against fabrication | §§45–50, 52 |

## 55. Final formula

```text
Deterministic Hub / durable shared state
+ independent agents and subagents
+ universal integration and capability negotiation
+ task graph / resource coordination
+ structured communication / relevant context
+ knowledge / artifacts / decision provenance
+ leases / fencing / checkpoints / recovery
+ quota pools / truthful usage telemetry
+ optional orchestration / human controls
+ Git integration / audit
+ production security and operations
= Agent Workspace / Multi-Agent Coordination OS
```

LLMs act as workers, planners, reviewers, or optional assistants. The Hub coordinates work and preserves state. Git is the source of truth for code. The external provider is the source of truth for its quota. The human is the owner and controlling principal. Agents, adapters, marketing claims, and documentation examples cannot override these boundaries.
