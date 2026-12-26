# ADR-0007 — Artifact upload readback

- Status: proposed, pending owner review
- Owner: Product owner
- Revision: 2
- Date: 2026-12-26
- Requirements: [`getArtifactUpload` and `abortArtifactUpload`](../../03-contracts/openapi.yaml), [`Upload` schema](../../03-contracts/schemas/api.schema.json), [change control](../../00-governance/CHANGE-CONTROL.md)

## Context

The database records an upload that failed integrity checks as `failed`. The wire `Upload.status` had no such value, so a readback could only misreport it or withhold it. The task instructions given for this work list decisions D1–D13 as owner-approved with option A; D5 allows a reviewed additive representation and keeps failed and aborted uploads distinct. No committed file records those decisions. The contract addition below is still proposed, pending review of the pull request that introduces it.

Revision 1 said that `abortArtifactUpload` would need its own migration, on the assumption that an aborted upload needs a storage state of its own. It does not. `aw.artifact_uploads` already requires `finished_at` and a `failure_code` for a `failed` upload, and `failure_code` is free text without a value constraint. Revision 2 uses that and adds the abort. It is proposed in the same way.

## Decision

Add `failed` to `Upload.status`. `pending` is reported as `awaiting_bytes`, and an unfinished upload past its expiry as `expired`. An upload stored as `failed` with the failure code `aborted` is reported as `aborted`; every other failure code is reported as `failed`.

The readback requires `artifacts.write` on the upload's current scope and the exact credential that created the upload: the same API token or the same web session. Any other caller receives `not_found`.

`abortArtifactUpload` stores `state = 'failed'`, `failure_code = 'aborted'` and the time under the workspace clock lock, and records the reason in the audit log. It requires `artifacts.write` on the upload's current scope and the principal that created the upload, the rule that stage and publish follow, so a creator whose token was rotated or who signed in again can still free the slot. Anyone else receives `not_found`, on a replay too.

- Only an unfinished upload can be aborted. One that is published, failed or already aborted answers `upload_state_conflict` and keeps its status; repeating the same key returns the first answer.
- An unfinished upload past its expiry can be aborted, and then reads `aborted`. No job closes such uploads yet, so they would otherwise keep their quota slot.
- The upload stops counting towards the open upload limits at once, and can no longer be staged or published.
- Staged bytes stay in private staging for the [storage cleanup](../../05-reliability-security/STORAGE-RETENTION.md), as for an upload closed by archiving its artifact. The artifact and its revision do not change and no event is sent, because the upload was never visible to others.

## Alternatives

- Report a failed upload as `aborted` or `expired`: states a cause that did not happen.
- Answer a failed upload with an error or `not_found`: the creator cannot tell a failed integrity check from a missing upload.
- Let any credential of the same principal read the upload: widens who can see an unpublished intent.
- Add an `aborted` storage state by migration: changes a constraint and the catalog digest to store what `failure_code` already records.
- Limit the abort to the creating credential: a rotated token would leave the quota slot taken, while the new token can already publish the upload or make it fail.
- Answer a second abort under a new key with success: hides that the upload had already finished, possibly by publication.

## Compatibility and security

A client that validates `status` against the previous closed set rejects `failed`. No earlier route returned it. A browser user who signs in again, or an agent whose token is rotated, can no longer read the upload; stage and publish keep their existing principal-level rule.

## Migration and rollback

No DDL and no data change: `failed` is already an allowed storage state, and no earlier build wrote the failure code `aborted`. Clients that validate `status` must accept the new value before they call this route. To roll back, deploy the previous Hub build; the routes disappear and stored uploads are unaffected. A build with the readback but without the abort reports an aborted upload as `failed`; it still refuses to stage or publish it.

## Acceptance

The PostgreSQL knowledge and artifact test reads back `awaiting_bytes`, `staged`, `published` (also after its expiry has passed), `failed` and an expired pending upload. It expects `not_found` for another token of the same agent, another user, a second web session of the same user, an agent reading a browser-created upload, an unknown identifier and a creator whose project grant was revoked, and `permission_denied` for a token without `artifacts.write`. Archived artifacts and uploads outside a project are not covered.

For the abort it covers pending, staged and overdue uploads, the freed quota slot, the kept bytes, the audit reason without an event, replay and key reuse, and refusal of finished uploads with their status unchanged. It expects `not_found` for another principal, an unknown identifier and a revoked grant, also when the abort was already waiting, and `permission_denied` without `artifacts.write`. An abort is raced against stage, publish and another abort.
