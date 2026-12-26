# ADR-0008 — Artifact without a current version

- Status: approved by the owner for `archiveArtifact`, as relayed in the task instructions; this text is pending review
- Owner: Product owner
- Revision: 1
- Date: 2026-12-26
- Requirements: [`archiveArtifact`](../../03-contracts/openapi.yaml), [`Artifact` schema](../../03-contracts/schemas/api.schema.json), [change control](../../00-governance/CHANGE-CONTROL.md)

## Context

An artifact record is created together with its first upload. It has no current version until that upload is published, and again once every version is tombstoned. The wire `Artifact` required `current_version_id`, so `archiveArtifact` had no conforming answer for such an artifact and returned `not_found`. The artifact still occupied its folder, so `archiveFolder` was refused with nothing the user could do about it.

## Decision

`Artifact.current_version_id` is optional. The Hub omits it only when the artifact has no version that is published and not tombstoned. It never sends `null` or a substitute.

`archiveArtifact` accepts such an artifact by identifier under its existing rules: `artifacts.delete` on the artifact's scope, the expected revision and no unreleased pin. As before, it closes the artifact's open uploads, whoever started them. An artifact that is hidden, archived or unknown remains `not_found`.

Reads and edits are unchanged. `getArtifact` and `updateArtifact` still answer `not_found` for an artifact without a current version, and `listArtifacts` still leaves it out. `searchWorkspace` already returns it by name, with the identifier and revision that an archive needs.

## Alternatives

- Let `archiveFolder` ignore such artifacts: leaves live artifacts and open uploads in an archived folder.
- Send the last tombstoned version, or an invented identifier: names content that is not current, or does not exist.
- Give `archiveArtifact` its own response schema: a second shape for the same object.
- Show these artifacts in `getArtifact` and `listArtifacts`: a wider change of read visibility that was not part of the approval.

## Compatibility and security

A client that requires `current_version_id` rejects the new archive answer. Every other `Artifact` answer still carries the field. Clients generated from the schema now see it as optional. The web client in this repository does not use it.

No permission changes. A caller with `artifacts.delete` on the scope can now close another principal's first upload, as was already possible for later uploads of a published artifact. The answer adds nothing that search does not already show to a reader of the scope, except the owner and a folder the caller may read.

## Migration and rollback

No DDL and no data change. Clients that validate `Artifact` must accept the missing field before they archive such an artifact. To roll back, deploy the previous Hub build: archived artifacts stay archived. A replay of an archive recorded without a version still returns the recorded answer without the field.

## Acceptance

The PostgreSQL knowledge and artifact test archives artifacts whose only upload is pending, staged, failed or expired, and one whose two versions are both tombstoned. For each it finds the artifact through search, is refused the folder archive, archives the artifact, compares the complete answer, replays it and then archives the folder. It expects `not_found` for artifacts without a version in a restricted and in an archived project, exactly as for an unknown identifier, `permission_denied` without `artifacts.delete`, and `revision_conflict` for a stale revision. It also races an archive against the first publication in both orders. The Stage 0 contract check accepts an archived `Artifact` without the field and rejects `null`.
