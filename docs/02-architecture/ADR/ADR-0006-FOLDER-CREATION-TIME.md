# ADR-0006 — Folder creation time

- Status: approved; the owner approved merging migration 9 ([PR #51](https://github.com/sshdw/agent-workspace/pull/51))
- Owner: Product owner
- Revision: 2
- Date: 2026-12-25
- Requirements: [API schema `Folder`](../../03-contracts/schemas/api.schema.json), [database schema contract](../../03-contracts/DATABASE-SCHEMA.md), [change control](../../00-governance/CHANGE-CONTROL.md)

## Context

The wire `Folder` object requires `created_at`. The baseline `aw.folders` table from migration 1 has no such column, so a folder read cannot return a conforming object without inventing a value.

## Decision

Forward-only migration 9 adds `aw.folders.created_at timestamptz NOT NULL DEFAULT now()`. Applied migrations and the baseline `schema.sql` stay unchanged. The wire contract is unchanged.

## Alternatives

- Make `created_at` optional on the wire: weakens an approved response shape for every client.
- Derive the time from audit records: there is no folder write path yet, so existing rows have no creation record to derive from.
- Edit migration 1: changes the checksum of an applied migration and breaks existing databases.

## Compatibility and security

The column is additive. Existing rows receive the time the migration was applied, not their real creation time. No constraint relates it to `archived_at`, so archived rows upgrade unchanged. The change grants no access and adds no personal or secret data.

## Migration and rollback

Run `aw-hub migrate` under the migration identity, then start the new Hub. A Hub built before migration 9 reports not ready against the migrated database because the ledger and catalog digest differ. There is no downgrade migration: to return to the older build, restore the database backup taken before the migration.

## Acceptance

The PostgreSQL foundation test upgrades a populated database from migrations 1, 7 and 8, runs `aw-hub migrate` twice, and checks the column definition, the backfill of active and archived rows, and the default for new rows. `aw-hub migrate` itself verifies the catalog digest of the upgraded database.
