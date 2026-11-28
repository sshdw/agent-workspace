# Workspace CLI

- Status `draft` · revision 1 · 2026-11-28
- Owner Stage 0 integration gateway owner
- Requirements [Concept §§5–8, 38, 42 and 44](../../AGENT-WORKSPACE-CONCEPT.md), [DEC-005/006/008/010](../../DECISION-LOG.md)
- Contracts [OpenAPI](../03-contracts/openapi.yaml), [errors](../03-contracts/ERROR-CONTRACT.md), [events](../03-contracts/EVENT-SCHEMA.md), [MCP](MCP-TOOLS.md), [agent integration](AGENT-INTEGRATION-SPEC.md)

## Connection and command contract

`aw` is the native cross-platform client. Use a named profile with an exact Hub HTTPS origin, default workspace and a local scoped credential reference. `--profile <name>` selects it. `--workspace <uuid>` explicitly selects a scoped workspace and must agree with any supplied workspace path. A selected profile has precedence over the default profile. Resolve the bearer through an explicitly configured OS-protected store or a protected one-shot local input owned by the principal. If no protected store or channel is available, require explicit independent provisioning. Never put token values in flags, checked-in configuration, stdout/stderr, shell history, diagnostic bundles, URLs or implicitly forwarded environment. Refuse TLS validation failure and cross-origin redirect, especially credential forwarding. CLI auth uses the Hub bearer; browser login/issuance and provider sign-in stay on their designated trusted surfaces. [Permissions](../05-reliability-security/PERMISSIONS.md)

`aw api call <operationId>` accepts only an explicitly listed canonical JSON operation that supports bearer auth. It generates method, path, headers and typed input from the exact negotiated OpenAPI version. Pass `--path <name>=<id>` and `--query <name>=<value>` for declared parameters and `--body <file|->` for canonical JSON input. `-` reads stdin. Use `--idempotency-key <uuid>` wherever required by OpenAPI. Refuse arbitrary raw methods/paths, opaque unbounded input, client-supplied auth headers, wrong parameter location or a conflicting workspace. Mark validations that ran locally as local errors. Server errors preserve the canonical code and request ID. The friendly aliases below bind to exactly the same operation and options, including the canonical DTO for `--body` and path/query flags. None of these paths owns business logic.

| Command | Semantics |
| --- | --- |
| `aw mcp` | Launch the local stdio server using selected profile. Use an explicit `.stdio` setup that supplies sanitized environment and no credentials in arguments. stdout follows [MCP framing](MCP-TOOLS.md). |
| `aw events watch` | Call `streamEvents`, with the authorized projection/filter and required snapshot/replay cursor. In JSON mode emit one validated frame per line. Follow the event contract for consuming and durably applying a frame before persisting its cursor. Halt on reset, credential/scope change or cursor expiry for authorized snapshot resync. Inbox delivery/read/ACK remain explicit operations. |
| `aw artifacts stage --file <path>` | Call `stageArtifactBytes` with the immutable authorized upload ID and exact byte length. Read only the explicit local input, with size/digest verification and no implicit traversal. A concurrent local file change must fail safely or stage a snapshot. Publish through `publishArtifact` only after successful verified staging. |
| `aw artifacts download --output <path>` | Call `downloadArtifact` for the exact artifact version and verify published size/digest. Stage into an exclusively created temporary file in the selected destination directory, then atomically publish the file after verification. Refuse existing destinations by default and remove only CLI-owned failed temp files. A revoked, truncated or mismatched stream leaves no finalized output. |

Commands use actionable human output by default and accept `--json` for machine output. JSON commands write exactly one canonical response DTO on stdout, or no bytes for a successful empty response. Mutations print or otherwise preserve the logical operation ID on ambiguous transport failure so the caller can reconcile. In JSON mode print canonical errors to stderr and keep stdout empty for unsuccessful single-response operations. Use a local error object `{"kind":"local","code":"...","message":"..."}` for local validation/credential/transport failures without an executed domain response. An ambiguous mutation includes its safe operation ID in that local envelope. Diagnostics contain no raw input or token. A stream may have valid prior stdout frames when a later error occurs. `aw mcp` follows JSON-RPC for machine responses.

| Exit | Meaning |
| --- | --- |
| `0` | Canonical success, including a committed Hub intent or successful session lifecycle where applicable. A `202` result is an accepted intent with a distinct eventual outcome. |
| `2` | Local argument or deterministic encoding error. |
| `3` | Authentication or authorization action required, including local missing bearer or Hub `401`/`403`. Concealed targets remain ordinary domain errors. |
| `4` | Other typed non-success response, including conflict, scope/version changes, capability unavailable and invalid reference. Use canonical code to decide next action. |
| `5` | Temporary response or unreachable transport after allowed attempts, including `429` and `503`. If the operation may have reached Hub, look up the retained UUID or retry the exact logical intent and key. |
| `6` | Local I/O, untrusted TLS, integrity, unsupported framing or unexpected response failure. Preserve the operation UUID if a write may have reached Hub. |
| `130` | User interruption. A request possibly received by Hub still requires outcome reconciliation. |

Reads may retry bounded transient failures. Mutations with outcome ambiguity retain original canonical body and key. Respect server `Retry-After`, request deadline and bounded jitter. Stop upon permanent, auth, stale revision/fence or uncertain external effect. Do not replay queued old-incarnation requests without explicit reconciliation. No CLI command can issue a child bearer or transfer a scoped proof to a parent. [Idempotency and errors](../03-contracts/API-SPEC.md#reads-writes-and-reconnect)

## End-to-end use and validation

An authorized runnerless client selects its provisioned profile, negotiates, uses its bound agent session, reads ready tasks and context, claims the task, and explicitly starts and renews the attempt. Then it saves checkpoints and submits a result or hands off. Keep the lease UUID, attempt UUID, generation and expected revisions as exact values. Use the same application command and check the effect through an independently authorized API/MCP consumer. `aw api call` is usable by custom agents independently of provider lifecycle and quota.

Test golden arguments and JSON/exit behavior, no mixed stderr/stdout in machine modes, profile precedence and credential leak checks, auth/ACL parity, missing fields and invalid IDs, contention, offline/restart, ambiguous commit lookups, typed receipts, and artifact corruption/revocation. Test native Windows, Linux and macOS entry points in their actual modes before claiming support. Product CLI, integration and OS release tests are `NOT_RUN` here. [Stage 0 dependency evidence](../02-architecture/TECH-STACK.md)

## Operation coverage

The registry below accounts for each existing OpenAPI `operationId`. `API call` means the fixed `aw api call` mapping. Named aliases and file/stream commands retain their canonical operation. Browser means use the separately authenticated browser flow. Edge marks the unauthenticated health endpoints or the remote MCP protocol ingress. MCP availability and input shapes come from the explicit [tool registry](schemas/mcp-tools.schema.json).

| OpenAPI operationId | CLI surface | MCP tool |
| --- | --- | --- |
| `getLiveness` | Edge | — |
| `getReadiness` | Edge | — |
| `bootstrapHub` | Browser | — |
| `acceptInvitation` | Browser | — |
| `createWebSession` | Browser | — |
| `revokeWebSession` | Browser | — |
| `getWebSession` | Browser | — |
| `refreshWebSession` | Browser | — |
| `listWorkspaces` | API call | `aw.workspaces.list` |
| `createWorkspace` | Browser | — |
| `getWorkspace` | API call | — |
| `updateWorkspace` | API call | — |
| `listMembers` | API call | — |
| `updateMember` | API call | — |
| `revokeMember` | API call | — |
| `listInvitations` | API call | — |
| `inviteMember` | Browser | — |
| `revokeInvitation` | API call | — |
| `createServicePrincipal` | API call | — |
| `revokeServicePrincipal` | API call | — |
| `listCredentials` | API call | — |
| `issueCredential` | Browser | — |
| `rotateCredential` | Browser | — |
| `revokeCredential` | API call | — |
| `negotiateClient` | `aw negotiate` | `aw.capabilities.negotiate` |
| `listProjects` | API call | `aw.projects.list` |
| `createProject` | API call | — |
| `getProject` | API call | — |
| `updateProject` | API call | — |
| `listRepositories` | API call | — |
| `connectRepository` | API call | — |
| `archiveRepository` | API call | — |
| `listAgents` | API call | — |
| `registerAgent` | `aw agents register` | `aw.agents.register` |
| `getAgent` | API call | — |
| `updateAgent` | API call | — |
| `deregisterAgent` | API call | — |
| `listChildAgents` | API call | `aw.agents.children` |
| `registerChildAgent` | `aw agents register-child` | `aw.agents.register_child` |
| `listAgentSessions` | API call | — |
| `openAgentSession` | `aw sessions open` | `aw.sessions.open` |
| `getAgentSession` | `aw sessions get` | `aw.sessions.get` |
| `heartbeatAgentSession` | `aw sessions heartbeat` | `aw.sessions.heartbeat` |
| `closeAgentSession` | `aw sessions close` | `aw.sessions.close` |
| `listTasks` | `aw tasks list` | `aw.tasks.list` |
| `createTask` | API call | — |
| `listReadyTasks` | `aw tasks ready` | `aw.tasks.ready` |
| `getTask` | `aw tasks get` | `aw.tasks.get` |
| `updateTask` | API call | — |
| `replaceTaskDependencies` | API call | — |
| `assignTask` | API call | — |
| `claimTask` | `aw tasks claim` | `aw.tasks.claim` |
| `getTaskLease` | API call | — |
| `renewTaskLease` | `aw tasks renew` | `aw.tasks.renew` |
| `releaseTaskLease` | `aw tasks release` | `aw.tasks.release` |
| `startTask` | `aw tasks start` | `aw.tasks.start` |
| `blockTask` | API call | — |
| `unblockTask` | API call | — |
| `holdTask` | API call | — |
| `resumeTaskScheduling` | API call | — |
| `cancelTask` | API call | — |
| `retryTask` | API call | — |
| `reopenTask` | API call | — |
| `archiveTask` | API call | — |
| `handoffTask` | `aw tasks handoff` | `aw.tasks.handoff` |
| `listConflicts` | API call | — |
| `listTaskLocks` | API call | — |
| `acquireTaskLocks` | API call | — |
| `releaseTaskLock` | API call | — |
| `overrideResourceConflict` | API call | — |
| `listTaskCheckpoints` | API call | — |
| `saveTaskCheckpoint` | `aw tasks checkpoint` | `aw.tasks.checkpoint` |
| `getTaskCheckpoint` | API call | — |
| `getTaskRecovery` | `aw tasks recovery` | `aw.tasks.recovery` |
| `reconcileTaskRecovery` | API call | — |
| `proposeSalvage` | API call | — |
| `decideSalvage` | API call | — |
| `listTaskResults` | API call | — |
| `publishTaskResult` | `aw tasks result` | `aw.tasks.result` |
| `getTaskResult` | API call | — |
| `listTaskReviews` | API call | — |
| `requestTaskReview` | `aw tasks request-review` | `aw.tasks.request_review` |
| `submitTaskReview` | API call | — |
| `completeTask` | `aw tasks complete` | `aw.tasks.complete` |
| `getTaskContext` | `aw tasks context` | `aw.tasks.context` |
| `checkTaskContext` | `aw tasks check-context` | `aw.tasks.check_context` |
| `listMessages` | API call | — |
| `sendMessage` | API call | `aw.messages.send` |
| `getMessage` | API call | — |
| `listInbox` | API call | `aw.inbox.list` |
| `markInboxDelivered` | API call | `aw.inbox.delivered` |
| `markInboxRead` | API call | `aw.inbox.read` |
| `ackInboxEvent` | API call | `aw.inbox.ack` |
| `listSubscriptions` | API call | — |
| `subscribe` | API call | — |
| `unsubscribe` | API call | — |
| `getEventSnapshot` | `aw events snapshot` | `aw.events.snapshot` |
| `streamEvents` | `aw events watch` | — |
| `listDeadLetters` | API call | — |
| `redriveDeadLetter` | API call | — |
| `listKnowledge` | API call | — |
| `createKnowledge` | API call | — |
| `getKnowledge` | API call | `aw.knowledge.get` |
| `listKnowledgeVersions` | API call | — |
| `reviseKnowledge` | API call | — |
| `getKnowledgeVersion` | API call | — |
| `proposeKnowledge` | API call | `aw.knowledge.propose` |
| `approveKnowledge` | API call | — |
| `rejectKnowledge` | API call | — |
| `promoteKnowledge` | API call | — |
| `supersedeKnowledge` | API call | — |
| `listFolders` | API call | — |
| `createFolder` | API call | — |
| `updateFolder` | API call | — |
| `archiveFolder` | API call | — |
| `listArtifacts` | API call | — |
| `getArtifact` | API call | — |
| `updateArtifact` | API call | — |
| `archiveArtifact` | API call | — |
| `listArtifactVersions` | API call | — |
| `getArtifactVersion` | API call | `aw.artifacts.get_version` |
| `downloadArtifact` | `aw artifacts download` | — |
| `createArtifactUpload` | `aw artifacts create-upload` | `aw.artifacts.create_upload` |
| `getArtifactUpload` | API call | — |
| `stageArtifactBytes` | `aw artifacts stage` | — |
| `publishArtifact` | `aw artifacts publish` | `aw.artifacts.publish` |
| `abortArtifactUpload` | API call | — |
| `searchWorkspace` | API call | — |
| `listTimeline` | API call | — |
| `listAudit` | API call | — |
| `exportAudit` | API call | — |
| `getWorkspaceCreationOperation` | Browser | — |
| `getOperation` | `aw operations get` | `aw.operations.get` |
| `listGitLinks` | API call | `aw.git.links` |
| `reportGitLink` | API call | `aw.git.report` |
| `getGitLink` | API call | — |
| `verifyGitLink` | API call | — |
| `listExternalOperations` | API call | — |
| `recordExternalIntent` | API call | — |
| `getExternalOperation` | API call | — |
| `markExternalSubmitted` | API call | — |
| `reconcileExternalOperation` | API call | — |
| `listIntegrations` | API call | — |
| `registerIntegration` | API call | — |
| `updateIntegration` | API call | — |
| `reportIntegration` | API call | — |
| `listAgentControls` | API call | — |
| `requestAgentControl` | API call | — |
| `getAgentControl` | API call | — |
| `reportAgentControl` | API call | — |
| `listQuotaPools` | API call | — |
| `createQuotaPool` | API call | — |
| `getQuotaPool` | API call | — |
| `updateQuotaPool` | API call | — |
| `setQuotaPoolMembers` | API call | — |
| `getAgentQuota` | API call | `aw.usage.agent` |
| `listQuotaObservations` | API call | — |
| `reportQuotaObservation` | API call | `aw.usage.report` |
| `listBudgets` | API call | — |
| `createBudget` | API call | — |
| `updateBudget` | API call | — |
| `listQuotaAlertRules` | API call | — |
| `createQuotaAlertRule` | API call | — |
| `updateQuotaAlertRule` | API call | — |
| `listQuotaAlerts` | API call | — |
| `invokeRemoteMcp` | Edge | — |
| `listProjectGrants` | API call | — |
| `grantProjectAccess` | API call | — |
| `revokeProjectGrant` | API call | — |
| `failTask` | API call | — |
| `listTaskRecoveries` | API call | — |
| `listGroups` | API call | — |
| `createGroup` | API call | — |
| `updateGroup` | API call | — |
| `archiveGroup` | API call | — |
| `tombstoneArtifactVersion` | API call | — |
