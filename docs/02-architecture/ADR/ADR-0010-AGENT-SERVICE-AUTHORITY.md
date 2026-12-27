# ADR-0010 — Agent, service and integration authority storage

- Status: additive migrations approved by the owner, as relayed in the task instructions (decision D5 A); this text is pending review
- Owner: Product owner
- Revision: 1
- Date: 2026-12-26
- Requirements: [`updateAgent`, `heartbeatAgentSession`, `createServicePrincipal`, `revokeServicePrincipal` and `reportIntegration`](../../03-contracts/openapi.yaml), [`AgentEdit`, `SessionHeartbeat`, `ServicePrincipal` and `IntegrationReport` schemas](../../03-contracts/schemas/api.schema.json), [adapter reporter binding](../../04-integrations/ADAPTER-SDK.md), [database schema contract](../../03-contracts/DATABASE-SCHEMA.md), [change control](../../00-governance/CHANGE-CONTROL.md)

## Context

Four parts of the wire contract have nowhere to be stored:

- `updateAgent` can narrow an agent's `authority`. `aw.agents` has no authority of its own.
- `heartbeatAgentSession` requires a `work_state`. `aw.agent_sessions` stores only `last_seen_at`.
- `reportIntegration` accepts a report from an authenticated reporter bound to the integration. `aw.integrations` names only the principal that manages it.
- A `ServicePrincipal` has a name, an authority and a revision. `aw.principals` can hold a principal of kind `service`, but none of these.

## Decision

Forward-only migration 11 adds:

- `aw.agents.permission_ceiling aw.object_json`, nullable. `NULL` means that the agent was not narrowed. A value can only restrict what grants and the credential's own ceiling allow.
- `aw.agent_sessions.reported_work_state text`, nullable and limited to the values of the contract's `WorkState`. `NULL` means that the session has reported none, which differs from a reported `unknown`. The value is the session's own claim, not verified progress.
- `aw.integrations.reporter_principal_id uuid`, nullable, a reference to a principal of the same workspace. `NULL` means that no reporter is bound.
- `aw.service_principals`, one row for each service principal, keyed by `workspace_id` and `principal_id` and referencing `aw.principals`. It holds `name`, `permission_ceiling`, `revision` and `created_at`.

The status of a service principal stays in `aw.principals.disabled_at`, which already disables every kind of principal. It is not copied into the new table.

Applied migrations and the baseline `schema.sql` stay unchanged. The wire contract is unchanged. This migration mounts no route and changes no query.

## Alternatives

- Narrow an agent by rewriting its tokens and grants: a token's ceiling is immutable, and a later grant or token would widen the agent again.
- Store the reported work state in `capability_manifest`: mixes a changing observation with the negotiated client request.
- Treat `managed_by_principal_id` as the reporter: gives the person who administers an integration the identity of the process that reports for it.
- Add `name`, `permission_ceiling` and `revision` to `aw.principals`: leaves columns that mean nothing for humans and agents.
- Edit migration 1: changes the checksum of an applied migration and breaks existing databases.

## Compatibility and security

The change is additive and grants no access. Existing agents are not narrowed, existing sessions have reported no work state and existing integrations have no reporter. Service principals that already exist get no record, because their name and authority are not known.

Nothing enforces the new columns yet. The changes that mount the routes must:

- apply an agent's ceiling in every authorization decision, not only show it;
- decide how a reporter is bound, because neither `IntegrationCreate` nor `IntegrationEdit` names one, and refuse a report from any other principal;
- create the principal of kind `service` and its record in one transaction. As with `aw.agents`, the database does not check the kind.

`SessionHeartbeat` also has the optional `active_task_ids` and `active_operation_ids`. No response returns them, so this migration does not store them.

## Migration and rollback

Run `aw-hub migrate` under the migration identity, then start the new Hub. A Hub built before migration 11 reports not ready against the migrated database because the ledger and catalog digest differ, and the new Hub reports not ready until the migration is applied.

`aw-hub migrate` does not manage grants. `GRANT ... ON ALL TABLES` covers only tables that exist when it runs, so repeat the runtime and backup grants after this migration. Readiness does not detect a missing table grant.

There is no downgrade migration: to return to the older build, restore the database backup taken before the migration.

## Acceptance

The PostgreSQL foundation test upgrades a populated database from migrations 1, 7, 8, 9 and 10. It checks that the Hub is not ready before the upgrade and ready after it, runs `aw-hub migrate` twice, and checks the column definitions. The existing agent, sessions and integration keep their rows and gain no values. The runtime role is refused on the new table until its grants are repeated. As that role, the test creates service principals at revision 1 and is refused a principal of another workspace, a missing or non-object ceiling, a second record and a revision of zero. It stores every `WorkState` of the contract schema and is refused any other value, a non-object agent ceiling and a reporter of another workspace. `aw-hub migrate` itself verifies the catalog digest of the upgraded database.
