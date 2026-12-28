//! ACL-filtered timeline and audit pages. Hidden filters are empty pages.
//! `request_id` is the stored ingress UUID and is never copied from `correlation_id`.

use aw_application::{
    access::{self, Decision},
    audit::{ActivityKind, ActivityRead},
    task::{ProofClass, TaskConflict, TaskFailure},
};
use aw_domain::{
    identity::{Action, PrincipalKind},
    workspace::Role,
};
use hmac::{Hmac, KeyInit, Mac};
use serde_json::{Map, Value, json};
use sha2::Sha256;
use sqlx::{Postgres, Row, Transaction};
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;
use uuid::Uuid;

use super::{Access, hex_decode, hex_encode};
use crate::credential::CredentialDigest;

const ENTITY_TYPES: &[&str] = &[
    "workspace",
    "membership",
    "invitation",
    "group",
    "project",
    "repository",
    "agent",
    "session",
    "task",
    "lease",
    "resource_lock",
    "conflict",
    "checkpoint",
    "recovery",
    "result",
    "review",
    "message",
    "inbox_item",
    "subscription",
    "knowledge",
    "folder",
    "artifact",
    "git_link",
    "external_operation",
    "quota_pool",
    "quota_observation",
    "budget",
    "integration",
    "control",
    "credential",
    "audit",
];

const GRANT_PREDICATE: &str = "
    g.workspace_id = p.workspace_id
    AND g.project_id = p.project_id
    AND g.principal_id = ANY($2)
    AND g.parent_grant_id IS NULL
    AND g.revoked_at IS NULL
    AND (g.expires_at IS NULL OR g.expires_at > $5)
    AND jsonb_typeof(g.permission_scope) = 'object'
    AND (SELECT count(*) FROM jsonb_object_keys(g.permission_scope)) = 1
    AND g.permission_scope ? 'scopes'
    AND jsonb_typeof(g.permission_scope->'scopes') = 'array'
    AND NOT EXISTS (
        SELECT 1 FROM jsonb_array_elements(g.permission_scope->'scopes') elem
        WHERE jsonb_typeof(elem) <> 'string'
    )
    AND EXISTS (
        SELECT 1 FROM jsonb_array_elements_text(g.permission_scope->'scopes') scope_name
        WHERE scope_name = ANY($4)
    )";

/// A row is kept only when its target is currently visible to the caller.
/// `$19` caller, `$20` workspace.read, `$21` messages.read, `$22` inbox.read,
/// `$23` agents.read, `$24` credentials.manage, `$25` members.manage,
/// `$26` knowledge.read, `$27` artifacts.read, `$28` quota.read, `$29` git.read,
/// `$30` tasks.read, `$31` owner or admin, `$32` quota.manage. `$14` is the audit-reader flag.
const TARGET_OK: &str = "
  a.target_id IS NULL
  OR CASE a.target_type
    WHEN 'workspace' THEN a.target_id = $1 AND $20
    WHEN 'membership' THEN $20 AND EXISTS (
      SELECT 1 FROM aw.memberships m
      WHERE m.workspace_id = a.workspace_id AND m.principal_id = a.target_id
        AND m.removed_at IS NULL)
    WHEN 'invitation' THEN $25 AND EXISTS (
      SELECT 1 FROM aw.invitations i
      WHERE i.workspace_id = a.workspace_id AND i.invitation_id = a.target_id)
    WHEN 'group' THEN $20 AND EXISTS (
      SELECT 1 FROM aw.workspace_groups g
      WHERE g.workspace_id = a.workspace_id AND g.group_id = a.target_id
        AND g.archived_at IS NULL)
    WHEN 'project' THEN a.target_id IN (SELECT project_id FROM visible)
    WHEN 'repository' THEN EXISTS (
      SELECT 1 FROM aw.repositories r
      WHERE r.workspace_id = a.workspace_id AND r.repository_id = a.target_id
        AND (
          EXISTS (
            SELECT 1 FROM aw.project_repositories pr
            WHERE pr.workspace_id = r.workspace_id AND pr.repository_id = r.repository_id
              AND pr.archived_at IS NULL
              AND pr.project_id IN (SELECT project_id FROM visible))
          OR (
            $20 AND NOT EXISTS (
              SELECT 1 FROM aw.project_repositories pr
              WHERE pr.workspace_id = r.workspace_id AND pr.repository_id = r.repository_id
                AND pr.archived_at IS NULL))))
    WHEN 'agent' THEN $23 AND EXISTS (
      SELECT 1 FROM aw.agents ag
      WHERE ag.workspace_id = a.workspace_id AND ag.agent_id = a.target_id)
    WHEN 'session' THEN $23 AND EXISTS (
      SELECT 1 FROM aw.agent_sessions s
      WHERE s.workspace_id = a.workspace_id AND s.session_id = a.target_id)
    WHEN 'task' THEN $30 AND EXISTS (
      SELECT 1 FROM aw.tasks t
      WHERE t.workspace_id = a.workspace_id AND t.task_id = a.target_id
        AND t.archived_at IS NULL AND t.task_scope = '{}'::jsonb
        AND t.project_id IN (SELECT project_id FROM visible))
    WHEN 'lease' THEN $30 AND EXISTS (
      SELECT 1 FROM aw.task_leases l
      JOIN aw.tasks t ON t.workspace_id = l.workspace_id AND t.task_id = l.task_id
      WHERE l.workspace_id = a.workspace_id AND l.lease_id = a.target_id
        AND t.archived_at IS NULL AND t.task_scope = '{}'::jsonb
        AND t.project_id IN (SELECT project_id FROM visible))
    WHEN 'resource_lock' THEN $30 AND EXISTS (
      SELECT 1 FROM aw.resource_locks l
      JOIN aw.resource_claims c
        ON c.workspace_id = l.workspace_id AND c.resource_claim_id = l.resource_claim_id
      WHERE l.workspace_id = a.workspace_id AND l.resource_lock_id = a.target_id
        AND c.project_id IN (SELECT project_id FROM visible))
    WHEN 'conflict' THEN $30 AND EXISTS (
      SELECT 1 FROM aw.resource_conflicts f
      JOIN aw.resource_claims c
        ON c.workspace_id = f.workspace_id AND c.resource_claim_id = f.requesting_claim_id
      WHERE f.workspace_id = a.workspace_id AND f.conflict_id = a.target_id
        AND c.project_id IN (SELECT project_id FROM visible))
    WHEN 'checkpoint' THEN $30 AND EXISTS (
      SELECT 1 FROM aw.checkpoints k
      JOIN aw.tasks t ON t.workspace_id = k.workspace_id AND t.task_id = k.task_id
      WHERE k.workspace_id = a.workspace_id AND k.checkpoint_id = a.target_id
        AND t.archived_at IS NULL AND t.task_scope = '{}'::jsonb
        AND t.project_id IN (SELECT project_id FROM visible))
    WHEN 'recovery' THEN $30 AND EXISTS (
      SELECT 1 FROM aw.recovery_packages r
      JOIN aw.tasks t ON t.workspace_id = r.workspace_id AND t.task_id = r.task_id
      WHERE r.workspace_id = a.workspace_id AND r.recovery_package_id = a.target_id
        AND t.archived_at IS NULL AND t.task_scope = '{}'::jsonb
        AND t.project_id IN (SELECT project_id FROM visible))
    WHEN 'result' THEN $30 AND EXISTS (
      SELECT 1 FROM aw.task_results r
      JOIN aw.tasks t ON t.workspace_id = r.workspace_id AND t.task_id = r.task_id
      WHERE r.workspace_id = a.workspace_id AND r.result_id = a.target_id
        AND t.archived_at IS NULL AND t.task_scope = '{}'::jsonb
        AND t.project_id IN (SELECT project_id FROM visible))
    WHEN 'review' THEN $30 AND EXISTS (
      SELECT 1 FROM aw.reviews v
      JOIN aw.tasks t ON t.workspace_id = v.workspace_id AND t.task_id = v.task_id
      WHERE v.workspace_id = a.workspace_id AND v.review_id = a.target_id
        AND t.archived_at IS NULL AND t.task_scope = '{}'::jsonb
        AND t.project_id IN (SELECT project_id FROM visible))
    WHEN 'message' THEN $21 AND EXISTS (
      SELECT 1 FROM aw.messages m
      WHERE m.workspace_id = a.workspace_id AND m.message_id = a.target_id
        AND m.redacted_at IS NULL
        AND NOT EXISTS (
          SELECT 1 FROM aw.workspace_objects o
          WHERE o.workspace_id = m.workspace_id AND o.object_type = 'message'
            AND o.object_id = m.message_id AND o.archived_at IS NOT NULL)
        AND (
          (m.audience = 'scope' AND m.project_id IS NULL AND $20)
          OR (m.project_id IS NOT NULL
              AND m.project_id IN (SELECT project_id FROM visible)
              AND (m.task_id IS NULL OR EXISTS (
                SELECT 1 FROM aw.tasks t
                WHERE t.workspace_id = m.workspace_id AND t.task_id = m.task_id
                  AND t.archived_at IS NULL AND t.task_scope = '{}'::jsonb
                  AND t.project_id = m.project_id)))
          OR (m.audience = 'addressed' AND (
            m.author_principal_id = $19
            OR EXISTS (
              SELECT 1 FROM aw.message_recipients r
              WHERE r.workspace_id = m.workspace_id AND r.message_id = m.message_id
                AND r.recipient_principal_id = $19)
            OR EXISTS (
              SELECT 1 FROM aw.message_group_recipient_snapshots s
              JOIN aw.workspace_group_members gm
                ON gm.workspace_id = s.workspace_id AND gm.group_id = s.group_id
               AND gm.principal_id = s.recipient_principal_id
              JOIN aw.workspace_groups g
                ON g.workspace_id = s.workspace_id AND g.group_id = s.group_id
               AND g.archived_at IS NULL
              WHERE s.workspace_id = m.workspace_id AND s.message_id = m.message_id
                AND s.recipient_principal_id = $19))))
        AND NOT EXISTS (
          SELECT 1 FROM (
            SELECT target_type, target_id FROM aw.message_links
            WHERE workspace_id = m.workspace_id AND message_id = m.message_id
            UNION ALL
            SELECT target_type, target_id FROM aw.message_mentions
            WHERE workspace_id = m.workspace_id AND message_id = m.message_id
          ) l
          WHERE NOT EXISTS (
            SELECT 1 FROM aw.workspace_objects o
            WHERE o.workspace_id = m.workspace_id AND o.object_type = l.target_type
              AND o.object_id = l.target_id AND o.archived_at IS NULL
              AND (
                (l.target_type = 'workspace' AND l.target_id = $1 AND $20
                 AND o.project_id IS NULL)
                OR (l.target_type = 'project'
                    AND l.target_id IN (SELECT project_id FROM visible)
                    AND (o.project_id IS NOT DISTINCT FROM l.target_id
                         OR o.project_id IS NULL))
                OR (l.target_type = 'task' AND EXISTS (
                  SELECT 1 FROM aw.tasks t
                  WHERE t.workspace_id = m.workspace_id AND t.task_id = l.target_id
                    AND t.archived_at IS NULL AND t.task_scope = '{}'::jsonb
                    AND t.project_id IN (SELECT project_id FROM visible)
                    AND o.project_id IS NOT DISTINCT FROM t.project_id))))))
    WHEN 'inbox_item' THEN $22 AND EXISTS (
      SELECT 1 FROM aw.inbox_items i
      WHERE i.workspace_id = a.workspace_id AND i.inbox_item_id = a.target_id
        AND i.recipient_principal_id = $19)
    WHEN 'subscription' THEN EXISTS (
      SELECT 1 FROM aw.subscriptions s
      WHERE s.workspace_id = a.workspace_id AND s.subscription_id = a.target_id
        AND s.subscriber_principal_id = $19)
    WHEN 'knowledge' THEN $26 AND EXISTS (
      SELECT 1 FROM aw.knowledge_items k
      WHERE k.workspace_id = a.workspace_id AND k.knowledge_id = a.target_id
        AND k.archived_at IS NULL
        AND (k.project_id IS NULL AND $20
             OR k.project_id IN (SELECT project_id FROM visible)))
    WHEN 'folder' THEN $26 AND EXISTS (
      SELECT 1 FROM aw.folders f
      WHERE f.workspace_id = a.workspace_id AND f.folder_id = a.target_id
        AND f.archived_at IS NULL
        AND (f.project_id IS NULL AND $20
             OR f.project_id IN (SELECT project_id FROM visible)))
    WHEN 'artifact' THEN $27 AND EXISTS (
      SELECT 1 FROM aw.artifacts f
      WHERE f.workspace_id = a.workspace_id AND f.artifact_id = a.target_id
        AND f.archived_at IS NULL
        AND (f.folder_id IS NULL OR EXISTS (
          SELECT 1 FROM aw.folders d
          WHERE d.workspace_id = f.workspace_id AND d.folder_id = f.folder_id
            AND d.archived_at IS NULL
            AND d.project_id IS NOT DISTINCT FROM f.project_id))
        AND (f.project_id IS NULL AND $20
             OR f.project_id IN (SELECT project_id FROM visible)))
    WHEN 'git_link' THEN $29 AND EXISTS (
      SELECT 1 FROM aw.git_links g
      WHERE g.workspace_id = a.workspace_id AND g.git_link_id = a.target_id
        AND g.project_id IN (SELECT project_id FROM visible))
    WHEN 'external_operation' THEN EXISTS (
      SELECT 1 FROM aw.external_operations e
      WHERE e.workspace_id = a.workspace_id AND e.external_operation_id = a.target_id
        AND (e.project_id IS NULL AND $20
             OR e.project_id IN (SELECT project_id FROM visible)))
    WHEN 'quota_pool' THEN $28 AND EXISTS (
      SELECT 1 FROM aw.quota_pools q
      WHERE q.workspace_id = a.workspace_id AND q.pool_id = a.target_id
        AND q.retired_at IS NULL
        AND ($32 OR q.owner_principal_id = $19
             OR q.visibility IN ('workspace_detail', 'workspace_availability')
             OR EXISTS (
               SELECT 1 FROM aw.quota_pool_agents m
               WHERE m.workspace_id = q.workspace_id AND m.pool_id = q.pool_id
                 AND m.agent_id = $19 AND m.ended_at IS NULL)))
    WHEN 'quota_observation' THEN $28 AND EXISTS (
      SELECT 1 FROM aw.usage_observations o
      JOIN aw.quota_pools q
        ON q.workspace_id = o.workspace_id AND q.pool_id = o.pool_id
      WHERE o.workspace_id = a.workspace_id AND o.observation_id = a.target_id
        AND q.retired_at IS NULL
        AND ($32 OR q.owner_principal_id = $19
             OR q.visibility IN ('workspace_detail', 'workspace_availability')
             OR EXISTS (
               SELECT 1 FROM aw.quota_pool_agents m
               WHERE m.workspace_id = q.workspace_id AND m.pool_id = q.pool_id
                 AND m.agent_id = $19 AND m.ended_at IS NULL)))
    WHEN 'budget' THEN $28 AND EXISTS (
      SELECT 1 FROM aw.workspace_budgets b
      WHERE b.workspace_id = a.workspace_id AND b.budget_id = a.target_id
        AND (b.project_id IS NULL AND $20
             OR b.project_id IN (SELECT project_id FROM visible)))
    WHEN 'integration' THEN $20 AND EXISTS (
      SELECT 1 FROM aw.integrations i
      WHERE i.workspace_id = a.workspace_id AND i.integration_id = a.target_id)
    WHEN 'control' THEN EXISTS (
      SELECT 1 FROM aw.process_control_requests c
      JOIN aw.external_operations e
        ON e.workspace_id = c.workspace_id
       AND e.external_operation_id = c.external_operation_id
      WHERE c.workspace_id = a.workspace_id AND c.external_operation_id = a.target_id
        AND (e.project_id IS NULL AND $20
             OR e.project_id IN (SELECT project_id FROM visible)))
    WHEN 'credential' THEN $24 AND EXISTS (
      SELECT 1 FROM aw.api_tokens t
      JOIN aw.principals p
        ON p.workspace_id = t.workspace_id AND p.principal_id = t.principal_id
      WHERE t.workspace_id = a.workspace_id AND t.api_token_id = a.target_id
        AND (t.principal_id = $19 OR p.owner_principal_id = $19 OR $31))
    WHEN 'audit' THEN $14 AND EXISTS (
      SELECT 1 FROM aw.audit_records x
      WHERE x.workspace_id = a.workspace_id AND x.audit_id = a.target_id)
    ELSE a.target_type <> ALL(ARRAY[
      'workspace','membership','invitation','group','project','repository','agent',
      'session','task','lease','resource_lock','conflict','checkpoint','recovery',
      'result','review','message','inbox_item','subscription','knowledge','folder',
      'artifact','git_link','external_operation','quota_pool','quota_observation',
      'budget','integration','control','credential','audit'])
  END";

pub(super) struct ActivityQuery {
    workspace: Uuid,
    caller: Uuid,
    limit: i64,
    oldest: bool,
    id_field: &'static str,
    include_denied: bool,
    audit_reader: bool,
    project_id: Option<Uuid>,
    actor_id: Option<Uuid>,
    entity_id: Option<Uuid>,
    action: Option<String>,
    after: Option<OffsetDateTime>,
    before: Option<OffsetDateTime>,
    captured: OffsetDateTime,
    subjects: Vec<Uuid>,
    cover: Vec<String>,
    seek: Option<(OffsetDateTime, Uuid)>,
    signer: Hmac<Sha256>,
    scope: [u8; 32],
    empty: bool,
    exclude: Option<Uuid>,
    sight: Sight,
}

#[derive(Clone, Copy)]
struct Sight {
    caller: Uuid,
    workspace_read: bool,
    messages_read: bool,
    inbox_read: bool,
    agents_read: bool,
    credentials_manage: bool,
    members_manage: bool,
    knowledge_read: bool,
    artifacts_read: bool,
    quota_read: bool,
    quota_manage: bool,
    git_read: bool,
    tasks_read: bool,
    audit_reader: bool,
    owner_admin: bool,
}

impl Sight {
    fn of(access: &Access, audit_reader: bool) -> Self {
        Self {
            caller: access.principal_id,
            workspace_read: holds(access, Action::WorkspaceRead),
            messages_read: holds(access, Action::MessagesRead),
            inbox_read: holds(access, Action::InboxRead),
            agents_read: holds(access, Action::AgentsRead),
            credentials_manage: holds(access, Action::CredentialsManage),
            members_manage: holds(access, Action::MembersManage),
            knowledge_read: holds(access, Action::KnowledgeRead),
            artifacts_read: holds(access, Action::ArtifactsRead),
            quota_read: holds(access, Action::QuotaRead),
            quota_manage: holds(access, Action::QuotaManage),
            git_read: holds(access, Action::GitRead),
            tasks_read: holds(access, Action::TasksRead),
            audit_reader,
            owner_admin: matches!(access.role, Some(Role::Owner | Role::Admin)),
        }
    }
}

fn holds(access: &Access, action: Action) -> bool {
    match access.kind {
        PrincipalKind::Service => access.scopes.iter().any(|scope| scope == action.scope()),
        PrincipalKind::Human | PrincipalKind::Agent => access.allows(action),
    }
}

struct Filters {
    project_id: Option<Uuid>,
    actor_id: Option<Uuid>,
    entity_id: Option<Uuid>,
    action: Option<String>,
    before: Option<OffsetDateTime>,
    after: Option<OffsetDateTime>,
}

struct Shown {
    id_field: &'static str,
    id: Uuid,
    at: OffsetDateTime,
    actor_id: Option<Uuid>,
    actor_kind: Option<String>,
    actor_owner: Option<Uuid>,
    session_id: Option<Uuid>,
    action: String,
    result: String,
    request_id: Option<Uuid>,
    workspace_id: Uuid,
    project_id: Option<Uuid>,
    operation_id: Option<Uuid>,
    target_type: Option<String>,
    target_id: Option<Uuid>,
    target_version: Option<i64>,
    reason: Option<String>,
    source: String,
    correlation_id: Uuid,
    audit_reader: bool,
    caller: Uuid,
}

#[derive(Clone, Copy)]
enum Hit {
    Workspace,
    Project(Uuid),
}

impl ActivityQuery {
    pub(super) async fn open(
        tx: &mut Transaction<'_, Postgres>,
        command: &ActivityRead,
        access: &Access,
        epoch: i64,
        history: Uuid,
        digest: &CredentialDigest,
        at: OffsetDateTime,
    ) -> Result<Self, TaskFailure> {
        if !(1..=200).contains(&command.limit) {
            return Err(TaskFailure::InvalidRequest);
        }
        let workspace = super::uuid_of(command.workspace_id);
        let audit_route = command.kind != ActivityKind::Timeline;
        if access.class == ProofClass::Bearer {
            require_action_list(tx, workspace, access).await?;
        }
        if audit_route {
            if !holds_audit(tx, workspace, access, at).await? {
                return Err(TaskFailure::PermissionDenied);
            }
        } else if !timeline_allowed(tx, workspace, access).await? {
            return Err(TaskFailure::PermissionDenied);
        }
        let audit_reader = holds_audit(tx, workspace, access, at).await?;
        let filters = Filters {
            project_id: command.project_id.map(super::uuid_of),
            actor_id: command.principal_id.map(super::uuid_of),
            entity_id: command.entity_id.map(super::uuid_of),
            action: match &command.action {
                Some(value) if valid_token(value) => Some(value.clone()),
                Some(_) => return Err(TaskFailure::InvalidRequest),
                None => None,
            },
            before: command.before.as_deref().map(parse_time).transpose()?,
            after: command.after.as_deref().map(parse_time).transpose()?,
        };
        let subjects = subjects_of(access);
        // Restricted-project rows follow the route action. An `events.read` grant
        // does not stand in for `audit.read`.
        let cover = if audit_route {
            vec!["audit.read".to_owned(), "projects.manage".to_owned()]
        } else {
            vec!["events.read".to_owned(), "projects.manage".to_owned()]
        };
        let sight = Sight::of(access, audit_reader);
        let (signer, scope) = sign_page(command, access, digest, epoch, history, &filters)?;
        let seek = match &command.cursor {
            Some(cursor) => Some(decode_cursor(cursor, &signer, &scope)?),
            None => None,
        };
        let mut empty = false;
        if let Some(project) = filters.project_id
            && !project_visible(tx, workspace, project, &subjects, &cover, at).await?
        {
            empty = true;
        }
        if let Some(actor) = filters.actor_id
            && !actor_visible(tx, workspace, actor).await?
        {
            empty = true;
        }
        if let Some(entity) = filters.entity_id
            && !entity_visible(tx, workspace, entity, &subjects, &cover, at, &sight).await?
        {
            empty = true;
        }
        Ok(Self {
            workspace,
            caller: access.principal_id,
            limit: command.limit,
            oldest: command.oldest,
            id_field: if audit_route {
                "audit_id"
            } else {
                "timeline_id"
            },
            include_denied: audit_reader,
            audit_reader,
            project_id: filters.project_id,
            actor_id: filters.actor_id,
            entity_id: filters.entity_id,
            action: filters.action.clone(),
            after: filters.after,
            before: filters.before,
            captured: at,
            subjects,
            cover,
            seek,
            signer,
            scope,
            empty,
            exclude: None,
            sight,
        })
    }

    /// Record the export before any row is returned. The new row is excluded from this page.
    /// `session_id` stays null: that column references an agent session, not a web session.
    pub(super) async fn write_export(
        &mut self,
        tx: &mut Transaction<'_, Postgres>,
        request_id: Uuid,
        at: OffsetDateTime,
    ) -> Result<(), TaskFailure> {
        let audit_id = Uuid::new_v4();
        let correlation = correlation_for(request_id);
        sqlx::query(
            "INSERT INTO aw.audit_records (
                workspace_id, audit_id, actor_principal_id, source_kind, correlation_id,
                request_id, action, result, metadata, occurred_at
             ) VALUES ($1, $2, $3, 'hub', $4, $5, 'audit.export', 'succeeded', '{}'::jsonb, $6)",
        )
        .bind(self.workspace)
        .bind(audit_id)
        .bind(self.caller)
        .bind(correlation)
        .bind(request_id)
        .bind(at)
        .execute(&mut **tx)
        .await
        .map_err(super::unavailable)?;
        self.exclude = Some(audit_id);
        Ok(())
    }

    pub(super) async fn project(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        at: OffsetDateTime,
    ) -> Result<String, TaskFailure> {
        if self.empty {
            return Ok(json!({"items": [], "next_cursor": Value::Null}).to_string());
        }
        let sql = page_sql(self.oldest);
        let (seek_at, seek_id) = self
            .seek
            .map(|(when, id)| (Some(when), Some(id)))
            .unwrap_or((None, None));
        let rows = sqlx::query(sqlx::AssertSqlSafe(sql.as_str()))
            .bind(self.workspace)
            .bind(&self.subjects)
            .bind(i64::try_from(self.subjects.len()).map_err(|_| TaskFailure::Unavailable)?)
            .bind(&self.cover)
            .bind(at)
            .bind(self.captured)
            .bind(self.after)
            .bind(self.before)
            .bind(self.exclude)
            .bind(self.project_id)
            .bind(self.actor_id)
            .bind(self.entity_id)
            .bind(self.action.clone())
            .bind(self.include_denied)
            .bind(self.seek.is_some())
            .bind(seek_at)
            .bind(seek_id)
            .bind(self.limit + 1)
            .bind(self.sight.caller)
            .bind(self.sight.workspace_read)
            .bind(self.sight.messages_read)
            .bind(self.sight.inbox_read)
            .bind(self.sight.agents_read)
            .bind(self.sight.credentials_manage)
            .bind(self.sight.members_manage)
            .bind(self.sight.knowledge_read)
            .bind(self.sight.artifacts_read)
            .bind(self.sight.quota_read)
            .bind(self.sight.git_read)
            .bind(self.sight.tasks_read)
            .bind(self.sight.owner_admin)
            .bind(self.sight.quota_manage)
            .fetch_all(&mut **tx)
            .await
            .map_err(super::unavailable)?;
        let mut shown = Vec::with_capacity(rows.len().min(self.limit as usize));
        for row in rows.iter().take(self.limit as usize) {
            shown.push(show_row(self, row)?);
        }
        let next = if rows.len() > self.limit as usize {
            let last = shown.last().ok_or(TaskFailure::Unavailable)?;
            Some(encode_cursor(&self.signer, &self.scope, last.at, last.id)?)
        } else {
            None
        };
        let items: Vec<Value> = shown.iter().map(record_json).collect();
        Ok(json!({"items": items, "next_cursor": next}).to_string())
    }
}

fn show_row(query: &ActivityQuery, row: &sqlx::postgres::PgRow) -> Result<Shown, TaskFailure> {
    Ok(Shown {
        id_field: query.id_field,
        id: row.try_get("audit_id").map_err(super::unavailable)?,
        at: row.try_get("occurred_at").map_err(super::unavailable)?,
        actor_id: row
            .try_get("actor_principal_id")
            .map_err(super::unavailable)?,
        actor_kind: row.try_get("actor_kind").map_err(super::unavailable)?,
        actor_owner: row.try_get("actor_owner").map_err(super::unavailable)?,
        session_id: row.try_get("session_id").map_err(super::unavailable)?,
        action: row.try_get("action").map_err(super::unavailable)?,
        result: row.try_get("result").map_err(super::unavailable)?,
        request_id: row.try_get("request_id").map_err(super::unavailable)?,
        workspace_id: query.workspace,
        project_id: row.try_get("project_id").map_err(super::unavailable)?,
        operation_id: row.try_get("operation_id").map_err(super::unavailable)?,
        target_type: row.try_get("target_type").map_err(super::unavailable)?,
        target_id: row.try_get("target_id").map_err(super::unavailable)?,
        target_version: row.try_get("target_version").map_err(super::unavailable)?,
        reason: row.try_get("reason").map_err(super::unavailable)?,
        source: row.try_get("source_kind").map_err(super::unavailable)?,
        correlation_id: row.try_get("correlation_id").map_err(super::unavailable)?,
        audit_reader: query.audit_reader,
        caller: query.caller,
    })
}

fn page_sql(oldest: bool) -> String {
    let (cmp, order) = if oldest { (">", "ASC") } else { ("<", "DESC") };
    format!(
        "WITH visible AS (
            SELECT p.project_id
            FROM aw.projects p
            WHERE p.workspace_id = $1
              AND p.archived_at IS NULL
              AND (
                p.visibility = 'workspace'
                OR (
                  $3 > 0
                  AND (
                    SELECT count(DISTINCT g.principal_id)
                    FROM aw.project_grants g
                    WHERE {GRANT_PREDICATE}
                  ) = $3
                )
              )
         )
         SELECT a.audit_id, a.occurred_at, a.actor_principal_id, actor.kind AS actor_kind,
                actor.owner_principal_id AS actor_owner, a.session_id, a.action, a.result,
                a.request_id, a.project_id, a.operation_id, a.target_type, a.target_id,
                a.target_version, a.reason, a.source_kind, a.correlation_id
         FROM aw.audit_records a
         LEFT JOIN aw.principals actor
           ON actor.workspace_id = a.workspace_id AND actor.principal_id = a.actor_principal_id
         WHERE a.workspace_id = $1
           AND a.occurred_at <= $6
           AND ($7::timestamptz IS NULL OR a.occurred_at >= $7)
           AND ($8::timestamptz IS NULL OR a.occurred_at < $8)
           AND ($9::uuid IS NULL OR a.audit_id <> $9)
           AND ($10::uuid IS NULL OR a.project_id = $10)
           AND ($11::uuid IS NULL OR a.actor_principal_id = $11)
           AND ($12::uuid IS NULL OR a.target_id = $12)
           AND ($13::text IS NULL OR a.action = $13)
           AND a.result IN ('succeeded', 'denied', 'failed')
           AND ($14::bool OR a.result <> 'denied')
           AND char_length(a.action) BETWEEN 1 AND 100
           AND a.action ~ '^[a-z][a-z0-9_.-]*$'
           AND (
             a.project_id IN (SELECT project_id FROM visible)
             OR (
               a.project_id IS NULL
               AND (
                 a.target_type IS DISTINCT FROM 'project'
                 OR a.target_id IN (SELECT project_id FROM visible)
               )
             )
           )
           AND ({TARGET_OK})
           AND (
             NOT $15::bool
             OR (
               $16::timestamptz IS NOT NULL
               AND $17::uuid IS NOT NULL
               AND (a.occurred_at, a.audit_id) {cmp} ($16, $17)
             )
           )
         ORDER BY a.occurred_at {order}, a.audit_id {order}
         LIMIT $18"
    )
}

fn record_json(row: &Shown) -> Value {
    let mut item = Map::new();
    item.insert(row.id_field.to_owned(), json!(row.id.to_string()));
    item.insert("at".to_owned(), json!(super::format_ts(row.at)));
    item.insert("actor".to_owned(), actor_json(row));
    item.insert("action".to_owned(), json!(row.action));
    item.insert("result".to_owned(), json!(row.result));
    item.insert("request_id".to_owned(), request_json(row.request_id));
    item.insert(
        "workspace_id".to_owned(),
        json!(row.workspace_id.to_string()),
    );
    if let Some(project) = row.project_id {
        item.insert("project_id".to_owned(), json!(project.to_string()));
    }
    if let Some(operation) = row.operation_id {
        item.insert("operation_id".to_owned(), json!(operation.to_string()));
    }
    if let Some(target) = target_json(row) {
        item.insert("target".to_owned(), target);
    }
    if let Some(reason) = row.reason.as_deref().filter(|value| valid_reason(value)) {
        item.insert("reason".to_owned(), json!(reason));
    }
    if valid_token(&row.source) {
        item.insert("source".to_owned(), json!(row.source));
    }
    item.insert(
        "correlation_id".to_owned(),
        json!(row.correlation_id.to_string()),
    );
    Value::Object(item)
}

fn actor_json(row: &Shown) -> Value {
    let (Some(id), Some(kind)) = (row.actor_id, row.actor_kind.as_deref()) else {
        return Value::Null;
    };
    if !matches!(kind, "human" | "agent" | "service") {
        return Value::Null;
    }
    let mut actor = Map::new();
    actor.insert("principal_id".to_owned(), json!(id.to_string()));
    actor.insert("kind".to_owned(), json!(kind));
    let reveal = row.audit_reader || row.actor_owner == Some(row.caller);
    if reveal {
        if let Some(owner) = row.actor_owner {
            actor.insert("owner_id".to_owned(), json!(owner.to_string()));
        }
        if let Some(session) = row.session_id {
            actor.insert("session_id".to_owned(), json!(session.to_string()));
        }
    }
    Value::Object(actor)
}

fn request_json(stored: Option<Uuid>) -> Value {
    match stored {
        Some(id) => json!(id.to_string()),
        None => Value::Null,
    }
}

fn target_json(row: &Shown) -> Option<Value> {
    let (Some(kind), Some(id)) = (row.target_type.as_deref(), row.target_id) else {
        return None;
    };
    if !ENTITY_TYPES.contains(&kind) {
        return None;
    }
    let mut target = Map::new();
    target.insert("kind".to_owned(), json!(kind));
    target.insert("id".to_owned(), json!(id.to_string()));
    if let Some(project) = row.project_id {
        target.insert("project_id".to_owned(), json!(project.to_string()));
    }
    if let Some(revision) = row.target_version.filter(|value| *value >= 1) {
        target.insert("revision".to_owned(), json!(revision.to_string()));
    }
    Some(Value::Object(target))
}

fn correlation_for(request_id: Uuid) -> Uuid {
    loop {
        let id = Uuid::new_v4();
        if id != request_id {
            return id;
        }
    }
}

fn valid_token(value: &str) -> bool {
    let bytes = value.as_bytes();
    (1..=100).contains(&bytes.len())
        && bytes[0].is_ascii_lowercase()
        && bytes[1..].iter().all(|byte| {
            byte.is_ascii_lowercase() || byte.is_ascii_digit() || matches!(byte, b'_' | b'.' | b'-')
        })
}

fn valid_reason(value: &str) -> bool {
    (1..=1000).contains(&value.chars().count())
}

fn parse_time(value: &str) -> Result<OffsetDateTime, TaskFailure> {
    let invalid = TaskFailure::InvalidRequest;
    let bytes = value.as_bytes();
    let shaped = bytes.len() == 20 || (22..=26).contains(&bytes.len());
    if !shaped || !value.ends_with('Z') || bytes.get(10) != Some(&b'T') {
        return Err(invalid);
    }
    if bytes.len() > 20
        && (bytes[19] != b'.' || !bytes[20..bytes.len() - 1].iter().all(u8::is_ascii_digit))
    {
        return Err(invalid);
    }
    let parsed = OffsetDateTime::parse(value, &Rfc3339).map_err(|_| invalid)?;
    if parsed.offset() != time::UtcOffset::UTC {
        return Err(invalid);
    }
    Ok(parsed)
}

fn subjects_of(access: &Access) -> Vec<Uuid> {
    match access.kind {
        PrincipalKind::Human => vec![access.principal_id],
        PrincipalKind::Agent => access
            .owner_principal_id
            .map(|owner| vec![access.principal_id, owner])
            .unwrap_or_default(),
        PrincipalKind::Service => Vec::new(),
    }
}

fn holds_role_audit(access: &Access) -> bool {
    access::audit_access(
        access.kind,
        match access.class {
            ProofClass::WebSession => aw_domain::identity::CredentialClass::WebSession,
            ProofClass::Bearer => aw_domain::identity::CredentialClass::Bearer,
        },
        access.role,
        &access.scopes,
    ) == Decision::Allow
}

async fn holds_audit(
    tx: &mut Transaction<'_, Postgres>,
    workspace: Uuid,
    access: &Access,
    at: OffsetDateTime,
) -> Result<bool, TaskFailure> {
    if holds_role_audit(access) {
        return Ok(true);
    }
    if access.kind != PrincipalKind::Human || access.class != ProofClass::WebSession {
        return Ok(false);
    }
    let designated: bool = sqlx::query_scalar(
        "SELECT EXISTS (
            SELECT 1
            FROM aw.project_grants g
            JOIN aw.projects p ON p.workspace_id = g.workspace_id AND p.project_id = g.project_id
            WHERE g.workspace_id = $1 AND g.principal_id = $2
              AND g.parent_grant_id IS NULL AND g.revoked_at IS NULL
              AND (g.expires_at IS NULL OR g.expires_at > $3)
              AND p.archived_at IS NULL
              AND jsonb_typeof(g.permission_scope) = 'object'
              AND (SELECT count(*) FROM jsonb_object_keys(g.permission_scope)) = 1
              AND g.permission_scope ? 'scopes'
              AND jsonb_typeof(g.permission_scope->'scopes') = 'array'
              AND NOT EXISTS (
                SELECT 1 FROM jsonb_array_elements(g.permission_scope->'scopes') elem
                WHERE jsonb_typeof(elem) <> 'string'
              )
              AND EXISTS (
                SELECT 1 FROM jsonb_array_elements_text(g.permission_scope->'scopes') scope_name
                WHERE scope_name = 'audit.read'
              )
         )",
    )
    .bind(workspace)
    .bind(access.principal_id)
    .bind(at)
    .fetch_one(&mut **tx)
    .await
    .map_err(super::unavailable)?;
    Ok(designated)
}

async fn timeline_allowed(
    tx: &mut Transaction<'_, Postgres>,
    workspace: Uuid,
    access: &Access,
) -> Result<bool, TaskFailure> {
    let allowed = match access.kind {
        PrincipalKind::Human | PrincipalKind::Agent => access.allows(Action::EventsRead),
        PrincipalKind::Service => access.scopes.iter().any(|scope| scope == "events.read"),
    };
    if !allowed {
        return Ok(false);
    }
    if access.kind != PrincipalKind::Agent {
        return Ok(true);
    }
    let child: Option<bool> = sqlx::query_scalar(
        "SELECT parent_agent_id IS NOT NULL FROM aw.agents
         WHERE workspace_id = $1 AND agent_id = $2",
    )
    .bind(workspace)
    .bind(access.principal_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(super::unavailable)?;
    Ok(child == Some(false))
}

async fn require_action_list(
    tx: &mut Transaction<'_, Postgres>,
    workspace: Uuid,
    access: &Access,
) -> Result<(), TaskFailure> {
    let Some(token) = access.token_id else {
        return Err(TaskFailure::PermissionDenied);
    };
    let ceiling: Option<Value> = sqlx::query_scalar(
        "SELECT permission_ceiling FROM aw.api_tokens
         WHERE workspace_id = $1 AND api_token_id = $2",
    )
    .bind(workspace)
    .bind(token)
    .fetch_optional(&mut **tx)
    .await
    .map_err(super::unavailable)?;
    match ceiling {
        Some(value) if super::disclosure::action_list_only(&value) => Ok(()),
        _ => Err(TaskFailure::PermissionDenied),
    }
}

async fn project_visible(
    tx: &mut Transaction<'_, Postgres>,
    workspace: Uuid,
    project: Uuid,
    subjects: &[Uuid],
    cover: &[String],
    at: OffsetDateTime,
) -> Result<bool, TaskFailure> {
    let count = i64::try_from(subjects.len()).map_err(|_| TaskFailure::Unavailable)?;
    let sql = format!(
        "SELECT EXISTS (
            SELECT 1 FROM aw.projects p
            WHERE p.workspace_id = $1 AND p.project_id = $6 AND p.archived_at IS NULL
              AND (
                p.visibility = 'workspace'
                OR (
                  $3 > 0
                  AND (
                    SELECT count(DISTINCT g.principal_id)
                    FROM aw.project_grants g
                    WHERE {GRANT_PREDICATE}
                  ) = $3
                )
              )
         )"
    );
    let visible: bool = sqlx::query_scalar(sqlx::AssertSqlSafe(sql.as_str()))
        .bind(workspace)
        .bind(subjects)
        .bind(count)
        .bind(cover)
        .bind(at)
        .bind(project)
        .fetch_one(&mut **tx)
        .await
        .map_err(super::unavailable)?;
    Ok(visible)
}

async fn actor_visible(
    tx: &mut Transaction<'_, Postgres>,
    workspace: Uuid,
    actor: Uuid,
) -> Result<bool, TaskFailure> {
    let live: Option<bool> = sqlx::query_scalar(
        "SELECT disabled_at IS NULL FROM aw.principals
         WHERE workspace_id = $1 AND principal_id = $2",
    )
    .bind(workspace)
    .bind(actor)
    .fetch_optional(&mut **tx)
    .await
    .map_err(super::unavailable)?;
    Ok(actor_open(live))
}

async fn entity_visible(
    tx: &mut Transaction<'_, Postgres>,
    workspace: Uuid,
    entity: Uuid,
    subjects: &[Uuid],
    cover: &[String],
    at: OffsetDateTime,
    sight: &Sight,
) -> Result<bool, TaskFailure> {
    let rows: Vec<(String, Option<Uuid>)> = sqlx::query_as(ENTITY_HITS)
        .bind(workspace)
        .bind(entity)
        .bind(sight.caller)
        .bind(sight.workspace_read)
        .bind(sight.messages_read)
        .bind(sight.inbox_read)
        .bind(sight.agents_read)
        .bind(sight.credentials_manage)
        .bind(sight.members_manage)
        .bind(sight.knowledge_read)
        .bind(sight.artifacts_read)
        .bind(sight.quota_read)
        .bind(sight.git_read)
        .bind(sight.tasks_read)
        .bind(sight.audit_reader)
        .bind(sight.owner_admin)
        .bind(sight.quota_manage)
        .fetch_all(&mut **tx)
        .await
        .map_err(super::unavailable)?;
    let hits: Vec<Hit> = rows
        .into_iter()
        .filter_map(|(scope, project)| match (scope.as_str(), project) {
            ("workspace", _) => Some(Hit::Workspace),
            ("project", Some(project)) => Some(Hit::Project(project)),
            _ => None,
        })
        .collect();
    let mut visible = Vec::new();
    for hit in &hits {
        if let Hit::Project(project) = hit
            && project_visible(tx, workspace, *project, subjects, cover, at).await?
        {
            visible.push(*project);
        }
    }
    Ok(entity_open(&hits, &visible))
}

fn actor_open(row: Option<bool>) -> bool {
    matches!(row, Some(true))
}

fn entity_open(hits: &[Hit], visible: &[Uuid]) -> bool {
    hits.iter().any(|hit| match hit {
        Hit::Workspace => true,
        Hit::Project(id) => visible.contains(id),
    })
}

fn sign_page(
    command: &ActivityRead,
    access: &Access,
    digest: &CredentialDigest,
    epoch: i64,
    history: Uuid,
    filters: &Filters,
) -> Result<(Hmac<Sha256>, [u8; 32]), TaskFailure> {
    let mut signer = Hmac::<Sha256>::new_from_slice(&command.cursor_key)
        .map_err(|_| TaskFailure::Unavailable)?;
    signer.update(b"aw/audit-page/v1\0");
    signer.update(&command.incarnation);
    signer.update(&command.workspace_id);
    signer.update(access.principal_id.as_bytes());
    signer.update(digest.as_storage_bytes());
    signer.update(&command.limit.to_le_bytes());
    signer.update(match command.kind {
        ActivityKind::Timeline => b"timeline".as_slice(),
        ActivityKind::Audit => b"audit".as_slice(),
        ActivityKind::Export => b"export".as_slice(),
    });
    signer.update(&[u8::from(command.oldest)]);
    let filter_bytes = serde_json::to_vec(&json!([
        filters.project_id.map(|id| id.to_string()),
        filters.actor_id.map(|id| id.to_string()),
        filters.entity_id.map(|id| id.to_string()),
        filters.action,
        filters.before.map(super::format_ts),
        filters.after.map(super::format_ts),
    ]))
    .map_err(|_| TaskFailure::Unavailable)?;
    signer.update(&filter_bytes);
    let mut authority = signer.clone();
    authority.update(b"\0visibility\0");
    authority.update(&super::fingerprint(
        "access",
        &json!([
            epoch,
            history,
            access.kind.to_string(),
            access.role.map(Role::as_str),
            access.owner_role.map(Role::as_str),
            access.owner_principal_id,
            access.token_id,
            access.web_session_id,
            access.user_id,
            access.scopes,
        ]),
    )?);
    let scope = authority.finalize().into_bytes().into();
    Ok((signer, scope))
}

fn encode_cursor(
    signer: &Hmac<Sha256>,
    scope: &[u8; 32],
    at: OffsetDateTime,
    id: Uuid,
) -> Result<String, TaskFailure> {
    let micros = super::epoch_us(at)?;
    let payload = format!("aud1.{}.{micros}.{id}", hex_encode(scope));
    let cursor = format!("{payload}.{}", hex_encode(&mac(signer, &payload)));
    if !(16..=2048).contains(&cursor.len()) || !cursor_chars(&cursor) {
        return Err(TaskFailure::Unavailable);
    }
    Ok(cursor)
}

fn decode_cursor(
    cursor: &str,
    signer: &Hmac<Sha256>,
    scope: &[u8; 32],
) -> Result<(OffsetDateTime, Uuid), TaskFailure> {
    let invalid = TaskFailure::Cursor;
    if !(16..=2048).contains(&cursor.len()) || !cursor_chars(cursor) {
        return Err(invalid);
    }
    let (payload, tag) = cursor.rsplit_once('.').ok_or(invalid)?;
    let signature = hex_decode::<32>(tag).ok_or(invalid)?;
    if !super::same_bytes(&signature, &mac(signer, payload)) {
        return Err(invalid);
    }
    let mut fields = payload.split('.');
    if fields.next() != Some("aud1") {
        return Err(invalid);
    }
    let presented = hex_decode::<32>(fields.next().ok_or(invalid)?).ok_or(invalid)?;
    if !super::same_bytes(&presented, scope) {
        return Err(TaskFailure::Conflict(TaskConflict::ScopeChanged));
    }
    let micros: i128 = fields.next().ok_or(invalid)?.parse().map_err(|_| invalid)?;
    let id_text = fields.next().ok_or(invalid)?;
    if fields.next().is_some() {
        return Err(invalid);
    }
    let id = Uuid::parse_str(id_text).map_err(|_| invalid)?;
    if id.to_string() != id_text {
        return Err(invalid);
    }
    Ok((super::from_epoch_us(micros)?, id))
}

fn mac(signer: &Hmac<Sha256>, payload: &str) -> [u8; 32] {
    let mut mac = signer.clone();
    mac.update(payload.as_bytes());
    mac.finalize().into_bytes().into()
}

fn cursor_chars(value: &str) -> bool {
    value
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'~' | b'-'))
}

const ENTITY_HITS: &str = "
SELECT scope, project_id FROM (
    SELECT 'workspace'::text AS scope, NULL::uuid AS project_id
    WHERE $2 = $1 AND $4
    UNION ALL
    SELECT 'workspace', NULL::uuid FROM aw.memberships
    WHERE workspace_id = $1 AND principal_id = $2 AND $4
    UNION ALL
    SELECT 'workspace', NULL::uuid FROM aw.invitations
    WHERE workspace_id = $1 AND invitation_id = $2 AND $9
    UNION ALL
    SELECT 'workspace', NULL::uuid FROM aw.workspace_groups
    WHERE workspace_id = $1 AND group_id = $2 AND archived_at IS NULL AND $4
    UNION ALL
    SELECT 'project', project_id FROM aw.projects
    WHERE workspace_id = $1 AND project_id = $2 AND archived_at IS NULL
    UNION ALL
    SELECT 'project', project_id FROM aw.project_repositories
    WHERE workspace_id = $1 AND repository_id = $2 AND archived_at IS NULL
    UNION ALL
    SELECT 'workspace', NULL::uuid FROM aw.repositories r
    WHERE r.workspace_id = $1 AND r.repository_id = $2 AND $4
      AND NOT EXISTS (
        SELECT 1 FROM aw.project_repositories pr
        WHERE pr.workspace_id = r.workspace_id AND pr.repository_id = r.repository_id
          AND pr.archived_at IS NULL
      )
    UNION ALL
    SELECT 'workspace', NULL::uuid FROM aw.agents
    WHERE workspace_id = $1 AND agent_id = $2 AND $7
    UNION ALL
    SELECT 'workspace', NULL::uuid FROM aw.agent_sessions
    WHERE workspace_id = $1 AND session_id = $2 AND $7
    UNION ALL
    SELECT 'project', project_id FROM aw.tasks
    WHERE workspace_id = $1 AND task_id = $2 AND archived_at IS NULL
      AND task_scope = '{}'::jsonb AND $14
    UNION ALL
    SELECT 'project', t.project_id FROM aw.task_leases l
    JOIN aw.tasks t ON t.workspace_id = l.workspace_id AND t.task_id = l.task_id
    WHERE l.workspace_id = $1 AND l.lease_id = $2 AND $14
      AND t.archived_at IS NULL AND t.task_scope = '{}'::jsonb
    UNION ALL
    SELECT 'project', c.project_id FROM aw.resource_locks l
    JOIN aw.resource_claims c
      ON c.workspace_id = l.workspace_id AND c.resource_claim_id = l.resource_claim_id
    WHERE l.workspace_id = $1 AND l.resource_lock_id = $2
    UNION ALL
    SELECT 'project', c.project_id FROM aw.resource_conflicts f
    JOIN aw.resource_claims c
      ON c.workspace_id = f.workspace_id AND c.resource_claim_id = f.requesting_claim_id
    WHERE f.workspace_id = $1 AND f.conflict_id = $2
    UNION ALL
    SELECT 'project', t.project_id FROM aw.checkpoints k
    JOIN aw.tasks t ON t.workspace_id = k.workspace_id AND t.task_id = k.task_id
    WHERE k.workspace_id = $1 AND k.checkpoint_id = $2 AND $14
      AND t.archived_at IS NULL AND t.task_scope = '{}'::jsonb
    UNION ALL
    SELECT 'project', t.project_id FROM aw.recovery_packages r
    JOIN aw.tasks t ON t.workspace_id = r.workspace_id AND t.task_id = r.task_id
    WHERE r.workspace_id = $1 AND r.recovery_package_id = $2 AND $14
      AND t.archived_at IS NULL AND t.task_scope = '{}'::jsonb
    UNION ALL
    SELECT 'project', t.project_id FROM aw.task_results r
    JOIN aw.tasks t ON t.workspace_id = r.workspace_id AND t.task_id = r.task_id
    WHERE r.workspace_id = $1 AND r.result_id = $2 AND $14
      AND t.archived_at IS NULL AND t.task_scope = '{}'::jsonb
    UNION ALL
    SELECT 'project', t.project_id FROM aw.reviews v
    JOIN aw.tasks t ON t.workspace_id = v.workspace_id AND t.task_id = v.task_id
    WHERE v.workspace_id = $1 AND v.review_id = $2 AND $14
      AND t.archived_at IS NULL AND t.task_scope = '{}'::jsonb
    UNION ALL
    SELECT CASE WHEN m.project_id IS NULL THEN 'workspace' ELSE 'project' END, m.project_id
    FROM aw.messages m
    WHERE m.workspace_id = $1 AND m.message_id = $2 AND $5
      AND m.redacted_at IS NULL
      AND NOT EXISTS (
        SELECT 1 FROM aw.workspace_objects o
        WHERE o.workspace_id = m.workspace_id AND o.object_type = 'message'
          AND o.object_id = m.message_id AND o.archived_at IS NOT NULL)
      AND (
        (m.audience = 'scope' AND m.project_id IS NULL AND $4)
        OR (m.project_id IS NOT NULL
            AND (m.task_id IS NULL OR EXISTS (
              SELECT 1 FROM aw.tasks t
              WHERE t.workspace_id = m.workspace_id AND t.task_id = m.task_id
                AND t.archived_at IS NULL AND t.task_scope = '{}'::jsonb
                AND t.project_id = m.project_id)))
        OR (m.audience = 'addressed' AND (
          m.author_principal_id = $3
          OR EXISTS (
            SELECT 1 FROM aw.message_recipients r
            WHERE r.workspace_id = m.workspace_id AND r.message_id = m.message_id
              AND r.recipient_principal_id = $3)
          OR EXISTS (
            SELECT 1 FROM aw.message_group_recipient_snapshots s
            JOIN aw.workspace_group_members gm
              ON gm.workspace_id = s.workspace_id AND gm.group_id = s.group_id
             AND gm.principal_id = s.recipient_principal_id
            JOIN aw.workspace_groups g
              ON g.workspace_id = s.workspace_id AND g.group_id = s.group_id
             AND g.archived_at IS NULL
            WHERE s.workspace_id = m.workspace_id AND s.message_id = m.message_id
              AND s.recipient_principal_id = $3))))
      AND NOT EXISTS (
        SELECT 1 FROM (
          SELECT target_type, target_id FROM aw.message_links
          WHERE workspace_id = m.workspace_id AND message_id = m.message_id
          UNION ALL
          SELECT target_type, target_id FROM aw.message_mentions
          WHERE workspace_id = m.workspace_id AND message_id = m.message_id
        ) l
        WHERE NOT EXISTS (
          SELECT 1 FROM aw.workspace_objects o
          WHERE o.workspace_id = m.workspace_id AND o.object_type = l.target_type
            AND o.object_id = l.target_id AND o.archived_at IS NULL
            AND (
              (l.target_type = 'workspace' AND l.target_id = $1 AND $4
               AND o.project_id IS NULL)
              OR (l.target_type = 'project' AND EXISTS (
                SELECT 1 FROM aw.projects p
                WHERE p.workspace_id = m.workspace_id AND p.project_id = l.target_id
                  AND p.archived_at IS NULL)
                AND (o.project_id IS NOT DISTINCT FROM l.target_id
                     OR o.project_id IS NULL))
              OR (l.target_type = 'task' AND EXISTS (
                SELECT 1 FROM aw.tasks t
                WHERE t.workspace_id = m.workspace_id AND t.task_id = l.target_id
                  AND t.archived_at IS NULL AND t.task_scope = '{}'::jsonb
                  AND o.project_id IS NOT DISTINCT FROM t.project_id)))))
    UNION ALL
    SELECT 'workspace', NULL::uuid FROM aw.inbox_items
    WHERE workspace_id = $1 AND inbox_item_id = $2
      AND recipient_principal_id = $3 AND $6
    UNION ALL
    SELECT 'workspace', NULL::uuid FROM aw.subscriptions
    WHERE workspace_id = $1 AND subscription_id = $2 AND subscriber_principal_id = $3
    UNION ALL
    SELECT CASE WHEN project_id IS NULL THEN 'workspace' ELSE 'project' END, project_id
    FROM aw.knowledge_items
    WHERE workspace_id = $1 AND knowledge_id = $2 AND archived_at IS NULL AND $10
      AND (project_id IS NOT NULL OR $4)
    UNION ALL
    SELECT CASE WHEN project_id IS NULL THEN 'workspace' ELSE 'project' END, project_id
    FROM aw.folders
    WHERE workspace_id = $1 AND folder_id = $2 AND archived_at IS NULL AND $10
      AND (project_id IS NOT NULL OR $4)
    UNION ALL
    SELECT CASE WHEN a.project_id IS NULL THEN 'workspace' ELSE 'project' END, a.project_id
    FROM aw.artifacts a
    WHERE a.workspace_id = $1 AND a.artifact_id = $2 AND a.archived_at IS NULL AND $11
      AND (a.project_id IS NOT NULL OR $4)
      AND (a.folder_id IS NULL OR EXISTS (
        SELECT 1 FROM aw.folders d
        WHERE d.workspace_id = a.workspace_id AND d.folder_id = a.folder_id
          AND d.archived_at IS NULL
          AND d.project_id IS NOT DISTINCT FROM a.project_id))
    UNION ALL
    SELECT 'project', project_id FROM aw.git_links
    WHERE workspace_id = $1 AND git_link_id = $2 AND $13
    UNION ALL
    SELECT CASE WHEN project_id IS NULL THEN 'workspace' ELSE 'project' END, project_id
    FROM aw.external_operations
    WHERE workspace_id = $1 AND external_operation_id = $2
      AND (project_id IS NOT NULL OR $4)
    UNION ALL
    SELECT 'workspace', NULL::uuid FROM aw.quota_pools q
    WHERE q.workspace_id = $1 AND q.pool_id = $2 AND $12
      AND q.retired_at IS NULL
      AND ($17 OR q.owner_principal_id = $3
           OR q.visibility IN ('workspace_detail', 'workspace_availability')
           OR EXISTS (
             SELECT 1 FROM aw.quota_pool_agents m
             WHERE m.workspace_id = q.workspace_id AND m.pool_id = q.pool_id
               AND m.agent_id = $3 AND m.ended_at IS NULL))
    UNION ALL
    SELECT 'workspace', NULL::uuid FROM aw.usage_observations o
    JOIN aw.quota_pools q
      ON q.workspace_id = o.workspace_id AND q.pool_id = o.pool_id
    WHERE o.workspace_id = $1 AND o.observation_id = $2 AND $12
      AND q.retired_at IS NULL
      AND ($17 OR q.owner_principal_id = $3
           OR q.visibility IN ('workspace_detail', 'workspace_availability')
           OR EXISTS (
             SELECT 1 FROM aw.quota_pool_agents m
             WHERE m.workspace_id = q.workspace_id AND m.pool_id = q.pool_id
               AND m.agent_id = $3 AND m.ended_at IS NULL))
    UNION ALL
    SELECT CASE WHEN project_id IS NULL THEN 'workspace' ELSE 'project' END, project_id
    FROM aw.workspace_budgets
    WHERE workspace_id = $1 AND budget_id = $2 AND $12
      AND (project_id IS NOT NULL OR $4)
    UNION ALL
    SELECT 'workspace', NULL::uuid FROM aw.integrations
    WHERE workspace_id = $1 AND integration_id = $2 AND $4
    UNION ALL
    SELECT 'workspace', NULL::uuid FROM aw.api_tokens t
    JOIN aw.principals p
      ON p.workspace_id = t.workspace_id AND p.principal_id = t.principal_id
    WHERE t.workspace_id = $1 AND t.api_token_id = $2 AND $8
      AND (t.principal_id = $3 OR p.owner_principal_id = $3 OR $16)
    UNION ALL
    SELECT CASE WHEN e.project_id IS NULL THEN 'workspace' ELSE 'project' END, e.project_id
    FROM aw.process_control_requests c
    JOIN aw.external_operations e
      ON e.workspace_id = c.workspace_id AND e.external_operation_id = c.external_operation_id
    WHERE c.workspace_id = $1 AND c.external_operation_id = $2
      AND (e.project_id IS NOT NULL OR $4)
    UNION ALL
    SELECT CASE WHEN project_id IS NULL THEN 'workspace' ELSE 'project' END, project_id
    FROM aw.audit_records
    WHERE workspace_id = $1 AND audit_id = $2 AND $15
      AND (project_id IS NOT NULL OR $4)
) hits";

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(request_id: Option<Uuid>, correlation: Uuid, reader: bool, caller: Uuid) -> Shown {
        Shown {
            id_field: "timeline_id",
            id: Uuid::from_u128(1),
            at: OffsetDateTime::UNIX_EPOCH,
            actor_id: Some(Uuid::from_u128(2)),
            actor_kind: Some("agent".to_owned()),
            actor_owner: Some(Uuid::from_u128(3)),
            session_id: Some(Uuid::from_u128(4)),
            action: "tasks.create".to_owned(),
            result: "succeeded".to_owned(),
            request_id,
            workspace_id: Uuid::from_u128(5),
            project_id: None,
            operation_id: None,
            target_type: None,
            target_id: None,
            target_version: None,
            reason: None,
            source: "hub".to_owned(),
            correlation_id: correlation,
            audit_reader: reader,
            caller,
        }
    }

    #[test]
    fn request_id_is_not_copied_from_correlation() {
        let correlation = Uuid::from_u128(9);
        let row = sample(None, correlation, false, Uuid::from_u128(8));
        let body = record_json(&row);
        assert!(body["request_id"].is_null());
        assert_eq!(body["correlation_id"], correlation.to_string());
        assert_ne!(body["request_id"], body["correlation_id"]);
        let stored = Uuid::from_u128(7);
        let row = sample(Some(stored), correlation, true, Uuid::from_u128(3));
        let body = record_json(&row);
        assert_eq!(body["request_id"], stored.to_string());
        assert_ne!(body["request_id"], body["correlation_id"]);
    }

    #[test]
    fn ordinary_callers_do_not_see_actor_secrets() {
        let caller = Uuid::from_u128(8);
        let body = record_json(&sample(None, Uuid::from_u128(9), false, caller));
        assert!(body["actor"].get("session_id").is_none());
        assert!(body["actor"].get("owner_id").is_none());
        let owner = record_json(&sample(None, Uuid::from_u128(9), false, Uuid::from_u128(3)));
        assert!(owner["actor"].get("session_id").is_some());
        assert!(owner["actor"].get("owner_id").is_some());
        let reader = record_json(&sample(None, Uuid::from_u128(9), true, caller));
        assert!(reader["actor"].get("session_id").is_some());
        let self_actor = Shown {
            caller: Uuid::from_u128(2),
            audit_reader: false,
            ..sample(None, Uuid::from_u128(9), false, Uuid::from_u128(2))
        };
        let body = record_json(&self_actor);
        assert!(body["actor"].get("session_id").is_none());
    }

    #[test]
    fn hidden_filters_are_empty_and_not_an_oracle() {
        assert!(!actor_open(None));
        assert!(!actor_open(Some(false)));
        assert!(actor_open(Some(true)));
        let hidden = Uuid::from_u128(1);
        let visible = Uuid::from_u128(2);
        assert!(!entity_open(&[], &[visible]));
        assert!(!entity_open(&[Hit::Project(hidden)], &[visible]));
        assert!(entity_open(&[Hit::Workspace], &[hidden]));
        assert!(entity_open(
            &[Hit::Project(hidden), Hit::Project(visible)],
            &[visible]
        ));
    }

    #[test]
    fn cursor_separates_filter_changes_from_authority_changes() {
        let signer = Hmac::<Sha256>::new_from_slice(&[7; 32]).unwrap();
        let scope = [1; 32];
        let at = OffsetDateTime::UNIX_EPOCH;
        let id = Uuid::from_u128(4);
        let cursor = encode_cursor(&signer, &scope, at, id).unwrap();
        assert_eq!(decode_cursor(&cursor, &signer, &scope).unwrap(), (at, id));
        let other = Hmac::<Sha256>::new_from_slice(&[8; 32]).unwrap();
        assert!(matches!(
            decode_cursor(&cursor, &other, &scope),
            Err(TaskFailure::Cursor)
        ));
        assert!(matches!(
            decode_cursor(&cursor, &signer, &[2; 32]),
            Err(TaskFailure::Conflict(TaskConflict::ScopeChanged))
        ));
    }

    #[test]
    fn export_correlation_is_distinct_from_the_ingress_id() {
        let request_id = Uuid::from_u128(11);
        assert_ne!(correlation_for(request_id), request_id);
    }
}
