BEGIN;

DO $schema_test$
DECLARE
    a uuid := '00000000-0000-4000-8000-000000000001';
    b uuid := '00000000-0000-4000-8000-000000000002';
    project_a uuid := '00000000-0000-4000-8000-000000000011';
    actor_b uuid := '00000000-0000-4000-8000-000000000021';
    human_a uuid := gen_random_uuid();
    human_b uuid := gen_random_uuid();
    actor_a uuid := gen_random_uuid();
    owner_b uuid := gen_random_uuid();
    browser_a uuid := gen_random_uuid();
    creation_operation uuid := gen_random_uuid();
    runner_a uuid := gen_random_uuid();
    agent_a uuid := gen_random_uuid();
    token_a uuid := gen_random_uuid();
    session_a uuid := gen_random_uuid();
    integration_a uuid := gen_random_uuid();
    other_integration_a uuid := gen_random_uuid();
    resume_operation uuid := gen_random_uuid();
    launch_operation uuid := gen_random_uuid();
    resume_external uuid := gen_random_uuid();
    launch_external uuid := gen_random_uuid();
    process_a uuid := gen_random_uuid();
    task_a uuid := gen_random_uuid();
    task_other uuid := gen_random_uuid();
    attempt_a uuid := gen_random_uuid();
    historical_attempt uuid := gen_random_uuid();
    lease_a uuid := gen_random_uuid();
    claim_a uuid := gen_random_uuid();
    claim_other uuid := gen_random_uuid();
    lock_a uuid := gen_random_uuid();
    quarantine_a uuid := gen_random_uuid();
    blocker_a uuid := gen_random_uuid();
    conflict_a uuid := gen_random_uuid();
    audit_a uuid := gen_random_uuid();
    event_a uuid := gen_random_uuid();
    item_a uuid := gen_random_uuid();
    message_a uuid := gen_random_uuid();
    scope_message_a uuid := gen_random_uuid();
    group_a uuid := gen_random_uuid();
    group_b uuid := gen_random_uuid();
    subscription_a uuid := gen_random_uuid();
    pool_a uuid := gen_random_uuid();
    pool_other uuid := gen_random_uuid();
    observation_a uuid := gen_random_uuid();
    rule_a uuid := gen_random_uuid();
    artifact_a uuid := gen_random_uuid();
    upload_a uuid := gen_random_uuid();
    version_a uuid := gen_random_uuid();
    pin_a uuid := gen_random_uuid();
    digest_a bytea := decode(repeat('ab', 32), 'hex');
BEGIN
    IF current_database() <> 'aw_stage0_contracts' OR current_setting('server_version_num') <> '180007' THEN
        RAISE EXCEPTION 'This test requires the isolated PostgreSQL 18.7 Stage 0 database';
    END IF;
    INSERT INTO aw.workspaces (workspace_id, name, created_at)
        VALUES (a, 'Synthetic A', now()), (b, 'Synthetic B', now());
    INSERT INTO aw.projects (workspace_id, project_id, name, created_at)
        VALUES (a, project_a, 'Synthetic project', now());
    INSERT INTO aw.principals (workspace_id, principal_id, kind, created_at)
        VALUES (b, actor_b, 'service', now());
    BEGIN
        INSERT INTO aw.tasks (workspace_id, task_id, project_id, created_by_principal_id, title, state, created_at, updated_at)
            VALUES (b, gen_random_uuid(), project_a, actor_b, 'Cross-tenant synthetic task', 'todo', now(), now());
        RAISE EXCEPTION 'Cross-workspace project link was accepted';
    EXCEPTION WHEN foreign_key_violation THEN
        NULL;
    END;
    BEGIN
        INSERT INTO aw.workspace_clocks (workspace_id, high_water, retained_through, history_epoch)
            VALUES (a, 2, 3, gen_random_uuid());
        RAISE EXCEPTION 'An invalid replay horizon was accepted';
    EXCEPTION WHEN check_violation THEN
        NULL;
    END;

    INSERT INTO aw.human_users (user_id, login_key, display_name, created_at)
        VALUES (human_a, 'synthetic-a', 'A', now()), (human_b, 'synthetic-b', 'B', now());
    INSERT INTO aw.principals (workspace_id, principal_id, kind, user_id, created_at)
        VALUES (a, actor_a, 'human', human_a, now()), (b, owner_b, 'human', human_a, now()),
            (a, runner_a, 'service', NULL, now());
    INSERT INTO aw.web_sessions (web_session_id, user_id, secret_hash, created_at, expires_at, idle_expires_at)
        VALUES (browser_a, human_a, decode(repeat('bc', 32), 'hex'), now(), now() + interval '1 hour', now() + interval '1 hour');

    -- A human/account key spans workspace boundaries, and another account can use the same UUID.
    INSERT INTO aw.workspace_creation_operations
        (user_id, operation_id, request_fingerprint, workspace_id, creator_principal_id, outcome, response_status, completed_at, result_expires_at)
        VALUES (human_a, creation_operation, digest_a, a, actor_a, 'succeeded', 201, now(), now() + interval '1 day'),
            (human_b, creation_operation, digest_a, NULL, NULL, 'rejected', 403, now(), now() + interval '1 day');
    BEGIN
        INSERT INTO aw.workspace_creation_operations
            (user_id, operation_id, request_fingerprint, workspace_id, creator_principal_id, outcome, response_status, completed_at, result_expires_at)
            VALUES (human_a, creation_operation, digest_a, b, owner_b, 'succeeded', 201, now(), now() + interval '1 day');
        RAISE EXCEPTION 'A human could reuse a bootstrap key to create another workspace';
    EXCEPTION WHEN unique_violation THEN NULL;
    END;
    BEGIN
        INSERT INTO aw.workspace_creation_operations
            (user_id, operation_id, request_fingerprint, workspace_id, creator_principal_id, outcome, response_status, completed_at, result_expires_at)
            VALUES (human_b, gen_random_uuid(), digest_a, a, actor_a, 'succeeded', 201, now(), now() + interval '1 day');
        RAISE EXCEPTION 'Bootstrap result accepted a creator principal from a different account';
    EXCEPTION WHEN foreign_key_violation THEN NULL;
    END;
    INSERT INTO aw.operations
        (workspace_id, actor_principal_id, operation_id, operation_kind, request_fingerprint, outcome, response_status, completed_at, result_expires_at)
        VALUES (a, actor_a, creation_operation, 'example', digest_a, 'succeeded', 200, now(), now() + interval '1 day'),
            (b, owner_b, creation_operation, 'example', digest_a, 'succeeded', 200, now(), now() + interval '1 day'),
            (a, actor_a, resume_operation, 'control', digest_a, 'accepted', 202, now(), now() + interval '1 day'),
            (a, actor_a, launch_operation, 'control', digest_a, 'accepted', 202, now(), now() + interval '1 day');

    -- Deadlines and task-blocker resolution leave the quarantine active until an evidenced resource disposition.
    INSERT INTO aw.tasks (workspace_id, task_id, project_id, created_by_principal_id, title, state, created_at, updated_at)
        VALUES (a, task_a, project_a, actor_a, 'A', 'blocked', now(), now()),
            (a, task_other, project_a, actor_a, 'B', 'working', now(), now());
    INSERT INTO aw.task_attempts (workspace_id, attempt_id, task_id, owner_principal_id, user_id, web_session_id, generation, started_at)
        VALUES (a, attempt_a, task_other, actor_a, human_a, browser_a, 1, now());
    INSERT INTO aw.task_leases (workspace_id, lease_id, task_id, attempt_id, generation, issued_at, expires_at)
        VALUES (a, lease_a, task_other, attempt_a, 1, now(), now() + interval '1 hour');

    -- Distinct nonterminal rows for the same task hit the open-row indexes.
    BEGIN
        INSERT INTO aw.task_attempts (workspace_id, attempt_id, task_id, owner_principal_id, user_id, web_session_id, generation, started_at)
            VALUES (a, gen_random_uuid(), task_other, actor_a, human_a, browser_a, 3, now());
        RAISE EXCEPTION 'A task accepted two open attempts';
    EXCEPTION WHEN unique_violation THEN NULL;
    END;
    INSERT INTO aw.task_attempts
        (workspace_id, attempt_id, task_id, owner_principal_id, user_id, web_session_id, generation, started_at, ended_at, end_reason)
        VALUES (a, historical_attempt, task_other, actor_a, human_a, browser_a, 2, now(), now(), 'fixture');
    BEGIN
        INSERT INTO aw.task_leases (workspace_id, lease_id, task_id, attempt_id, generation, issued_at, expires_at)
            VALUES (a, gen_random_uuid(), task_other, historical_attempt, 2, now(), now() + interval '1 hour');
        RAISE EXCEPTION 'A task accepted two open leases';
    EXCEPTION WHEN unique_violation THEN NULL;
    END;
    INSERT INTO aw.task_holds
        (workspace_id, hold_id, task_id, placed_by_principal_id, reason, lease_disposition, retained_lease_id, renew_until, placed_at)
        VALUES (a, gen_random_uuid(), task_other, actor_a, 'Fixture hold', 'retain', lease_a, now() + interval '1 hour', now());
    BEGIN
        INSERT INTO aw.task_holds (workspace_id, hold_id, task_id, placed_by_principal_id, reason, lease_disposition, placed_at)
            VALUES (a, gen_random_uuid(), task_other, actor_a, 'Second fixture hold', 'release_for_recovery', now());
        RAISE EXCEPTION 'A task accepted two open holds';
    EXCEPTION WHEN unique_violation THEN NULL;
    END;

    INSERT INTO aw.resource_claims
        (workspace_id, resource_claim_id, project_id, task_id, resource_kind, selector, normalization_profile, access_mode, created_at)
        VALUES (a, claim_a, project_a, task_a, 'logical', 'test', 'fixture', 'exclusive', now()),
            (a, claim_other, project_a, task_other, 'logical', 'test', 'fixture', 'exclusive', now());
    INSERT INTO aw.resource_locks (workspace_id, resource_lock_id, task_id, resource_claim_id, lease_id, protection, acquired_at, expires_at)
        VALUES (a, lock_a, task_other, claim_other, lease_a, 'advisory', now(), now() + interval '1 hour');
    INSERT INTO aw.task_blockers (workspace_id, blocker_id, task_id, opened_by_principal_id, reason, created_at, resolved_by_principal_id, resolved_at)
        VALUES (a, blocker_a, task_a, actor_a, 'Fixture', now(), actor_a, now());
    INSERT INTO aw.resource_quarantines
        (workspace_id, quarantine_id, task_id, resource_claim_id, owner_principal_id, reason, created_at, review_due_at, escalation_due_at, escalation_blocker_id)
        VALUES (a, quarantine_a, task_a, claim_a, actor_a, 'Unknown external state', now() - interval '3 days',
            now() - interval '2 days', now() - interval '1 day', blocker_a);
    BEGIN
        INSERT INTO aw.resource_quarantines
            (workspace_id, quarantine_id, task_id, resource_claim_id, owner_principal_id, reason, created_at, review_due_at, escalation_due_at)
            VALUES (a, gen_random_uuid(), task_a, claim_a, actor_a, 'Duplicate restraint',
                now(), now() + interval '1 day', now() + interval '1 day');
        RAISE EXCEPTION 'An overdue quarantine with a resolved task blocker ceased to be active';
    EXCEPTION WHEN unique_violation THEN NULL;
    END;
    BEGIN
        UPDATE aw.resource_quarantines SET released_at = now() WHERE workspace_id = a AND quarantine_id = quarantine_a;
        RAISE EXCEPTION 'Quarantine release accepted no actor, reason or evidence';
    EXCEPTION WHEN check_violation THEN NULL;
    END;
    UPDATE aw.resource_quarantines
        SET released_at = now(), released_by_principal_id = actor_a,
            release_reason = 'Process reconciled', release_evidence = '{"observation":"fixture"}'
        WHERE workspace_id = a AND quarantine_id = quarantine_a;

    INSERT INTO aw.resource_conflicts
        (workspace_id, conflict_id, requesting_claim_id, conflicting_lock_id, assessment, reason, evidence, occurred_at)
        VALUES (a, conflict_a, claim_a, lock_a, 'block', 'Fixture overlap', '{}', now());
    INSERT INTO aw.audit_records
        (workspace_id, audit_id, actor_principal_id, source_kind, correlation_id, target_type, target_id, action, result, reason, occurred_at)
        VALUES (a, audit_a, actor_a, 'fixture', gen_random_uuid(), 'conflict', conflict_a, 'resources.override', 'accepted', 'Fixture', now());
    BEGIN
        INSERT INTO aw.resource_conflict_overrides
            (workspace_id, override_id, conflict_id, conflict_revision, assessment, task_id, requesting_claim_id,
             authorized_by_principal_id, authorized_by_user_id, audit_id, reason, created_at, expires_at)
            VALUES (a, gen_random_uuid(), conflict_a, 1, 'block', task_other, claim_a, actor_a, human_a,
                audit_a, 'Wrong task', now(), now() + interval '1 hour');
        RAISE EXCEPTION 'A conflict override accepted the wrong task';
    EXCEPTION WHEN foreign_key_violation THEN NULL;
    END;
    BEGIN
        INSERT INTO aw.resource_conflict_overrides
            (workspace_id, override_id, conflict_id, conflict_revision, assessment, task_id, requesting_claim_id,
             authorized_by_principal_id, authorized_by_user_id, audit_id, reason, created_at, expires_at)
            VALUES (a, gen_random_uuid(), conflict_a, 1, 'block', task_a, claim_a, actor_a, human_a,
                audit_a, 'Invalid deadline', now(), now());
        RAISE EXCEPTION 'A conflict override accepted an invalid validity interval';
    EXCEPTION WHEN check_violation THEN NULL;
    END;
    INSERT INTO aw.resource_conflict_overrides
        (workspace_id, override_id, conflict_id, conflict_revision, assessment, task_id, requesting_claim_id,
         authorized_by_principal_id, authorized_by_user_id, audit_id, reason, created_at, expires_at)
        VALUES (a, gen_random_uuid(), conflict_a, 1, 'block', task_a, claim_a, actor_a, human_a,
            audit_a, 'Fixture', now(), now() + interval '1 hour');

    -- Distinct normalized selection rows share the same versioned subscription.
    INSERT INTO aw.workspace_objects (workspace_id, object_id, object_type, project_id)
        VALUES (a, project_a, 'project', project_a), (a, task_a, 'task', project_a);
    INSERT INTO aw.subscriptions (workspace_id, subscription_id, subscriber_principal_id, event_scope, revision, created_at)
        VALUES (a, subscription_a, actor_a, 'selected', 2, now());
    INSERT INTO aw.subscription_targets (workspace_id, subscription_id, target_type, target_id, project_id)
        VALUES (a, subscription_a, 'task', task_a, project_a), (a, subscription_a, 'project', project_a, project_a);
    INSERT INTO aw.subscription_event_types (workspace_id, subscription_id, event_type)
        VALUES (a, subscription_a, 'task.ready'), (a, subscription_a, 'task.worker_lost');
    BEGIN
        INSERT INTO aw.subscription_targets (workspace_id, subscription_id, target_type, target_id, project_id)
            VALUES (a, subscription_a, 'project', task_a, project_a);
        RAISE EXCEPTION 'A subscription target accepted the wrong entity type';
    EXCEPTION WHEN foreign_key_violation THEN NULL;
    END;
    BEGIN
        INSERT INTO aw.subscription_event_types (workspace_id, subscription_id, event_type)
            VALUES (a, subscription_a, 'task.ready');
        RAISE EXCEPTION 'A subscription accepted a duplicate event type';
    EXCEPTION WHEN unique_violation THEN NULL;
    END;

    -- Group expansion history survives removal from the current membership set.
    INSERT INTO aw.messages (workspace_id, message_id, author_principal_id, audience, kind, body, created_at)
        VALUES (a, message_a, actor_a, 'addressed', 'request', 'Fixture', now()),
            (a, scope_message_a, actor_a, 'scope', 'text', 'Fixture', now());
    INSERT INTO aw.workspace_groups (workspace_id, group_id, name)
        VALUES (a, group_a, 'Local group'), (b, group_b, 'Other group');
    INSERT INTO aw.workspace_group_members (workspace_id, group_id, principal_id, added_at)
        VALUES (a, group_a, actor_a, now());
    INSERT INTO aw.message_recipients (workspace_id, message_id, recipient_principal_id)
        VALUES (a, message_a, runner_a);
    INSERT INTO aw.message_recipient_groups (workspace_id, message_id, group_id)
        VALUES (a, message_a, group_a);
    INSERT INTO aw.message_group_recipient_snapshots (workspace_id, message_id, group_id, recipient_principal_id)
        VALUES (a, message_a, group_a, actor_a);
    DELETE FROM aw.workspace_group_members WHERE workspace_id = a AND group_id = group_a AND principal_id = actor_a;
    IF NOT EXISTS (
        SELECT FROM aw.message_group_recipient_snapshots
        WHERE workspace_id = a AND message_id = message_a AND group_id = group_a AND recipient_principal_id = actor_a
    ) THEN
        RAISE EXCEPTION 'Group removal erased a send-time membership snapshot';
    END IF;
    BEGIN
        INSERT INTO aw.message_recipient_groups (workspace_id, message_id, group_id) VALUES (a, message_a, group_b);
        RAISE EXCEPTION 'An addressed message accepted a group from another workspace';
    EXCEPTION WHEN foreign_key_violation THEN NULL;
    END;
    BEGIN
        INSERT INTO aw.message_recipients (workspace_id, message_id, recipient_principal_id)
            VALUES (a, scope_message_a, actor_a);
        RAISE EXCEPTION 'A scope message accepted explicit recipients';
    EXCEPTION WHEN foreign_key_violation THEN NULL;
    END;

    -- ACK provenance survives outbox pruning, while required ACK without provenance is rejected.
    INSERT INTO aw.workspace_clocks (workspace_id, high_water, history_epoch) VALUES (a, 1, gen_random_uuid());
    INSERT INTO aw.outbox_events
        (workspace_id, event_position, event_id, event_type, schema_version, aggregate_type, aggregate_id,
         aggregate_version, correlation_id, occurred_at, payload)
        VALUES (a, 1, event_a, 'task.ready', 1, 'task', task_a, 1, gen_random_uuid(), now(), '{}');
    INSERT INTO aw.inbox_items (workspace_id, inbox_item_id, recipient_principal_id, kind, event_id, message_id, dedup_key, requires_ack, created_at)
        VALUES (a, item_a, actor_a, 'request', event_a, message_a, 'fixture-ack', true, now());
    BEGIN
        INSERT INTO aw.inbox_items (workspace_id, inbox_item_id, recipient_principal_id, kind, message_id, dedup_key, requires_ack, created_at)
            VALUES (a, gen_random_uuid(), actor_a, 'request', message_a, 'missing-event', true, now());
        RAISE EXCEPTION 'An ACK-required inbox item accepted missing event provenance';
    EXCEPTION WHEN check_violation THEN NULL;
    END;
    DELETE FROM aw.outbox_events WHERE workspace_id = a AND event_id = event_a;
    UPDATE aw.workspace_clocks SET retained_through = 1 WHERE workspace_id = a;
    IF NOT EXISTS (
        SELECT FROM aw.inbox_items WHERE workspace_id = a AND inbox_item_id = item_a AND revision = 1 AND event_id = event_a
    ) THEN
        RAISE EXCEPTION 'Outbox pruning erased Inbox provenance or its initial revision';
    END IF;

    -- Launch can reserve a process before session attachment. Existing process controls bind a specific session.
    INSERT INTO aw.principals (workspace_id, principal_id, kind, owner_principal_id, created_at)
        VALUES (a, agent_a, 'agent', actor_a, now());
    INSERT INTO aw.agents (workspace_id, agent_id, display_name, lifecycle, created_at)
        VALUES (a, agent_a, 'Fixture agent', 'active', now());
    INSERT INTO aw.api_tokens (workspace_id, api_token_id, principal_id, issued_by_principal_id, secret_hash, permission_ceiling, created_at, expires_at)
        VALUES (a, token_a, agent_a, actor_a, decode(repeat('cd', 32), 'hex'), '{}', now(), now() + interval '1 hour');
    INSERT INTO aw.integrations (workspace_id, integration_id, managed_by_principal_id, name, kind, status, created_at)
        VALUES (a, integration_a, runner_a, 'Fixture Runner', 'runner', 'active', now()),
            (a, other_integration_a, runner_a, 'Other Runner', 'runner', 'active', now());
    INSERT INTO aw.agent_sessions (workspace_id, session_id, agent_id, api_token_id, integration_id, integration_mode, capability_manifest, created_at)
        VALUES (a, session_a, agent_a, token_a, integration_a, 'runner', '{}', now());
    INSERT INTO aw.external_operations
        (workspace_id, external_operation_id, actor_principal_id, operation_id, user_id, web_session_id, destination_kind,
         action, safe_target, state, created_at, updated_at)
        VALUES (a, resume_external, actor_a, resume_operation, human_a, browser_a, 'runner', 'resume', '{}', 'pending', now(), now()),
            (a, launch_external, actor_a, launch_operation, human_a, browser_a, 'runner', 'launch', '{}', 'pending', now(), now());
    BEGIN
        INSERT INTO aw.process_control_requests
            (workspace_id, external_operation_id, agent_id, integration_id, expected_runner_principal_id, process_instance_id,
             command_generation, capability_id, capability_revision, requested_action)
            VALUES (a, resume_external, agent_a, integration_a, runner_a, process_a, 2, 'resume', 1, 'resume');
        RAISE EXCEPTION 'Resume accepted no existing session';
    EXCEPTION WHEN check_violation THEN NULL;
    END;
    BEGIN
        INSERT INTO aw.process_control_requests
            (workspace_id, external_operation_id, agent_id, session_id, expected_runner_principal_id, process_instance_id,
             command_generation, capability_id, capability_revision, requested_action)
            VALUES (a, launch_external, agent_a, session_a, runner_a, process_a, 1, 'launch', 1, 'launch');
        RAISE EXCEPTION 'Launch accepted no Runner integration';
    EXCEPTION WHEN check_violation THEN NULL;
    END;
    BEGIN
        INSERT INTO aw.process_control_requests
            (workspace_id, external_operation_id, agent_id, session_id, integration_id, expected_runner_principal_id, process_instance_id,
             command_generation, capability_id, capability_revision, requested_action)
            VALUES (a, resume_external, agent_a, session_a, other_integration_a, runner_a, process_a, 2, 'resume', 1, 'resume');
        RAISE EXCEPTION 'Resume accepted a mismatched session and integration';
    EXCEPTION WHEN foreign_key_violation THEN NULL;
    END;
    BEGIN
        INSERT INTO aw.process_control_requests
            (workspace_id, external_operation_id, agent_id, session_id, integration_id, expected_runner_principal_id, process_instance_id,
             command_generation, capability_id, capability_revision, requested_action)
            VALUES (a, resume_external, agent_a, session_a, integration_a, actor_b, process_a, 2, 'resume', 1, 'resume');
        RAISE EXCEPTION 'A process control accepted a Runner from another workspace';
    EXCEPTION WHEN foreign_key_violation THEN NULL;
    END;
    BEGIN
        INSERT INTO aw.process_control_requests
            (workspace_id, external_operation_id, agent_id, session_id, integration_id, expected_runner_principal_id, process_instance_id,
             command_generation, capability_id, capability_revision, requested_action)
            VALUES (a, resume_external, agent_a, session_a, integration_a, runner_a, process_a, 0, 'resume', 1, 'resume');
        RAISE EXCEPTION 'A process control accepted a nonpositive command generation';
    EXCEPTION WHEN check_violation THEN NULL;
    END;
    INSERT INTO aw.process_control_requests
        (workspace_id, external_operation_id, agent_id, session_id, integration_id, expected_runner_principal_id, process_instance_id,
         command_generation, capability_id, capability_revision, requested_action)
        VALUES (a, launch_external, agent_a, NULL, integration_a, runner_a, process_a, 1, 'launch', 1, 'launch'),
            (a, resume_external, agent_a, session_a, integration_a, runner_a, process_a, 2, 'resume', 1, 'resume');
    UPDATE aw.process_control_requests SET session_id = session_a
        WHERE workspace_id = a AND external_operation_id = launch_external;

    -- Persist explicit unknown confidence and exact wire visibility. Keep alerts attached to their immutable trigger revision.
    INSERT INTO aw.quota_pools
        (workspace_id, pool_id, owner_principal_id, provider, account_pseudonym, scope_key, metric, unit, window_kind, visibility, created_at)
        VALUES (a, pool_a, actor_a, 'fixture', 'a', 'a', 'usage', 'requests', 'weekly', 'workspace_availability', now()),
            (a, pool_other, actor_a, 'fixture', 'a', 'b', 'usage', 'requests', 'weekly', 'workspace_detail', now());
    BEGIN
        UPDATE aw.quota_pools SET visibility = 'workspace' WHERE workspace_id = a AND pool_id = pool_a;
        RAISE EXCEPTION 'Quota pool accepted ambiguous visibility';
    EXCEPTION WHEN check_violation THEN NULL;
    END;
    INSERT INTO aw.usage_observations
        (workspace_id, observation_id, pool_id, reported_by_principal_id, source_kind, source_identity, source_event_key,
         confidence, availability, window_semantics, received_at)
        VALUES (a, observation_a, pool_a, actor_a, 'manual', 'fixture', 'observation-1', 'unknown', 'unknown', 'unknown', now());
    INSERT INTO aw.quota_alert_rules (workspace_id, rule_id, created_at) VALUES (a, rule_a, now());
    INSERT INTO aw.quota_alert_rule_revisions (workspace_id, rule_id, revision, pool_id, metric, threshold, enabled, recorded_at)
        VALUES (a, rule_a, 1, pool_a, 'usage', 80, true, now()),
            (a, rule_a, 2, pool_a, 'usage', 90, false, now()),
            (a, rule_a, 3, pool_other, 'usage', 90, true, now());
    BEGIN
        INSERT INTO aw.quota_alert_rule_revisions (workspace_id, rule_id, revision, pool_id, metric, threshold, enabled, recorded_at)
            VALUES (a, rule_a, 4, pool_a, 'usage', -1, true, now());
        RAISE EXCEPTION 'A quota alert rule accepted a negative threshold';
    EXCEPTION WHEN check_violation THEN NULL;
    END;
    BEGIN
        INSERT INTO aw.quota_alerts
            (workspace_id, alert_id, pool_id, rule_id, rule_revision, observation_id, window_instance_key, metric, threshold, created_at)
            VALUES (a, gen_random_uuid(), pool_a, rule_a, 2, observation_a, 'fixture-window', 'usage', 90, now());
        RAISE EXCEPTION 'A quota alert accepted a disabled rule revision';
    EXCEPTION WHEN foreign_key_violation THEN NULL;
    END;
    INSERT INTO aw.quota_alerts
        (workspace_id, alert_id, pool_id, rule_id, rule_revision, observation_id, window_instance_key, metric, threshold, created_at)
        VALUES (a, gen_random_uuid(), pool_a, rule_a, 1, observation_a, 'fixture-window', 'usage', 80, now());
    UPDATE aw.quota_alert_rules SET revision = 3 WHERE workspace_id = a AND rule_id = rule_a;
    BEGIN
        INSERT INTO aw.quota_alerts
            (workspace_id, alert_id, pool_id, rule_id, rule_revision, observation_id, window_instance_key, metric, threshold, created_at)
            VALUES (a, gen_random_uuid(), pool_a, rule_a, 1, observation_a, 'fixture-window', 'usage', 80, now());
        RAISE EXCEPTION 'A quota alert duplicated a metric threshold for the same window';
    EXCEPTION WHEN unique_violation THEN NULL;
    END;

    INSERT INTO aw.artifacts (workspace_id, artifact_id, created_by_principal_id, name, created_at)
        VALUES (a, artifact_a, actor_a, 'Fixture artifact', now());
    INSERT INTO aw.artifact_uploads
        (workspace_id, upload_id, artifact_id, created_by_principal_id, user_id, web_session_id,
         expected_artifact_revision, expected_sha256, expected_byte_count, state, created_at, expires_at, finished_at)
        VALUES (a, upload_a, artifact_a, actor_a, human_a, browser_a, 1, digest_a, 42, 'published', now(), now() + interval '1 hour', now());
    INSERT INTO aw.artifact_versions
        (workspace_id, artifact_version_id, artifact_id, upload_id, version, published_by_principal_id, sha256, byte_count, published_at)
        VALUES (a, version_a, artifact_a, upload_a, 1, actor_a, digest_a, 42, now());
    INSERT INTO aw.artifact_blobs (workspace_id, sha256, byte_count, state, verified_at)
        VALUES (a, digest_a, 42, 'available', now());
    INSERT INTO aw.artifact_blob_refs (workspace_id, artifact_version_id, sha256) VALUES (a, version_a, digest_a);
    INSERT INTO aw.artifact_pins (workspace_id, pin_id, artifact_version_id, owner_principal_id, purpose, purpose_reference, created_at)
        VALUES (a, pin_a, version_a, actor_a, 'review', gen_random_uuid(), now());
    BEGIN
        DELETE FROM aw.artifact_blob_refs WHERE workspace_id = a AND artifact_version_id = version_a;
        RAISE EXCEPTION 'A live artifact pin allowed detaching its byte reference';
    EXCEPTION WHEN foreign_key_violation THEN NULL;
    END;
    UPDATE aw.artifact_pins SET released_at = now() WHERE workspace_id = a AND pin_id = pin_a;
    DELETE FROM aw.artifact_blob_refs WHERE workspace_id = a AND artifact_version_id = version_a;
    DELETE FROM aw.artifact_blobs WHERE workspace_id = a AND sha256 = digest_a;
    IF NOT EXISTS (
        SELECT FROM aw.artifact_pins WHERE workspace_id = a AND pin_id = pin_a AND artifact_version_id = version_a AND released_at IS NOT NULL
    ) THEN
        RAISE EXCEPTION 'Pin release and blob deletion erased pin history';
    END IF;
END;
$schema_test$;

SET CONSTRAINTS ALL IMMEDIATE;
ROLLBACK;
\echo 'Stage 0 schema smoke passed for tenant references, replay horizon, open-row uniqueness, receipts, quarantines, overrides, communication, controls, quota and pins'
