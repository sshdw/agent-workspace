# ADR-0007 — Artifact upload readback

- Status: proposed, pending owner review
- Owner: Product owner
- Revision: 1
- Date: 2026-12-25
- Requirements: [`getArtifactUpload`](../../03-contracts/openapi.yaml), [`Upload` schema](../../03-contracts/schemas/api.schema.json), [change control](../../00-governance/CHANGE-CONTROL.md)

## Context

The database records an upload that failed integrity checks as `failed`. The wire `Upload.status` had no such value, so a readback could only misreport it or withhold it. The task instructions given for this work list decisions D1–D13 as owner-approved with option A; D5 allows a reviewed additive representation and keeps failed and aborted uploads distinct. No committed file records those decisions. The contract addition below is still proposed, pending review of the pull request that introduces it.

## Decision

Add `failed` to `Upload.status`. `pending` is reported as `awaiting_bytes`, and an unfinished upload past its expiry as `expired`. `aborted` stays reserved: no storage state produces it yet, and `abortArtifactUpload` will need its own migration.

The readback requires `artifacts.write` on the upload's current scope and the exact credential that created the upload: the same API token or the same web session. Any other caller receives `not_found`.

## Alternatives

- Report a failed upload as `aborted` or `expired`: states a cause that did not happen.
- Answer a failed upload with an error or `not_found`: the creator cannot tell a failed integrity check from a missing upload.
- Let any credential of the same principal read the upload: widens who can see an unpublished intent.

## Compatibility and security

A client that validates `status` against the previous closed set rejects `failed`. No earlier route returned it. A browser user who signs in again, or an agent whose token is rotated, can no longer read the upload; stage and publish keep their existing principal-level rule.

## Migration and rollback

No DDL and no data change: `failed` is already an allowed storage state. Clients that validate `status` must accept the new value before they call this route. To roll back, deploy the previous Hub build; the route disappears and stored uploads are unaffected.

## Acceptance

The PostgreSQL knowledge and artifact test reads back `awaiting_bytes`, `staged`, `published` (also after its expiry has passed), `failed` and an expired pending upload; `aborted` cannot be produced. It expects `not_found` for another token of the same agent, another user, a second web session of the same user, an agent reading a browser-created upload, an unknown identifier and a creator whose project grant was revoked, and `permission_denied` for a token without `artifacts.write`. Archived artifacts and uploads outside a project are not covered.
