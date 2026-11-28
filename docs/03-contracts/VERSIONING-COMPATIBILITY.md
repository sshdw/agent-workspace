# Versioning and compatibility

Status **Proposed**, Stage 0 Wave 2. [DEC-005 and DEC-010](../../DECISION-LOG.md), [API](API-SPEC.md), [events](EVENT-SCHEMA.md), [Wave 1 toolchain evidence](../02-architecture/TECH-STACK.md), [provider compatibility](../04-integrations/PROVIDER-COMPATIBILITY.md)

## Negotiation

The REST major is `/v1`. The initial exact wire contract is `1.0`, and `1.0.0` is the OpenAPI artifact revision. A request without `X-AW-Version` selects `1.0` within that major. `negotiateClient` or the session-open input presents acceptable exact client versions and independently declared capability IDs. Hub selects the highest mutually supported version within the path major and returns it plus capability status, permission and evidence reference when disclosable. If no version overlaps, return `406 version_unsupported` and supported versions when authorized. A malformed header returns `400 version_invalid`. Clients send the selected version on subsequent requests and check the effective version response. Session/reconnect repeats authorization and capability checks as needed.

MCP and adapter protocol revisions, optional lifecycle support and physical enforcement capabilities are independent of REST. A declaration, configured permission and verified availability each have separate meaning. An unsupported/unknown capability leaves independent actions available. Report provider observation gaps without fabricating/quasi-inferring quota balances. Only observed specific client version, mode and OS evidence qualifies for the compatibility matrix.

## Compatible evolution

- Keep the operation ID and its semantic action stable across transport bindings. Existing routes, accepted requests and required response fields keep their v1 meaning. Use UUIDs, UTC timestamps, decimal bigint strings and opaque handles according to the negotiated version. An opaque handle cannot cross projection, schema assumptions or epoch boundaries unless explicitly specified.
- A patch corrects schema/prose without changing wire shape or semantics. An additive minor can add optional fields or new capability-gated operations and event types. Serve the exact negotiated DTO projection to older clients and use compatibility fixtures to verify that older inputs, response validators and replay behavior still work. Never make a previously unrequired input field mandatory within the same wire minor. Unknown compatible event types trigger a safe refresh when a typed decoder cannot apply them. Unknown or unapproved capability IDs fail closed for activation.
- Incompatible request/response changes, removals, enum meaning changes, tighter validation that rejects previously valid inputs, narrowed idempotency/replay guarantees and security model changes require explicit change control and documented migration. Use a distinct major for incompatible normal wire behavior. Emergency security revocation applies promptly under the permission contract and requires an explicit incident record and downstream notification.
- Version event envelopes and event payloads independently of server build and database row version. A supported consumer receives an authorized projection in its negotiated event schema/version; preserve event identity and causality across projection or replay. If a version cannot be safely projected, require authorized resync rather than silently skipping behavior. Version parsers operate on supported ranges without treating unknown data as confirmed state.
- Deprecate only with versioned replacement, migration notes, announced support window and verified negotiated fallbacks. A deprecated field stays functional within its advertised version until retirement approved through change control. Never imply current adapter availability or production readiness from documentation generation.

## Required verification

| Evidence | Required |
| --- | --- |
| Static contract | OpenAPI 3.1 and JSON Schema meta-validation, all reference resolution, unique operation IDs, path binding and permission-action coverage. Generated client types compile against the registry. |
| Version negotiation | Malformed/unsupported versions, defaults, older clients against additive server, incomplete offers, unknown capabilities and stable fallback operations. |
| Cross-transport parity | Identical domain permission, error, idempotency, revision, fence and audit effects for appropriate direct API, CLI, stdio MCP, HTTP MCP and SPA actions. |
| Replay and persistence | Snapshot plus replay across restart, expiry, revocation and version/restore changes. Persist exact identity and verify explicit resync when support or scope differs. |
| Real integrations | Harness/version/mode/OS evidence and limitations for each declared capability. E2E-01 requires both independent clients and E2E-25 requires production-supported live provider evidence. |

The existing Wave 1 isolated fixtures established toolchain and probe compatibility. Passing a schema validator or type generator does not attest that any product endpoint, credential path, quota source or integration is implemented. Track OQ-007 through the release gate.
