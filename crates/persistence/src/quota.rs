//! Quota pools, observations, budgets and claim eligibility.
//! Amounts stay decimal strings. Provider tokens are not stored.

use std::collections::BTreeMap;

use aw_application::{
    operation::OperationKind,
    quota::{
        CreateAlertRule, CreateBudget, CreatePool, ListQuota, QuotaStore, ReadAgentQuota, ReadPool,
        ReportObservation, SetPoolMembers, UpdateAlertRule, UpdateBudget, UpdatePool, WindowInput,
    },
    scheduler_quota::{self, AvailabilityClass, PoolEvidence, WorkerCandidate},
    task::{TaskConflict, TaskFailure, TaskOutcome},
};
use aw_domain::{
    budget::{self, BudgetWindow},
    identity::Action,
    quota::{self, Amount, AmountSet, Freshness},
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use sqlx::{PgPool, Postgres, Row, Transaction};
use time::format_description::well_known::Rfc3339;
use time::{Duration, OffsetDateTime};
use uuid::Uuid;

use crate::mutate::{self, Mutation};
use crate::task::{self, Access};

const FIXTURE_TTL_SECONDS: i64 = 900;

#[derive(Clone)]
pub struct QuotaAdapter {
    pool: PgPool,
}

impl QuotaAdapter {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

struct ScopeDoc {
    name: String,
    semantics: String,
    reset_at: Option<String>,
    model: Option<String>,
}

struct PoolRow {
    pool_id: Uuid,
    owner_id: Uuid,
    provider: String,
    reference: String,
    scope_key: String,
    metric: String,
    unit: String,
    kind: String,
    duration: Option<i64>,
    visibility: String,
    revision: i64,
}

struct StoredObservation {
    observation_id: Uuid,
    source_kind: String,
    source_identity: String,
    source_event_key: String,
    confidence: String,
    availability: String,
    rate_limited: bool,
    attributable: Option<String>,
    used: Option<String>,
    limit: Option<String>,
    remaining: Option<String>,
    utilization: Option<String>,
    semantics: String,
    duration: Option<i64>,
    reset_at: Option<OffsetDateTime>,
    observed_at: Option<OffsetDateTime>,
    received_at: OffsetDateTime,
    fresh_until: Option<OffsetDateTime>,
    source_unit: Option<String>,
}

struct Sample {
    availability: String,
    rate_limited: bool,
    limit_known: bool,
    remaining_zero: Option<bool>,
    fresh_until: Option<OffsetDateTime>,
}

pub(crate) struct ClaimBlock {
    pub reason: String,
}

pub(crate) async fn claim_block(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    agent_id: Uuid,
    project_id: Uuid,
    at: OffsetDateTime,
) -> Result<Option<ClaimBlock>, TaskFailure> {
    let (blocking_pool, _) = agent_standing(tx, workspace_id, agent_id, at).await?;
    let blocking_budget = if blocking_pool.is_none() {
        blocking_budget(tx, workspace_id, agent_id, project_id, at).await?
    } else {
        None
    };
    let Some((kind, id)) = blocking_pool
        .map(|pool_id| ("pool", pool_id))
        .or_else(|| blocking_budget.map(|budget_id| ("budget", budget_id)))
    else {
        return Ok(None);
    };
    let others = other_agents(tx, workspace_id, agent_id).await?;
    let mut workers = Vec::new();
    for other in others {
        let (blocked, known) = agent_standing(tx, workspace_id, other, at).await?;
        if blocked.is_some() {
            continue;
        }
        let active_work: i64 = sqlx::query_scalar(
            "SELECT count(*)::bigint FROM aw.task_attempts
             WHERE workspace_id = $1 AND owner_principal_id = $2 AND ended_at IS NULL",
        )
        .bind(workspace_id)
        .bind(other)
        .fetch_one(&mut **tx)
        .await
        .map_err(map_db)?;
        workers.push(WorkerCandidate {
            agent_id: *other.as_bytes(),
            class: if known {
                AvailabilityClass::KnownEligible
            } else {
                AvailabilityClass::Unknown
            },
            active_work,
        });
    }
    let decision = scheduler_quota::replacement_from_handoff(workers, None);
    Ok(Some(ClaimBlock {
        reason: scheduler_quota::exhaustion_reason(
            kind,
            &id.to_string(),
            decision.selected.is_some(),
        ),
    }))
}

impl QuotaStore for QuotaAdapter {
    async fn create_pool(&self, command: CreatePool) -> Result<TaskOutcome, TaskFailure> {
        let window = checked_window(&command.window, false)?;
        validate_identity(&command.provider, &command.metric, &command.unit)?;
        if !quota::bounded_text(&command.name, 200)
            || !safe_label(&command.safe_provider_reference)
            || !matches!(
                command.visibility.as_str(),
                "private" | "workspace_availability" | "workspace_detail"
            )
        {
            return Err(TaskFailure::InvalidRequest);
        }
        if let Some(model) = &command.model
            && !quota::bounded_text(model, 200)
        {
            return Err(TaskFailure::InvalidRequest);
        }
        let workspace_id = task::uuid_of(command.workspace_id);
        let operation_id = task::uuid_of(command.operation_id);
        let digest = task::fingerprint(
            OperationKind::CreateQuotaPool.as_str(),
            &json!({
                "metric": command.metric,
                "model": command.model,
                "name": command.name,
                "provider": command.provider,
                "safe_provider_reference": command.safe_provider_reference,
                "unit": command.unit,
                "visibility": command.visibility,
                "window": window_canon(&window),
            }),
        )?;
        let (mut tx, access, at, _) =
            task::begin(&self.pool, &command.proof, workspace_id, true).await?;
        if let Some(prior) = replay_ok(
            &mut tx,
            &access,
            workspace_id,
            operation_id,
            &digest,
            at,
            Action::QuotaManage,
        )
        .await?
        {
            tx.commit().await.map_err(map_db)?;
            return Ok(prior);
        }
        require(&access, Action::QuotaManage)?;
        let pool_id = Uuid::new_v4();
        let scope = encode_scope(
            &command.name,
            window.semantics,
            command.window.reset_at.as_deref(),
            command.model.as_deref(),
        );
        let inserted = sqlx::query(
            "INSERT INTO aw.quota_pools (
                workspace_id, pool_id, owner_principal_id, provider, account_pseudonym, scope_key,
                metric, unit, window_kind, window_duration_seconds, visibility, revision, created_at
             ) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,1,$12)",
        )
        .bind(workspace_id)
        .bind(pool_id)
        .bind(access.principal_id)
        .bind(&command.provider)
        .bind(&command.safe_provider_reference)
        .bind(&scope)
        .bind(&command.metric)
        .bind(&command.unit)
        .bind(window.kind)
        .bind(window.duration)
        .bind(&command.visibility)
        .bind(at)
        .execute(&mut *tx)
        .await;
        if let Err(error) = inserted {
            return Err(map_db(error));
        }
        let body = render_pool(&mut tx, workspace_id, pool_id, &access, at, true).await?;
        mutate::commit(
            tx,
            &access,
            workspace_id,
            operation_id,
            Mutation {
                kind: OperationKind::CreateQuotaPool,
                fingerprint: &digest,
                target_type: "quota_pool",
                target_id: pool_id,
                project_id: None,
                status: 201,
                body,
                succeeded: true,
                action: "quota.manage",
                version: 1,
                reason: None,
                event_type: None,
                change: "created",
            },
            at,
        )
        .await
    }

    async fn update_pool(&self, command: UpdatePool) -> Result<TaskOutcome, TaskFailure> {
        if command.expected_revision < 1
            || !matches!(
                command.visibility.as_str(),
                "private" | "workspace_availability" | "workspace_detail"
            )
        {
            return Err(TaskFailure::InvalidRequest);
        }
        if let Some(name) = &command.name
            && !quota::bounded_text(name, 200)
        {
            return Err(TaskFailure::InvalidRequest);
        }
        let workspace_id = task::uuid_of(command.workspace_id);
        let pool_id = task::uuid_of(command.pool_id);
        let operation_id = task::uuid_of(command.operation_id);
        let digest = task::fingerprint(
            OperationKind::UpdateQuotaPool.as_str(),
            &json!({
                "expected_revision": command.expected_revision,
                "name": command.name,
                "pool_id": pool_id.to_string(),
                "visibility": command.visibility,
            }),
        )?;
        let (mut tx, access, at, _) =
            task::begin(&self.pool, &command.proof, workspace_id, true).await?;
        if let Some(prior) = replay_ok(
            &mut tx,
            &access,
            workspace_id,
            operation_id,
            &digest,
            at,
            Action::QuotaManage,
        )
        .await?
        {
            tx.commit().await.map_err(map_db)?;
            return Ok(prior);
        }
        require(&access, Action::QuotaManage)?;
        let row = lock_pool(&mut tx, workspace_id, pool_id).await?;
        if row.revision != command.expected_revision {
            return Err(TaskFailure::Conflict(TaskConflict::Revision));
        }
        let mut scope = decode_scope(&row.scope_key);
        if let Some(name) = &command.name {
            scope.name = name.clone();
        }
        let scope_key = encode_scope(
            &scope.name,
            &scope.semantics,
            scope.reset_at.as_deref(),
            scope.model.as_deref(),
        );
        let revision: i64 = sqlx::query_scalar(
            "UPDATE aw.quota_pools
             SET visibility = $4, scope_key = $5, revision = revision + 1
             WHERE workspace_id = $1 AND pool_id = $2 AND revision = $3
             RETURNING revision",
        )
        .bind(workspace_id)
        .bind(pool_id)
        .bind(command.expected_revision)
        .bind(&command.visibility)
        .bind(&scope_key)
        .fetch_one(&mut *tx)
        .await
        .map_err(map_db)?;
        let body = render_pool(&mut tx, workspace_id, pool_id, &access, at, true).await?;
        mutate::commit(
            tx,
            &access,
            workspace_id,
            operation_id,
            Mutation {
                kind: OperationKind::UpdateQuotaPool,
                fingerprint: &digest,
                target_type: "quota_pool",
                target_id: pool_id,
                project_id: None,
                status: 200,
                body,
                succeeded: true,
                action: "quota.manage",
                version: revision,
                reason: None,
                event_type: None,
                change: "updated",
            },
            at,
        )
        .await
    }

    async fn set_members(&self, command: SetPoolMembers) -> Result<TaskOutcome, TaskFailure> {
        if command.expected_revision < 1
            || command.agent_ids.len() > 100
            || !quota::bounded_text(&command.reason, 1000)
        {
            return Err(TaskFailure::InvalidRequest);
        }
        let mut agent_ids: Vec<Uuid> = command
            .agent_ids
            .iter()
            .copied()
            .map(Uuid::from_bytes)
            .collect();
        agent_ids.sort();
        agent_ids.dedup();
        if agent_ids.len() != command.agent_ids.len() {
            return Err(TaskFailure::InvalidRequest);
        }
        let workspace_id = task::uuid_of(command.workspace_id);
        let pool_id = task::uuid_of(command.pool_id);
        let operation_id = task::uuid_of(command.operation_id);
        let mut listed: Vec<String> = agent_ids.iter().map(ToString::to_string).collect();
        listed.sort();
        let digest = task::fingerprint(
            OperationKind::SetQuotaPoolMembers.as_str(),
            &json!({
                "agent_ids": listed,
                "expected_revision": command.expected_revision,
                "pool_id": pool_id.to_string(),
                "reason": command.reason,
            }),
        )?;
        let (mut tx, access, at, _) =
            task::begin(&self.pool, &command.proof, workspace_id, true).await?;
        if let Some(prior) = replay_ok(
            &mut tx,
            &access,
            workspace_id,
            operation_id,
            &digest,
            at,
            Action::QuotaManage,
        )
        .await?
        {
            tx.commit().await.map_err(map_db)?;
            return Ok(prior);
        }
        require(&access, Action::QuotaManage)?;
        let row = lock_pool(&mut tx, workspace_id, pool_id).await?;
        if row.revision != command.expected_revision {
            return Err(TaskFailure::Conflict(TaskConflict::Revision));
        }
        let found: i64 = sqlx::query_scalar(
            "SELECT count(*)::bigint FROM aw.agents WHERE workspace_id = $1 AND agent_id = ANY($2)",
        )
        .bind(workspace_id)
        .bind(&agent_ids)
        .fetch_one(&mut *tx)
        .await
        .map_err(map_db)?;
        if found != i64::try_from(agent_ids.len()).unwrap_or(i64::MAX) {
            return Err(TaskFailure::Unprocessable("invalid_reference"));
        }
        sqlx::query(
            "UPDATE aw.quota_pool_agents
             SET ended_at = $3
             WHERE workspace_id = $1 AND pool_id = $2 AND ended_at IS NULL
               AND agent_id <> ALL($4::uuid[])",
        )
        .bind(workspace_id)
        .bind(pool_id)
        .bind(at)
        .bind(&agent_ids)
        .execute(&mut *tx)
        .await
        .map_err(map_db)?;
        sqlx::query(
            "INSERT INTO aw.quota_pool_agents (
                workspace_id, pool_id, agent_id, mapped_by_principal_id, mapped_at
             )
             SELECT $1, $2, agent_id, $3, $4
             FROM unnest($5::uuid[]) AS agent_id
             WHERE NOT EXISTS (
                SELECT 1 FROM aw.quota_pool_agents current
                WHERE current.workspace_id = $1 AND current.pool_id = $2
                  AND current.agent_id = agent_id AND current.ended_at IS NULL
             )",
        )
        .bind(workspace_id)
        .bind(pool_id)
        .bind(access.principal_id)
        .bind(at)
        .bind(&agent_ids)
        .execute(&mut *tx)
        .await
        .map_err(map_db)?;
        let revision: i64 = sqlx::query_scalar(
            "UPDATE aw.quota_pools SET revision = revision + 1
             WHERE workspace_id = $1 AND pool_id = $2 RETURNING revision",
        )
        .bind(workspace_id)
        .bind(pool_id)
        .fetch_one(&mut *tx)
        .await
        .map_err(map_db)?;
        let body = render_pool(&mut tx, workspace_id, pool_id, &access, at, true).await?;
        mutate::commit(
            tx,
            &access,
            workspace_id,
            operation_id,
            Mutation {
                kind: OperationKind::SetQuotaPoolMembers,
                fingerprint: &digest,
                target_type: "quota_pool",
                target_id: pool_id,
                project_id: None,
                status: 200,
                body,
                succeeded: true,
                action: "quota.manage",
                version: revision,
                reason: Some(command.reason.as_str()),
                event_type: None,
                change: "updated",
            },
            at,
        )
        .await
    }

    async fn report_observation(
        &self,
        command: ReportObservation,
    ) -> Result<TaskOutcome, TaskFailure> {
        let workspace_id = task::uuid_of(command.workspace_id);
        let pool_id = task::uuid_of(command.pool_id);
        let operation_id = task::uuid_of(command.operation_id);
        if !quota::identifier(&command.metric, 100)
            || !quota::identifier(&command.unit, 100)
            || !safe_label(&command.source_ref)
        {
            return Err(TaskFailure::InvalidRequest);
        }
        if let Some(model) = &command.model
            && !quota::bounded_text(model, 200)
        {
            return Err(TaskFailure::InvalidRequest);
        }
        if let Some(basis) = &command.overage_basis
            && !quota::bounded_text(basis, 1000)
        {
            return Err(TaskFailure::InvalidRequest);
        }
        let confidence = quota::derive_confidence(
            &command.source_kind,
            &command.source_ref,
            &command.confidence,
        )
        .ok_or(TaskFailure::InvalidRequest)?;
        let used = optional_amount(command.used.as_deref())?;
        let limit = optional_amount(command.limit.as_deref())?;
        let remaining = optional_amount(command.remaining.as_deref())?;
        let utilization = optional_amount(command.utilization.as_deref())?;
        let attributable = optional_amount(command.attributable_increment.as_deref())?;
        if !quota::amounts_match(&AmountSet {
            used: used.as_ref(),
            limit: limit.as_ref(),
            remaining: remaining.as_ref(),
            utilization: utilization.as_ref(),
            overage: command.overage_basis.is_some(),
        }) {
            return Err(TaskFailure::InvalidRequest);
        }
        let verified = confidence == "verified";
        let manual = matches!(command.source_kind.as_str(), "manual" | "estimate");
        let availability = quota::derive_availability(
            verified,
            manual,
            command.rate_limited,
            limit.is_some(),
            remaining.as_ref().map(Amount::is_zero),
            &command.availability,
        )
        .ok_or(TaskFailure::InvalidRequest)?;
        let (mut tx, access, at, _) =
            task::begin(&self.pool, &command.proof, workspace_id, true).await?;
        let observed_at = match command.observed_at.as_deref() {
            Some(value) => Some(parse_ts(value)?),
            None => None,
        };
        if let Some(observed) = observed_at
            && observed > at + Duration::seconds(300)
        {
            return Err(TaskFailure::InvalidRequest);
        }
        if attributable.is_some()
            && (observed_at.is_none()
                || command.source_observation_id.is_none()
                || !verified
                || manual)
        {
            return Err(TaskFailure::InvalidRequest);
        }
        let digest = task::fingerprint(
            OperationKind::ReportQuotaObservation.as_str(),
            &json!({
                "availability": command.availability,
                "confidence": command.confidence,
                "limit": command.limit,
                "metric": command.metric,
                "observed_at": command.observed_at,
                "pool_id": pool_id.to_string(),
                "rate_limited": command.rate_limited,
                "remaining": command.remaining,
                "source_kind": command.source_kind,
                "source_observation_id": command.source_observation_id,
                "source_ref": command.source_ref,
                "unit": command.unit,
                "used": command.used,
                "utilization": command.utilization,
                "window": {
                    "duration_seconds": command.window.duration_seconds,
                    "kind": command.window.kind,
                    "reset_at": command.window.reset_at,
                    "semantics": command.window.semantics,
                },
            }),
        )?;
        if let Some(prior) = replay_ok(
            &mut tx,
            &access,
            workspace_id,
            operation_id,
            &digest,
            at,
            Action::QuotaReport,
        )
        .await?
        {
            tx.commit().await.map_err(map_db)?;
            return Ok(prior);
        }
        require(&access, Action::QuotaReport)?;
        let pool = lock_pool(&mut tx, workspace_id, pool_id).await?;
        let window = checked_window(&command.window, limit.is_some())?;
        if pool.metric != command.metric
            || pool.unit != command.unit
            || pool.kind != window.kind
            || decode_scope(&pool.scope_key).semantics != window.semantics
            || pool.duration != window.duration
        {
            return Err(TaskFailure::InvalidRequest);
        }
        let reset_at = match command.window.reset_at.as_deref() {
            Some(value) => Some(parse_ts(value)?),
            None => None,
        };
        if command.source_observation_id.is_none() && observed_at.is_none() {
            return Err(TaskFailure::InvalidRequest);
        }
        let source_identity = format!("{}:{}", command.source_kind, command.source_ref);
        let event_key = match command.source_observation_id.as_deref() {
            Some(value) => {
                if !quota::bounded_text(value, 200) {
                    return Err(TaskFailure::InvalidRequest);
                }
                value.to_owned()
            }
            None => {
                let material = quota::observation_fingerprint(&quota::FingerprintParts {
                    source_identity: &source_identity,
                    pool_id: &pool_id.to_string(),
                    metric: &command.metric,
                    window_kind: window.kind,
                    window_semantics: window.semantics,
                    duration_seconds: window.duration,
                    observed_at: command.observed_at.as_deref().unwrap_or(""),
                    used: command.used.as_deref(),
                    limit: command.limit.as_deref(),
                    remaining: command.remaining.as_deref(),
                    utilization: command.utilization.as_deref(),
                })
                .map_err(|_| TaskFailure::InvalidRequest)?;
                fingerprint_key(&material)?
            }
        };
        let fresh_until = fixture_deadline(verified, observed_at, reset_at);
        let incoming = StoredObservation {
            observation_id: Uuid::nil(),
            source_kind: command.source_kind.clone(),
            source_identity: source_identity.clone(),
            source_event_key: event_key.clone(),
            confidence: confidence.to_owned(),
            availability: availability.to_owned(),
            rate_limited: command.rate_limited,
            attributable: attributable.as_ref().map(Amount::canonical),
            used: used.as_ref().map(Amount::canonical),
            limit: limit.as_ref().map(Amount::canonical),
            remaining: remaining.as_ref().map(Amount::canonical),
            utilization: utilization.as_ref().map(Amount::canonical),
            semantics: window.semantics.to_owned(),
            duration: window.duration,
            reset_at,
            observed_at,
            received_at: at,
            fresh_until,
            source_unit: Some(command.unit.clone()),
        };
        if let Some(existing) =
            find_observation(&mut tx, workspace_id, pool_id, &source_identity, &event_key).await?
        {
            return finish_existing(
                tx,
                &access,
                workspace_id,
                operation_id,
                &digest,
                &pool,
                &incoming,
                existing,
                at,
            )
            .await;
        }
        let observation_id = Uuid::new_v4();
        let inserted = sqlx::query(
            "INSERT INTO aw.usage_observations (
                workspace_id, observation_id, pool_id, reported_by_principal_id, source_kind,
                source_identity, source_event_key, source_unit, confidence, availability,
                rate_limited, attributable_increment, used_amount, limit_amount, remaining_amount,
                utilization_percent, window_semantics, window_duration_seconds, reset_at,
                observed_at, received_at, fresh_until
             ) VALUES (
                $1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,CAST($12 AS numeric),CAST($13 AS numeric),
                CAST($14 AS numeric),CAST($15 AS numeric),CAST($16 AS numeric),$17,$18,$19,$20,$21,$22
             )",
        )
        .bind(workspace_id)
        .bind(observation_id)
        .bind(pool_id)
        .bind(access.principal_id)
        .bind(&command.source_kind)
        .bind(&source_identity)
        .bind(&event_key)
        .bind(&command.unit)
        .bind(confidence)
        .bind(availability)
        .bind(command.rate_limited)
        .bind(incoming.attributable.clone())
        .bind(incoming.used.clone())
        .bind(incoming.limit.clone())
        .bind(incoming.remaining.clone())
        .bind(incoming.utilization.clone())
        .bind(window.semantics)
        .bind(window.duration)
        .bind(reset_at)
        .bind(observed_at)
        .bind(at)
        .bind(fresh_until)
        .execute(&mut *tx)
        .await;
        if let Err(error) = inserted {
            if unique_violation(&error)
                && let Some(existing) =
                    find_observation(&mut tx, workspace_id, pool_id, &source_identity, &event_key)
                        .await?
            {
                return finish_existing(
                    tx,
                    &access,
                    workspace_id,
                    operation_id,
                    &digest,
                    &pool,
                    &incoming,
                    existing,
                    at,
                )
                .await;
            }
            return Err(map_db(error));
        }
        if incoming.attributable.is_some() && observed_at.is_some() {
            book_contributions(
                &mut tx,
                workspace_id,
                pool_id,
                observation_id,
                &source_identity,
                &event_key,
                incoming.attributable.as_deref().unwrap_or("0"),
                observed_at.unwrap_or(at),
                at,
                &pool.metric,
                &command.unit,
                window.kind,
                window.semantics,
                window.duration,
            )
            .await?;
        }
        if verified
            && fresh_until.is_some_and(|until| until > at)
            && window.semantics == "fixed"
            && let Some(reset_at) = reset_at
            && let Some(utilization) = incoming.utilization.clone()
        {
            raise_alerts(
                &mut tx,
                workspace_id,
                pool_id,
                observation_id,
                &task::format_ts(reset_at),
                &pool.metric,
                &utilization,
                at,
            )
            .await?;
        }
        let stored = find_observation(&mut tx, workspace_id, pool_id, &source_identity, &event_key)
            .await?
            .ok_or(TaskFailure::Unavailable)?;
        let body = observation_json(&pool, &stored, at);
        mutate::commit(
            tx,
            &access,
            workspace_id,
            operation_id,
            Mutation {
                kind: OperationKind::ReportQuotaObservation,
                fingerprint: &digest,
                target_type: "usage_observation",
                target_id: observation_id,
                project_id: None,
                status: 201,
                body,
                succeeded: true,
                action: "quota.report",
                version: 1,
                reason: None,
                event_type: None,
                change: "created",
            },
            at,
        )
        .await
    }

    async fn list_pools(&self, command: ListQuota) -> Result<TaskOutcome, TaskFailure> {
        self.list_rows(command, ListKind::Pools).await
    }

    async fn get_pool(&self, command: ReadPool) -> Result<TaskOutcome, TaskFailure> {
        let workspace_id = task::uuid_of(command.workspace_id);
        let pool_id = task::uuid_of(command.pool_id);
        let (mut tx, access, at, _) =
            task::begin(&self.pool, &command.proof, workspace_id, false).await?;
        require(&access, Action::QuotaRead)?;
        let body = render_pool(&mut tx, workspace_id, pool_id, &access, at, false).await?;
        tx.commit().await.map_err(map_db)?;
        Ok(TaskOutcome {
            status: 200,
            body_json: serde_json::to_string(&body).map_err(|_| TaskFailure::Unavailable)?,
            replay: false,
        })
    }

    async fn get_agent_quota(&self, command: ReadAgentQuota) -> Result<TaskOutcome, TaskFailure> {
        let workspace_id = task::uuid_of(command.workspace_id);
        let agent_id = task::uuid_of(command.agent_id);
        let (mut tx, access, at, _) =
            task::begin(&self.pool, &command.proof, workspace_id, false).await?;
        require(&access, Action::QuotaRead)?;
        let exists: Option<Uuid> = sqlx::query_scalar(
            "SELECT agent_id FROM aw.agents WHERE workspace_id = $1 AND agent_id = $2",
        )
        .bind(workspace_id)
        .bind(agent_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_db)?;
        if exists.is_none() {
            return Err(TaskFailure::NotFound);
        }
        let ids: Vec<Uuid> = sqlx::query_scalar(
            "SELECT pool_id FROM aw.quota_pool_agents
             WHERE workspace_id = $1 AND agent_id = $2 AND ended_at IS NULL
             ORDER BY pool_id",
        )
        .bind(workspace_id)
        .bind(agent_id)
        .fetch_all(&mut *tx)
        .await
        .map_err(map_db)?;
        let mut pools = Vec::new();
        for pool_id in ids {
            if let Ok(body) = render_pool(&mut tx, workspace_id, pool_id, &access, at, false).await
            {
                pools.push(body);
            }
        }
        let mapping = if pools.is_empty() {
            "pool_mapping_unknown"
        } else {
            "confirmed"
        };
        let availability = rollup_availability(&pools);
        tx.commit().await.map_err(map_db)?;
        Ok(TaskOutcome {
            status: 200,
            body_json: serde_json::to_string(&json!({
                "agent_id": agent_id.to_string(),
                "mapping": mapping,
                "availability": availability,
                "pools": pools,
            }))
            .map_err(|_| TaskFailure::Unavailable)?,
            replay: false,
        })
    }

    async fn list_observations(&self, command: ListQuota) -> Result<TaskOutcome, TaskFailure> {
        self.list_rows(command, ListKind::Observations).await
    }

    async fn list_budgets(&self, command: ListQuota) -> Result<TaskOutcome, TaskFailure> {
        self.list_rows(command, ListKind::Budgets).await
    }

    async fn create_budget(&self, command: CreateBudget) -> Result<TaskOutcome, TaskFailure> {
        let window = checked_window(&command.window, false)?;
        validate_identity("metric", &command.metric, &command.unit)?;
        if !quota::bounded_text(&command.name, 200) {
            return Err(TaskFailure::InvalidRequest);
        }
        let limit = quota::parse_amount(&command.limit).map_err(|_| TaskFailure::InvalidRequest)?;
        let workspace_id = task::uuid_of(command.workspace_id);
        let operation_id = task::uuid_of(command.operation_id);
        let project_id = command.project_id.map(Uuid::from_bytes);
        let pool_id = command.pool_id.map(Uuid::from_bytes);
        let digest = task::fingerprint(
            OperationKind::CreateBudget.as_str(),
            &json!({
                "limit": limit.canonical(),
                "metric": command.metric,
                "name": command.name,
                "pool_id": pool_id.map(|id| id.to_string()),
                "project_id": project_id.map(|id| id.to_string()),
                "unit": command.unit,
                "window": window_canon(&window),
            }),
        )?;
        let (mut tx, access, at, _) =
            task::begin(&self.pool, &command.proof, workspace_id, true).await?;
        if let Some(prior) = replay_ok(
            &mut tx,
            &access,
            workspace_id,
            operation_id,
            &digest,
            at,
            Action::QuotaManage,
        )
        .await?
        {
            tx.commit().await.map_err(map_db)?;
            return Ok(prior);
        }
        require(&access, Action::QuotaManage)?;
        if let Some(pool_id) = pool_id {
            lock_pool(&mut tx, workspace_id, pool_id).await?;
        }
        if let Some(project_id) = project_id {
            let found: Option<Uuid> = sqlx::query_scalar(
                "SELECT project_id FROM aw.projects
                 WHERE workspace_id = $1 AND project_id = $2 AND archived_at IS NULL",
            )
            .bind(workspace_id)
            .bind(project_id)
            .fetch_optional(&mut *tx)
            .await
            .map_err(map_db)?;
            if found.is_none() {
                return Err(TaskFailure::Unprocessable("invalid_reference"));
            }
        }
        let budget_id = Uuid::new_v4();
        let anchor = match command.window.reset_at.as_deref() {
            Some(value) => Some(parse_ts(value)?),
            None => None,
        };
        sqlx::query(
            "INSERT INTO aw.workspace_budgets (
                workspace_id, budget_id, project_id, pool_id, owner_principal_id, revision, created_at
             ) VALUES ($1,$2,$3,$4,$5,1,$6)",
        )
        .bind(workspace_id)
        .bind(budget_id)
        .bind(project_id)
        .bind(pool_id)
        .bind(access.principal_id)
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(map_db)?;
        sqlx::query(
            "INSERT INTO aw.workspace_budget_revisions (
                workspace_id, budget_id, revision, name, metric, unit, window_kind, window_semantics,
                window_duration_seconds, reset_anchor, budget_limit, effective_at
             ) VALUES ($1,$2,1,$3,$4,$5,$6,$7,$8,$9,CAST($10 AS numeric),$11)",
        )
        .bind(workspace_id)
        .bind(budget_id)
        .bind(&command.name)
        .bind(&command.metric)
        .bind(&command.unit)
        .bind(window.kind)
        .bind(window.semantics)
        .bind(window.duration)
        .bind(anchor)
        .bind(limit.canonical())
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(map_db)?;
        backfill_budget_contributions(
            &mut tx,
            workspace_id,
            budget_id,
            1,
            pool_id,
            project_id,
            &command.metric,
            &command.unit,
            window.kind,
            window.semantics,
            window.duration,
            at,
        )
        .await?;
        let body = budget_json(&mut tx, workspace_id, budget_id, at).await?;
        mutate::commit(
            tx,
            &access,
            workspace_id,
            operation_id,
            Mutation {
                kind: OperationKind::CreateBudget,
                fingerprint: &digest,
                target_type: "budget",
                target_id: budget_id,
                project_id,
                status: 201,
                body,
                succeeded: true,
                action: "quota.manage",
                version: 1,
                reason: None,
                event_type: None,
                change: "created",
            },
            at,
        )
        .await
    }

    async fn update_budget(&self, command: UpdateBudget) -> Result<TaskOutcome, TaskFailure> {
        if command.expected_revision < 1 || !quota::bounded_text(&command.name, 200) {
            return Err(TaskFailure::InvalidRequest);
        }
        let window = checked_window(&command.window, false)?;
        validate_identity("metric", &command.metric, &command.unit)?;
        let limit = quota::parse_amount(&command.limit).map_err(|_| TaskFailure::InvalidRequest)?;
        let workspace_id = task::uuid_of(command.workspace_id);
        let budget_id = task::uuid_of(command.budget_id);
        let operation_id = task::uuid_of(command.operation_id);
        let digest = task::fingerprint(
            OperationKind::UpdateBudget.as_str(),
            &json!({
                "budget_id": budget_id.to_string(),
                "expected_revision": command.expected_revision,
                "limit": limit.canonical(),
                "metric": command.metric,
                "name": command.name,
                "unit": command.unit,
                "window": window_canon(&window),
            }),
        )?;
        let (mut tx, access, at, _) =
            task::begin(&self.pool, &command.proof, workspace_id, true).await?;
        if let Some(prior) = replay_ok(
            &mut tx,
            &access,
            workspace_id,
            operation_id,
            &digest,
            at,
            Action::QuotaManage,
        )
        .await?
        {
            tx.commit().await.map_err(map_db)?;
            return Ok(prior);
        }
        require(&access, Action::QuotaManage)?;
        let current = budget_record(&mut tx, workspace_id, budget_id).await?;
        if current.revision != command.expected_revision {
            return Err(TaskFailure::Conflict(TaskConflict::Revision));
        }
        if current.metric != command.metric || current.unit != command.unit {
            return Err(TaskFailure::InvalidRequest);
        }
        let anchor = match command.window.reset_at.as_deref() {
            Some(value) => Some(parse_ts(value)?),
            None => None,
        };
        let revision = command.expected_revision + 1;
        sqlx::query(
            "INSERT INTO aw.workspace_budget_revisions (
                workspace_id, budget_id, revision, name, metric, unit, window_kind, window_semantics,
                window_duration_seconds, reset_anchor, budget_limit, effective_at
             ) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,CAST($11 AS numeric),$12)",
        )
        .bind(workspace_id)
        .bind(budget_id)
        .bind(revision)
        .bind(&command.name)
        .bind(&command.metric)
        .bind(&command.unit)
        .bind(window.kind)
        .bind(window.semantics)
        .bind(window.duration)
        .bind(anchor)
        .bind(limit.canonical())
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(map_db)?;
        sqlx::query(
            "UPDATE aw.workspace_budgets SET revision = $3
             WHERE workspace_id = $1 AND budget_id = $2",
        )
        .bind(workspace_id)
        .bind(budget_id)
        .bind(revision)
        .execute(&mut *tx)
        .await
        .map_err(map_db)?;
        let body = budget_json(&mut tx, workspace_id, budget_id, at).await?;
        mutate::commit(
            tx,
            &access,
            workspace_id,
            operation_id,
            Mutation {
                kind: OperationKind::UpdateBudget,
                fingerprint: &digest,
                target_type: "budget",
                target_id: budget_id,
                project_id: current.project_id,
                status: 200,
                body,
                succeeded: true,
                action: "quota.manage",
                version: revision,
                reason: None,
                event_type: None,
                change: "updated",
            },
            at,
        )
        .await
    }

    async fn list_alert_rules(&self, command: ListQuota) -> Result<TaskOutcome, TaskFailure> {
        self.list_rows(command, ListKind::Rules).await
    }

    async fn create_alert_rule(
        &self,
        command: CreateAlertRule,
    ) -> Result<TaskOutcome, TaskFailure> {
        if !quota::identifier(&command.metric, 100) {
            return Err(TaskFailure::InvalidRequest);
        }
        let threshold =
            quota::parse_amount(&command.threshold).map_err(|_| TaskFailure::InvalidRequest)?;
        let workspace_id = task::uuid_of(command.workspace_id);
        let pool_id = task::uuid_of(command.pool_id);
        let operation_id = task::uuid_of(command.operation_id);
        let digest = task::fingerprint(
            OperationKind::CreateQuotaAlertRule.as_str(),
            &json!({
                "enabled": command.enabled,
                "metric": command.metric,
                "pool_id": pool_id.to_string(),
                "threshold": threshold.canonical(),
            }),
        )?;
        let (mut tx, access, at, _) =
            task::begin(&self.pool, &command.proof, workspace_id, true).await?;
        if let Some(prior) = replay_ok(
            &mut tx,
            &access,
            workspace_id,
            operation_id,
            &digest,
            at,
            Action::QuotaManage,
        )
        .await?
        {
            tx.commit().await.map_err(map_db)?;
            return Ok(prior);
        }
        require(&access, Action::QuotaManage)?;
        lock_pool(&mut tx, workspace_id, pool_id).await?;
        let rule_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO aw.quota_alert_rules (workspace_id, rule_id, revision, created_at)
             VALUES ($1,$2,1,$3)",
        )
        .bind(workspace_id)
        .bind(rule_id)
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(map_db)?;
        sqlx::query(
            "INSERT INTO aw.quota_alert_rule_revisions (
                workspace_id, rule_id, revision, pool_id, metric, threshold, enabled, recorded_at
             ) VALUES ($1,$2,1,$3,$4,CAST($5 AS numeric),$6,$7)",
        )
        .bind(workspace_id)
        .bind(rule_id)
        .bind(pool_id)
        .bind(&command.metric)
        .bind(threshold.canonical())
        .bind(command.enabled)
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(map_db)?;
        let body = json!({
            "rule_id": rule_id.to_string(),
            "revision": "1",
            "pool_id": pool_id.to_string(),
            "threshold": threshold.canonical(),
            "metric": command.metric,
            "enabled": command.enabled,
        });
        mutate::commit(
            tx,
            &access,
            workspace_id,
            operation_id,
            Mutation {
                kind: OperationKind::CreateQuotaAlertRule,
                fingerprint: &digest,
                target_type: "quota_alert_rule",
                target_id: rule_id,
                project_id: None,
                status: 201,
                body,
                succeeded: true,
                action: "quota.manage",
                version: 1,
                reason: None,
                event_type: None,
                change: "created",
            },
            at,
        )
        .await
    }

    async fn update_alert_rule(
        &self,
        command: UpdateAlertRule,
    ) -> Result<TaskOutcome, TaskFailure> {
        if command.expected_revision < 1 || !quota::identifier(&command.metric, 100) {
            return Err(TaskFailure::InvalidRequest);
        }
        let threshold =
            quota::parse_amount(&command.threshold).map_err(|_| TaskFailure::InvalidRequest)?;
        let workspace_id = task::uuid_of(command.workspace_id);
        let rule_id = task::uuid_of(command.rule_id);
        let pool_id = task::uuid_of(command.pool_id);
        let operation_id = task::uuid_of(command.operation_id);
        let digest = task::fingerprint(
            OperationKind::UpdateQuotaAlertRule.as_str(),
            &json!({
                "enabled": command.enabled,
                "expected_revision": command.expected_revision,
                "metric": command.metric,
                "pool_id": pool_id.to_string(),
                "rule_id": rule_id.to_string(),
                "threshold": threshold.canonical(),
            }),
        )?;
        let (mut tx, access, at, _) =
            task::begin(&self.pool, &command.proof, workspace_id, true).await?;
        if let Some(prior) = replay_ok(
            &mut tx,
            &access,
            workspace_id,
            operation_id,
            &digest,
            at,
            Action::QuotaManage,
        )
        .await?
        {
            tx.commit().await.map_err(map_db)?;
            return Ok(prior);
        }
        require(&access, Action::QuotaManage)?;
        let current: Option<i64> = sqlx::query_scalar(
            "SELECT revision FROM aw.quota_alert_rules WHERE workspace_id = $1 AND rule_id = $2",
        )
        .bind(workspace_id)
        .bind(rule_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(map_db)?;
        let Some(current) = current else {
            return Err(TaskFailure::NotFound);
        };
        if current != command.expected_revision {
            return Err(TaskFailure::Conflict(TaskConflict::Revision));
        }
        lock_pool(&mut tx, workspace_id, pool_id).await?;
        let revision = current + 1;
        sqlx::query(
            "INSERT INTO aw.quota_alert_rule_revisions (
                workspace_id, rule_id, revision, pool_id, metric, threshold, enabled, recorded_at
             ) VALUES ($1,$2,$3,$4,$5,CAST($6 AS numeric),$7,$8)",
        )
        .bind(workspace_id)
        .bind(rule_id)
        .bind(revision)
        .bind(pool_id)
        .bind(&command.metric)
        .bind(threshold.canonical())
        .bind(command.enabled)
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(map_db)?;
        sqlx::query(
            "UPDATE aw.quota_alert_rules SET revision = $3 WHERE workspace_id = $1 AND rule_id = $2",
        )
        .bind(workspace_id)
        .bind(rule_id)
        .bind(revision)
        .execute(&mut *tx)
        .await
        .map_err(map_db)?;
        let body = json!({
            "rule_id": rule_id.to_string(),
            "revision": revision.to_string(),
            "pool_id": pool_id.to_string(),
            "threshold": threshold.canonical(),
            "metric": command.metric,
            "enabled": command.enabled,
        });
        mutate::commit(
            tx,
            &access,
            workspace_id,
            operation_id,
            Mutation {
                kind: OperationKind::UpdateQuotaAlertRule,
                fingerprint: &digest,
                target_type: "quota_alert_rule",
                target_id: rule_id,
                project_id: None,
                status: 200,
                body,
                succeeded: true,
                action: "quota.manage",
                version: revision,
                reason: None,
                event_type: None,
                change: "updated",
            },
            at,
        )
        .await
    }

    async fn list_alerts(&self, command: ListQuota) -> Result<TaskOutcome, TaskFailure> {
        self.list_rows(command, ListKind::Alerts).await
    }
}

enum ListKind {
    Pools,
    Observations,
    Budgets,
    Rules,
    Alerts,
}

impl QuotaAdapter {
    async fn list_rows(
        &self,
        command: ListQuota,
        kind: ListKind,
    ) -> Result<TaskOutcome, TaskFailure> {
        if !(1..=200).contains(&command.limit) {
            return Err(TaskFailure::InvalidRequest);
        }
        let workspace_id = task::uuid_of(command.workspace_id);
        let action = match kind {
            ListKind::Rules => Action::QuotaManage,
            _ => Action::QuotaRead,
        };
        let (mut tx, access, at, epoch) =
            task::begin(&self.pool, &command.proof, workspace_id, false).await?;
        require(&access, action)?;
        let cursor = match command.cursor.as_deref() {
            Some(value) => Some(decode_cursor(value, epoch)?),
            None => None,
        };
        let before = match command.before.as_deref() {
            Some(value) => Some(parse_ts(value)?),
            None => None,
        };
        let after = match command.after.as_deref() {
            Some(value) => Some(parse_ts(value)?),
            None => None,
        };
        let fetch = command.limit + 1;
        let (mut items, last) = match kind {
            ListKind::Pools => {
                list_pool_page(
                    &mut tx,
                    workspace_id,
                    &access,
                    at,
                    fetch,
                    cursor,
                    command.agent_id.map(Uuid::from_bytes),
                )
                .await?
            }
            ListKind::Observations => {
                let Some(pool_id) = command.pool_id.map(Uuid::from_bytes) else {
                    return Err(TaskFailure::InvalidRequest);
                };
                render_pool(&mut tx, workspace_id, pool_id, &access, at, false).await?;
                list_observations(
                    &mut tx,
                    workspace_id,
                    pool_id,
                    at,
                    fetch,
                    cursor,
                    before,
                    after,
                    command.oldest,
                )
                .await?
            }
            ListKind::Budgets => {
                list_budgets(
                    &mut tx,
                    workspace_id,
                    at,
                    fetch,
                    cursor,
                    command.project_id.map(Uuid::from_bytes),
                )
                .await?
            }
            ListKind::Rules => list_rules(&mut tx, workspace_id, fetch, cursor).await?,
            ListKind::Alerts => {
                list_alerts(
                    &mut tx,
                    workspace_id,
                    fetch,
                    cursor,
                    before,
                    after,
                    command.oldest,
                )
                .await?
            }
        };
        let next = if items.len() > usize::try_from(command.limit).unwrap_or(200) {
            items.pop();
            last.map(|id| encode_cursor(epoch, id))
        } else {
            None
        };
        tx.commit().await.map_err(map_db)?;
        Ok(TaskOutcome {
            status: 200,
            body_json: serde_json::to_string(&json!({
                "items": items,
                "next_cursor": next,
            }))
            .map_err(|_| TaskFailure::Unavailable)?,
            replay: false,
        })
    }
}

struct CheckedWindow<'a> {
    kind: &'a str,
    semantics: &'a str,
    duration: Option<i64>,
}

fn checked_window(window: &WindowInput, tied: bool) -> Result<CheckedWindow<'_>, TaskFailure> {
    let kind = quota::reconcile_window(&window.kind, window.duration_seconds, tied)
        .map_err(|_| TaskFailure::InvalidRequest)?;
    let semantics = quota::validate_semantics(
        &window.semantics,
        window.duration_seconds,
        window.reset_at.is_some(),
    )
    .map_err(|_| TaskFailure::InvalidRequest)?;
    Ok(CheckedWindow {
        kind,
        semantics,
        duration: window.duration_seconds,
    })
}

fn window_canon(window: &CheckedWindow<'_>) -> Value {
    json!({
        "duration_seconds": window.duration,
        "kind": window.kind,
        "semantics": window.semantics,
    })
}

fn validate_identity(provider: &str, metric: &str, unit: &str) -> Result<(), TaskFailure> {
    if provider != "metric" && !quota::identifier(provider, 100) {
        return Err(TaskFailure::InvalidRequest);
    }
    if !quota::identifier(metric, 100) || !quota::identifier(unit, 100) {
        return Err(TaskFailure::InvalidRequest);
    }
    Ok(())
}

fn optional_amount(raw: Option<&str>) -> Result<Option<Amount>, TaskFailure> {
    match raw {
        Some(value) => Ok(Some(
            quota::parse_amount(value).map_err(|_| TaskFailure::InvalidRequest)?,
        )),
        None => Ok(None),
    }
}

fn require(access: &Access, action: Action) -> Result<(), TaskFailure> {
    if access.allows(action) {
        Ok(())
    } else {
        Err(TaskFailure::PermissionDenied)
    }
}

fn safe_label(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    quota::bounded_text(value, 200)
        && !lower.contains("bearer ")
        && !lower.contains("oauth")
        && !value.starts_with("eyJ")
}

fn parse_ts(value: &str) -> Result<OffsetDateTime, TaskFailure> {
    if value.len() > 32 || !value.ends_with('Z') || value.contains('+') {
        return Err(TaskFailure::InvalidRequest);
    }
    OffsetDateTime::parse(value, &Rfc3339).map_err(|_| TaskFailure::InvalidRequest)
}

fn encode_scope(
    name: &str,
    semantics: &str,
    reset_at: Option<&str>,
    model: Option<&str>,
) -> String {
    json!({
        "model": model,
        "name": name,
        "reset_at": reset_at,
        "semantics": semantics,
    })
    .to_string()
}

fn decode_scope(raw: &str) -> ScopeDoc {
    let Ok(value) = serde_json::from_str::<Value>(raw) else {
        return ScopeDoc {
            name: raw.to_owned(),
            semantics: "unknown".to_owned(),
            reset_at: None,
            model: None,
        };
    };
    let Some(name) = value.get("name").and_then(Value::as_str) else {
        return ScopeDoc {
            name: raw.to_owned(),
            semantics: "unknown".to_owned(),
            reset_at: None,
            model: None,
        };
    };
    ScopeDoc {
        name: name.to_owned(),
        semantics: value
            .get("semantics")
            .and_then(Value::as_str)
            .unwrap_or("unknown")
            .to_owned(),
        reset_at: value
            .get("reset_at")
            .and_then(Value::as_str)
            .map(str::to_owned),
        model: value
            .get("model")
            .and_then(Value::as_str)
            .map(str::to_owned),
    }
}

fn encode_cursor(epoch: i64, id: Uuid) -> String {
    format!("q1.{epoch}.{id}")
}

fn decode_cursor(raw: &str, epoch: i64) -> Result<Uuid, TaskFailure> {
    let mut parts = raw.split('.');
    let (Some("q1"), Some(epoch_text), Some(id_text), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return Err(TaskFailure::Cursor);
    };
    let parsed: i64 = epoch_text.parse().map_err(|_| TaskFailure::Cursor)?;
    if parsed != epoch {
        return Err(TaskFailure::Conflict(TaskConflict::ScopeChanged));
    }
    let id = Uuid::parse_str(id_text).map_err(|_| TaskFailure::Cursor)?;
    if id_text != id.to_string() || raw.len() < 16 {
        return Err(TaskFailure::Cursor);
    }
    Ok(id)
}

fn fingerprint_key(material: &str) -> Result<String, TaskFailure> {
    let mut sha = Sha256::new();
    sha.update(material.as_bytes());
    let mut key = String::from("fp1.");
    for byte in sha.finalize() {
        key.push_str(&format!("{byte:02x}"));
    }
    Ok(key)
}

fn fixture_deadline(
    verified: bool,
    observed_at: Option<OffsetDateTime>,
    reset_at: Option<OffsetDateTime>,
) -> Option<OffsetDateTime> {
    if !verified {
        return None;
    }
    let observed = observed_at?;
    let ttl = observed + Duration::seconds(FIXTURE_TTL_SECONDS);
    Some(match reset_at {
        Some(reset) if reset <= observed => observed,
        Some(reset) if reset < ttl => reset,
        _ => ttl,
    })
}

fn map_db(error: sqlx::Error) -> TaskFailure {
    if let Some(db) = error.as_database_error() {
        match db.code().as_deref() {
            Some("23505" | "23503") => return TaskFailure::Unprocessable("invalid_reference"),
            Some("23514") => return TaskFailure::InvalidRequest,
            _ => {}
        }
    }
    task::unavailable(error)
}

fn unique_violation(error: &sqlx::Error) -> bool {
    error
        .as_database_error()
        .is_some_and(|db| db.code().as_deref() == Some("23505"))
}

async fn replay_ok(
    tx: &mut Transaction<'_, Postgres>,
    access: &Access,
    workspace_id: Uuid,
    operation_id: Uuid,
    digest: &[u8],
    at: OffsetDateTime,
    action: Action,
) -> Result<Option<TaskOutcome>, TaskFailure> {
    let Some(prior) = task::replay(tx, access, workspace_id, operation_id, digest, at).await?
    else {
        return Ok(None);
    };
    require(access, action)?;
    Ok(Some(prior))
}

fn unix_micros(value: OffsetDateTime) -> i64 {
    value
        .unix_timestamp()
        .saturating_mul(1_000_000)
        .saturating_add(i64::from(value.microsecond()))
}

fn freshness_at(fresh_until: Option<OffsetDateTime>, at: OffsetDateTime) -> Freshness {
    quota::classify_freshness(fresh_until.map(unix_micros), unix_micros(at))
}

fn freshness_name(freshness: Freshness) -> &'static str {
    match freshness {
        Freshness::Fresh => "fresh",
        Freshness::Stale => "stale",
        Freshness::Unknown => "unknown",
    }
}

fn amount_text(raw: Option<String>) -> Option<String> {
    raw.and_then(|value| {
        quota::parse_amount(&value)
            .ok()
            .map(|amount| amount.canonical())
    })
}

fn window_json(
    kind: &str,
    semantics: &str,
    duration: Option<i64>,
    reset_at: Option<OffsetDateTime>,
) -> Value {
    json!({
        "kind": kind,
        "semantics": semantics,
        "duration_seconds": duration,
        "reset_at": reset_at.map(task::format_ts),
    })
}

async fn lock_pool(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    pool_id: Uuid,
) -> Result<PoolRow, TaskFailure> {
    let row = sqlx::query(
        "SELECT pool_id, owner_principal_id, provider, account_pseudonym, scope_key, metric, unit,
                window_kind, window_duration_seconds, visibility, revision
         FROM aw.quota_pools
         WHERE workspace_id = $1 AND pool_id = $2 AND retired_at IS NULL
         FOR UPDATE",
    )
    .bind(workspace_id)
    .bind(pool_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db)?;
    let Some(row) = row else {
        return Err(TaskFailure::NotFound);
    };
    read_pool(&row)
}

fn read_pool(row: &sqlx::postgres::PgRow) -> Result<PoolRow, TaskFailure> {
    Ok(PoolRow {
        pool_id: row.try_get("pool_id").map_err(map_db)?,
        owner_id: row.try_get("owner_principal_id").map_err(map_db)?,
        provider: row.try_get("provider").map_err(map_db)?,
        reference: row.try_get("account_pseudonym").map_err(map_db)?,
        scope_key: row.try_get("scope_key").map_err(map_db)?,
        metric: row.try_get("metric").map_err(map_db)?,
        unit: row.try_get("unit").map_err(map_db)?,
        kind: row.try_get("window_kind").map_err(map_db)?,
        duration: row.try_get("window_duration_seconds").map_err(map_db)?,
        visibility: row.try_get("visibility").map_err(map_db)?,
        revision: row.try_get("revision").map_err(map_db)?,
    })
}

async fn render_pool(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    pool_id: Uuid,
    access: &Access,
    at: OffsetDateTime,
    manage: bool,
) -> Result<Value, TaskFailure> {
    let row = sqlx::query(
        "SELECT pool_id, owner_principal_id, provider, account_pseudonym, scope_key, metric, unit,
                window_kind, window_duration_seconds, visibility, revision,
                EXISTS (
                    SELECT 1 FROM aw.quota_pool_agents member
                    WHERE member.workspace_id = aw.quota_pools.workspace_id
                      AND member.pool_id = aw.quota_pools.pool_id
                      AND member.agent_id = $3 AND member.ended_at IS NULL
                ) AS member
         FROM aw.quota_pools
         WHERE workspace_id = $1 AND pool_id = $2 AND retired_at IS NULL",
    )
    .bind(workspace_id)
    .bind(pool_id)
    .bind(access.principal_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db)?;
    let Some(row) = row else {
        return Err(TaskFailure::NotFound);
    };
    let member: bool = row.try_get("member").map_err(map_db)?;
    let pool = read_pool(&row)?;
    if !manage && !pool_visible(&pool, access, member) {
        return Err(TaskFailure::NotFound);
    }
    let detail = manage || pool_detail(&pool, access, member);
    let latest = latest_observation(tx, workspace_id, pool_id).await?;
    let (availability, freshness) = current_state(&latest, at);
    let scope = decode_scope(&pool.scope_key);
    let reset_at = scope
        .reset_at
        .as_deref()
        .and_then(|value| parse_ts(value).ok());
    let mut body = json!({
        "pool_id": pool.pool_id.to_string(),
        "name": scope.name,
        "revision": pool.revision.to_string(),
        "metric": pool.metric,
        "unit": pool.unit,
        "window": window_json(&pool.kind, &scope.semantics, pool.duration, reset_at),
        "availability": availability,
        "freshness": freshness_name(freshness),
        "mapping": "confirmed",
    });
    if detail {
        body["owner_id"] = json!(pool.owner_id.to_string());
        body["provider"] = json!(pool.provider);
        body["safe_provider_reference"] = json!(pool.reference);
        if let Some(model) = scope.model {
            body["model"] = json!(model);
        }
        body["agent_ids"] = json!(member_ids(tx, workspace_id, pool_id).await?);
        if let Some(latest) = latest {
            body["latest_observation"] = observation_json(&pool, &latest, at);
        }
    }
    Ok(body)
}

fn pool_visible(pool: &PoolRow, access: &Access, member: bool) -> bool {
    access.allows(Action::QuotaManage)
        || access.principal_id == pool.owner_id
        || member
        || matches!(
            pool.visibility.as_str(),
            "workspace_detail" | "workspace_availability"
        )
}

fn pool_detail(pool: &PoolRow, access: &Access, member: bool) -> bool {
    access.allows(Action::QuotaManage)
        || access.principal_id == pool.owner_id
        || member
        || pool.visibility == "workspace_detail"
}

async fn member_ids(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    pool_id: Uuid,
) -> Result<Vec<String>, TaskFailure> {
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT agent_id FROM aw.quota_pool_agents
         WHERE workspace_id = $1 AND pool_id = $2 AND ended_at IS NULL
         ORDER BY agent_id
         LIMIT 100",
    )
    .bind(workspace_id)
    .bind(pool_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db)?;
    Ok(ids.into_iter().map(|id| id.to_string()).collect())
}

async fn latest_observation(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    pool_id: Uuid,
) -> Result<Option<StoredObservation>, TaskFailure> {
    let row = sqlx::query(
        "SELECT observation_id, source_kind, source_identity, source_event_key, confidence,
                availability, rate_limited, attributable_increment::text AS attributable_increment,
                used_amount::text AS used_amount, limit_amount::text AS limit_amount,
                remaining_amount::text AS remaining_amount,
                utilization_percent::text AS utilization_percent, window_semantics,
                window_duration_seconds, reset_at, observed_at, received_at, fresh_until,
                source_unit
         FROM aw.usage_observations
         WHERE workspace_id = $1 AND pool_id = $2
         ORDER BY observed_at DESC NULLS LAST, received_at DESC, observation_id DESC
         LIMIT 1",
    )
    .bind(workspace_id)
    .bind(pool_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db)?;
    row.as_ref().map(read_observation).transpose()
}

fn read_observation(row: &sqlx::postgres::PgRow) -> Result<StoredObservation, TaskFailure> {
    Ok(StoredObservation {
        observation_id: row.try_get("observation_id").map_err(map_db)?,
        source_kind: row.try_get("source_kind").map_err(map_db)?,
        source_identity: row.try_get("source_identity").map_err(map_db)?,
        source_event_key: row.try_get("source_event_key").map_err(map_db)?,
        confidence: row.try_get("confidence").map_err(map_db)?,
        availability: row.try_get("availability").map_err(map_db)?,
        rate_limited: row.try_get("rate_limited").map_err(map_db)?,
        attributable: row.try_get("attributable_increment").map_err(map_db)?,
        used: row.try_get("used_amount").map_err(map_db)?,
        limit: row.try_get("limit_amount").map_err(map_db)?,
        remaining: row.try_get("remaining_amount").map_err(map_db)?,
        utilization: row.try_get("utilization_percent").map_err(map_db)?,
        semantics: row.try_get("window_semantics").map_err(map_db)?,
        duration: row.try_get("window_duration_seconds").map_err(map_db)?,
        reset_at: row.try_get("reset_at").map_err(map_db)?,
        observed_at: row.try_get("observed_at").map_err(map_db)?,
        received_at: row.try_get("received_at").map_err(map_db)?,
        fresh_until: row.try_get("fresh_until").map_err(map_db)?,
        source_unit: row.try_get("source_unit").map_err(map_db)?,
    })
}

fn current_state(
    latest: &Option<StoredObservation>,
    at: OffsetDateTime,
) -> (&'static str, Freshness) {
    let Some(latest) = latest else {
        return ("unknown", Freshness::Unknown);
    };
    let freshness = freshness_at(latest.fresh_until, at);
    if latest.confidence == "verified" && freshness == Freshness::Fresh {
        let availability = if latest.rate_limited && latest.limit.is_none() {
            "unknown"
        } else {
            match latest.availability.as_str() {
                "available" => "available",
                "near_limit" => "near_limit",
                "exhausted" => "exhausted",
                "unavailable_source" => "unavailable_source",
                _ => "unknown",
            }
        };
        (availability, freshness)
    } else if freshness == Freshness::Stale {
        ("unknown", Freshness::Stale)
    } else {
        ("unknown", freshness)
    }
}

fn observation_json(pool: &PoolRow, stored: &StoredObservation, at: OffsetDateTime) -> Value {
    let freshness = freshness_at(stored.fresh_until, at);
    let source_ref = stored
        .source_identity
        .strip_prefix(&format!("{}:", stored.source_kind))
        .unwrap_or(stored.source_identity.as_str());
    let mut body = json!({
        "observation_id": stored.observation_id.to_string(),
        "received_at": task::format_ts(stored.received_at),
        "freshness": freshness_name(freshness),
        "pool_id": pool.pool_id.to_string(),
        "metric": pool.metric,
        "unit": stored.source_unit.clone().unwrap_or_else(|| pool.unit.clone()),
        "window": window_json(&pool.kind, &stored.semantics, stored.duration, stored.reset_at),
        "observed_at": stored.observed_at.map(task::format_ts),
        "source_kind": stored.source_kind,
        "source_ref": source_ref,
        "confidence": stored.confidence,
        "used": amount_text(stored.used.clone()),
        "limit": amount_text(stored.limit.clone()),
        "remaining": amount_text(stored.remaining.clone()),
        "utilization": amount_text(stored.utilization.clone()),
        "availability": stored.availability,
        "rate_limited": stored.rate_limited,
    });
    if !stored.source_event_key.starts_with("fp1.") {
        body["source_observation_id"] = json!(stored.source_event_key);
    }
    body
}

fn same_evidence(stored: &StoredObservation, incoming: &StoredObservation) -> bool {
    stored.availability == incoming.availability
        && stored.rate_limited == incoming.rate_limited
        && stored.semantics == incoming.semantics
        && stored.duration == incoming.duration
        && stored.reset_at == incoming.reset_at
        && stored.observed_at == incoming.observed_at
        && amount_text(stored.used.clone()) == incoming.used
        && amount_text(stored.limit.clone()) == incoming.limit
        && amount_text(stored.remaining.clone()) == incoming.remaining
        && amount_text(stored.utilization.clone()) == incoming.utilization
        && amount_text(stored.attributable.clone()) == incoming.attributable
        && stored.source_unit == incoming.source_unit
}

async fn find_observation(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    pool_id: Uuid,
    source_identity: &str,
    event_key: &str,
) -> Result<Option<StoredObservation>, TaskFailure> {
    let row = sqlx::query(
        "SELECT observation_id, source_kind, source_identity, source_event_key, confidence,
                availability, rate_limited, attributable_increment::text AS attributable_increment,
                used_amount::text AS used_amount, limit_amount::text AS limit_amount,
                remaining_amount::text AS remaining_amount,
                utilization_percent::text AS utilization_percent, window_semantics,
                window_duration_seconds, reset_at, observed_at, received_at, fresh_until,
                source_unit
         FROM aw.usage_observations
         WHERE workspace_id = $1 AND pool_id = $2 AND source_identity = $3 AND source_event_key = $4",
    )
    .bind(workspace_id)
    .bind(pool_id)
    .bind(source_identity)
    .bind(event_key)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db)?;
    row.as_ref().map(read_observation).transpose()
}

#[allow(clippy::too_many_arguments)]
async fn finish_existing(
    tx: Transaction<'_, Postgres>,
    access: &Access,
    workspace_id: Uuid,
    operation_id: Uuid,
    digest: &[u8],
    pool: &PoolRow,
    incoming: &StoredObservation,
    existing: StoredObservation,
    at: OffsetDateTime,
) -> Result<TaskOutcome, TaskFailure> {
    if !same_evidence(&existing, incoming) {
        let failure = TaskFailure::Conflict(TaskConflict::ConflictingReport);
        return mutate::commit(
            tx,
            access,
            workspace_id,
            operation_id,
            Mutation {
                kind: OperationKind::ReportQuotaObservation,
                fingerprint: digest,
                target_type: "usage_observation",
                target_id: existing.observation_id,
                project_id: None,
                status: failure.status(),
                body: task::failure_body(failure),
                succeeded: false,
                action: "quota.report",
                version: 1,
                reason: Some("contradictory observation"),
                event_type: None,
                change: "rejected",
            },
            at,
        )
        .await;
    }
    let body = observation_json(pool, &existing, at);
    mutate::commit(
        tx,
        access,
        workspace_id,
        operation_id,
        Mutation {
            kind: OperationKind::ReportQuotaObservation,
            fingerprint: digest,
            target_type: "usage_observation",
            target_id: existing.observation_id,
            project_id: None,
            status: 201,
            body,
            succeeded: true,
            action: "quota.report",
            version: 1,
            reason: None,
            event_type: None,
            change: "created",
        },
        at,
    )
    .await
}

#[allow(clippy::too_many_arguments)]
async fn book_contributions(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    pool_id: Uuid,
    observation_id: Uuid,
    source_identity: &str,
    event_key: &str,
    amount: &str,
    observed_at: OffsetDateTime,
    at: OffsetDateTime,
    metric: &str,
    unit: &str,
    kind: &str,
    semantics: &str,
    duration: Option<i64>,
) -> Result<(), TaskFailure> {
    sqlx::query(
        "INSERT INTO aw.budget_usage_contributions (
            workspace_id, budget_id, budget_revision, source_pool_id, observation_id,
            source_identity, source_event_key, contributed_amount, occurred_at, booked_at
         )
         SELECT b.workspace_id, b.budget_id, b.revision, $3, $4, $5, $6, CAST($7 AS numeric), $8, $9
         FROM aw.workspace_budgets b
         JOIN aw.workspace_budget_revisions r
           ON r.workspace_id = b.workspace_id AND r.budget_id = b.budget_id AND r.revision = b.revision
         WHERE b.workspace_id = $1 AND b.retired_at IS NULL AND b.project_id IS NULL
           AND (b.pool_id IS NULL OR b.pool_id = $2)
           AND r.metric = $10 AND r.unit = $11 AND r.window_kind = $12
           AND r.window_semantics = $13
           AND r.window_duration_seconds IS NOT DISTINCT FROM $14
         ON CONFLICT DO NOTHING",
    )
    .bind(workspace_id)
    .bind(pool_id)
    .bind(pool_id)
    .bind(observation_id)
    .bind(source_identity)
    .bind(event_key)
    .bind(amount)
    .bind(observed_at)
    .bind(at)
    .bind(metric)
    .bind(unit)
    .bind(kind)
    .bind(semantics)
    .bind(duration)
    .execute(&mut **tx)
    .await
    .map_err(map_db)?;
    Ok(())
}

/// Book stable attributable observations that already exist when a budget is created.
/// A later report of the same measurement hits the contribution identity and does nothing.
#[allow(clippy::too_many_arguments)]
async fn backfill_budget_contributions(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    budget_id: Uuid,
    revision: i64,
    pool_id: Option<Uuid>,
    project_id: Option<Uuid>,
    metric: &str,
    unit: &str,
    kind: &str,
    semantics: &str,
    duration: Option<i64>,
    at: OffsetDateTime,
) -> Result<(), TaskFailure> {
    if project_id.is_some() {
        return Ok(());
    }
    sqlx::query(
        "INSERT INTO aw.budget_usage_contributions (
            workspace_id, budget_id, budget_revision, source_pool_id, observation_id,
            source_identity, source_event_key, contributed_amount, occurred_at, booked_at
         )
         SELECT o.workspace_id, $2, $3, o.pool_id, o.observation_id,
                o.source_identity, o.source_event_key, o.attributable_increment, o.observed_at,
                GREATEST($4, o.observed_at)
         FROM aw.usage_observations o
         JOIN aw.quota_pools p
           ON p.workspace_id = o.workspace_id AND p.pool_id = o.pool_id
         WHERE o.workspace_id = $1
           AND o.confidence = 'verified'
           AND o.attributable_increment IS NOT NULL
           AND o.observed_at IS NOT NULL
           AND p.metric = $5
           AND o.source_unit = $6
           AND p.window_kind = $7
           AND o.window_semantics = $8
           AND o.window_duration_seconds IS NOT DISTINCT FROM $9
           AND ($10::uuid IS NULL OR o.pool_id = $10)
         ON CONFLICT DO NOTHING",
    )
    .bind(workspace_id)
    .bind(budget_id)
    .bind(revision)
    .bind(at)
    .bind(metric)
    .bind(unit)
    .bind(kind)
    .bind(semantics)
    .bind(duration)
    .bind(pool_id)
    .execute(&mut **tx)
    .await
    .map_err(map_db)?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
async fn raise_alerts(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    pool_id: Uuid,
    observation_id: Uuid,
    window_instance_key: &str,
    metric: &str,
    utilization: &str,
    at: OffsetDateTime,
) -> Result<(), TaskFailure> {
    sqlx::query(
        "INSERT INTO aw.quota_alerts (
            workspace_id, alert_id, pool_id, rule_id, rule_revision, observation_id,
            window_instance_key, metric, threshold, created_at
         )
         SELECT r.workspace_id, gen_random_uuid(), r.pool_id, r.rule_id, r.revision, $3,
                $4, r.metric, r.threshold, $6
         FROM aw.quota_alert_rule_revisions r
         JOIN aw.quota_alert_rules rules
           ON rules.workspace_id = r.workspace_id AND rules.rule_id = r.rule_id
          AND rules.revision = r.revision
         WHERE r.workspace_id = $1 AND r.pool_id = $2 AND r.enabled AND r.metric = $5
           AND r.threshold <= CAST($7 AS numeric)
         ON CONFLICT DO NOTHING",
    )
    .bind(workspace_id)
    .bind(pool_id)
    .bind(observation_id)
    .bind(window_instance_key)
    .bind(metric)
    .bind(at)
    .bind(utilization)
    .execute(&mut **tx)
    .await
    .map_err(map_db)?;
    Ok(())
}

fn rollup_availability(pools: &[Value]) -> &'static str {
    let values = pools
        .iter()
        .filter_map(|pool| pool.get("availability").and_then(Value::as_str))
        .collect::<Vec<_>>();
    if values.contains(&"exhausted") {
        "exhausted"
    } else if values
        .iter()
        .any(|value| *value == "available" || *value == "near_limit")
    {
        "available"
    } else {
        "unknown"
    }
}

async fn list_pool_page(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    access: &Access,
    at: OffsetDateTime,
    fetch: i64,
    cursor: Option<Uuid>,
    agent_id: Option<Uuid>,
) -> Result<(Vec<Value>, Option<Uuid>), TaskFailure> {
    let manage = access.allows(Action::QuotaManage);
    let rows = sqlx::query(
        "SELECT pool_id FROM aw.quota_pools p
         WHERE p.workspace_id = $1 AND p.retired_at IS NULL
           AND ($2::uuid IS NULL OR p.pool_id > $2)
           AND ($3::uuid IS NULL OR EXISTS (
                SELECT 1 FROM aw.quota_pool_agents m
                WHERE m.workspace_id = p.workspace_id AND m.pool_id = p.pool_id
                  AND m.agent_id = $3 AND m.ended_at IS NULL
           ))
           AND (
                $4 OR p.owner_principal_id = $5
                OR p.visibility IN ('workspace_detail', 'workspace_availability')
                OR EXISTS (
                    SELECT 1 FROM aw.quota_pool_agents m
                    WHERE m.workspace_id = p.workspace_id AND m.pool_id = p.pool_id
                      AND m.agent_id = $5 AND m.ended_at IS NULL
                )
           )
         ORDER BY p.pool_id
         LIMIT $6",
    )
    .bind(workspace_id)
    .bind(cursor)
    .bind(agent_id)
    .bind(manage)
    .bind(access.principal_id)
    .bind(fetch)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db)?;
    let mut items = Vec::new();
    let mut last = None;
    for row in rows {
        let pool_id: Uuid = row.try_get("pool_id").map_err(map_db)?;
        last = Some(pool_id);
        items.push(render_pool(tx, workspace_id, pool_id, access, at, false).await?);
    }
    Ok((items, last))
}

#[allow(clippy::too_many_arguments)]
async fn list_observations(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    pool_id: Uuid,
    at: OffsetDateTime,
    fetch: i64,
    cursor: Option<Uuid>,
    before: Option<OffsetDateTime>,
    after: Option<OffsetDateTime>,
    oldest: bool,
) -> Result<(Vec<Value>, Option<Uuid>), TaskFailure> {
    let pool = lock_pool(tx, workspace_id, pool_id).await?;
    let order = if oldest {
        "received_at ASC, observation_id ASC"
    } else {
        "received_at DESC, observation_id DESC"
    };
    let comparison = if oldest { ">" } else { "<" };
    let sql = format!(
        "SELECT observation_id FROM aw.usage_observations
         WHERE workspace_id = $1 AND pool_id = $2
           AND ($3::timestamptz IS NULL OR observed_at < $3)
           AND ($4::timestamptz IS NULL OR observed_at > $4)
           AND ($5::uuid IS NULL OR (received_at, observation_id) {comparison} (
                SELECT received_at, observation_id FROM aw.usage_observations
                WHERE workspace_id = $1 AND observation_id = $5
           ))
         ORDER BY {order}
         LIMIT $6"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
        .bind(workspace_id)
        .bind(pool_id)
        .bind(before)
        .bind(after)
        .bind(cursor)
        .bind(fetch)
        .fetch_all(&mut **tx)
        .await
        .map_err(map_db)?;
    let mut items = Vec::new();
    let mut last = None;
    for row in rows {
        let observation_id: Uuid = row.try_get("observation_id").map_err(map_db)?;
        last = Some(observation_id);
        let loaded = find_by_id(tx, workspace_id, observation_id).await?;
        items.push(observation_json(&pool, &loaded, at));
    }
    Ok((items, last))
}

async fn find_by_id(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    observation_id: Uuid,
) -> Result<StoredObservation, TaskFailure> {
    let row = sqlx::query(
        "SELECT observation_id, source_kind, source_identity, source_event_key, confidence,
                availability, rate_limited, attributable_increment::text AS attributable_increment,
                used_amount::text AS used_amount, limit_amount::text AS limit_amount,
                remaining_amount::text AS remaining_amount,
                utilization_percent::text AS utilization_percent, window_semantics,
                window_duration_seconds, reset_at, observed_at, received_at, fresh_until,
                source_unit
         FROM aw.usage_observations
         WHERE workspace_id = $1 AND observation_id = $2",
    )
    .bind(workspace_id)
    .bind(observation_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db)?;
    read_observation(&row)
}

struct BudgetRecord {
    revision: i64,
    metric: String,
    unit: String,
    project_id: Option<Uuid>,
    pool_id: Option<Uuid>,
    semantics: String,
    duration: Option<i64>,
    anchor: Option<OffsetDateTime>,
    limit: String,
    name: String,
    kind: String,
}

async fn budget_record(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    budget_id: Uuid,
) -> Result<BudgetRecord, TaskFailure> {
    let row = sqlx::query(
        "SELECT b.revision, b.project_id, b.pool_id, r.name, r.metric, r.unit, r.window_kind,
                r.window_semantics, r.window_duration_seconds, r.reset_anchor,
                r.budget_limit::text AS budget_limit
         FROM aw.workspace_budgets b
         JOIN aw.workspace_budget_revisions r
           ON r.workspace_id = b.workspace_id AND r.budget_id = b.budget_id AND r.revision = b.revision
         WHERE b.workspace_id = $1 AND b.budget_id = $2 AND b.retired_at IS NULL",
    )
    .bind(workspace_id)
    .bind(budget_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(map_db)?;
    let Some(row) = row else {
        return Err(TaskFailure::NotFound);
    };
    Ok(BudgetRecord {
        revision: row.try_get("revision").map_err(map_db)?,
        metric: row.try_get("metric").map_err(map_db)?,
        unit: row.try_get("unit").map_err(map_db)?,
        project_id: row.try_get("project_id").map_err(map_db)?,
        pool_id: row.try_get("pool_id").map_err(map_db)?,
        semantics: row.try_get("window_semantics").map_err(map_db)?,
        duration: row.try_get("window_duration_seconds").map_err(map_db)?,
        anchor: row.try_get("reset_anchor").map_err(map_db)?,
        limit: row.try_get("budget_limit").map_err(map_db)?,
        name: row.try_get("name").map_err(map_db)?,
        kind: row.try_get("window_kind").map_err(map_db)?,
    })
}

async fn budget_json(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    budget_id: Uuid,
    at: OffsetDateTime,
) -> Result<Value, TaskFailure> {
    let record = budget_record(tx, workspace_id, budget_id).await?;
    let used = measured_use(tx, workspace_id, budget_id, &record, at).await?;
    let mut body = json!({
        "budget_id": budget_id.to_string(),
        "name": record.name,
        "revision": record.revision.to_string(),
        "metric": record.metric,
        "unit": record.unit,
        "window": window_json(&record.kind, &record.semantics, record.duration, record.anchor),
        "limit": amount_text(Some(record.limit)).unwrap_or_else(|| "0".to_owned()),
        "used": used.as_ref().map(Amount::canonical),
    });
    if let Some(project_id) = record.project_id {
        body["project_id"] = json!(project_id.to_string());
    }
    if let Some(pool_id) = record.pool_id {
        body["pool_id"] = json!(pool_id.to_string());
    }
    Ok(body)
}

async fn measured_use(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    budget_id: Uuid,
    record: &BudgetRecord,
    at: OffsetDateTime,
) -> Result<Option<Amount>, TaskFailure> {
    if record.project_id.is_some() && record.pool_id.is_none() {
        return Ok(None);
    }
    if !budget::windows_compatible(
        BudgetWindow {
            kind: &record.kind,
            semantics: &record.semantics,
            duration_seconds: record.duration,
        },
        BudgetWindow {
            kind: &record.kind,
            semantics: &record.semantics,
            duration_seconds: record.duration,
        },
    ) {
        return Ok(None);
    }
    let row = sqlx::query(
        "WITH win AS (
            SELECT CASE
                WHEN $4 = 'fixed' AND $5::timestamptz IS NOT NULL AND $6::bigint IS NOT NULL THEN
                    $5 + (floor(extract(epoch FROM ($3 - $5)) / $6) * $6) * interval '1 second'
                WHEN $4 = 'rolling' AND $6::bigint IS NOT NULL THEN
                    $3 - $6 * interval '1 second'
                ELSE NULL
            END AS start_at
        )
        SELECT
            (SELECT start_at IS NULL FROM win) AS unknown_window,
            COALESCE((
                SELECT sum(c.contributed_amount)::text
                FROM aw.budget_usage_contributions c, win
                WHERE c.workspace_id = $1 AND c.budget_id = $2
                  AND win.start_at IS NOT NULL
                  AND c.occurred_at >= win.start_at
                  AND c.occurred_at < CASE
                        WHEN $4 = 'rolling' THEN $3 + interval '5 minutes'
                        ELSE win.start_at + $6 * interval '1 second'
                      END
            ), '0') AS used_text,
            EXISTS (
                SELECT 1
                FROM aw.usage_observations o
                JOIN aw.quota_pools p ON p.workspace_id = o.workspace_id AND p.pool_id = o.pool_id
                CROSS JOIN win
                WHERE o.workspace_id = $1
                  AND o.confidence = 'verified'
                  AND o.attributable_increment IS NOT NULL
                  AND o.observed_at IS NOT NULL
                  AND win.start_at IS NOT NULL
                  AND o.observed_at >= win.start_at
                  AND o.observed_at < CASE
                        WHEN $4 = 'rolling' THEN $3 + interval '5 minutes'
                        ELSE win.start_at + $6 * interval '1 second'
                      END
                  AND p.metric = $7
                  AND o.source_unit = $8
                  AND ($9::uuid IS NULL OR o.pool_id = $9)
                  AND NOT EXISTS (
                        SELECT 1 FROM aw.budget_usage_contributions c
                        WHERE c.workspace_id = o.workspace_id AND c.budget_id = $2
                          AND c.observation_id = o.observation_id
                  )
            ) AS missing",
    )
    .bind(workspace_id)
    .bind(budget_id)
    .bind(at)
    .bind(&record.semantics)
    .bind(record.anchor)
    .bind(record.duration)
    .bind(&record.metric)
    .bind(&record.unit)
    .bind(record.pool_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(map_db)?;
    let unknown: bool = row.try_get("unknown_window").map_err(map_db)?;
    let missing: bool = row.try_get("missing").map_err(map_db)?;
    if unknown || missing {
        return Ok(None);
    }
    let used: String = row.try_get("used_text").map_err(map_db)?;
    Ok(quota::parse_amount(used.trim()).ok())
}

async fn list_budgets(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    at: OffsetDateTime,
    fetch: i64,
    cursor: Option<Uuid>,
    project_id: Option<Uuid>,
) -> Result<(Vec<Value>, Option<Uuid>), TaskFailure> {
    let rows = sqlx::query(
        "SELECT budget_id FROM aw.workspace_budgets
         WHERE workspace_id = $1 AND retired_at IS NULL
           AND ($2::uuid IS NULL OR budget_id > $2)
           AND ($3::uuid IS NULL OR project_id = $3 OR project_id IS NULL)
         ORDER BY budget_id
         LIMIT $4",
    )
    .bind(workspace_id)
    .bind(cursor)
    .bind(project_id)
    .bind(fetch)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db)?;
    let mut items = Vec::new();
    let mut last = None;
    for row in rows {
        let budget_id: Uuid = row.try_get("budget_id").map_err(map_db)?;
        last = Some(budget_id);
        items.push(budget_json(tx, workspace_id, budget_id, at).await?);
    }
    Ok((items, last))
}

async fn list_rules(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    fetch: i64,
    cursor: Option<Uuid>,
) -> Result<(Vec<Value>, Option<Uuid>), TaskFailure> {
    let rows = sqlx::query(
        "SELECT rules.rule_id, rules.revision, r.pool_id, r.metric, r.threshold::text AS threshold, r.enabled
         FROM aw.quota_alert_rules rules
         JOIN aw.quota_alert_rule_revisions r
           ON r.workspace_id = rules.workspace_id AND r.rule_id = rules.rule_id
          AND r.revision = rules.revision
         WHERE rules.workspace_id = $1 AND ($2::uuid IS NULL OR rules.rule_id > $2)
         ORDER BY rules.rule_id
         LIMIT $3",
    )
    .bind(workspace_id)
    .bind(cursor)
    .bind(fetch)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db)?;
    let mut items = Vec::new();
    let mut last = None;
    for row in rows {
        let rule_id: Uuid = row.try_get("rule_id").map_err(map_db)?;
        last = Some(rule_id);
        let revision: i64 = row.try_get("revision").map_err(map_db)?;
        let pool_id: Uuid = row.try_get("pool_id").map_err(map_db)?;
        let threshold: String = row.try_get("threshold").map_err(map_db)?;
        items.push(json!({
            "rule_id": rule_id.to_string(),
            "revision": revision.to_string(),
            "pool_id": pool_id.to_string(),
            "threshold": amount_text(Some(threshold)).unwrap_or_else(|| "0".to_owned()),
            "metric": row.try_get::<String, _>("metric").map_err(map_db)?,
            "enabled": row.try_get::<bool, _>("enabled").map_err(map_db)?,
        }));
    }
    Ok((items, last))
}

async fn list_alerts(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    fetch: i64,
    cursor: Option<Uuid>,
    before: Option<OffsetDateTime>,
    after: Option<OffsetDateTime>,
    oldest: bool,
) -> Result<(Vec<Value>, Option<Uuid>), TaskFailure> {
    let order = if oldest {
        "a.created_at ASC, a.alert_id ASC"
    } else {
        "a.created_at DESC, a.alert_id DESC"
    };
    let comparison = if oldest { ">" } else { "<" };
    let sql = format!(
        "SELECT a.alert_id, a.pool_id, a.rule_id, a.created_at, p.window_kind, o.window_semantics,
                o.window_duration_seconds, o.reset_at, o.availability
         FROM aw.quota_alerts a
         JOIN aw.quota_pools p ON p.workspace_id = a.workspace_id AND p.pool_id = a.pool_id
         JOIN aw.usage_observations o
           ON o.workspace_id = a.workspace_id AND o.observation_id = a.observation_id
         WHERE a.workspace_id = $1
           AND ($2::timestamptz IS NULL OR a.created_at < $2)
           AND ($3::timestamptz IS NULL OR a.created_at > $3)
           AND ($4::uuid IS NULL OR (a.created_at, a.alert_id) {comparison} (
                SELECT created_at, alert_id FROM aw.quota_alerts
                WHERE workspace_id = $1 AND alert_id = $4
           ))
         ORDER BY {order}
         LIMIT $5"
    );
    let rows = sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
        .bind(workspace_id)
        .bind(before)
        .bind(after)
        .bind(cursor)
        .bind(fetch)
        .fetch_all(&mut **tx)
        .await
        .map_err(map_db)?;
    let mut items = Vec::new();
    let mut last = None;
    for row in rows {
        let alert_id: Uuid = row.try_get("alert_id").map_err(map_db)?;
        last = Some(alert_id);
        let pool_id: Uuid = row.try_get("pool_id").map_err(map_db)?;
        let rule_id: Uuid = row.try_get("rule_id").map_err(map_db)?;
        let created_at: OffsetDateTime = row.try_get("created_at").map_err(map_db)?;
        let kind: String = row.try_get("window_kind").map_err(map_db)?;
        let semantics: String = row.try_get("window_semantics").map_err(map_db)?;
        let duration: Option<i64> = row.try_get("window_duration_seconds").map_err(map_db)?;
        let reset_at: Option<OffsetDateTime> = row.try_get("reset_at").map_err(map_db)?;
        let availability: String = row.try_get("availability").map_err(map_db)?;
        items.push(json!({
            "alert_id": alert_id.to_string(),
            "pool_id": pool_id.to_string(),
            "rule_id": rule_id.to_string(),
            "window": window_json(&kind, &semantics, duration, reset_at),
            "availability": availability,
            "created_at": task::format_ts(created_at),
        }));
    }
    Ok((items, last))
}

async fn agent_standing(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    agent_id: Uuid,
    at: OffsetDateTime,
) -> Result<(Option<Uuid>, bool), TaskFailure> {
    let rows = sqlx::query(
        "SELECT o.pool_id, o.availability, o.rate_limited, o.limit_amount IS NOT NULL AS limit_known,
                o.remaining_amount::text AS remaining_amount, o.fresh_until
         FROM aw.usage_observations o
         JOIN aw.quota_pool_agents m
           ON m.workspace_id = o.workspace_id AND m.pool_id = o.pool_id
          AND m.agent_id = $2 AND m.ended_at IS NULL
         JOIN aw.quota_pools p
           ON p.workspace_id = o.workspace_id AND p.pool_id = o.pool_id AND p.retired_at IS NULL
         WHERE o.workspace_id = $1 AND o.confidence = 'verified' AND o.observed_at IS NOT NULL
           AND o.observed_at = (
                SELECT max(n.observed_at) FROM aw.usage_observations n
                WHERE n.workspace_id = o.workspace_id AND n.pool_id = o.pool_id
                  AND n.confidence = 'verified' AND n.observed_at IS NOT NULL
           )",
    )
    .bind(workspace_id)
    .bind(agent_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db)?;
    let mut grouped: BTreeMap<Uuid, Vec<Sample>> = BTreeMap::new();
    for row in rows {
        let pool_id: Uuid = row.try_get("pool_id").map_err(map_db)?;
        let remaining: Option<String> = row.try_get("remaining_amount").map_err(map_db)?;
        grouped.entry(pool_id).or_default().push(Sample {
            availability: row.try_get("availability").map_err(map_db)?,
            rate_limited: row.try_get("rate_limited").map_err(map_db)?,
            limit_known: row.try_get("limit_known").map_err(map_db)?,
            remaining_zero: remaining
                .as_deref()
                .and_then(|value| quota::parse_amount(value.trim()).ok())
                .map(|amount| amount.is_zero()),
            fresh_until: row.try_get("fresh_until").map_err(map_db)?,
        });
    }
    let mut blocking = None;
    let mut known = false;
    for (pool_id, samples) in grouped {
        let mut fresh_block = false;
        let mut fresh_clear = false;
        for sample in &samples {
            let freshness = freshness_at(sample.fresh_until, at);
            let evidence = PoolEvidence {
                verified: true,
                freshness,
                exhausted: sample.availability == "exhausted"
                    && sample.remaining_zero == Some(true),
                limit_known: sample.limit_known,
                rate_limited_without_balance: sample.rate_limited && !sample.limit_known,
                disputed: false,
                unavailable_source: sample.availability == "unavailable_source",
            };
            if scheduler_quota::pool_blocks_claim(&evidence) {
                fresh_block = true;
            } else if freshness == Freshness::Fresh
                && sample.limit_known
                && sample.remaining_zero == Some(false)
                && !evidence.rate_limited_without_balance
                && !evidence.unavailable_source
            {
                fresh_clear = true;
                known = true;
            }
        }
        if fresh_block && fresh_clear {
            continue;
        }
        if fresh_block {
            blocking = Some(blocking.map_or(pool_id, |current: Uuid| current.min(pool_id)));
        }
    }
    Ok((blocking, known && blocking.is_none()))
}

async fn blocking_budget(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    agent_id: Uuid,
    project_id: Uuid,
    at: OffsetDateTime,
) -> Result<Option<Uuid>, TaskFailure> {
    let rows = sqlx::query(
        "SELECT b.budget_id
         FROM aw.workspace_budgets b
         WHERE b.workspace_id = $1 AND b.retired_at IS NULL
           AND (
                (b.pool_id IS NOT NULL AND (b.project_id IS NULL OR b.project_id = $3)
                    AND EXISTS (
                        SELECT 1 FROM aw.quota_pool_agents m
                        WHERE m.workspace_id = b.workspace_id AND m.pool_id = b.pool_id
                          AND m.agent_id = $2 AND m.ended_at IS NULL
                    ))
                OR (b.pool_id IS NULL AND b.project_id IS NULL)
                OR (b.pool_id IS NULL AND b.project_id = $3)
           )
         ORDER BY b.budget_id",
    )
    .bind(workspace_id)
    .bind(agent_id)
    .bind(project_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db)?;
    for row in rows {
        let budget_id: Uuid = row.try_get("budget_id").map_err(map_db)?;
        let record = budget_record(tx, workspace_id, budget_id).await?;
        let Some(limit) = quota::parse_amount(record.limit.trim()).ok() else {
            continue;
        };
        let Some(used) = measured_use(tx, workspace_id, budget_id, &record, at).await? else {
            continue;
        };
        if budget::budget_hard_blocks(true, true, Some(&used), &limit) {
            return Ok(Some(budget_id));
        }
    }
    Ok(None)
}

async fn other_agents(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    agent_id: Uuid,
) -> Result<Vec<Uuid>, TaskFailure> {
    sqlx::query_scalar(
        "SELECT agent_id FROM aw.agents
         WHERE workspace_id = $1 AND lifecycle = 'active' AND agent_id <> $2
         ORDER BY agent_id",
    )
    .bind(workspace_id)
    .bind(agent_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(map_db)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_fixture_report_passes_pre_database_checks() {
        let window = WindowInput {
            kind: "five_hour".to_owned(),
            semantics: "rolling".to_owned(),
            duration_seconds: Some(18_000),
            reset_at: None,
        };
        let created = checked_window(&window, false).expect("pool window");
        let reported = checked_window(&window, true).expect("observation window");
        assert_eq!(created.kind, reported.kind);
        assert_eq!(created.semantics, reported.semantics);
        assert_eq!(created.duration, reported.duration);
        let scope = encode_scope("shared", created.semantics, None, None);
        assert_eq!(decode_scope(&scope).semantics, reported.semantics);
        assert!(safe_label("aw.fixture.quota.nonproduction"));
        assert_eq!(
            quota::derive_confidence(
                "official_api",
                quota::NON_PRODUCTION_FIXTURE_SOURCE,
                "reported"
            ),
            Some("verified")
        );
        let limit = quota::parse_amount("100").unwrap();
        let remaining = quota::parse_amount("40").unwrap();
        let utilization = quota::parse_amount("60").unwrap();
        let attributable = quota::parse_amount("1").unwrap();
        assert!(quota::amounts_match(&AmountSet {
            used: None,
            limit: Some(&limit),
            remaining: Some(&remaining),
            utilization: Some(&utilization),
            overage: false,
        }));
        assert_eq!(
            quota::derive_availability(true, false, false, true, Some(false), "available"),
            Some("available")
        );
        let observed = parse_ts("2026-12-01T16:15:00.000000Z").expect("timestamp");
        let fresh_until = fixture_deadline(true, Some(observed), None).expect("fresh_until");
        assert!(fresh_until >= observed);
        assert!(quota::bounded_text("shared-1", 200));
        assert_eq!(attributable.canonical(), "1");
    }
}
