-- Agent, service and integration authority migration 11.
-- Stores the narrowed authority of an agent, the work state a session reports, the
-- principal bound to report for an integration, and the service principal record, as
-- required by docs/03-contracts/openapi.yaml and docs/03-contracts/schemas/api.schema.json.
-- Existing agents stay not narrowed. Existing sessions have reported no work state and
-- existing integrations have no bound reporter.
ALTER TABLE aw.agents
    ADD COLUMN permission_ceiling aw.object_json;

ALTER TABLE aw.agent_sessions
    ADD COLUMN reported_work_state text
        CHECK (reported_work_state IN ('idle', 'working', 'blocked', 'waiting', 'reviewing', 'unknown'));

ALTER TABLE aw.integrations
    ADD COLUMN reporter_principal_id uuid,
    ADD FOREIGN KEY (workspace_id, reporter_principal_id) REFERENCES aw.principals (workspace_id, principal_id);

CREATE TABLE aw.service_principals (
    workspace_id uuid NOT NULL,
    principal_id uuid NOT NULL,
    name text NOT NULL,
    permission_ceiling aw.object_json NOT NULL,
    revision aw.positive_revision NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL,
    PRIMARY KEY (workspace_id, principal_id),
    FOREIGN KEY (workspace_id, principal_id) REFERENCES aw.principals (workspace_id, principal_id)
);
