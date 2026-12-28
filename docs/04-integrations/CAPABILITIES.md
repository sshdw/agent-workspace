# Client capability surface

- Status `draft` · revision 1 · 2026-11-28
- Owner Stage 0 integration contract owner
- Requirements [Concept §§5–8, 11, 14, 38–44](../../AGENT-WORKSPACE-CONCEPT.md), [DEC-003/005/010](../../DECISION-LOG.md), [OQ-009](../00-governance/OPEN-QUESTIONS.md#oq-009--set-the-supported-lifecycle-floor-for-v10)
- Contracts [versioning](../03-contracts/VERSIONING-COMPATIBILITY.md), [REST schemas](../03-contracts/schemas/api.schema.json), [agent integration](AGENT-INTEGRATION-SPEC.md), [provider evidence](PROVIDER-COMPATIBILITY.md)

## Negotiation

1. A client sends the `Negotiation` object to `negotiateClient` in an authenticated workspace, and presents it at `openAgentSession` for workers. Send the required `client_kind`, `client_version`, exact supported REST `versions` and independent `capabilities`. `harness` and `adapter_id` are optional hints to resolve a registered source and verified profile. The Hub selects the highest shared version within major 1, initially `1.0`, and returns `Negotiated`. Incompatible versions fail with `version_unsupported`. Clients send and verify the effective `X-AW-Version` on subsequent requests. MCP protocol revision negotiation is independent.
2. Interpret the returned map per requested capability. `available` requires the versioned feature and a working path for the integration profile, `unsupported` covers a known missing mechanism or capability ID outside the registered vocabulary, `unknown` covers inconclusive or expired evidence, and `disabled` denotes an explicit feature or integration disablement. Set `permitted` independently using the current authorized projection. Unrecognized IDs return `unsupported` with `permitted=false`, have no effect on other capabilities, and must never satisfy task requirements. Omitted capabilities cannot be used as negotiated feature evidence. Disclose a bounded `reason` and policy-approved `evidence_ref` only where allowed.
3. A usable feature needs `available`, `permitted=true` and a currently valid target and state. Each action still invokes all current domain checks. A permission bit does not attest mechanism or fresh evidence. Treat the result as a snapshot scoped to the authenticating authority and deployment incarnation. Refresh after reconnect and changes in authority, adapter status/version, capabilities, or evidence expiry. Repeat or terminate streams when effective scope changes. Unknown evidence cannot downgrade an enforced requirement to accepted advisory ownership.

## Initial ID registry

| Capability IDs | Working path and proof expectation |
| --- | --- |
| `tasks.read`, `tasks.claim`, `tasks.update` | Authorized work query, atomic claim, and scoped task/attempt operations respectively. Preserve separate permission and fence checks. |
| `messages.send`, `events.receive` | Authorized structured send, or snapshot/replay over SSE with recipient acknowledgment where supported. MCP tool discovery does not establish subscriber support. |
| `knowledge.read`, `knowledge.publish` | Scope-filtered knowledge/context, or versioned publish operations under applicable review authority. |
| `artifacts.upload`, `artifacts.download` | Verified staged artifact bytes and authorized retrieval. MCP exposes metadata and upload intent; use REST or CLI for bytes. |
| `heartbeat`, `checkpoints` | Explicit activity and canonical checkpoint operations. Background scheduling and renewal delegation require separate mode evidence. |
| `usage.report` | Authorized observation reporting. A separate approved source/pool binding and fresh evidence establish whether any value qualifies as verified. |
| `git.metadata`, `git.isolation` | Local observed metadata, or locally verified worktree creation and identity respectively. Git isolation alone gives no filesystem enforcement. |
| `subagents.observe`, `subagents.spawn` | Verified durable lineage observation, or verified harness creation respectively. Authorized Hub child registration is a separate operation using `agents.spawn`; independent provisioning still applies. |
| `lifecycle.launch`, `lifecycle.stop` | Runner-owned process launched and bound to an established session, or graceful termination with observed exit. Confirm and fence the exact control binding. |
| `lifecycle.pause`, `lifecycle.resume`, `lifecycle.kill` | Separately controlled and verified process suspension, resumption, or forced exit. Verify each effect without relying on a tool acknowledgment or presence. |
| `scope.enforce` | Verified exact coverage of restriction by a real enforcement mechanism. Test scope escape, unrelated processes, expiry and reconnect for the declared platform/mode. |

The descriptive Basic, Coordinated, Telemetry-enabled and Managed levels are independent summaries of demonstrated abilities. Verify the capabilities individually, including actual isolation before using Managed as an assurance. No project or harness obtains implied entitlement from a level.

## Lifecycle floor and evidence gate

The v1.0 minimum target is a Runner-owned CLI mode with supported launch and graceful stop, independent heartbeat/renewal, checkpoint/patch capture and preservation of authorized identity across reconnect. Optional per-integration controls include arbitrary-process attachment, process pause/resume or kill, harness-native child launch, turn interruption and stronger platform enforcement. Turn interruption is harness state and must never stand in for process exit or suspension. External processes outside verified Runner control retain advisory Hub coordination. DEC-005 does not mandate general OS sandboxing. OQ-009 lifecycle support still needs approval and live evidence.

Until a specific harness, OS and process mode has observed evidence, `lifecycle.launch`, `lifecycle.stop`, `lifecycle.pause`, `lifecycle.resume` and `lifecycle.kill` are `unsupported` when the mechanism is known absent, or `unknown` when evidence is missing. `requestAgentControl` then returns `capability_unsupported` or `capability_unavailable`. Hub must not record `confirmed` or otherwise fake process execution. Control list, get, request and report stay scoped to the exact agent, session, process-instance UUID and command generation.

Record requested and confirmed capability, exact harness/runtime version and build, OS/architecture, transport and process mode, tested authority, source and test revision, reproducible procedure, UTC observation and review/expiry conditions, outcome and known exclusions. Test granted/refused use, disconnection, stale and mismatched control binding, separate receipt/confirmation, controlled shutdown, restart and expiry. For Windows, Linux and macOS record each actual mode independently. The Wave 1 compatibility record establishes no released lifecycle or enforcement row. E2E-01/03/07/12/22/23 remain product checks. Use `unknown` when evidence is missing and `unsupported` when the mechanism is known absent.
