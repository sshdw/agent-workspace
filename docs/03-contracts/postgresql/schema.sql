-- Stage 0 persistence contract for PostgreSQL 18.7. Apply in one transaction.
CREATE SCHEMA aw;

CREATE DOMAIN aw.positive_revision AS bigint CHECK (VALUE > 0);
CREATE DOMAIN aw.nonnegative_counter AS bigint CHECK (VALUE >= 0);
CREATE DOMAIN aw.sha256 AS bytea CHECK (octet_length(VALUE) = 32);
CREATE DOMAIN aw.object_json AS jsonb CHECK (jsonb_typeof(VALUE) = 'object');
CREATE DOMAIN aw.nonnegative_amount AS numeric CHECK (VALUE >= 0 AND VALUE < 'Infinity'::numeric);

CREATE TABLE aw.human_users (
    user_id uuid PRIMARY KEY,
    login_key text NOT NULL UNIQUE,
    display_name text NOT NULL,
    password_verifier text,
    disabled_at timestamptz,
    created_at timestamptz NOT NULL
);

CREATE TABLE aw.web_sessions (
    web_session_id uuid PRIMARY KEY,
    user_id uuid NOT NULL REFERENCES aw.human_users (user_id),
    secret_hash aw.sha256 NOT NULL UNIQUE,
    created_at timestamptz NOT NULL,
    expires_at timestamptz NOT NULL,
    idle_expires_at timestamptz NOT NULL,
    password_verified_at timestamptz,
    revoked_at timestamptz,
    UNIQUE (user_id, web_session_id),
    CHECK (expires_at > created_at),
    CHECK (idle_expires_at > created_at AND idle_expires_at <= expires_at),
    CHECK (password_verified_at >= created_at AND password_verified_at < expires_at),
    CHECK (revoked_at >= created_at)
);

CREATE TABLE aw.workspaces (
    workspace_id uuid PRIMARY KEY,
    name text NOT NULL,
    policy aw.object_json NOT NULL DEFAULT '{}',
    revision aw.positive_revision NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL,
    archived_at timestamptz
);

CREATE TABLE aw.workspace_clocks (
    workspace_id uuid PRIMARY KEY REFERENCES aw.workspaces (workspace_id),
    high_water aw.nonnegative_counter NOT NULL DEFAULT 0,
    retained_through aw.nonnegative_counter NOT NULL DEFAULT 0,
    authz_epoch aw.nonnegative_counter NOT NULL DEFAULT 0,
    history_epoch uuid NOT NULL,
    CHECK (retained_through <= high_water)
);

CREATE TABLE aw.principals (
    workspace_id uuid NOT NULL REFERENCES aw.workspaces (workspace_id),
    principal_id uuid NOT NULL,
    kind text NOT NULL CHECK (kind IN ('human', 'agent', 'service')),
    user_id uuid REFERENCES aw.human_users (user_id),
    owner_principal_id uuid,
    disabled_at timestamptz,
    created_at timestamptz NOT NULL,
    PRIMARY KEY (workspace_id, principal_id),
    UNIQUE (workspace_id, user_id),
    UNIQUE (workspace_id, principal_id, user_id),
    FOREIGN KEY (workspace_id, owner_principal_id) REFERENCES aw.principals (workspace_id, principal_id),
    CHECK ((kind = 'human') = (user_id IS NOT NULL)),
    CHECK ((kind = 'agent') = (owner_principal_id IS NOT NULL)),
    CHECK (owner_principal_id <> principal_id)
);

CREATE TABLE aw.memberships (
    workspace_id uuid NOT NULL,
    principal_id uuid NOT NULL,
    user_id uuid NOT NULL,
    role text NOT NULL CHECK (role IN ('owner', 'admin', 'member', 'viewer')),
    revision aw.positive_revision NOT NULL DEFAULT 1,
    joined_at timestamptz NOT NULL,
    removed_at timestamptz,
    PRIMARY KEY (workspace_id, principal_id),
    FOREIGN KEY (workspace_id, principal_id, user_id)
        REFERENCES aw.principals (workspace_id, principal_id, user_id),
    CHECK (removed_at >= joined_at)
);

-- Creation starts before a workspace exists and follows the stable human account.
CREATE TABLE aw.workspace_creation_operations (
    user_id uuid NOT NULL REFERENCES aw.human_users (user_id),
    operation_id uuid NOT NULL,
    request_fingerprint aw.sha256 NOT NULL,
    workspace_id uuid,
    creator_principal_id uuid,
    outcome text NOT NULL CHECK (outcome IN ('succeeded', 'rejected')),
    response_status integer CHECK (response_status BETWEEN 100 AND 599),
    response_body aw.object_json,
    completed_at timestamptz NOT NULL,
    result_expires_at timestamptz NOT NULL,
    compacted_at timestamptz,
    PRIMARY KEY (user_id, operation_id),
    FOREIGN KEY (workspace_id, creator_principal_id, user_id)
        REFERENCES aw.principals (workspace_id, principal_id, user_id),
    CHECK ((workspace_id IS NULL) = (creator_principal_id IS NULL)),
    CHECK ((outcome = 'succeeded') = (workspace_id IS NOT NULL)),
    CHECK ((response_status IS NULL) = (compacted_at IS NOT NULL)),
    CHECK (compacted_at IS NULL OR response_body IS NULL),
    CHECK (result_expires_at > completed_at),
    CHECK (compacted_at >= result_expires_at)
);
CREATE INDEX workspace_creation_operation_expiry_idx ON aw.workspace_creation_operations (result_expires_at, user_id)
    WHERE compacted_at IS NULL;

CREATE TABLE aw.workspace_groups (
    workspace_id uuid NOT NULL REFERENCES aw.workspaces (workspace_id),
    group_id uuid NOT NULL,
    name text NOT NULL,
    revision aw.positive_revision NOT NULL DEFAULT 1,
    archived_at timestamptz,
    PRIMARY KEY (workspace_id, group_id)
);

CREATE TABLE aw.workspace_group_members (
    workspace_id uuid NOT NULL,
    group_id uuid NOT NULL,
    principal_id uuid NOT NULL,
    added_at timestamptz NOT NULL,
    PRIMARY KEY (workspace_id, group_id, principal_id),
    FOREIGN KEY (workspace_id, group_id) REFERENCES aw.workspace_groups (workspace_id, group_id),
    FOREIGN KEY (workspace_id, principal_id) REFERENCES aw.principals (workspace_id, principal_id)
);

CREATE TABLE aw.invitations (
    workspace_id uuid NOT NULL REFERENCES aw.workspaces (workspace_id),
    invitation_id uuid NOT NULL,
    issued_by_principal_id uuid NOT NULL,
    role text NOT NULL CHECK (role IN ('owner', 'admin', 'member', 'viewer')),
    recipient_login_key text,
    secret_hash aw.sha256 NOT NULL UNIQUE,
    created_at timestamptz NOT NULL,
    expires_at timestamptz NOT NULL,
    accepted_by_principal_id uuid,
    accepted_at timestamptz,
    revoked_at timestamptz,
    PRIMARY KEY (workspace_id, invitation_id),
    FOREIGN KEY (workspace_id, issued_by_principal_id) REFERENCES aw.principals (workspace_id, principal_id),
    FOREIGN KEY (workspace_id, accepted_by_principal_id) REFERENCES aw.memberships (workspace_id, principal_id),
    CHECK (expires_at > created_at),
    CHECK ((accepted_at IS NULL) = (accepted_by_principal_id IS NULL)),
    CHECK (accepted_at >= created_at AND accepted_at < expires_at),
    CHECK (revoked_at >= created_at),
    CHECK (accepted_at IS NULL OR revoked_at IS NULL)
);

CREATE TABLE aw.api_tokens (
    workspace_id uuid NOT NULL,
    api_token_id uuid NOT NULL,
    principal_id uuid NOT NULL,
    issued_by_principal_id uuid NOT NULL,
    previous_token_id uuid,
    secret_hash aw.sha256 NOT NULL UNIQUE,
    permission_ceiling aw.object_json NOT NULL,
    created_at timestamptz NOT NULL,
    expires_at timestamptz NOT NULL,
    revoked_at timestamptz,
    PRIMARY KEY (workspace_id, api_token_id),
    UNIQUE (workspace_id, principal_id, api_token_id),
    FOREIGN KEY (workspace_id, principal_id) REFERENCES aw.principals (workspace_id, principal_id),
    FOREIGN KEY (workspace_id, issued_by_principal_id) REFERENCES aw.principals (workspace_id, principal_id),
    FOREIGN KEY (workspace_id, principal_id, previous_token_id) REFERENCES aw.api_tokens (workspace_id, principal_id, api_token_id),
    CHECK (previous_token_id <> api_token_id),
    CHECK (expires_at > created_at),
    CHECK (revoked_at >= created_at)
);

CREATE TABLE aw.projects (
    workspace_id uuid NOT NULL REFERENCES aw.workspaces (workspace_id),
    project_id uuid NOT NULL,
    name text NOT NULL,
    visibility text NOT NULL DEFAULT 'restricted' CHECK (visibility IN ('restricted', 'workspace')),
    policy aw.object_json NOT NULL DEFAULT '{}',
    revision aw.positive_revision NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL,
    archived_at timestamptz,
    PRIMARY KEY (workspace_id, project_id)
);

-- Typed lookup for heterogeneous links. The owning module creates or archives
-- the lookup and its backing entity together. A lookup conveys no permission.
CREATE TABLE aw.workspace_objects (
    workspace_id uuid NOT NULL REFERENCES aw.workspaces (workspace_id),
    object_id uuid NOT NULL,
    object_type text NOT NULL,
    project_id uuid,
    archived_at timestamptz,
    PRIMARY KEY (workspace_id, object_id),
    UNIQUE (workspace_id, object_type, object_id),
    FOREIGN KEY (workspace_id, project_id) REFERENCES aw.projects (workspace_id, project_id)
);

CREATE TABLE aw.project_grants (
    workspace_id uuid NOT NULL,
    grant_id uuid NOT NULL,
    project_id uuid NOT NULL,
    principal_id uuid NOT NULL,
    granted_by_principal_id uuid NOT NULL,
    parent_grant_id uuid,
    permission_scope aw.object_json NOT NULL,
    revision aw.positive_revision NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL,
    expires_at timestamptz,
    revoked_at timestamptz,
    PRIMARY KEY (workspace_id, grant_id),
    UNIQUE (workspace_id, project_id, grant_id),
    FOREIGN KEY (workspace_id, project_id) REFERENCES aw.projects (workspace_id, project_id),
    FOREIGN KEY (workspace_id, principal_id) REFERENCES aw.principals (workspace_id, principal_id),
    FOREIGN KEY (workspace_id, granted_by_principal_id) REFERENCES aw.principals (workspace_id, principal_id),
    FOREIGN KEY (workspace_id, project_id, parent_grant_id) REFERENCES aw.project_grants (workspace_id, project_id, grant_id),
    CHECK (parent_grant_id <> grant_id),
    CHECK (expires_at > created_at),
    CHECK (revoked_at >= created_at)
);
CREATE INDEX project_grants_subject_idx ON aw.project_grants (workspace_id, principal_id, project_id) WHERE revoked_at IS NULL;

CREATE TABLE aw.integrations (
    workspace_id uuid NOT NULL REFERENCES aw.workspaces (workspace_id),
    integration_id uuid NOT NULL,
    managed_by_principal_id uuid NOT NULL,
    name text NOT NULL,
    kind text NOT NULL CHECK (kind IN ('runner', 'adapter', 'git_connector')),
    status text NOT NULL CHECK (status IN ('active', 'degraded', 'disabled', 'unknown')),
    client_version text,
    capability_manifest aw.object_json NOT NULL DEFAULT '{}',
    revision aw.positive_revision NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL,
    last_seen_at timestamptz,
    status_reason text,
    PRIMARY KEY (workspace_id, integration_id),
    FOREIGN KEY (workspace_id, managed_by_principal_id) REFERENCES aw.principals (workspace_id, principal_id),
    CHECK (last_seen_at >= created_at)
);

CREATE TABLE aw.agents (
    workspace_id uuid NOT NULL,
    agent_id uuid NOT NULL,
    parent_agent_id uuid,
    display_name text NOT NULL,
    harness text,
    harness_version text,
    model text,
    provider text,
    lifecycle text NOT NULL CHECK (lifecycle IN ('active', 'stopped', 'failed', 'expired')),
    lifetime_ends_at timestamptz,
    revision aw.positive_revision NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL,
    PRIMARY KEY (workspace_id, agent_id),
    FOREIGN KEY (workspace_id, agent_id) REFERENCES aw.principals (workspace_id, principal_id),
    FOREIGN KEY (workspace_id, parent_agent_id) REFERENCES aw.agents (workspace_id, agent_id),
    CHECK (parent_agent_id <> agent_id),
    CHECK (lifetime_ends_at > created_at)
);
CREATE INDEX agents_parent_idx ON aw.agents (workspace_id, parent_agent_id);

CREATE TABLE aw.agent_sessions (
    workspace_id uuid NOT NULL,
    session_id uuid NOT NULL,
    agent_id uuid NOT NULL,
    api_token_id uuid NOT NULL,
    integration_id uuid,
    integration_mode text NOT NULL,
    capability_manifest aw.object_json NOT NULL,
    capability_revision aw.positive_revision NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL,
    last_seen_at timestamptz,
    ended_at timestamptz,
    end_reason text,
    PRIMARY KEY (workspace_id, session_id),
    UNIQUE (workspace_id, agent_id, session_id),
    UNIQUE (workspace_id, agent_id, session_id, api_token_id),
    UNIQUE (workspace_id, agent_id, session_id, integration_id),
    FOREIGN KEY (workspace_id, agent_id) REFERENCES aw.agents (workspace_id, agent_id),
    FOREIGN KEY (workspace_id, agent_id, api_token_id) REFERENCES aw.api_tokens (workspace_id, principal_id, api_token_id),
    FOREIGN KEY (workspace_id, integration_id) REFERENCES aw.integrations (workspace_id, integration_id),
    CHECK (last_seen_at >= created_at),
    CHECK (ended_at >= created_at),
    CHECK ((ended_at IS NULL) = (end_reason IS NULL))
);
CREATE INDEX agent_sessions_agent_idx ON aw.agent_sessions (workspace_id, agent_id, last_seen_at DESC);

CREATE TABLE aw.process_observations (
    workspace_id uuid NOT NULL,
    process_observation_id uuid NOT NULL,
    session_id uuid NOT NULL,
    reporter_session_id uuid NOT NULL,
    observed_state text NOT NULL CHECK (observed_state IN ('running', 'paused', 'stopped', 'exited', 'failed', 'unknown')),
    evidence aw.object_json NOT NULL,
    observed_at timestamptz,
    received_at timestamptz NOT NULL,
    PRIMARY KEY (workspace_id, process_observation_id),
    FOREIGN KEY (workspace_id, session_id) REFERENCES aw.agent_sessions (workspace_id, session_id),
    FOREIGN KEY (workspace_id, reporter_session_id) REFERENCES aw.agent_sessions (workspace_id, session_id)
);

CREATE TABLE aw.repositories (
    workspace_id uuid NOT NULL REFERENCES aw.workspaces (workspace_id),
    repository_id uuid NOT NULL,
    name text NOT NULL,
    external_identity text,
    revision aw.positive_revision NOT NULL DEFAULT 1,
    archived_at timestamptz,
    PRIMARY KEY (workspace_id, repository_id),
    UNIQUE (workspace_id, external_identity)
);

CREATE TABLE aw.project_repositories (
    workspace_id uuid NOT NULL,
    project_id uuid NOT NULL,
    repository_id uuid NOT NULL,
    PRIMARY KEY (workspace_id, project_id, repository_id),
    FOREIGN KEY (workspace_id, project_id) REFERENCES aw.projects (workspace_id, project_id),
    FOREIGN KEY (workspace_id, repository_id) REFERENCES aw.repositories (workspace_id, repository_id)
);

CREATE TABLE aw.worktrees (
    workspace_id uuid NOT NULL,
    worktree_id uuid NOT NULL,
    repository_id uuid NOT NULL,
    observed_by_session_id uuid,
    identity_evidence aw.object_json NOT NULL,
    canonical_branch text,
    observed_at timestamptz NOT NULL,
    verification_status text NOT NULL CHECK (verification_status IN ('reported', 'verified', 'unknown')),
    PRIMARY KEY (workspace_id, worktree_id),
    UNIQUE (workspace_id, repository_id, worktree_id),
    FOREIGN KEY (workspace_id, repository_id) REFERENCES aw.repositories (workspace_id, repository_id),
    FOREIGN KEY (workspace_id, observed_by_session_id) REFERENCES aw.agent_sessions (workspace_id, session_id)
);

CREATE TABLE aw.tasks (
    workspace_id uuid NOT NULL,
    task_id uuid NOT NULL,
    project_id uuid NOT NULL,
    parent_task_id uuid,
    created_by_principal_id uuid NOT NULL,
    title text NOT NULL,
    description text NOT NULL DEFAULT '',
    priority integer NOT NULL DEFAULT 0,
    state text NOT NULL CHECK (state IN (
        'todo', 'waiting_dependency', 'claimed', 'working', 'blocked', 'review',
        'done', 'failed', 'cancelled', 'worker_lost', 'available_for_recovery'
    )),
    revision aw.positive_revision NOT NULL DEFAULT 1,
    last_lease_generation aw.nonnegative_counter NOT NULL DEFAULT 0,
    task_scope aw.object_json NOT NULL DEFAULT '{}',
    required_capabilities aw.object_json NOT NULL DEFAULT '{}',
    acceptance_criteria aw.object_json NOT NULL DEFAULT '{}',
    review_policy aw.object_json NOT NULL DEFAULT '{}',
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    archived_at timestamptz,
    PRIMARY KEY (workspace_id, task_id),
    UNIQUE (workspace_id, project_id, task_id),
    FOREIGN KEY (workspace_id, project_id) REFERENCES aw.projects (workspace_id, project_id),
    FOREIGN KEY (workspace_id, project_id, parent_task_id) REFERENCES aw.tasks (workspace_id, project_id, task_id),
    FOREIGN KEY (workspace_id, created_by_principal_id) REFERENCES aw.principals (workspace_id, principal_id),
    CHECK (parent_task_id <> task_id),
    CHECK (updated_at >= created_at),
    CHECK (archived_at >= created_at)
);
CREATE INDEX task_readiness_idx ON aw.tasks (workspace_id, project_id, state, priority DESC, created_at, task_id)
    WHERE archived_at IS NULL;

CREATE TABLE aw.task_dependencies (
    workspace_id uuid NOT NULL,
    task_id uuid NOT NULL,
    predecessor_task_id uuid NOT NULL,
    added_by_principal_id uuid NOT NULL,
    created_at timestamptz NOT NULL,
    PRIMARY KEY (workspace_id, task_id, predecessor_task_id),
    FOREIGN KEY (workspace_id, task_id) REFERENCES aw.tasks (workspace_id, task_id),
    FOREIGN KEY (workspace_id, predecessor_task_id) REFERENCES aw.tasks (workspace_id, task_id),
    FOREIGN KEY (workspace_id, added_by_principal_id) REFERENCES aw.principals (workspace_id, principal_id),
    CHECK (task_id <> predecessor_task_id)
);
CREATE INDEX task_dependencies_reverse_idx ON aw.task_dependencies (workspace_id, predecessor_task_id, task_id);

CREATE TABLE aw.task_blockers (
    workspace_id uuid NOT NULL,
    blocker_id uuid NOT NULL,
    task_id uuid NOT NULL,
    opened_by_principal_id uuid NOT NULL,
    reason text NOT NULL,
    created_at timestamptz NOT NULL,
    resolved_by_principal_id uuid,
    resolved_at timestamptz,
    PRIMARY KEY (workspace_id, blocker_id),
    UNIQUE (workspace_id, task_id, blocker_id),
    FOREIGN KEY (workspace_id, task_id) REFERENCES aw.tasks (workspace_id, task_id),
    FOREIGN KEY (workspace_id, opened_by_principal_id) REFERENCES aw.principals (workspace_id, principal_id),
    FOREIGN KEY (workspace_id, resolved_by_principal_id) REFERENCES aw.principals (workspace_id, principal_id),
    CHECK ((resolved_at IS NULL) = (resolved_by_principal_id IS NULL)),
    CHECK (resolved_at >= created_at)
);

CREATE TABLE aw.task_assignments (
    workspace_id uuid NOT NULL,
    assignment_id uuid NOT NULL,
    task_id uuid NOT NULL,
    assignee_principal_id uuid NOT NULL,
    assigned_by_principal_id uuid NOT NULL,
    assigned_at timestamptz NOT NULL,
    ended_at timestamptz,
    PRIMARY KEY (workspace_id, assignment_id),
    FOREIGN KEY (workspace_id, task_id) REFERENCES aw.tasks (workspace_id, task_id),
    FOREIGN KEY (workspace_id, assignee_principal_id) REFERENCES aw.principals (workspace_id, principal_id),
    FOREIGN KEY (workspace_id, assigned_by_principal_id) REFERENCES aw.principals (workspace_id, principal_id),
    CHECK (ended_at >= assigned_at)
);
CREATE UNIQUE INDEX task_one_assignment_idx ON aw.task_assignments (workspace_id, task_id) WHERE ended_at IS NULL;

CREATE TABLE aw.task_attempts (
    workspace_id uuid NOT NULL,
    attempt_id uuid NOT NULL,
    task_id uuid NOT NULL,
    owner_principal_id uuid NOT NULL,
    session_id uuid,
    api_token_id uuid,
    user_id uuid,
    web_session_id uuid,
    generation aw.positive_revision NOT NULL,
    started_at timestamptz NOT NULL,
    ended_at timestamptz,
    end_reason text,
    PRIMARY KEY (workspace_id, attempt_id),
    UNIQUE (workspace_id, task_id, generation),
    UNIQUE (workspace_id, task_id, attempt_id),
    UNIQUE (workspace_id, task_id, attempt_id, generation),
    FOREIGN KEY (workspace_id, task_id) REFERENCES aw.tasks (workspace_id, task_id),
    FOREIGN KEY (workspace_id, owner_principal_id) REFERENCES aw.principals (workspace_id, principal_id),
    FOREIGN KEY (workspace_id, owner_principal_id, api_token_id) REFERENCES aw.api_tokens (workspace_id, principal_id, api_token_id),
    FOREIGN KEY (workspace_id, owner_principal_id, session_id, api_token_id)
        REFERENCES aw.agent_sessions (workspace_id, agent_id, session_id, api_token_id),
    FOREIGN KEY (workspace_id, owner_principal_id, user_id) REFERENCES aw.principals (workspace_id, principal_id, user_id),
    FOREIGN KEY (user_id, web_session_id) REFERENCES aw.web_sessions (user_id, web_session_id),
    CHECK (num_nonnulls(web_session_id, api_token_id) = 1),
    CHECK ((web_session_id IS NULL) = (user_id IS NULL)),
    CHECK (session_id IS NULL OR api_token_id IS NOT NULL),
    CHECK ((ended_at IS NULL) = (end_reason IS NULL)),
    CHECK (ended_at >= started_at)
);
CREATE UNIQUE INDEX task_one_attempt_idx ON aw.task_attempts (workspace_id, task_id) WHERE ended_at IS NULL;
CREATE INDEX task_attempts_token_idx ON aw.task_attempts (workspace_id, api_token_id) WHERE ended_at IS NULL;
CREATE INDEX task_attempts_web_session_idx ON aw.task_attempts (web_session_id, workspace_id) WHERE ended_at IS NULL;

CREATE TABLE aw.task_leases (
    workspace_id uuid NOT NULL,
    lease_id uuid NOT NULL,
    task_id uuid NOT NULL,
    attempt_id uuid NOT NULL,
    generation aw.positive_revision NOT NULL,
    revision aw.positive_revision NOT NULL DEFAULT 1,
    state text NOT NULL DEFAULT 'active' CHECK (state IN ('active', 'released', 'expired', 'revoked')),
    issued_at timestamptz NOT NULL,
    expires_at timestamptz NOT NULL,
    ended_at timestamptz,
    end_reason text,
    PRIMARY KEY (workspace_id, lease_id),
    UNIQUE (workspace_id, attempt_id),
    UNIQUE (workspace_id, task_id, lease_id),
    FOREIGN KEY (workspace_id, task_id, attempt_id, generation)
        REFERENCES aw.task_attempts (workspace_id, task_id, attempt_id, generation),
    CHECK (expires_at > issued_at),
    CHECK ((state = 'active') = (ended_at IS NULL)),
    CHECK ((ended_at IS NULL) = (end_reason IS NULL)),
    CHECK (ended_at >= issued_at)
);
CREATE UNIQUE INDEX task_one_lease_idx ON aw.task_leases (workspace_id, task_id) WHERE ended_at IS NULL;
CREATE INDEX task_lease_expiry_idx ON aw.task_leases (expires_at, workspace_id, task_id) WHERE ended_at IS NULL;

CREATE TABLE aw.task_holds (
    workspace_id uuid NOT NULL,
    hold_id uuid NOT NULL,
    task_id uuid NOT NULL,
    placed_by_principal_id uuid NOT NULL,
    reason text NOT NULL CHECK (length(btrim(reason)) > 0),
    lease_disposition text NOT NULL CHECK (lease_disposition IN ('retain', 'release_for_recovery')),
    retained_lease_id uuid,
    renew_until timestamptz,
    placed_at timestamptz NOT NULL,
    cleared_by_principal_id uuid,
    cleared_at timestamptz,
    PRIMARY KEY (workspace_id, hold_id),
    FOREIGN KEY (workspace_id, task_id) REFERENCES aw.tasks (workspace_id, task_id),
    FOREIGN KEY (workspace_id, task_id, retained_lease_id) REFERENCES aw.task_leases (workspace_id, task_id, lease_id),
    FOREIGN KEY (workspace_id, placed_by_principal_id) REFERENCES aw.principals (workspace_id, principal_id),
    FOREIGN KEY (workspace_id, cleared_by_principal_id) REFERENCES aw.principals (workspace_id, principal_id),
    CHECK ((retained_lease_id IS NULL) = (renew_until IS NULL)),
    CHECK (retained_lease_id IS NULL OR lease_disposition = 'retain'),
    CHECK (renew_until > placed_at),
    CHECK ((cleared_at IS NULL) = (cleared_by_principal_id IS NULL)),
    CHECK (cleared_at >= placed_at)
);
CREATE UNIQUE INDEX task_one_hold_idx ON aw.task_holds (workspace_id, task_id) WHERE cleared_at IS NULL;

CREATE TABLE aw.resource_claims (
    workspace_id uuid NOT NULL,
    resource_claim_id uuid NOT NULL,
    project_id uuid NOT NULL,
    task_id uuid NOT NULL,
    repository_id uuid,
    worktree_id uuid,
    canonical_branch text,
    resource_kind text NOT NULL CHECK (resource_kind IN ('file', 'directory', 'migration', 'contract', 'logical')),
    selector text NOT NULL,
    normalization_profile text NOT NULL,
    access_mode text NOT NULL CHECK (access_mode IN ('shared', 'exclusive')),
    revision aw.positive_revision NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL,
    retired_at timestamptz,
    PRIMARY KEY (workspace_id, resource_claim_id),
    UNIQUE (workspace_id, task_id, resource_claim_id),
    FOREIGN KEY (workspace_id, project_id, task_id) REFERENCES aw.tasks (workspace_id, project_id, task_id),
    FOREIGN KEY (workspace_id, project_id, repository_id) REFERENCES aw.project_repositories (workspace_id, project_id, repository_id),
    FOREIGN KEY (workspace_id, repository_id, worktree_id) REFERENCES aw.worktrees (workspace_id, repository_id, worktree_id),
    CHECK (resource_kind NOT IN ('file', 'directory') OR repository_id IS NOT NULL),
    CHECK (worktree_id IS NULL OR repository_id IS NOT NULL),
    CHECK (canonical_branch IS NULL OR repository_id IS NOT NULL),
    CHECK (length(selector) > 0),
    CHECK (retired_at >= created_at)
);

CREATE TABLE aw.resource_locks (
    workspace_id uuid NOT NULL,
    resource_lock_id uuid NOT NULL,
    task_id uuid NOT NULL,
    resource_claim_id uuid NOT NULL,
    lease_id uuid NOT NULL,
    protection text NOT NULL CHECK (protection IN ('advisory', 'enforced')),
    enforcement_reference text,
    acquired_at timestamptz NOT NULL,
    expires_at timestamptz NOT NULL,
    released_at timestamptz,
    PRIMARY KEY (workspace_id, resource_lock_id),
    FOREIGN KEY (workspace_id, task_id, resource_claim_id)
        REFERENCES aw.resource_claims (workspace_id, task_id, resource_claim_id),
    FOREIGN KEY (workspace_id, task_id, lease_id) REFERENCES aw.task_leases (workspace_id, task_id, lease_id),
    CHECK ((protection = 'enforced') = (enforcement_reference IS NOT NULL)),
    CHECK (expires_at > acquired_at),
    CHECK (released_at >= acquired_at)
);
CREATE UNIQUE INDEX resource_one_active_lock_idx ON aw.resource_locks (workspace_id, resource_claim_id) WHERE released_at IS NULL;
CREATE INDEX resource_locks_lease_idx ON aw.resource_locks (workspace_id, lease_id) WHERE released_at IS NULL;
CREATE INDEX resource_claims_active_scope_idx ON aw.resource_claims (workspace_id, repository_id, worktree_id, canonical_branch)
    WHERE retired_at IS NULL;

CREATE TABLE aw.resource_quarantines (
    workspace_id uuid NOT NULL,
    quarantine_id uuid NOT NULL,
    task_id uuid NOT NULL,
    resource_claim_id uuid NOT NULL,
    owner_principal_id uuid NOT NULL,
    reason text NOT NULL CHECK (length(btrim(reason)) > 0),
    created_at timestamptz NOT NULL,
    review_due_at timestamptz NOT NULL,
    escalation_due_at timestamptz NOT NULL,
    escalation_blocker_id uuid,
    released_by_principal_id uuid,
    released_at timestamptz,
    release_reason text CHECK (length(btrim(release_reason)) > 0),
    release_evidence aw.object_json,
    PRIMARY KEY (workspace_id, quarantine_id),
    FOREIGN KEY (workspace_id, task_id, resource_claim_id)
        REFERENCES aw.resource_claims (workspace_id, task_id, resource_claim_id),
    FOREIGN KEY (workspace_id, owner_principal_id) REFERENCES aw.principals (workspace_id, principal_id),
    FOREIGN KEY (workspace_id, task_id, escalation_blocker_id) REFERENCES aw.task_blockers (workspace_id, task_id, blocker_id),
    FOREIGN KEY (workspace_id, released_by_principal_id) REFERENCES aw.principals (workspace_id, principal_id),
    CHECK (review_due_at > created_at AND escalation_due_at >= review_due_at AND isfinite(escalation_due_at)),
    CHECK (num_nonnulls(released_by_principal_id, released_at, release_reason, release_evidence) IN (0, 4)),
    CHECK (release_evidence <> '{}'::jsonb),
    CHECK (released_at >= created_at)
);
CREATE UNIQUE INDEX resource_one_quarantine_idx ON aw.resource_quarantines (workspace_id, resource_claim_id) WHERE released_at IS NULL;

CREATE TABLE aw.resource_conflicts (
    workspace_id uuid NOT NULL,
    conflict_id uuid NOT NULL,
    requesting_claim_id uuid NOT NULL,
    conflicting_lock_id uuid NOT NULL,
    assessment text NOT NULL CHECK (assessment IN ('block', 'warn', 'indeterminate')),
    reason text NOT NULL CHECK (length(btrim(reason)) BETWEEN 1 AND 1000),
    evidence aw.object_json NOT NULL,
    revision aw.positive_revision NOT NULL DEFAULT 1,
    occurred_at timestamptz NOT NULL,
    resolved_at timestamptz,
    PRIMARY KEY (workspace_id, conflict_id),
    UNIQUE (workspace_id, conflict_id, requesting_claim_id, assessment),
    FOREIGN KEY (workspace_id, requesting_claim_id) REFERENCES aw.resource_claims (workspace_id, resource_claim_id),
    FOREIGN KEY (workspace_id, conflicting_lock_id) REFERENCES aw.resource_locks (workspace_id, resource_lock_id),
    CHECK (resolved_at >= occurred_at)
);

CREATE TABLE aw.resource_conflict_overrides (
    workspace_id uuid NOT NULL,
    override_id uuid NOT NULL,
    conflict_id uuid NOT NULL,
    conflict_revision aw.positive_revision NOT NULL,
    assessment text NOT NULL CHECK (assessment IN ('block', 'indeterminate')),
    task_id uuid NOT NULL,
    requesting_claim_id uuid NOT NULL,
    authorized_by_principal_id uuid NOT NULL,
    authorized_by_user_id uuid NOT NULL,
    audit_id uuid NOT NULL,
    reason text NOT NULL CHECK (length(btrim(reason)) BETWEEN 1 AND 1000),
    created_at timestamptz NOT NULL,
    expires_at timestamptz NOT NULL,
    PRIMARY KEY (workspace_id, override_id),
    UNIQUE (workspace_id, conflict_id, conflict_revision),
    UNIQUE (workspace_id, audit_id),
    FOREIGN KEY (workspace_id, conflict_id, requesting_claim_id, assessment)
        REFERENCES aw.resource_conflicts (workspace_id, conflict_id, requesting_claim_id, assessment),
    FOREIGN KEY (workspace_id, task_id, requesting_claim_id)
        REFERENCES aw.resource_claims (workspace_id, task_id, resource_claim_id),
    FOREIGN KEY (workspace_id, authorized_by_principal_id, authorized_by_user_id)
        REFERENCES aw.principals (workspace_id, principal_id, user_id),
    CHECK (expires_at > created_at AND isfinite(expires_at))
);

CREATE TABLE aw.folders (
    workspace_id uuid NOT NULL,
    folder_id uuid NOT NULL,
    project_id uuid,
    parent_folder_id uuid,
    name text NOT NULL,
    revision aw.positive_revision NOT NULL DEFAULT 1,
    archived_at timestamptz,
    PRIMARY KEY (workspace_id, folder_id),
    FOREIGN KEY (workspace_id) REFERENCES aw.workspaces (workspace_id),
    FOREIGN KEY (workspace_id, project_id) REFERENCES aw.projects (workspace_id, project_id),
    FOREIGN KEY (workspace_id, parent_folder_id) REFERENCES aw.folders (workspace_id, folder_id),
    CHECK (parent_folder_id <> folder_id)
);

CREATE TABLE aw.artifacts (
    workspace_id uuid NOT NULL,
    artifact_id uuid NOT NULL,
    project_id uuid,
    folder_id uuid,
    created_by_principal_id uuid NOT NULL,
    name text NOT NULL,
    revision aw.positive_revision NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL,
    archived_at timestamptz,
    PRIMARY KEY (workspace_id, artifact_id),
    FOREIGN KEY (workspace_id) REFERENCES aw.workspaces (workspace_id),
    FOREIGN KEY (workspace_id, project_id) REFERENCES aw.projects (workspace_id, project_id),
    FOREIGN KEY (workspace_id, folder_id) REFERENCES aw.folders (workspace_id, folder_id),
    FOREIGN KEY (workspace_id, created_by_principal_id) REFERENCES aw.principals (workspace_id, principal_id)
);

CREATE TABLE aw.artifact_blobs (
    workspace_id uuid NOT NULL REFERENCES aw.workspaces (workspace_id),
    sha256 aw.sha256 NOT NULL,
    byte_count aw.nonnegative_counter NOT NULL,
    state text NOT NULL CHECK (state IN ('available', 'unavailable', 'deleting')),
    verified_at timestamptz NOT NULL,
    unreferenced_since timestamptz,
    deleting_since timestamptz,
    delete_claim_id uuid,
    PRIMARY KEY (workspace_id, sha256),
    CHECK ((state = 'deleting') = (deleting_since IS NOT NULL)),
    CHECK ((state = 'deleting') = (delete_claim_id IS NOT NULL)),
    CHECK (state <> 'deleting' OR unreferenced_since IS NOT NULL)
);

CREATE TABLE aw.artifact_uploads (
    workspace_id uuid NOT NULL,
    upload_id uuid NOT NULL,
    artifact_id uuid NOT NULL,
    created_by_principal_id uuid NOT NULL,
    api_token_id uuid,
    user_id uuid,
    web_session_id uuid,
    task_id uuid,
    attempt_id uuid,
    generation aw.positive_revision,
    expected_task_revision aw.positive_revision,
    expected_artifact_revision aw.positive_revision NOT NULL,
    expected_sha256 aw.sha256 NOT NULL,
    expected_byte_count aw.nonnegative_counter NOT NULL,
    state text NOT NULL CHECK (state IN ('pending', 'staged', 'published', 'failed', 'expired')),
    created_at timestamptz NOT NULL,
    expires_at timestamptz NOT NULL,
    finished_at timestamptz,
    failure_code text,
    PRIMARY KEY (workspace_id, upload_id),
    UNIQUE (workspace_id, artifact_id, upload_id),
    FOREIGN KEY (workspace_id, artifact_id) REFERENCES aw.artifacts (workspace_id, artifact_id),
    FOREIGN KEY (workspace_id, created_by_principal_id) REFERENCES aw.principals (workspace_id, principal_id),
    FOREIGN KEY (workspace_id, created_by_principal_id, api_token_id) REFERENCES aw.api_tokens (workspace_id, principal_id, api_token_id),
    FOREIGN KEY (workspace_id, created_by_principal_id, user_id) REFERENCES aw.principals (workspace_id, principal_id, user_id),
    FOREIGN KEY (user_id, web_session_id) REFERENCES aw.web_sessions (user_id, web_session_id),
    FOREIGN KEY (workspace_id, task_id) REFERENCES aw.tasks (workspace_id, task_id),
    FOREIGN KEY (workspace_id, task_id, attempt_id, generation)
        REFERENCES aw.task_attempts (workspace_id, task_id, attempt_id, generation),
    CHECK (num_nonnulls(web_session_id, api_token_id) = 1),
    CHECK ((web_session_id IS NULL) = (user_id IS NULL)),
    CHECK ((task_id IS NULL) = (expected_task_revision IS NULL)),
    CHECK (num_nonnulls(attempt_id, generation) IN (0, 2)),
    CHECK (attempt_id IS NULL OR task_id IS NOT NULL),
    CHECK (expires_at > created_at),
    CHECK (finished_at >= created_at),
    CHECK ((state IN ('published', 'failed', 'expired')) = (finished_at IS NOT NULL)),
    CHECK ((state IN ('failed', 'expired')) = (failure_code IS NOT NULL))
);
CREATE INDEX artifact_upload_expiry_idx ON aw.artifact_uploads (expires_at, workspace_id, upload_id)
    WHERE state IN ('pending', 'staged');

CREATE TABLE aw.artifact_versions (
    workspace_id uuid NOT NULL,
    artifact_version_id uuid NOT NULL,
    artifact_id uuid NOT NULL,
    upload_id uuid NOT NULL,
    version aw.positive_revision NOT NULL,
    published_by_principal_id uuid NOT NULL,
    sha256 aw.sha256 NOT NULL,
    byte_count aw.nonnegative_counter NOT NULL,
    media_type text,
    published_at timestamptz NOT NULL,
    withdrawn_at timestamptz,
    PRIMARY KEY (workspace_id, artifact_version_id),
    UNIQUE (workspace_id, artifact_id, version),
    UNIQUE (workspace_id, artifact_id, artifact_version_id),
    UNIQUE (workspace_id, artifact_version_id, sha256),
    UNIQUE (workspace_id, upload_id),
    FOREIGN KEY (workspace_id, artifact_id, upload_id) REFERENCES aw.artifact_uploads (workspace_id, artifact_id, upload_id),
    FOREIGN KEY (workspace_id, published_by_principal_id) REFERENCES aw.principals (workspace_id, principal_id),
    CHECK (withdrawn_at >= published_at)
);

-- A reference pins bytes independently of immutable version history.
CREATE TABLE aw.artifact_blob_refs (
    workspace_id uuid NOT NULL,
    artifact_version_id uuid NOT NULL,
    sha256 aw.sha256 NOT NULL,
    PRIMARY KEY (workspace_id, artifact_version_id),
    FOREIGN KEY (workspace_id, artifact_version_id, sha256) REFERENCES aw.artifact_versions (workspace_id, artifact_version_id, sha256),
    FOREIGN KEY (workspace_id, sha256) REFERENCES aw.artifact_blobs (workspace_id, sha256)
);
CREATE INDEX artifact_blob_refs_digest_idx ON aw.artifact_blob_refs (workspace_id, sha256);

CREATE TABLE aw.artifact_pins (
    workspace_id uuid NOT NULL,
    pin_id uuid NOT NULL,
    artifact_version_id uuid NOT NULL,
    owner_principal_id uuid NOT NULL,
    purpose text NOT NULL,
    purpose_reference uuid NOT NULL,
    created_at timestamptz NOT NULL,
    expires_at timestamptz,
    released_at timestamptz,
    pinned_artifact_version_id uuid GENERATED ALWAYS AS (
        CASE WHEN released_at IS NULL THEN artifact_version_id END
    ) STORED,
    PRIMARY KEY (workspace_id, pin_id),
    FOREIGN KEY (workspace_id, artifact_version_id) REFERENCES aw.artifact_versions (workspace_id, artifact_version_id),
    FOREIGN KEY (workspace_id, pinned_artifact_version_id) REFERENCES aw.artifact_blob_refs (workspace_id, artifact_version_id),
    FOREIGN KEY (workspace_id, owner_principal_id) REFERENCES aw.principals (workspace_id, principal_id),
    CHECK (expires_at > created_at),
    CHECK (released_at >= created_at)
);
CREATE INDEX artifact_pins_live_version_idx ON aw.artifact_pins (workspace_id, pinned_artifact_version_id)
    WHERE pinned_artifact_version_id IS NOT NULL;

CREATE TABLE aw.task_artifacts (
    workspace_id uuid NOT NULL,
    task_id uuid NOT NULL,
    artifact_version_id uuid NOT NULL,
    relation text NOT NULL CHECK (relation IN ('input', 'output', 'evidence')),
    PRIMARY KEY (workspace_id, task_id, artifact_version_id, relation),
    FOREIGN KEY (workspace_id, task_id) REFERENCES aw.tasks (workspace_id, task_id),
    FOREIGN KEY (workspace_id, artifact_version_id) REFERENCES aw.artifact_versions (workspace_id, artifact_version_id)
);

CREATE TABLE aw.git_links (
    workspace_id uuid NOT NULL,
    git_link_id uuid NOT NULL,
    project_id uuid NOT NULL,
    repository_id uuid NOT NULL,
    task_id uuid,
    recorded_by_principal_id uuid NOT NULL,
    kind text NOT NULL CHECK (kind IN ('branch', 'commit', 'diff', 'pull_request', 'ci', 'merge')),
    external_reference text NOT NULL,
    evidence aw.object_json NOT NULL DEFAULT '{}',
    verification_status text NOT NULL CHECK (verification_status IN ('reported', 'verified', 'unknown')),
    recorded_at timestamptz NOT NULL,
    verified_at timestamptz,
    PRIMARY KEY (workspace_id, git_link_id),
    FOREIGN KEY (workspace_id, project_id, repository_id) REFERENCES aw.project_repositories (workspace_id, project_id, repository_id),
    FOREIGN KEY (workspace_id, project_id, task_id) REFERENCES aw.tasks (workspace_id, project_id, task_id),
    FOREIGN KEY (workspace_id, recorded_by_principal_id) REFERENCES aw.principals (workspace_id, principal_id),
    CHECK ((verification_status = 'verified') = (verified_at IS NOT NULL)),
    CHECK (verified_at >= recorded_at)
);

CREATE TABLE aw.task_results (
    workspace_id uuid NOT NULL,
    result_id uuid NOT NULL,
    task_id uuid NOT NULL,
    attempt_id uuid NOT NULL,
    version aw.positive_revision NOT NULL,
    published_by_principal_id uuid NOT NULL,
    summary text NOT NULL,
    git_link_id uuid,
    published_at timestamptz NOT NULL,
    PRIMARY KEY (workspace_id, result_id),
    UNIQUE (workspace_id, task_id, result_id),
    UNIQUE (workspace_id, task_id, version),
    FOREIGN KEY (workspace_id, task_id, attempt_id) REFERENCES aw.task_attempts (workspace_id, task_id, attempt_id),
    FOREIGN KEY (workspace_id, git_link_id) REFERENCES aw.git_links (workspace_id, git_link_id),
    FOREIGN KEY (workspace_id, published_by_principal_id) REFERENCES aw.principals (workspace_id, principal_id)
);

ALTER TABLE aw.tasks ADD COLUMN current_result_id uuid;
ALTER TABLE aw.tasks ADD FOREIGN KEY (workspace_id, task_id, current_result_id)
    REFERENCES aw.task_results (workspace_id, task_id, result_id);

CREATE TABLE aw.result_artifacts (
    workspace_id uuid NOT NULL,
    result_id uuid NOT NULL,
    artifact_version_id uuid NOT NULL,
    PRIMARY KEY (workspace_id, result_id, artifact_version_id),
    FOREIGN KEY (workspace_id, result_id) REFERENCES aw.task_results (workspace_id, result_id),
    FOREIGN KEY (workspace_id, artifact_version_id) REFERENCES aw.artifact_versions (workspace_id, artifact_version_id)
);

CREATE TABLE aw.reviews (
    workspace_id uuid NOT NULL,
    review_id uuid NOT NULL,
    task_id uuid NOT NULL,
    result_id uuid NOT NULL,
    requested_by_principal_id uuid NOT NULL,
    reviewer_principal_id uuid,
    review_kind text NOT NULL CHECK (review_kind IN ('human', 'agent', 'ci')),
    state text NOT NULL CHECK (state IN ('requested', 'completed', 'cancelled')),
    verdict text CHECK (verdict IN ('approved', 'changes_requested', 'rejected')),
    policy_snapshot aw.object_json NOT NULL,
    findings aw.object_json,
    requested_at timestamptz NOT NULL,
    resolved_at timestamptz,
    PRIMARY KEY (workspace_id, review_id),
    FOREIGN KEY (workspace_id, task_id, result_id) REFERENCES aw.task_results (workspace_id, task_id, result_id),
    FOREIGN KEY (workspace_id, requested_by_principal_id) REFERENCES aw.principals (workspace_id, principal_id),
    FOREIGN KEY (workspace_id, reviewer_principal_id) REFERENCES aw.principals (workspace_id, principal_id),
    CHECK ((state = 'completed') = (verdict IS NOT NULL)),
    CHECK (state <> 'completed' OR (reviewer_principal_id IS NOT NULL AND findings IS NOT NULL)),
    CHECK ((state <> 'requested') = (resolved_at IS NOT NULL)),
    CHECK (resolved_at >= requested_at)
);
CREATE INDEX reviews_result_idx ON aw.reviews (workspace_id, result_id, state);

CREATE TABLE aw.review_evidence (
    workspace_id uuid NOT NULL,
    evidence_id uuid NOT NULL,
    review_id uuid NOT NULL,
    status text NOT NULL CHECK (status IN ('reported', 'verified', 'not_run', 'failed', 'unknown')),
    check_name text NOT NULL,
    git_link_id uuid,
    artifact_version_id uuid,
    recorded_at timestamptz NOT NULL,
    PRIMARY KEY (workspace_id, evidence_id),
    FOREIGN KEY (workspace_id, review_id) REFERENCES aw.reviews (workspace_id, review_id),
    FOREIGN KEY (workspace_id, git_link_id) REFERENCES aw.git_links (workspace_id, git_link_id),
    FOREIGN KEY (workspace_id, artifact_version_id) REFERENCES aw.artifact_versions (workspace_id, artifact_version_id),
    CHECK (status <> 'verified' OR num_nonnulls(git_link_id, artifact_version_id) > 0)
);

CREATE TABLE aw.knowledge_items (
    workspace_id uuid NOT NULL REFERENCES aw.workspaces (workspace_id),
    knowledge_id uuid NOT NULL,
    project_id uuid,
    created_by_principal_id uuid NOT NULL,
    kind text NOT NULL CHECK (kind IN (
        'note', 'decision', 'research', 'spec', 'known_issue', 'runbook', 'incident', 'review', 'artifact', 'contract'
    )),
    revision aw.positive_revision NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL,
    archived_at timestamptz,
    PRIMARY KEY (workspace_id, knowledge_id),
    FOREIGN KEY (workspace_id, project_id) REFERENCES aw.projects (workspace_id, project_id),
    FOREIGN KEY (workspace_id, created_by_principal_id) REFERENCES aw.principals (workspace_id, principal_id),
    CHECK (archived_at >= created_at)
);

CREATE TABLE aw.knowledge_versions (
    workspace_id uuid NOT NULL,
    knowledge_version_id uuid NOT NULL,
    knowledge_id uuid NOT NULL,
    version aw.positive_revision NOT NULL,
    title text NOT NULL,
    content text,
    sources aw.object_json NOT NULL DEFAULT '{}',
    artifact_version_id uuid,
    review_id uuid,
    author_principal_id uuid NOT NULL,
    state text NOT NULL CHECK (state IN ('draft', 'proposed', 'active', 'superseded', 'rejected')),
    approved_by_principal_id uuid,
    approved_at timestamptz,
    replaced_by_knowledge_version_id uuid,
    disposition_reason text,
    created_at timestamptz NOT NULL,
    PRIMARY KEY (workspace_id, knowledge_version_id),
    UNIQUE (workspace_id, knowledge_id, version),
    FOREIGN KEY (workspace_id, knowledge_id) REFERENCES aw.knowledge_items (workspace_id, knowledge_id),
    FOREIGN KEY (workspace_id, author_principal_id) REFERENCES aw.principals (workspace_id, principal_id),
    FOREIGN KEY (workspace_id, approved_by_principal_id) REFERENCES aw.principals (workspace_id, principal_id),
    FOREIGN KEY (workspace_id, artifact_version_id) REFERENCES aw.artifact_versions (workspace_id, artifact_version_id),
    FOREIGN KEY (workspace_id, review_id) REFERENCES aw.reviews (workspace_id, review_id),
    FOREIGN KEY (workspace_id, replaced_by_knowledge_version_id) REFERENCES aw.knowledge_versions (workspace_id, knowledge_version_id),
    CHECK (num_nonnulls(content, artifact_version_id, review_id) > 0),
    CHECK ((state IN ('active', 'superseded')) = (approved_by_principal_id IS NOT NULL)),
    CHECK ((approved_at IS NULL) = (approved_by_principal_id IS NULL)),
    CHECK ((state = 'superseded') = (replaced_by_knowledge_version_id IS NOT NULL)),
    CHECK (state NOT IN ('superseded', 'rejected') OR nullif(btrim(disposition_reason), '') IS NOT NULL),
    CHECK (replaced_by_knowledge_version_id <> knowledge_version_id),
    CHECK (approved_at >= created_at)
);
CREATE UNIQUE INDEX knowledge_one_active_idx ON aw.knowledge_versions (workspace_id, knowledge_id) WHERE state = 'active';

CREATE TABLE aw.task_knowledge (
    workspace_id uuid NOT NULL,
    task_id uuid NOT NULL,
    knowledge_version_id uuid NOT NULL,
    required boolean NOT NULL DEFAULT false,
    PRIMARY KEY (workspace_id, task_id, knowledge_version_id),
    FOREIGN KEY (workspace_id, task_id) REFERENCES aw.tasks (workspace_id, task_id),
    FOREIGN KEY (workspace_id, knowledge_version_id) REFERENCES aw.knowledge_versions (workspace_id, knowledge_version_id)
);

CREATE TABLE aw.knowledge_links (
    workspace_id uuid NOT NULL,
    knowledge_version_id uuid NOT NULL,
    target_type text NOT NULL,
    target_id uuid NOT NULL,
    relation text NOT NULL,
    PRIMARY KEY (workspace_id, knowledge_version_id, target_type, target_id, relation),
    FOREIGN KEY (workspace_id, knowledge_version_id) REFERENCES aw.knowledge_versions (workspace_id, knowledge_version_id),
    FOREIGN KEY (workspace_id, target_type, target_id) REFERENCES aw.workspace_objects (workspace_id, object_type, object_id)
);

CREATE TABLE aw.checkpoints (
    workspace_id uuid NOT NULL,
    checkpoint_id uuid NOT NULL,
    task_id uuid NOT NULL,
    attempt_id uuid NOT NULL,
    generation aw.positive_revision NOT NULL,
    version aw.positive_revision NOT NULL,
    author_principal_id uuid NOT NULL,
    git_link_id uuid,
    progress aw.object_json NOT NULL,
    recovery_completeness text NOT NULL CHECK (recovery_completeness IN ('complete', 'partial', 'unknown')),
    created_at timestamptz NOT NULL,
    PRIMARY KEY (workspace_id, checkpoint_id),
    UNIQUE (workspace_id, task_id, attempt_id, checkpoint_id),
    UNIQUE (workspace_id, attempt_id, version),
    FOREIGN KEY (workspace_id, task_id, attempt_id, generation)
        REFERENCES aw.task_attempts (workspace_id, task_id, attempt_id, generation),
    FOREIGN KEY (workspace_id, author_principal_id) REFERENCES aw.principals (workspace_id, principal_id),
    FOREIGN KEY (workspace_id, git_link_id) REFERENCES aw.git_links (workspace_id, git_link_id)
);

ALTER TABLE aw.task_attempts ADD COLUMN current_checkpoint_id uuid;
ALTER TABLE aw.task_attempts ADD FOREIGN KEY (workspace_id, task_id, attempt_id, current_checkpoint_id)
    REFERENCES aw.checkpoints (workspace_id, task_id, attempt_id, checkpoint_id);

CREATE TABLE aw.checkpoint_artifacts (
    workspace_id uuid NOT NULL,
    checkpoint_id uuid NOT NULL,
    artifact_version_id uuid NOT NULL,
    purpose text NOT NULL CHECK (purpose IN ('patch', 'snapshot', 'evidence', 'input', 'output')),
    PRIMARY KEY (workspace_id, checkpoint_id, artifact_version_id, purpose),
    FOREIGN KEY (workspace_id, checkpoint_id) REFERENCES aw.checkpoints (workspace_id, checkpoint_id),
    FOREIGN KEY (workspace_id, artifact_version_id) REFERENCES aw.artifact_versions (workspace_id, artifact_version_id)
);

CREATE TABLE aw.checkpoint_knowledge (
    workspace_id uuid NOT NULL,
    checkpoint_id uuid NOT NULL,
    knowledge_version_id uuid NOT NULL,
    PRIMARY KEY (workspace_id, checkpoint_id, knowledge_version_id),
    FOREIGN KEY (workspace_id, checkpoint_id) REFERENCES aw.checkpoints (workspace_id, checkpoint_id),
    FOREIGN KEY (workspace_id, knowledge_version_id) REFERENCES aw.knowledge_versions (workspace_id, knowledge_version_id)
);

CREATE TABLE aw.recovery_packages (
    workspace_id uuid NOT NULL,
    recovery_package_id uuid NOT NULL,
    task_id uuid NOT NULL,
    attempt_id uuid NOT NULL,
    checkpoint_id uuid,
    state text NOT NULL CHECK (state IN ('preparing', 'ready', 'blocked', 'claimed', 'closed')),
    completeness text NOT NULL CHECK (completeness IN ('complete', 'partial', 'unknown')),
    observed_loss_cause text NOT NULL,
    missing_evidence aw.object_json NOT NULL DEFAULT '{}',
    claimed_attempt_id uuid,
    revision aw.positive_revision NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    PRIMARY KEY (workspace_id, recovery_package_id),
    UNIQUE (workspace_id, task_id, recovery_package_id),
    UNIQUE (workspace_id, attempt_id),
    FOREIGN KEY (workspace_id, task_id, attempt_id) REFERENCES aw.task_attempts (workspace_id, task_id, attempt_id),
    FOREIGN KEY (workspace_id, task_id, attempt_id, checkpoint_id)
        REFERENCES aw.checkpoints (workspace_id, task_id, attempt_id, checkpoint_id),
    FOREIGN KEY (workspace_id, task_id, claimed_attempt_id) REFERENCES aw.task_attempts (workspace_id, task_id, attempt_id),
    CHECK (state <> 'claimed' OR claimed_attempt_id IS NOT NULL),
    CHECK (claimed_attempt_id IS NULL OR (state IN ('claimed', 'closed') AND claimed_attempt_id <> attempt_id)),
    CHECK (updated_at >= created_at)
);

ALTER TABLE aw.tasks ADD COLUMN current_recovery_id uuid;
ALTER TABLE aw.tasks ADD FOREIGN KEY (workspace_id, task_id, current_recovery_id)
    REFERENCES aw.recovery_packages (workspace_id, task_id, recovery_package_id);

CREATE TABLE aw.recovery_components (
    workspace_id uuid NOT NULL,
    recovery_package_id uuid NOT NULL,
    component_id uuid NOT NULL,
    component_kind text NOT NULL,
    status text NOT NULL CHECK (status IN ('verified', 'reported', 'missing', 'unavailable', 'unknown')),
    target_type text,
    target_id uuid,
    reason text,
    PRIMARY KEY (workspace_id, component_id),
    FOREIGN KEY (workspace_id, recovery_package_id) REFERENCES aw.recovery_packages (workspace_id, recovery_package_id),
    FOREIGN KEY (workspace_id, target_type, target_id) REFERENCES aw.workspace_objects (workspace_id, object_type, object_id),
    CHECK ((target_type IS NULL) = (target_id IS NULL))
);

CREATE TABLE aw.salvage_proposals (
    workspace_id uuid NOT NULL,
    salvage_id uuid NOT NULL,
    recovery_package_id uuid NOT NULL,
    proposed_by_principal_id uuid NOT NULL,
    artifact_version_id uuid NOT NULL,
    git_link_id uuid,
    expected_recovery_revision aw.positive_revision NOT NULL,
    revision aw.positive_revision NOT NULL DEFAULT 1,
    state text NOT NULL CHECK (state IN ('proposed', 'accepted', 'rejected')),
    reason text NOT NULL CHECK (length(btrim(reason)) > 0),
    proposed_at timestamptz NOT NULL,
    decided_by_principal_id uuid,
    decided_at timestamptz,
    decision_reason text,
    PRIMARY KEY (workspace_id, salvage_id),
    FOREIGN KEY (workspace_id, recovery_package_id) REFERENCES aw.recovery_packages (workspace_id, recovery_package_id),
    FOREIGN KEY (workspace_id, proposed_by_principal_id) REFERENCES aw.principals (workspace_id, principal_id),
    FOREIGN KEY (workspace_id, artifact_version_id) REFERENCES aw.artifact_versions (workspace_id, artifact_version_id),
    FOREIGN KEY (workspace_id, git_link_id) REFERENCES aw.git_links (workspace_id, git_link_id),
    FOREIGN KEY (workspace_id, decided_by_principal_id) REFERENCES aw.principals (workspace_id, principal_id),
    CHECK (num_nonnulls(decided_by_principal_id, decided_at, decision_reason) IN (0, 3)),
    CHECK ((state = 'proposed') = (decided_at IS NULL)),
    CHECK (decided_at >= proposed_at)
);

-- A committed operation represents the stable Hub outcome. Compaction removes
-- the response but retains the scoped identifier and request fingerprint.
CREATE TABLE aw.operations (
    workspace_id uuid NOT NULL,
    actor_principal_id uuid NOT NULL,
    operation_id uuid NOT NULL,
    operation_kind text NOT NULL,
    request_fingerprint aw.sha256 NOT NULL,
    target_type text,
    target_id uuid,
    outcome text NOT NULL CHECK (outcome IN ('succeeded', 'rejected', 'accepted')),
    response_status integer CHECK (response_status BETWEEN 100 AND 599),
    response_body aw.object_json,
    completed_at timestamptz NOT NULL,
    result_expires_at timestamptz NOT NULL,
    compacted_at timestamptz,
    PRIMARY KEY (workspace_id, actor_principal_id, operation_id),
    FOREIGN KEY (workspace_id, actor_principal_id) REFERENCES aw.principals (workspace_id, principal_id),
    CHECK ((target_type IS NULL) = (target_id IS NULL)),
    CHECK ((response_status IS NULL) = (compacted_at IS NOT NULL)),
    CHECK (compacted_at IS NULL OR response_body IS NULL),
    CHECK (result_expires_at > completed_at),
    CHECK (compacted_at >= result_expires_at)
);
CREATE INDEX operation_result_expiry_idx ON aw.operations (result_expires_at, workspace_id) WHERE compacted_at IS NULL;

CREATE TABLE aw.external_operations (
    workspace_id uuid NOT NULL,
    external_operation_id uuid NOT NULL,
    actor_principal_id uuid NOT NULL,
    operation_id uuid NOT NULL,
    project_id uuid,
    repository_id uuid,
    task_id uuid,
    attempt_id uuid,
    session_id uuid,
    api_token_id uuid,
    user_id uuid,
    web_session_id uuid,
    destination_kind text NOT NULL,
    action text NOT NULL CHECK (action IN (
        'create_branch', 'create_worktree', 'create_pull_request', 'merge', 'rebase',
        'force_push', 'reset', 'delete_branch', 'deploy', 'revert',
        'launch', 'pause', 'resume', 'stop', 'kill'
    )),
    safe_target aw.object_json NOT NULL,
    destination_idempotency_key text,
    state text NOT NULL CHECK (state IN (
        'pending', 'dispatching', 'acknowledged', 'confirmed', 'failed', 'unknown'
    )),
    evidence aw.object_json,
    revision aw.positive_revision NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL,
    updated_at timestamptz NOT NULL,
    PRIMARY KEY (workspace_id, external_operation_id),
    UNIQUE (workspace_id, external_operation_id, action),
    UNIQUE (workspace_id, actor_principal_id, operation_id),
    FOREIGN KEY (workspace_id, actor_principal_id, operation_id) REFERENCES aw.operations (workspace_id, actor_principal_id, operation_id),
    FOREIGN KEY (workspace_id, project_id) REFERENCES aw.projects (workspace_id, project_id),
    FOREIGN KEY (workspace_id, project_id, repository_id) REFERENCES aw.project_repositories (workspace_id, project_id, repository_id),
    FOREIGN KEY (workspace_id, task_id) REFERENCES aw.tasks (workspace_id, task_id),
    FOREIGN KEY (workspace_id, project_id, task_id) REFERENCES aw.tasks (workspace_id, project_id, task_id),
    FOREIGN KEY (workspace_id, task_id, attempt_id) REFERENCES aw.task_attempts (workspace_id, task_id, attempt_id),
    FOREIGN KEY (workspace_id, actor_principal_id, api_token_id) REFERENCES aw.api_tokens (workspace_id, principal_id, api_token_id),
    FOREIGN KEY (workspace_id, actor_principal_id, session_id, api_token_id)
        REFERENCES aw.agent_sessions (workspace_id, agent_id, session_id, api_token_id),
    FOREIGN KEY (workspace_id, actor_principal_id, user_id) REFERENCES aw.principals (workspace_id, principal_id, user_id),
    FOREIGN KEY (user_id, web_session_id) REFERENCES aw.web_sessions (user_id, web_session_id),
    CHECK (repository_id IS NULL OR project_id IS NOT NULL),
    CHECK ((action IN ('launch', 'pause', 'resume', 'stop', 'kill')) = (repository_id IS NULL)),
    CHECK (task_id IS NULL OR project_id IS NOT NULL),
    CHECK (attempt_id IS NULL OR task_id IS NOT NULL),
    CHECK (num_nonnulls(web_session_id, api_token_id) = 1),
    CHECK ((web_session_id IS NULL) = (user_id IS NULL)),
    CHECK (session_id IS NULL OR api_token_id IS NOT NULL),
    CHECK (state <> 'confirmed' OR evidence IS NOT NULL),
    CHECK (updated_at >= created_at)
);
CREATE INDEX external_operations_task_idx ON aw.external_operations (workspace_id, task_id, state);

CREATE TABLE aw.checkpoint_external_operations (
    workspace_id uuid NOT NULL,
    checkpoint_id uuid NOT NULL,
    external_operation_id uuid NOT NULL,
    PRIMARY KEY (workspace_id, checkpoint_id, external_operation_id),
    FOREIGN KEY (workspace_id, checkpoint_id) REFERENCES aw.checkpoints (workspace_id, checkpoint_id),
    FOREIGN KEY (workspace_id, external_operation_id) REFERENCES aw.external_operations (workspace_id, external_operation_id)
);

CREATE TABLE aw.recovery_external_operations (
    workspace_id uuid NOT NULL,
    recovery_package_id uuid NOT NULL,
    external_operation_id uuid NOT NULL,
    PRIMARY KEY (workspace_id, recovery_package_id, external_operation_id),
    FOREIGN KEY (workspace_id, recovery_package_id) REFERENCES aw.recovery_packages (workspace_id, recovery_package_id),
    FOREIGN KEY (workspace_id, external_operation_id) REFERENCES aw.external_operations (workspace_id, external_operation_id)
);

CREATE TABLE aw.process_control_requests (
    workspace_id uuid NOT NULL,
    external_operation_id uuid NOT NULL,
    agent_id uuid NOT NULL,
    session_id uuid,
    integration_id uuid,
    expected_runner_principal_id uuid NOT NULL,
    process_instance_id uuid NOT NULL,
    command_generation aw.positive_revision NOT NULL,
    capability_id text NOT NULL,
    capability_revision aw.positive_revision NOT NULL,
    requested_action text NOT NULL CHECK (requested_action IN ('launch', 'pause', 'resume', 'stop', 'kill')),
    PRIMARY KEY (workspace_id, external_operation_id),
    UNIQUE (workspace_id, process_instance_id, command_generation),
    FOREIGN KEY (workspace_id, external_operation_id, requested_action)
        REFERENCES aw.external_operations (workspace_id, external_operation_id, action),
    FOREIGN KEY (workspace_id, agent_id) REFERENCES aw.agents (workspace_id, agent_id),
    FOREIGN KEY (workspace_id, expected_runner_principal_id) REFERENCES aw.principals (workspace_id, principal_id),
    FOREIGN KEY (workspace_id, agent_id, session_id) REFERENCES aw.agent_sessions (workspace_id, agent_id, session_id),
    FOREIGN KEY (workspace_id, integration_id) REFERENCES aw.integrations (workspace_id, integration_id),
    FOREIGN KEY (workspace_id, agent_id, session_id, integration_id)
        REFERENCES aw.agent_sessions (workspace_id, agent_id, session_id, integration_id),
    CHECK (CASE WHEN requested_action = 'launch' THEN integration_id IS NOT NULL ELSE session_id IS NOT NULL END)
);

CREATE TABLE aw.outbox_events (
    workspace_id uuid NOT NULL REFERENCES aw.workspace_clocks (workspace_id),
    event_position aw.positive_revision NOT NULL,
    event_id uuid NOT NULL,
    event_type text NOT NULL,
    schema_version integer NOT NULL CHECK (schema_version > 0),
    project_id uuid,
    aggregate_type text NOT NULL,
    aggregate_id uuid NOT NULL,
    aggregate_version aw.positive_revision NOT NULL,
    actor_principal_id uuid,
    owner_principal_id uuid,
    session_id uuid,
    operation_id uuid,
    correlation_id uuid NOT NULL,
    causation_id uuid,
    occurred_at timestamptz NOT NULL,
    payload aw.object_json NOT NULL,
    PRIMARY KEY (workspace_id, event_position),
    UNIQUE (workspace_id, event_id),
    FOREIGN KEY (workspace_id, project_id) REFERENCES aw.projects (workspace_id, project_id),
    FOREIGN KEY (workspace_id, actor_principal_id) REFERENCES aw.principals (workspace_id, principal_id),
    FOREIGN KEY (workspace_id, owner_principal_id) REFERENCES aw.principals (workspace_id, principal_id),
    FOREIGN KEY (workspace_id, session_id) REFERENCES aw.agent_sessions (workspace_id, session_id),
    FOREIGN KEY (workspace_id, actor_principal_id, operation_id) REFERENCES aw.operations (workspace_id, actor_principal_id, operation_id),
    CHECK (operation_id IS NULL OR actor_principal_id IS NOT NULL)
);
CREATE INDEX outbox_events_occurred_idx ON aw.outbox_events (workspace_id, occurred_at, event_position);

CREATE TABLE aw.messages (
    workspace_id uuid NOT NULL REFERENCES aw.workspaces (workspace_id),
    message_id uuid NOT NULL,
    project_id uuid,
    task_id uuid,
    author_principal_id uuid NOT NULL,
    parent_message_id uuid,
    audience text NOT NULL CHECK (audience IN ('scope', 'addressed')),
    kind text NOT NULL CHECK (kind IN ('text', 'request', 'notice')),
    body text NOT NULL,
    created_at timestamptz NOT NULL,
    redacted_at timestamptz,
    PRIMARY KEY (workspace_id, message_id),
    UNIQUE (workspace_id, message_id, audience),
    FOREIGN KEY (workspace_id, project_id) REFERENCES aw.projects (workspace_id, project_id),
    FOREIGN KEY (workspace_id, project_id, task_id) REFERENCES aw.tasks (workspace_id, project_id, task_id),
    FOREIGN KEY (workspace_id, author_principal_id) REFERENCES aw.principals (workspace_id, principal_id),
    FOREIGN KEY (workspace_id, parent_message_id) REFERENCES aw.messages (workspace_id, message_id),
    CHECK (task_id IS NULL OR project_id IS NOT NULL),
    CHECK (audience <> 'addressed' OR project_id IS NULL),
    CHECK (parent_message_id <> message_id),
    CHECK (redacted_at >= created_at)
);
CREATE INDEX messages_scope_history_idx ON aw.messages (workspace_id, project_id, task_id, created_at, message_id);

CREATE TABLE aw.message_recipients (
    workspace_id uuid NOT NULL,
    message_id uuid NOT NULL,
    recipient_principal_id uuid NOT NULL,
    audience text GENERATED ALWAYS AS ('addressed'::text) STORED,
    PRIMARY KEY (workspace_id, message_id, recipient_principal_id),
    FOREIGN KEY (workspace_id, message_id, audience) REFERENCES aw.messages (workspace_id, message_id, audience),
    FOREIGN KEY (workspace_id, recipient_principal_id) REFERENCES aw.principals (workspace_id, principal_id)
);

CREATE TABLE aw.message_recipient_groups (
    workspace_id uuid NOT NULL,
    message_id uuid NOT NULL,
    group_id uuid NOT NULL,
    audience text GENERATED ALWAYS AS ('addressed'::text) STORED,
    PRIMARY KEY (workspace_id, message_id, group_id),
    FOREIGN KEY (workspace_id, message_id, audience) REFERENCES aw.messages (workspace_id, message_id, audience),
    FOREIGN KEY (workspace_id, group_id) REFERENCES aw.workspace_groups (workspace_id, group_id)
);

-- Historical expansion is independent of group membership changes.
CREATE TABLE aw.message_group_recipient_snapshots (
    workspace_id uuid NOT NULL,
    message_id uuid NOT NULL,
    group_id uuid NOT NULL,
    recipient_principal_id uuid NOT NULL,
    PRIMARY KEY (workspace_id, message_id, group_id, recipient_principal_id),
    FOREIGN KEY (workspace_id, message_id, group_id)
        REFERENCES aw.message_recipient_groups (workspace_id, message_id, group_id),
    FOREIGN KEY (workspace_id, recipient_principal_id) REFERENCES aw.principals (workspace_id, principal_id)
);

CREATE TABLE aw.message_mentions (
    workspace_id uuid NOT NULL,
    message_id uuid NOT NULL,
    target_type text NOT NULL,
    target_id uuid NOT NULL,
    PRIMARY KEY (workspace_id, message_id, target_type, target_id),
    FOREIGN KEY (workspace_id, message_id) REFERENCES aw.messages (workspace_id, message_id),
    FOREIGN KEY (workspace_id, target_type, target_id) REFERENCES aw.workspace_objects (workspace_id, object_type, object_id)
);

CREATE TABLE aw.message_links (
    workspace_id uuid NOT NULL,
    message_id uuid NOT NULL,
    target_type text NOT NULL,
    target_id uuid NOT NULL,
    PRIMARY KEY (workspace_id, message_id, target_type, target_id),
    FOREIGN KEY (workspace_id, message_id) REFERENCES aw.messages (workspace_id, message_id),
    FOREIGN KEY (workspace_id, target_type, target_id) REFERENCES aw.workspace_objects (workspace_id, object_type, object_id)
);

CREATE TABLE aw.subscriptions (
    workspace_id uuid NOT NULL,
    subscription_id uuid NOT NULL,
    subscriber_principal_id uuid NOT NULL,
    event_scope text NOT NULL CHECK (event_scope IN ('selected', 'all_authorized')),
    revision aw.positive_revision NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL,
    ended_at timestamptz,
    PRIMARY KEY (workspace_id, subscription_id),
    FOREIGN KEY (workspace_id, subscriber_principal_id) REFERENCES aw.principals (workspace_id, principal_id),
    CHECK (ended_at >= created_at)
);
CREATE INDEX subscriptions_principal_idx ON aw.subscriptions (workspace_id, subscriber_principal_id) WHERE ended_at IS NULL;

CREATE TABLE aw.subscription_targets (
    workspace_id uuid NOT NULL,
    subscription_id uuid NOT NULL,
    target_type text NOT NULL,
    target_id uuid NOT NULL,
    project_id uuid,
    target_revision aw.positive_revision,
    path_filter aw.object_json,
    PRIMARY KEY (workspace_id, subscription_id, target_type, target_id),
    FOREIGN KEY (workspace_id, subscription_id) REFERENCES aw.subscriptions (workspace_id, subscription_id),
    FOREIGN KEY (workspace_id, target_type, target_id) REFERENCES aw.workspace_objects (workspace_id, object_type, object_id),
    FOREIGN KEY (workspace_id, project_id) REFERENCES aw.projects (workspace_id, project_id)
);

CREATE TABLE aw.subscription_event_types (
    workspace_id uuid NOT NULL,
    subscription_id uuid NOT NULL,
    event_type text NOT NULL CHECK (length(event_type) <= 100 AND event_type ~ '^[a-z][a-z0-9_.-]*$'),
    PRIMARY KEY (workspace_id, subscription_id, event_type),
    FOREIGN KEY (workspace_id, subscription_id) REFERENCES aw.subscriptions (workspace_id, subscription_id)
);

-- event_id is retained provenance, deliberately independent of outbox replay retention.
CREATE TABLE aw.inbox_items (
    workspace_id uuid NOT NULL,
    inbox_item_id uuid NOT NULL,
    recipient_principal_id uuid NOT NULL,
    revision aw.positive_revision NOT NULL DEFAULT 1,
    kind text NOT NULL CHECK (kind IN ('message', 'request', 'handoff', 'mention', 'notification', 'event')),
    event_id uuid,
    message_id uuid,
    target_type text,
    target_id uuid,
    dedup_key text NOT NULL,
    requires_ack boolean NOT NULL DEFAULT false,
    created_at timestamptz NOT NULL,
    delivered_at timestamptz,
    read_at timestamptz,
    processed_at timestamptz,
    processing_expired_at timestamptz,
    expires_at timestamptz,
    PRIMARY KEY (workspace_id, inbox_item_id),
    UNIQUE (workspace_id, recipient_principal_id, dedup_key),
    FOREIGN KEY (workspace_id, recipient_principal_id) REFERENCES aw.principals (workspace_id, principal_id),
    FOREIGN KEY (workspace_id, message_id) REFERENCES aw.messages (workspace_id, message_id),
    FOREIGN KEY (workspace_id, target_type, target_id) REFERENCES aw.workspace_objects (workspace_id, object_type, object_id),
    CHECK ((target_type IS NULL) = (target_id IS NULL)),
    CHECK (num_nonnulls(event_id, message_id, target_id) > 0),
    CHECK (NOT requires_ack OR event_id IS NOT NULL),
    CHECK (num_nonnulls(processed_at, processing_expired_at) <= 1),
    CHECK (requires_ack OR (processed_at IS NULL AND processing_expired_at IS NULL)),
    CHECK (delivered_at >= created_at),
    CHECK (read_at >= created_at),
    CHECK (processed_at >= created_at),
    CHECK (processing_expired_at >= created_at),
    CHECK (expires_at > created_at)
);
CREATE INDEX inbox_recipient_idx ON aw.inbox_items (workspace_id, recipient_principal_id, created_at, inbox_item_id);

CREATE TABLE aw.jobs (
    workspace_id uuid NOT NULL REFERENCES aw.workspaces (workspace_id),
    job_id uuid NOT NULL,
    job_kind text NOT NULL,
    dedup_key text NOT NULL,
    external_operation_id uuid,
    inbox_item_id uuid,
    arguments aw.object_json NOT NULL DEFAULT '{}',
    state text NOT NULL CHECK (state IN ('ready', 'running', 'succeeded', 'dead_letter', 'cancelled')),
    attempt_count integer NOT NULL DEFAULT 0 CHECK (attempt_count >= 0),
    max_attempts integer NOT NULL CHECK (max_attempts > 0),
    claim_id uuid,
    claim_expires_at timestamptz,
    next_run_at timestamptz NOT NULL,
    created_at timestamptz NOT NULL,
    finished_at timestamptz,
    failure_code text,
    PRIMARY KEY (workspace_id, job_id),
    FOREIGN KEY (workspace_id, external_operation_id) REFERENCES aw.external_operations (workspace_id, external_operation_id),
    FOREIGN KEY (workspace_id, inbox_item_id) REFERENCES aw.inbox_items (workspace_id, inbox_item_id),
    CHECK (num_nonnulls(external_operation_id, inbox_item_id) <= 1),
    CHECK ((state = 'running') = (claim_id IS NOT NULL)),
    CHECK ((claim_id IS NULL) = (claim_expires_at IS NULL)),
    CHECK ((state IN ('succeeded', 'dead_letter', 'cancelled')) = (finished_at IS NOT NULL)),
    CHECK (state <> 'dead_letter' OR failure_code IS NOT NULL),
    CHECK (attempt_count <= max_attempts),
    CHECK (finished_at >= created_at)
);
CREATE UNIQUE INDEX job_one_active_key_idx ON aw.jobs (workspace_id, job_kind, dedup_key) WHERE state IN ('ready', 'running');
CREATE INDEX job_due_idx ON aw.jobs (next_run_at, workspace_id, job_id) WHERE state = 'ready';
CREATE INDEX job_claim_expiry_idx ON aw.jobs (claim_expires_at, workspace_id, job_id) WHERE state = 'running';

CREATE TABLE aw.audit_records (
    workspace_id uuid NOT NULL REFERENCES aw.workspaces (workspace_id),
    audit_id uuid NOT NULL,
    project_id uuid,
    actor_principal_id uuid,
    owner_principal_id uuid,
    session_id uuid,
    operation_id uuid,
    source_kind text NOT NULL,
    correlation_id uuid NOT NULL,
    target_type text,
    target_id uuid,
    target_version aw.positive_revision,
    action text NOT NULL,
    result text NOT NULL,
    reason text,
    metadata aw.object_json NOT NULL DEFAULT '{}',
    occurred_at timestamptz NOT NULL,
    PRIMARY KEY (workspace_id, audit_id),
    UNIQUE (workspace_id, audit_id, actor_principal_id, target_id),
    FOREIGN KEY (workspace_id, project_id) REFERENCES aw.projects (workspace_id, project_id),
    FOREIGN KEY (workspace_id, actor_principal_id) REFERENCES aw.principals (workspace_id, principal_id),
    FOREIGN KEY (workspace_id, owner_principal_id) REFERENCES aw.principals (workspace_id, principal_id),
    FOREIGN KEY (workspace_id, session_id) REFERENCES aw.agent_sessions (workspace_id, session_id),
    CHECK ((target_type IS NULL) = (target_id IS NULL)),
    CHECK (target_version IS NULL OR target_id IS NOT NULL)
);
CREATE INDEX audit_target_idx ON aw.audit_records (workspace_id, target_type, target_id, occurred_at DESC, audit_id);
CREATE INDEX audit_actor_idx ON aw.audit_records (workspace_id, actor_principal_id, occurred_at DESC, audit_id);
CREATE INDEX audit_time_idx ON aw.audit_records (workspace_id, occurred_at DESC, audit_id);

ALTER TABLE aw.resource_conflict_overrides
    ADD FOREIGN KEY (workspace_id, audit_id, authorized_by_principal_id, conflict_id)
        REFERENCES aw.audit_records (workspace_id, audit_id, actor_principal_id, target_id);

CREATE TABLE aw.identity_audit_records (
    audit_id uuid PRIMARY KEY,
    user_id uuid REFERENCES aw.human_users (user_id),
    correlation_id uuid NOT NULL,
    action text NOT NULL,
    result text NOT NULL,
    safe_reason_code text,
    occurred_at timestamptz NOT NULL
);

CREATE TABLE aw.quota_pools (
    workspace_id uuid NOT NULL,
    pool_id uuid NOT NULL,
    owner_principal_id uuid NOT NULL,
    provider text NOT NULL,
    account_pseudonym text NOT NULL,
    scope_key text NOT NULL,
    metric text NOT NULL,
    unit text NOT NULL,
    window_kind text NOT NULL,
    window_duration_seconds aw.positive_revision,
    visibility text NOT NULL CHECK (visibility IN ('private', 'workspace_availability', 'workspace_detail')),
    revision aw.positive_revision NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL,
    retired_at timestamptz,
    PRIMARY KEY (workspace_id, pool_id),
    UNIQUE NULLS NOT DISTINCT (workspace_id, provider, account_pseudonym, scope_key, metric, unit, window_kind, window_duration_seconds),
    FOREIGN KEY (workspace_id, owner_principal_id) REFERENCES aw.principals (workspace_id, principal_id),
    CHECK (retired_at >= created_at)
);

CREATE TABLE aw.quota_pool_agents (
    workspace_id uuid NOT NULL,
    pool_id uuid NOT NULL,
    agent_id uuid NOT NULL,
    mapped_by_principal_id uuid NOT NULL,
    inherited_from_agent_id uuid,
    mapped_at timestamptz NOT NULL,
    ended_at timestamptz,
    PRIMARY KEY (workspace_id, pool_id, agent_id, mapped_at),
    FOREIGN KEY (workspace_id, pool_id) REFERENCES aw.quota_pools (workspace_id, pool_id),
    FOREIGN KEY (workspace_id, agent_id) REFERENCES aw.agents (workspace_id, agent_id),
    FOREIGN KEY (workspace_id, inherited_from_agent_id) REFERENCES aw.agents (workspace_id, agent_id),
    FOREIGN KEY (workspace_id, mapped_by_principal_id) REFERENCES aw.principals (workspace_id, principal_id),
    CHECK (inherited_from_agent_id <> agent_id),
    CHECK (ended_at >= mapped_at)
);
CREATE UNIQUE INDEX quota_agent_pool_active_idx ON aw.quota_pool_agents (workspace_id, agent_id, pool_id) WHERE ended_at IS NULL;

CREATE TABLE aw.usage_observations (
    workspace_id uuid NOT NULL,
    observation_id uuid NOT NULL,
    pool_id uuid NOT NULL,
    reported_by_principal_id uuid NOT NULL,
    source_kind text NOT NULL,
    source_identity text NOT NULL,
    source_event_key text NOT NULL,
    source_version text,
    source_unit text,
    provider_reference text,
    confidence text NOT NULL CHECK (confidence IN ('reported', 'verified', 'estimated', 'unknown')),
    availability text NOT NULL CHECK (availability IN ('available', 'near_limit', 'exhausted', 'unknown', 'unavailable_source')),
    rate_limited boolean NOT NULL DEFAULT false,
    attributable_increment aw.nonnegative_amount,
    used_amount aw.nonnegative_amount,
    limit_amount aw.nonnegative_amount,
    remaining_amount aw.nonnegative_amount,
    utilization_percent aw.nonnegative_amount,
    window_semantics text NOT NULL CHECK (window_semantics IN ('fixed', 'rolling', 'unknown')),
    window_duration_seconds aw.positive_revision,
    reset_at timestamptz,
    observed_at timestamptz,
    received_at timestamptz NOT NULL,
    fresh_until timestamptz,
    PRIMARY KEY (workspace_id, observation_id),
    UNIQUE (workspace_id, pool_id, observation_id),
    UNIQUE (workspace_id, pool_id, source_identity, source_event_key),
    UNIQUE (workspace_id, pool_id, observation_id, source_identity, source_event_key, attributable_increment, observed_at),
    FOREIGN KEY (workspace_id, pool_id) REFERENCES aw.quota_pools (workspace_id, pool_id),
    FOREIGN KEY (workspace_id, reported_by_principal_id) REFERENCES aw.principals (workspace_id, principal_id),
    CHECK (attributable_increment IS NULL OR (
        confidence = 'verified' AND observed_at IS NOT NULL
        AND source_kind IN ('official_api', 'documented_output', 'supported_adapter')
    )),
    CHECK (fresh_until IS NULL OR observed_at IS NOT NULL),
    CHECK (fresh_until >= observed_at)
);
CREATE INDEX usage_pool_observed_idx ON aw.usage_observations (workspace_id, pool_id, observed_at DESC NULLS LAST, received_at DESC, observation_id);

CREATE TABLE aw.workspace_budgets (
    workspace_id uuid NOT NULL REFERENCES aw.workspaces (workspace_id),
    budget_id uuid NOT NULL,
    project_id uuid,
    pool_id uuid,
    owner_principal_id uuid NOT NULL,
    revision aw.positive_revision NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL,
    retired_at timestamptz,
    PRIMARY KEY (workspace_id, budget_id),
    FOREIGN KEY (workspace_id, project_id) REFERENCES aw.projects (workspace_id, project_id),
    FOREIGN KEY (workspace_id, pool_id) REFERENCES aw.quota_pools (workspace_id, pool_id),
    FOREIGN KEY (workspace_id, owner_principal_id) REFERENCES aw.principals (workspace_id, principal_id),
    CHECK (retired_at >= created_at)
);

CREATE TABLE aw.workspace_budget_revisions (
    workspace_id uuid NOT NULL,
    budget_id uuid NOT NULL,
    revision aw.positive_revision NOT NULL,
    name text NOT NULL CHECK (length(btrim(name)) BETWEEN 1 AND 200),
    metric text NOT NULL,
    unit text NOT NULL,
    window_kind text NOT NULL,
    window_semantics text NOT NULL CHECK (window_semantics IN ('fixed', 'rolling', 'unknown')),
    window_duration_seconds aw.positive_revision,
    reset_anchor timestamptz,
    budget_limit aw.nonnegative_amount NOT NULL,
    effective_at timestamptz NOT NULL,
    PRIMARY KEY (workspace_id, budget_id, revision),
    FOREIGN KEY (workspace_id, budget_id) REFERENCES aw.workspace_budgets (workspace_id, budget_id),
    CHECK (window_duration_seconds IS NULL OR window_duration_seconds <= 315576000),
    CHECK (window_semantics = 'unknown' OR window_duration_seconds IS NOT NULL),
    CHECK ((window_semantics = 'fixed') = (reset_anchor IS NOT NULL))
);
ALTER TABLE aw.workspace_budgets ADD FOREIGN KEY (workspace_id, budget_id, revision)
    REFERENCES aw.workspace_budget_revisions (workspace_id, budget_id, revision) DEFERRABLE INITIALLY DEFERRED;

CREATE TABLE aw.budget_usage_contributions (
    workspace_id uuid NOT NULL,
    budget_id uuid NOT NULL,
    budget_revision aw.positive_revision NOT NULL,
    source_pool_id uuid NOT NULL,
    observation_id uuid NOT NULL,
    source_identity text NOT NULL,
    source_event_key text NOT NULL,
    contributed_amount aw.nonnegative_amount NOT NULL,
    occurred_at timestamptz NOT NULL,
    booked_at timestamptz NOT NULL,
    PRIMARY KEY (workspace_id, budget_id, source_identity, source_event_key),
    UNIQUE (workspace_id, budget_id, observation_id),
    FOREIGN KEY (workspace_id, budget_id, budget_revision)
        REFERENCES aw.workspace_budget_revisions (workspace_id, budget_id, revision),
    FOREIGN KEY (workspace_id, source_pool_id, observation_id, source_identity, source_event_key, contributed_amount, occurred_at)
        REFERENCES aw.usage_observations (workspace_id, pool_id, observation_id, source_identity, source_event_key, attributable_increment, observed_at),
    CHECK (booked_at >= occurred_at)
);
CREATE INDEX budget_contributions_window_idx ON aw.budget_usage_contributions (workspace_id, budget_id, occurred_at);

CREATE TABLE aw.quota_alert_rules (
    workspace_id uuid NOT NULL REFERENCES aw.workspaces (workspace_id),
    rule_id uuid NOT NULL,
    revision aw.positive_revision NOT NULL DEFAULT 1,
    created_at timestamptz NOT NULL,
    PRIMARY KEY (workspace_id, rule_id)
);

-- Alerts retain the rule settings in effect when they were produced, including after an edit moves the rule to another pool.
CREATE TABLE aw.quota_alert_rule_revisions (
    workspace_id uuid NOT NULL,
    rule_id uuid NOT NULL,
    revision aw.positive_revision NOT NULL,
    pool_id uuid NOT NULL,
    metric text NOT NULL CHECK (length(metric) <= 100 AND metric ~ '^[a-z][a-z0-9_.-]*$'),
    threshold aw.nonnegative_amount NOT NULL CHECK (threshold < 1e24 AND scale(threshold) <= 12),
    enabled boolean NOT NULL,
    recorded_at timestamptz NOT NULL,
    PRIMARY KEY (workspace_id, rule_id, revision),
    UNIQUE (workspace_id, rule_id, revision, pool_id, metric, threshold, enabled),
    FOREIGN KEY (workspace_id, rule_id) REFERENCES aw.quota_alert_rules (workspace_id, rule_id),
    FOREIGN KEY (workspace_id, pool_id) REFERENCES aw.quota_pools (workspace_id, pool_id)
);

ALTER TABLE aw.quota_alert_rules
    ADD FOREIGN KEY (workspace_id, rule_id, revision) REFERENCES aw.quota_alert_rule_revisions (workspace_id, rule_id, revision)
        DEFERRABLE INITIALLY DEFERRED;

CREATE TABLE aw.quota_alerts (
    workspace_id uuid NOT NULL,
    alert_id uuid NOT NULL,
    pool_id uuid NOT NULL,
    rule_id uuid NOT NULL,
    rule_revision aw.positive_revision NOT NULL,
    observation_id uuid NOT NULL,
    window_instance_key text NOT NULL CHECK (length(window_instance_key) > 0),
    metric text NOT NULL,
    threshold aw.nonnegative_amount NOT NULL,
    enabled_rule boolean GENERATED ALWAYS AS (true) STORED,
    created_at timestamptz NOT NULL,
    PRIMARY KEY (workspace_id, alert_id),
    UNIQUE (workspace_id, pool_id, window_instance_key, metric, threshold),
    FOREIGN KEY (workspace_id, rule_id, rule_revision, pool_id, metric, threshold, enabled_rule)
        REFERENCES aw.quota_alert_rule_revisions (workspace_id, rule_id, revision, pool_id, metric, threshold, enabled),
    FOREIGN KEY (workspace_id, pool_id, observation_id) REFERENCES aw.usage_observations (workspace_id, pool_id, observation_id)
);
