-- Audit request identity, dead-letter queue and partial recovery policy migration 12.
-- Adds aw.projects.allow_partial_recovery_restart, nullable aw.audit_records.request_id,
-- and aw.dead_letters, as required by ADR-0011, docs/03-contracts/DATABASE-SCHEMA.md,
-- docs/03-contracts/openapi.yaml and docs/03-contracts/schemas/api.schema.json.
-- Existing projects stay allow_partial_recovery_restart = false. Existing audit records
-- keep request_id = NULL without backfilling from correlation_id.
ALTER TABLE aw.projects
    ADD COLUMN allow_partial_recovery_restart boolean NOT NULL DEFAULT false;

ALTER TABLE aw.audit_records
    ADD COLUMN request_id uuid;

CREATE TABLE aw.dead_letters (
    workspace_id uuid NOT NULL REFERENCES aw.workspaces (workspace_id),
    dead_letter_id uuid NOT NULL,
    revision aw.positive_revision NOT NULL DEFAULT 1,
    event_id uuid NOT NULL,
    project_id uuid,
    recipient_principal_id uuid,
    target_type text,
    target_id uuid,
    target_project_id uuid,
    inbox_item_id uuid,
    external_operation_id uuid,
    source_job_id uuid,
    redrive_job_id uuid,
    execution_fence_id uuid,
    attempts integer NOT NULL CHECK (attempts >= 1),
    redrive_count integer NOT NULL DEFAULT 0 CHECK (redrive_count >= 0),
    safe_reason text NOT NULL CHECK (length(btrim(safe_reason)) > 0 AND length(safe_reason) <= 1000),
    status text NOT NULL DEFAULT 'dead' CHECK (status IN ('dead', 'redrive_queued', 'resolved')),
    recorded_at timestamptz NOT NULL,
    redrive_requested_at timestamptz,
    redrive_requested_by_principal_id uuid,
    redrive_reason text,
    resolved_at timestamptz,
    PRIMARY KEY (workspace_id, dead_letter_id),
    FOREIGN KEY (workspace_id, project_id) REFERENCES aw.projects (workspace_id, project_id),
    FOREIGN KEY (workspace_id, recipient_principal_id) REFERENCES aw.principals (workspace_id, principal_id),
    FOREIGN KEY (workspace_id, target_project_id) REFERENCES aw.projects (workspace_id, project_id),
    FOREIGN KEY (workspace_id, inbox_item_id) REFERENCES aw.inbox_items (workspace_id, inbox_item_id),
    FOREIGN KEY (workspace_id, external_operation_id) REFERENCES aw.external_operations (workspace_id, external_operation_id),
    FOREIGN KEY (workspace_id, source_job_id) REFERENCES aw.jobs (workspace_id, job_id),
    FOREIGN KEY (workspace_id, redrive_job_id) REFERENCES aw.jobs (workspace_id, job_id),
    FOREIGN KEY (workspace_id, redrive_requested_by_principal_id) REFERENCES aw.principals (workspace_id, principal_id),
    CHECK ((target_type IS NULL) = (target_id IS NULL)),
    CHECK (target_type IS NULL OR length(btrim(target_type)) > 0),
    CHECK (target_project_id IS NULL OR target_id IS NOT NULL),
    CHECK ((status = 'redrive_queued') = (execution_fence_id IS NOT NULL)),
    CHECK ((status = 'resolved') = (resolved_at IS NOT NULL)),
    CHECK (num_nonnulls(redrive_requested_at, redrive_requested_by_principal_id, redrive_reason) IN (0, 3)),
    CHECK (redrive_reason IS NULL OR (length(btrim(redrive_reason)) > 0 AND length(redrive_reason) <= 1000)),
    CHECK (redrive_requested_at >= recorded_at),
    CHECK (resolved_at >= recorded_at)
);

CREATE INDEX dead_letters_recorded_idx
    ON aw.dead_letters (workspace_id, recorded_at DESC, dead_letter_id);
CREATE INDEX dead_letters_status_idx
    ON aw.dead_letters (workspace_id, status, recorded_at DESC, dead_letter_id);
CREATE INDEX dead_letters_event_idx
    ON aw.dead_letters (workspace_id, event_id);
CREATE INDEX dead_letters_project_idx
    ON aw.dead_letters (workspace_id, project_id, recorded_at DESC, dead_letter_id)
    WHERE project_id IS NOT NULL;
