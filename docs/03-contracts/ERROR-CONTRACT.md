# REST and adapter errors

Status **Proposed**, Stage 0 Wave 2. [OpenAPI](openapi.yaml), [typed error schema](schemas/error.schema.json), [API](API-SPEC.md), [concurrency](../05-reliability-security/CONCURRENCY-SPEC.md), [permissions](../05-reliability-security/PERMISSIONS.md)

Hub errors are `application/json` with `error.code`, `error.message`, `error.request_id` and optional code-appropriate `error.details`. Clients branch on the status and code, never on the explanation. The response `X-Request-ID` equals the body request UUID. Return safe field pointers and machine rules without inputs or private values. Emit conflict IDs, current revisions, operation IDs and target-related fields only when every referenced value is presently disclosable. A forbidden hidden target uses `not_found` with the same safe shape as an absent target. Audit sensitive actions and denials with redacted server metadata.

```json
{
  "error": {
    "code": "stale_fence",
    "message": "This attempt no longer owns the task.",
    "request_id": "a3fc42f7-6486-4dd9-9928-c078630144d5"
  }
}
```

| HTTP | Code | Client action |
| --- | --- | --- |
| 400 | `invalid_request`, `cursor_invalid`, `version_invalid` | Fix syntax or declared invalid fields. Obtain a fresh snapshot for invalid replay input. |
| 401 | `authentication_required`, `invalid_credential` | Stop using the credential. Reauthenticate; no automatic replacement of a stale lease. |
| 403 | `permission_denied`, `csrf_failed`, `origin_rejected` | Obtain explicitly authorized access or fix the authorized browser session. |
| 404 | `not_found` | Treat target as unavailable. Same response for nonexistent and concealed IDs. |
| 406 | `version_unsupported` | Negotiate a supported contract version before any dependent operation. |
| 409 | `revision_conflict`, `context_stale`, `scope_changed` | Refresh authorized state, context or snapshot; review new inputs before sending a new intent. |
| 409 | `invalid_transition`, `dependency_cycle`, `dependency_incomplete`, `claim_conflict`, `stale_fence`, `scheduling_held`, `resource_conflict`, `last_owner`, `review_required`, `upload_state_conflict`, `quota_blocked` | Respect canonical state. Revise the proposed operation or obtain explicitly authorized resolution. Never repeat a rejected stale write with an updated fence on behalf of the old attempt. |
| 409 | `idempotency_conflict` | This key belongs to a different intent. Preserve the already recorded action and use a separate key only for an actually new action. |
| 409 | `operation_pending` | Poll or retry the same operation/key, honoring `Retry-After`. |
| 409 | `external_outcome_unknown` | Resolve actual external state under the reconciliation contract before authorizing a new effect. |
| 410 | `cursor_expired`, `snapshot_expired` | Request a fresh authorized snapshot or restart the affected list. |
| 410 | `idempotency_expired`, `secret_already_issued` | For an expired matching receipt inspect current state; a replay never re-executes. For one-time issuance, use authorized rotation or revoke/reissue if delivery was lost. |
| 412 | `precondition_required` | Supply the required operation key, state precondition or initial event cursor. |
| 413 | `payload_too_large`, `snapshot_too_large` | Reduce body/scope within authorized bounds and check strict artifact limits before retry. |
| 415 | `media_type_unsupported` | Use the operation's media type. |
| 422 | `invalid_reference`, `integrity_mismatch`, `recovery_blocked` | Inspect canonical state and fix a semantic constraint or reconcile required evidence. Never disclose inaccessible linked targets. |
| 422 | `capability_unsupported`, `capability_unavailable` | Use authorized coordination fallback or wait for separately evidenced availability. |
| 429 | `rate_limited` | Respect `Retry-After` and bounded jitter. This is a Hub request limit. |
| 503 | `service_unavailable` | Retry with bounded delay under the same key if the logical mutation could have reached Hub. |

Authenticate and authorize before revealing operation matches, revisions, fences, conflicts or external results. For an unseen claim, a competing live owner returns `claim_conflict` without private ownership details. For an unseen owner-only mutation, stale authority yields `stale_fence` before reporting a mere revision discrepancy. A matching already committed idempotent reply may disclose a still-authorized historical outcome; it cannot resurrect execution rights.

Timeouts, truncated downloads and connection loss are transport outcomes. A binary or SSE response that has already started cannot change HTTP status; terminate the authorized stream at revocation or integrity failure and reconnect using the relevant contract. After a lost mutation response query the same operation or retry the same validated intent/key. After a new Hub deployment incarnation freeze older queued writes until authorized reconciliation.

MCP, CLI, adapters and the SDK preserve stable domain code and request ID using their transport-specific error encoding. Transport authentication, decoding and framing failures remain separate from an executed Hub operation. Wave 3 defines MCP/CLI mapping and process exit behavior.
