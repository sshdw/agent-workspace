# ADR-0009 — Project description and repository links

- Status: additive migrations approved by the owner, as relayed in the task instructions (decision D5 A); this text is pending review
- Owner: Product owner
- Revision: 1
- Date: 2026-12-26
- Requirements: [`updateProject`, `connectRepository` and `archiveRepository`](../../03-contracts/openapi.yaml), [`Project`, `ProjectEdit` and `Repository` schemas](../../03-contracts/schemas/api.schema.json), [database schema contract](../../03-contracts/DATABASE-SCHEMA.md), [change control](../../00-governance/CHANGE-CONTROL.md)

## Context

`ProjectCreate`, `ProjectEdit` and `Project` carry a `description`, but `aw.projects` has nowhere to store it.

The wire `Repository` belongs to one project and has a `revision` and a `status` of `active` or `archived`. `archiveRepository` archives the link of a repository to a project, not the repository, and checks an expected revision. The baseline keeps `revision` and `archived_at` only on `aw.repositories`, a row that several projects can share. `aw.project_repositories` holds nothing but the link's key.

## Decision

Forward-only migration 10 adds:

- `aw.projects.description text`, nullable. `NULL` means that the project has no description, and the optional wire field is then omitted.
- `aw.project_repositories.revision aw.positive_revision NOT NULL DEFAULT 1`, the revision of the link.
- `aw.project_repositories.archived_at timestamptz`, nullable. `NULL` means that the link is active.

Applied migrations and the baseline `schema.sql` stay unchanged. The wire contract is unchanged. This migration mounts no route and changes no query.

The other fields of these operations already have a place: `name`, `visibility`, `revision` and `policy` on `aw.projects`, `name` and `external_identity` on `aw.repositories`. `policy` is a JSON object that can hold `allow_cross_project_dependencies` next to the review policy, and `external_identity` can hold `remote_url`.

## Alternatives

- Archive the row in `aw.repositories`: disconnects the repository from every project that shares it, including projects the caller cannot manage.
- Delete the link: loses the history the operation must retain, and fails while resource claims, Git links or external operations reference the link.
- Keep the description in `policy`: mixes free text into the object that carries rules.
- Edit migration 1: changes the checksum of an applied migration and breaks existing databases.

## Compatibility and security

All three columns are additive. Existing projects get no description. Existing links become active at revision 1, whatever the revision of their repository. The change grants no access.

`listRepositories`, Git link disclosure and resource claims do not read the new columns yet. The change that mounts `archiveRepository` must make them respect an archived link and must report the link's revision.

## Migration and rollback

Run `aw-hub migrate` under the migration identity, then start the new Hub. A Hub built before migration 10 reports not ready against the migrated database because the ledger and catalog digest differ, and the new Hub reports not ready until the migration is applied. There is no downgrade migration: to return to the older build, restore the database backup taken before the migration.

## Acceptance

The PostgreSQL foundation test upgrades a populated database from migrations 1, 7, 8 and 9. It checks that the Hub is not ready before the upgrade and ready after it, runs `aw-hub migrate` twice, and checks the column definitions. Existing active and archived projects are unchanged and have no description. Two links to one shared repository start active at revision 1, and archiving one changes neither the other nor the repository. A revision of zero is refused. `aw-hub migrate` itself verifies the catalog digest of the upgraded database.
