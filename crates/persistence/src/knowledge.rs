//! Append-only knowledge versions. Approval is required before a version is active.

use aw_application::{
    knowledge::{
        CreateKnowledge, KnowledgeStore, KnowledgeText, KnowledgeTransition, ReadKnowledge,
        ReviseKnowledge, SupersedeKnowledge,
    },
    operation::OperationKind,
    task::{TaskConflict, TaskFailure, TaskOutcome},
};
use aw_domain::{
    identity::{Action, PrincipalKind},
    knowledge as kinds,
};
use serde_json::{Value, json};
use sqlx::{PgPool, Postgres, Row, Transaction};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::mutate::{self, Mutation};
use crate::task::{self, Access, Gate};

#[derive(Clone)]
pub struct KnowledgeAdapter {
    pool: PgPool,
}

impl KnowledgeAdapter {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

pub(crate) struct KnowledgeContext {
    pub material: String,
    pub items: Vec<Value>,
    pub missing: Vec<&'static str>,
}

pub(crate) struct KnowledgePage<'a> {
    pub workspace: Uuid,
    pub projects: &'a [Uuid],
    pub include_workspace_level: bool,
    pub kind: Option<&'a str>,
    pub status: Option<&'a str>,
    pub oldest: bool,
    pub after: Option<(OffsetDateTime, Uuid)>,
    pub limit: i64,
}

pub(crate) async fn knowledge_page_rows(
    tx: &mut Transaction<'_, Postgres>,
    page: KnowledgePage<'_>,
) -> Result<(Vec<(OffsetDateTime, Uuid, Value)>, bool), TaskFailure> {
    let sql = if page.oldest {
        "SELECT v.knowledge_id, v.knowledge_version_id, v.version, i.revision, i.kind, v.state,
                v.title, v.content, v.sources, i.project_id, v.author_principal_id, v.created_at,
                CASE WHEN v.replaced_by_knowledge_version_id IS NOT NULL AND EXISTS (
                    SELECT 1
                    FROM aw.knowledge_versions rv
                    JOIN aw.knowledge_items ri
                      ON ri.workspace_id = rv.workspace_id AND ri.knowledge_id = rv.knowledge_id
                    WHERE rv.workspace_id = v.workspace_id
                      AND rv.knowledge_version_id = v.replaced_by_knowledge_version_id
                      AND ri.archived_at IS NULL
                      AND (ri.project_id = ANY($2) OR ($3 AND ri.project_id IS NULL))
                ) THEN v.replaced_by_knowledge_version_id ELSE NULL END,
                v.disposition_reason, v.artifact_version_id,
                i.archived_at IS NOT NULL
         FROM aw.knowledge_versions v
         JOIN aw.knowledge_items i
           ON i.workspace_id = v.workspace_id AND i.knowledge_id = v.knowledge_id
         WHERE v.workspace_id = $1
           AND i.archived_at IS NULL
           AND (i.project_id = ANY($2) OR ($3 AND i.project_id IS NULL))
           AND ($4::text IS NULL OR i.kind = $4)
           AND ($5::text IS NULL OR v.state = $5)
           AND ($6::timestamptz IS NULL
                OR v.created_at > $6
                OR (v.created_at = $6 AND v.knowledge_version_id > $7))
         ORDER BY v.created_at ASC, v.knowledge_version_id ASC
         LIMIT $8"
    } else {
        "SELECT v.knowledge_id, v.knowledge_version_id, v.version, i.revision, i.kind, v.state,
                v.title, v.content, v.sources, i.project_id, v.author_principal_id, v.created_at,
                CASE WHEN v.replaced_by_knowledge_version_id IS NOT NULL AND EXISTS (
                    SELECT 1
                    FROM aw.knowledge_versions rv
                    JOIN aw.knowledge_items ri
                      ON ri.workspace_id = rv.workspace_id AND ri.knowledge_id = rv.knowledge_id
                    WHERE rv.workspace_id = v.workspace_id
                      AND rv.knowledge_version_id = v.replaced_by_knowledge_version_id
                      AND ri.archived_at IS NULL
                      AND (ri.project_id = ANY($2) OR ($3 AND ri.project_id IS NULL))
                ) THEN v.replaced_by_knowledge_version_id ELSE NULL END,
                v.disposition_reason, v.artifact_version_id,
                i.archived_at IS NOT NULL
         FROM aw.knowledge_versions v
         JOIN aw.knowledge_items i
           ON i.workspace_id = v.workspace_id AND i.knowledge_id = v.knowledge_id
         WHERE v.workspace_id = $1
           AND i.archived_at IS NULL
           AND (i.project_id = ANY($2) OR ($3 AND i.project_id IS NULL))
           AND ($4::text IS NULL OR i.kind = $4)
           AND ($5::text IS NULL OR v.state = $5)
           AND ($6::timestamptz IS NULL
                OR v.created_at < $6
                OR (v.created_at = $6 AND v.knowledge_version_id > $7))
         ORDER BY v.created_at DESC, v.knowledge_version_id ASC
         LIMIT $8"
    };
    let rows = sqlx::query(sql)
        .bind(page.workspace)
        .bind(page.projects)
        .bind(page.include_workspace_level)
        .bind(page.kind)
        .bind(page.status)
        .bind(page.after.map(|(created_at, _)| created_at))
        .bind(page.after.map(|(_, version_id)| version_id))
        .bind(page.limit + 1)
        .fetch_all(&mut **tx)
        .await
        .map_err(task::unavailable)?;
    let limit = page.limit as usize;
    let has_more = rows.len() > limit;
    let mut items = Vec::with_capacity(rows.len().min(limit));
    for row in rows.into_iter().take(limit) {
        let version = version_from(row)?;
        let body = document(tx, page.workspace, &version).await?;
        items.push((version.created_at, version.version_id, body));
    }
    Ok((items, has_more))
}

pub(crate) struct KnowledgeTarget {
    pub knowledge_id: Uuid,
    pub project_id: Option<Uuid>,
}

pub(crate) async fn knowledge_target(
    tx: &mut Transaction<'_, Postgres>,
    workspace: Uuid,
    knowledge_id: Uuid,
) -> Result<KnowledgeTarget, TaskFailure> {
    let project_id: Option<Uuid> = sqlx::query_scalar::<_, Option<Uuid>>(
        "SELECT project_id
         FROM aw.knowledge_items
         WHERE workspace_id = $1 AND knowledge_id = $2 AND archived_at IS NULL",
    )
    .bind(workspace)
    .bind(knowledge_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(task::unavailable)?
    .ok_or(TaskFailure::NotFound)?;
    Ok(KnowledgeTarget {
        knowledge_id,
        project_id,
    })
}

pub(crate) struct KnowledgeVersionPage {
    pub workspace: Uuid,
    pub knowledge_id: Uuid,
    pub after: Option<(OffsetDateTime, Uuid)>,
    pub limit: i64,
}

pub(crate) async fn knowledge_version_page_rows(
    tx: &mut Transaction<'_, Postgres>,
    access: &Access,
    at: OffsetDateTime,
    deadline: &mut OffsetDateTime,
    page: KnowledgeVersionPage,
) -> Result<(Vec<(OffsetDateTime, Uuid, Value)>, bool), TaskFailure> {
    let rows = sqlx::query(
        "SELECT v.knowledge_id, v.knowledge_version_id, v.version, i.revision, i.kind, v.state,
                v.title, v.content, v.sources, i.project_id, v.author_principal_id, v.created_at,
                v.replaced_by_knowledge_version_id, v.disposition_reason, v.artifact_version_id,
                i.archived_at IS NOT NULL,
                rv.knowledge_id, ri.project_id, ri.archived_at IS NOT NULL
         FROM aw.knowledge_versions v
         JOIN aw.knowledge_items i
           ON i.workspace_id = v.workspace_id AND i.knowledge_id = v.knowledge_id
         LEFT JOIN aw.knowledge_versions rv
           ON rv.workspace_id = v.workspace_id
          AND rv.knowledge_version_id = v.replaced_by_knowledge_version_id
         LEFT JOIN aw.knowledge_items ri
           ON ri.workspace_id = rv.workspace_id AND ri.knowledge_id = rv.knowledge_id
         WHERE v.workspace_id = $1
           AND v.knowledge_id = $2
           AND i.archived_at IS NULL
           AND ($3::timestamptz IS NULL
                OR v.created_at < $3
                OR (v.created_at = $3 AND v.knowledge_version_id > $4))
         ORDER BY v.created_at DESC, v.knowledge_version_id ASC
         LIMIT $5",
    )
    .bind(page.workspace)
    .bind(page.knowledge_id)
    .bind(page.after.map(|(created_at, _)| created_at))
    .bind(page.after.map(|(_, version_id)| version_id))
    .bind(page.limit + 1)
    .fetch_all(&mut **tx)
    .await
    .map_err(task::unavailable)?;
    let limit = page.limit as usize;
    let has_more = rows.len() > limit;
    let mut items = Vec::with_capacity(rows.len().min(limit));
    for row in rows.into_iter().take(limit) {
        let replaced_knowledge_id: Option<Uuid> = row.try_get(16).map_err(task::unavailable)?;
        let replaced_project_id: Option<Uuid> = row.try_get(17).map_err(task::unavailable)?;
        let replaced_archived: Option<bool> = row.try_get(18).map_err(task::unavailable)?;
        let mut version = version_from(row)?;
        if version.replaced_by.is_some() {
            let visible = match (replaced_knowledge_id, replaced_archived) {
                (Some(rk_id), Some(false)) if rk_id == version.knowledge_id => true,
                (Some(_), Some(false)) => match replaced_project_id {
                    Some(project_id) => {
                        let decision = task::disclosure::gate_project_visibility(
                            tx,
                            access,
                            page.workspace,
                            project_id,
                            &[Action::KnowledgeRead],
                            at,
                        )
                        .await?;
                        if decision.gate == Gate::Allowed {
                            if let Some(expires) = decision.deadline {
                                *deadline = (*deadline).min(expires);
                            }
                            true
                        } else {
                            false
                        }
                    }
                    None => {
                        task::disclosure::evaluate_workspace_visibility(
                            access,
                            &[Action::KnowledgeRead],
                        ) == Gate::Allowed
                    }
                },
                _ => false,
            };
            if !visible {
                version.replaced_by = None;
            }
        }
        let body = document(tx, page.workspace, &version).await?;
        items.push((version.created_at, version.version_id, body));
    }
    Ok((items, has_more))
}

struct Item {
    project_id: Option<Uuid>,
    kind: String,
    revision: i64,
    archived: bool,
}

struct Version {
    knowledge_id: Uuid,
    version_id: Uuid,
    version: i64,
    item_revision: i64,
    kind: String,
    state: String,
    title: String,
    content: Option<String>,
    sources: Value,
    project_id: Option<Uuid>,
    author_id: Uuid,
    created_at: OffsetDateTime,
    replaced_by: Option<Uuid>,
    disposition: Option<String>,
    artifact_version_id: Option<Uuid>,
    archived: bool,
}

pub(crate) async fn knowledge_context(
    tx: &mut Transaction<'_, Postgres>,
    access: &Access,
    workspace_id: Uuid,
    task_id: Uuid,
    project_id: Uuid,
    at: OffsetDateTime,
) -> Result<KnowledgeContext, TaskFailure> {
    let linked = sqlx::query(
        "SELECT i.knowledge_id, i.project_id, i.revision, i.archived_at IS NOT NULL,
                v.knowledge_version_id, v.state, v.title, v.content,
                (SELECT a.knowledge_version_id FROM aw.knowledge_versions a
                 WHERE a.workspace_id = v.workspace_id AND a.knowledge_id = v.knowledge_id
                   AND a.state = 'active')
         FROM aw.task_knowledge tk
         JOIN aw.knowledge_versions v
           ON v.workspace_id = tk.workspace_id AND v.knowledge_version_id = tk.knowledge_version_id
         JOIN aw.knowledge_items i
           ON i.workspace_id = v.workspace_id AND i.knowledge_id = v.knowledge_id
         WHERE tk.workspace_id = $1 AND tk.task_id = $2 AND tk.required
         ORDER BY i.knowledge_id, v.knowledge_version_id",
    )
    .bind(workspace_id)
    .bind(task_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(task::unavailable)?;
    let active = sqlx::query(
        "SELECT i.knowledge_id, i.project_id, i.revision, v.knowledge_version_id, v.title, v.content
         FROM aw.knowledge_versions v
         JOIN aw.knowledge_items i
           ON i.workspace_id = v.workspace_id AND i.knowledge_id = v.knowledge_id
         WHERE v.workspace_id = $1 AND i.project_id = $2 AND v.state = 'active'
           AND i.archived_at IS NULL
         ORDER BY i.knowledge_id",
    )
    .bind(workspace_id)
    .bind(project_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(task::unavailable)?;

    let mut lines = Vec::new();
    let mut items = Vec::new();
    let mut unknown = false;
    let mut stale = false;
    let mut linked_ids = Vec::new();
    for row in &linked {
        let knowledge_id: Uuid = row.try_get(0).map_err(task::unavailable)?;
        linked_ids.push(knowledge_id);
        let project: Option<Uuid> = row.try_get(1).map_err(task::unavailable)?;
        let revision: i64 = row.try_get(2).map_err(task::unavailable)?;
        let archived: bool = row.try_get(3).map_err(task::unavailable)?;
        let version_id: Uuid = row.try_get(4).map_err(task::unavailable)?;
        let state: String = row.try_get(5).map_err(task::unavailable)?;
        let title: String = row.try_get(6).map_err(task::unavailable)?;
        let content: Option<String> = row.try_get(7).map_err(task::unavailable)?;
        let active_id: Option<Uuid> = row.try_get(8).map_err(task::unavailable)?;
        let gate = see(tx, access, workspace_id, project, at).await?;
        if archived || gate != Gate::Allowed {
            unknown = true;
            lines.push(format!(
                "{knowledge_id} unknown {revision} unknown required"
            ));
            continue;
        }
        let current = state == "active" && active_id == Some(version_id);
        if !current {
            stale = true;
        }
        lines.push(format!(
            "{knowledge_id} {version_id} {revision} {} required",
            if current { "active" } else { "stale" }
        ));
        items.push(context_item(
            knowledge_id,
            version_id,
            project,
            revision,
            &title,
            content.as_deref(),
            current,
            true,
        ));
    }
    for row in &active {
        let knowledge_id: Uuid = row.try_get(0).map_err(task::unavailable)?;
        if linked_ids.contains(&knowledge_id) {
            continue;
        }
        let project: Option<Uuid> = row.try_get(1).map_err(task::unavailable)?;
        let revision: i64 = row.try_get(2).map_err(task::unavailable)?;
        let version_id: Uuid = row.try_get(3).map_err(task::unavailable)?;
        let title: String = row.try_get(4).map_err(task::unavailable)?;
        let content: Option<String> = row.try_get(5).map_err(task::unavailable)?;
        if see(tx, access, workspace_id, project, at).await? != Gate::Allowed {
            continue;
        }
        lines.push(format!(
            "{knowledge_id} {version_id} {revision} active optional"
        ));
        items.push(context_item(
            knowledge_id,
            version_id,
            project,
            revision,
            &title,
            content.as_deref(),
            true,
            false,
        ));
    }
    items.truncate(99);
    lines.sort();
    let mut missing = Vec::new();
    if unknown {
        missing.push("unknown");
    }
    if stale {
        missing.push("stale");
    }
    Ok(KnowledgeContext {
        material: lines.join("\n"),
        items,
        missing,
    })
}

#[allow(clippy::too_many_arguments)]
fn context_item(
    knowledge_id: Uuid,
    version_id: Uuid,
    project_id: Option<Uuid>,
    revision: i64,
    title: &str,
    content: Option<&str>,
    current: bool,
    required: bool,
) -> Value {
    let mut reference = json!({
        "kind": "knowledge",
        "id": knowledge_id.to_string(),
        "revision": revision.to_string(),
    });
    if let Some(project_id) = project_id {
        reference["project_id"] = json!(project_id.to_string());
    }
    let mut item = json!({
        "ref": reference,
        "current": current,
        "required": required,
        "version_id": version_id.to_string(),
    });
    if !title.is_empty() {
        item["title"] = json!(title);
    }
    if let Some(content) = content.filter(|text| !text.is_empty()) {
        item["text"] = json!(content);
    }
    item
}

impl KnowledgeStore for KnowledgeAdapter {
    async fn create_knowledge(&self, command: CreateKnowledge) -> Result<TaskOutcome, TaskFailure> {
        let text = checked_text(&command.text)?;
        let kind = kinds::parse_kind(&command.kind).ok_or(TaskFailure::InvalidRequest)?;
        let sources = source_uris(&command.text.sources)?;
        if command.related.len() > 100 {
            return Err(TaskFailure::InvalidRequest);
        }
        let project_id = command.project_id.map(task::uuid_of);
        let artifact_id = command.artifact_version_id.map(task::uuid_of);
        if kind == "artifact" && artifact_id.is_none() && text.body.is_none() {
            return Err(TaskFailure::InvalidRequest);
        }
        if kind != "artifact" && text.body.is_none() {
            return Err(TaskFailure::InvalidRequest);
        }
        let workspace_id = task::uuid_of(command.workspace_id);
        let operation_id = task::uuid_of(command.operation_id);
        let mut related: Vec<String> = command
            .related
            .iter()
            .map(|item| format!("{}:{}", item.kind, task::uuid_of(item.id)))
            .collect();
        related.sort();
        let digest = task::fingerprint(
            OperationKind::CreateKnowledge.as_str(),
            &json!({
                "artifact_version_id": artifact_id.map(|id| id.to_string()),
                "body": text.body,
                "kind": kind,
                "project_id": project_id.map(|id| id.to_string()),
                "reason": text.reason,
                "related": related,
                "sources": sources,
                "title": text.title,
            }),
        )?;
        let (mut tx, access, at, _) =
            task::begin(&self.pool, &command.proof, workspace_id, true).await?;
        if let Some(prior) = mutate::replay_authorized(
            &mut tx,
            &access,
            workspace_id,
            operation_id,
            &digest,
            at,
            Action::KnowledgeRead,
        )
        .await?
        {
            tx.commit().await.map_err(task::unavailable)?;
            return Ok(prior);
        }
        let gate = require_write(&mut tx, &access, workspace_id, project_id, at).await?;
        if let Some(artifact_id) = artifact_id {
            confirm_artifact(
                &mut tx,
                &access,
                workspace_id,
                artifact_id,
                project_id,
                true,
                at,
            )
            .await?;
        }
        for item in &command.related {
            confirm_related(
                &mut tx,
                &access,
                workspace_id,
                &item.kind,
                task::uuid_of(item.id),
                at,
            )
            .await?;
        }
        let knowledge_id = Uuid::new_v4();
        let version_id = Uuid::new_v4();
        let stored_sources = json!({"reason": text.reason, "uris": sources});
        sqlx::query(
            "INSERT INTO aw.knowledge_items (
                workspace_id, knowledge_id, project_id, created_by_principal_id, kind, revision, created_at
             ) VALUES ($1,$2,$3,$4,$5,1,$6)",
        )
        .bind(workspace_id)
        .bind(knowledge_id)
        .bind(project_id)
        .bind(access.principal_id)
        .bind(kind)
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        sqlx::query(
            "INSERT INTO aw.workspace_objects (workspace_id, object_id, object_type, project_id)
             VALUES ($1, $2, 'knowledge', $3)",
        )
        .bind(workspace_id)
        .bind(knowledge_id)
        .bind(project_id)
        .execute(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        insert_version(
            &mut tx,
            workspace_id,
            version_id,
            knowledge_id,
            1,
            &text.title,
            text.body.as_deref(),
            &stored_sources,
            artifact_id,
            access.principal_id,
            "draft",
            at,
        )
        .await?;
        for item in &command.related {
            link_related(
                &mut tx,
                workspace_id,
                version_id,
                &item.kind,
                task::uuid_of(item.id),
            )
            .await?;
        }
        let _ = gate;
        let body = load_document(&mut tx, workspace_id, version_id).await?;
        mutate::commit(
            tx,
            &access,
            workspace_id,
            operation_id,
            Mutation {
                kind: OperationKind::CreateKnowledge,
                fingerprint: &digest,
                target_type: "knowledge",
                target_id: knowledge_id,
                project_id,
                status: 201,
                body,
                succeeded: true,
                action: "knowledge.publish",
                version: 1,
                reason: Some(text.reason.as_str()),
                event_type: project_id.map(|_| "knowledge.changed"),
                change: "created",
            },
            at,
        )
        .await
    }

    async fn revise_knowledge(&self, command: ReviseKnowledge) -> Result<TaskOutcome, TaskFailure> {
        if command.expected_revision < 1 {
            return Err(TaskFailure::InvalidRequest);
        }
        let text = command.text.as_ref().map(checked_text).transpose()?;
        let sources = command
            .text
            .as_ref()
            .map(|item| source_uris(&item.sources))
            .transpose()?;
        let workspace_id = task::uuid_of(command.workspace_id);
        let knowledge_id = task::uuid_of(command.knowledge_id);
        let operation_id = task::uuid_of(command.operation_id);
        let digest = task::fingerprint(
            OperationKind::ReviseKnowledge.as_str(),
            &json!({
                "artifact_version_id": command.artifact_version_id.map(|id| task::uuid_of(id).to_string()),
                "body": text.as_ref().and_then(|item| item.body.clone()),
                "expected_revision": command.expected_revision,
                "knowledge_id": knowledge_id.to_string(),
                "reason": text.as_ref().map(|item| item.reason.clone()),
                "sources": sources,
                "title": text.as_ref().map(|item| item.title.clone()),
            }),
        )?;
        let (mut tx, access, at, _) =
            task::begin(&self.pool, &command.proof, workspace_id, true).await?;
        if let Some(prior) = mutate::replay_authorized(
            &mut tx,
            &access,
            workspace_id,
            operation_id,
            &digest,
            at,
            Action::KnowledgeRead,
        )
        .await?
        {
            tx.commit().await.map_err(task::unavailable)?;
            return Ok(prior);
        }
        let item = lock_item(&mut tx, workspace_id, knowledge_id).await?;
        require_write(&mut tx, &access, workspace_id, item.project_id, at).await?;
        if item.revision != command.expected_revision {
            return reject(
                tx,
                &access,
                workspace_id,
                operation_id,
                &digest,
                knowledge_id,
                item,
                TaskFailure::Conflict(TaskConflict::Revision),
                "knowledge.publish",
                at,
            )
            .await;
        }
        let previous = latest_version(&mut tx, workspace_id, knowledge_id).await?;
        let (title, body, stored_sources, artifact_id) = if let Some(text) = text {
            let artifact_id = match command.artifact_version_id {
                Some(id) => Some(task::uuid_of(id)),
                None => previous.artifact_version_id,
            };
            if let Some(artifact_id) = artifact_id {
                confirm_artifact(
                    &mut tx,
                    &access,
                    workspace_id,
                    artifact_id,
                    item.project_id,
                    command.artifact_version_id.is_some(),
                    at,
                )
                .await?;
            }
            if item.kind != "artifact" && text.body.is_none() && previous.content.is_none() {
                return Err(TaskFailure::InvalidRequest);
            }
            (
                text.title,
                text.body.or(previous.content),
                json!({"reason": text.reason, "uris": sources.unwrap_or_default()}),
                artifact_id,
            )
        } else {
            (
                previous.title,
                previous.content,
                previous.sources,
                previous.artifact_version_id,
            )
        };
        let version_id = Uuid::new_v4();
        let next = previous.version + 1;
        insert_version(
            &mut tx,
            workspace_id,
            version_id,
            knowledge_id,
            next,
            &title,
            body.as_deref(),
            &stored_sources,
            artifact_id,
            access.principal_id,
            "draft",
            at,
        )
        .await?;
        let revision = bump_item(&mut tx, workspace_id, knowledge_id).await?;
        let document = load_document(&mut tx, workspace_id, version_id).await?;
        mutate::commit(
            tx,
            &access,
            workspace_id,
            operation_id,
            Mutation {
                kind: OperationKind::ReviseKnowledge,
                fingerprint: &digest,
                target_type: "knowledge",
                target_id: knowledge_id,
                project_id: item.project_id,
                status: 201,
                body: document,
                succeeded: true,
                action: "knowledge.publish",
                version: revision,
                reason: None,
                event_type: item.project_id.map(|_| "knowledge.changed"),
                change: "created",
            },
            at,
        )
        .await
    }

    async fn promote_knowledge(
        &self,
        command: KnowledgeTransition,
    ) -> Result<TaskOutcome, TaskFailure> {
        transition(
            self,
            command,
            "draft",
            "proposed",
            OperationKind::PromoteKnowledge,
            "knowledge.publish",
            "updated",
        )
        .await
    }

    async fn approve_knowledge(
        &self,
        command: KnowledgeTransition,
    ) -> Result<TaskOutcome, TaskFailure> {
        let workspace_id = task::uuid_of(command.workspace_id);
        let knowledge_id = task::uuid_of(command.knowledge_id);
        let version_id = task::uuid_of(command.knowledge_version_id);
        let operation_id = task::uuid_of(command.operation_id);
        checked_reason(&command.reason)?;
        if command.expected_revision < 1 {
            return Err(TaskFailure::InvalidRequest);
        }
        let digest = transition_digest(OperationKind::ApproveKnowledge, &command)?;
        let (mut tx, access, at, _) =
            task::begin(&self.pool, &command.proof, workspace_id, true).await?;
        if let Some(prior) = mutate::replay_authorized(
            &mut tx,
            &access,
            workspace_id,
            operation_id,
            &digest,
            at,
            Action::KnowledgeRead,
        )
        .await?
        {
            tx.commit().await.map_err(task::unavailable)?;
            return Ok(prior);
        }
        let item = lock_item(&mut tx, workspace_id, knowledge_id).await?;
        require_action(
            &mut tx,
            &access,
            workspace_id,
            item.project_id,
            Action::KnowledgeApprove,
            at,
        )
        .await?;
        if item.revision != command.expected_revision {
            return reject(
                tx,
                &access,
                workspace_id,
                operation_id,
                &digest,
                knowledge_id,
                item,
                TaskFailure::Conflict(TaskConflict::Revision),
                "knowledge.approve",
                at,
            )
            .await;
        }
        let version = lock_version(&mut tx, workspace_id, knowledge_id, version_id).await?;
        if version.state != "proposed" {
            return reject(
                tx,
                &access,
                workspace_id,
                operation_id,
                &digest,
                knowledge_id,
                item,
                TaskFailure::Conflict(TaskConflict::InvalidTransition),
                "knowledge.approve",
                at,
            )
            .await;
        }
        independent(&access, &item.kind, version.author_id)?;
        supersede_active(
            &mut tx,
            workspace_id,
            knowledge_id,
            version_id,
            &command.reason,
        )
        .await?;
        sqlx::query(
            "UPDATE aw.knowledge_versions
             SET state = 'active', approved_by_principal_id = $3, approved_at = $4
             WHERE workspace_id = $1 AND knowledge_version_id = $2",
        )
        .bind(workspace_id)
        .bind(version_id)
        .bind(access.principal_id)
        .bind(at)
        .execute(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        let revision = bump_item(&mut tx, workspace_id, knowledge_id).await?;
        let document = load_document(&mut tx, workspace_id, version_id).await?;
        mutate::commit(
            tx,
            &access,
            workspace_id,
            operation_id,
            Mutation {
                kind: OperationKind::ApproveKnowledge,
                fingerprint: &digest,
                target_type: "knowledge",
                target_id: knowledge_id,
                project_id: item.project_id,
                status: 200,
                body: document,
                succeeded: true,
                action: "knowledge.approve",
                version: revision,
                reason: Some(command.reason.as_str()),
                event_type: item.project_id.map(|_| {
                    if item.kind == "decision" {
                        "decision.superseded"
                    } else {
                        "knowledge.changed"
                    }
                }),
                change: "updated",
            },
            at,
        )
        .await
    }

    async fn reject_knowledge(
        &self,
        command: KnowledgeTransition,
    ) -> Result<TaskOutcome, TaskFailure> {
        let workspace_id = task::uuid_of(command.workspace_id);
        let knowledge_id = task::uuid_of(command.knowledge_id);
        let version_id = task::uuid_of(command.knowledge_version_id);
        let operation_id = task::uuid_of(command.operation_id);
        checked_reason(&command.reason)?;
        let digest = transition_digest(OperationKind::RejectKnowledge, &command)?;
        let (mut tx, access, at, _) =
            task::begin(&self.pool, &command.proof, workspace_id, true).await?;
        if let Some(prior) = mutate::replay_authorized(
            &mut tx,
            &access,
            workspace_id,
            operation_id,
            &digest,
            at,
            Action::KnowledgeRead,
        )
        .await?
        {
            tx.commit().await.map_err(task::unavailable)?;
            return Ok(prior);
        }
        let item = lock_item(&mut tx, workspace_id, knowledge_id).await?;
        require_action(
            &mut tx,
            &access,
            workspace_id,
            item.project_id,
            Action::KnowledgeApprove,
            at,
        )
        .await?;
        if item.revision != command.expected_revision {
            return reject(
                tx,
                &access,
                workspace_id,
                operation_id,
                &digest,
                knowledge_id,
                item,
                TaskFailure::Conflict(TaskConflict::Revision),
                "knowledge.approve",
                at,
            )
            .await;
        }
        let version = lock_version(&mut tx, workspace_id, knowledge_id, version_id).await?;
        if version.state != "proposed" {
            return reject(
                tx,
                &access,
                workspace_id,
                operation_id,
                &digest,
                knowledge_id,
                item,
                TaskFailure::Conflict(TaskConflict::InvalidTransition),
                "knowledge.approve",
                at,
            )
            .await;
        }
        sqlx::query(
            "UPDATE aw.knowledge_versions SET state = 'rejected', disposition_reason = $3
             WHERE workspace_id = $1 AND knowledge_version_id = $2",
        )
        .bind(workspace_id)
        .bind(version_id)
        .bind(&command.reason)
        .execute(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        let revision = bump_item(&mut tx, workspace_id, knowledge_id).await?;
        let document = load_document(&mut tx, workspace_id, version_id).await?;
        mutate::commit(
            tx,
            &access,
            workspace_id,
            operation_id,
            Mutation {
                kind: OperationKind::RejectKnowledge,
                fingerprint: &digest,
                target_type: "knowledge",
                target_id: knowledge_id,
                project_id: item.project_id,
                status: 200,
                body: document,
                succeeded: true,
                action: "knowledge.approve",
                version: revision,
                reason: Some(command.reason.as_str()),
                event_type: item.project_id.map(|_| "knowledge.changed"),
                change: "updated",
            },
            at,
        )
        .await
    }

    async fn supersede_knowledge(
        &self,
        command: SupersedeKnowledge,
    ) -> Result<TaskOutcome, TaskFailure> {
        checked_reason(&command.reason)?;
        if command.expected_revision < 1 || command.expected_replacement_revision < 1 {
            return Err(TaskFailure::InvalidRequest);
        }
        let workspace_id = task::uuid_of(command.workspace_id);
        let knowledge_id = task::uuid_of(command.knowledge_id);
        let version_id = task::uuid_of(command.knowledge_version_id);
        let replacement_knowledge = task::uuid_of(command.replacement_knowledge_id);
        let replacement_version = task::uuid_of(command.replacement_version_id);
        let operation_id = task::uuid_of(command.operation_id);
        if version_id == replacement_version {
            return Err(TaskFailure::InvalidRequest);
        }
        let digest = task::fingerprint(
            OperationKind::SupersedeKnowledge.as_str(),
            &json!({
                "expected_replacement_revision": command.expected_replacement_revision,
                "expected_revision": command.expected_revision,
                "knowledge_id": knowledge_id.to_string(),
                "knowledge_version_id": version_id.to_string(),
                "reason": command.reason,
                "replacement_knowledge_id": replacement_knowledge.to_string(),
                "replacement_version_id": replacement_version.to_string(),
            }),
        )?;
        let (mut tx, access, at, _) =
            task::begin(&self.pool, &command.proof, workspace_id, true).await?;
        if let Some(prior) = mutate::replay_authorized(
            &mut tx,
            &access,
            workspace_id,
            operation_id,
            &digest,
            at,
            Action::KnowledgeRead,
        )
        .await?
        {
            tx.commit().await.map_err(task::unavailable)?;
            return Ok(prior);
        }
        let first = knowledge_id.min(replacement_knowledge);
        let second = knowledge_id.max(replacement_knowledge);
        let first_item = lock_item(&mut tx, workspace_id, first).await?;
        let second_item = if first == second {
            first_item.clone_header()
        } else {
            lock_item(&mut tx, workspace_id, second).await?
        };
        let item = if knowledge_id == first {
            &first_item
        } else {
            &second_item
        };
        let replacement_item = if replacement_knowledge == first {
            &first_item
        } else {
            &second_item
        };
        require_action(
            &mut tx,
            &access,
            workspace_id,
            item.project_id,
            Action::KnowledgeApprove,
            at,
        )
        .await?;
        require_action(
            &mut tx,
            &access,
            workspace_id,
            replacement_item.project_id,
            Action::KnowledgeApprove,
            at,
        )
        .await?;
        if item.revision != command.expected_revision
            || replacement_item.revision != command.expected_replacement_revision
        {
            return reject(
                tx,
                &access,
                workspace_id,
                operation_id,
                &digest,
                knowledge_id,
                item.clone_header(),
                TaskFailure::Conflict(TaskConflict::Revision),
                "knowledge.approve",
                at,
            )
            .await;
        }
        let current = lock_version(&mut tx, workspace_id, knowledge_id, version_id).await?;
        if current.state != "active" {
            return reject(
                tx,
                &access,
                workspace_id,
                operation_id,
                &digest,
                knowledge_id,
                item.clone_header(),
                TaskFailure::Conflict(TaskConflict::InvalidTransition),
                "knowledge.approve",
                at,
            )
            .await;
        }
        let replacement = lock_version(
            &mut tx,
            workspace_id,
            replacement_knowledge,
            replacement_version,
        )
        .await?;
        if !matches!(replacement.state.as_str(), "proposed" | "active") {
            return reject(
                tx,
                &access,
                workspace_id,
                operation_id,
                &digest,
                knowledge_id,
                item.clone_header(),
                TaskFailure::Conflict(TaskConflict::InvalidTransition),
                "knowledge.approve",
                at,
            )
            .await;
        }
        if cycle(&mut tx, workspace_id, version_id, replacement_version).await? {
            return reject(
                tx,
                &access,
                workspace_id,
                operation_id,
                &digest,
                knowledge_id,
                item.clone_header(),
                TaskFailure::Conflict(TaskConflict::InvalidTransition),
                "knowledge.approve",
                at,
            )
            .await;
        }
        if replacement.state == "proposed" {
            independent(&access, &replacement_item.kind, replacement.author_id)?;
            sqlx::query(
                "UPDATE aw.knowledge_versions
                 SET state = 'active', approved_by_principal_id = $3, approved_at = $4
                 WHERE workspace_id = $1 AND knowledge_version_id = $2",
            )
            .bind(workspace_id)
            .bind(replacement_version)
            .bind(access.principal_id)
            .bind(at)
            .execute(&mut *tx)
            .await
            .map_err(task::unavailable)?;
        }
        sqlx::query(
            "UPDATE aw.knowledge_versions
             SET state = 'superseded', replaced_by_knowledge_version_id = $3, disposition_reason = $4
             WHERE workspace_id = $1 AND knowledge_version_id = $2",
        )
        .bind(workspace_id)
        .bind(version_id)
        .bind(replacement_version)
        .bind(&command.reason)
        .execute(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        let revision = bump_item(&mut tx, workspace_id, knowledge_id).await?;
        if knowledge_id != replacement_knowledge {
            bump_item(&mut tx, workspace_id, replacement_knowledge).await?;
        }
        let document = load_document(&mut tx, workspace_id, version_id).await?;
        mutate::commit(
            tx,
            &access,
            workspace_id,
            operation_id,
            Mutation {
                kind: OperationKind::SupersedeKnowledge,
                fingerprint: &digest,
                target_type: "knowledge",
                target_id: knowledge_id,
                project_id: item.project_id,
                status: 200,
                body: document,
                succeeded: true,
                action: "knowledge.approve",
                version: revision,
                reason: Some(command.reason.as_str()),
                event_type: item.project_id.map(|_| {
                    if item.kind == "decision" {
                        "decision.superseded"
                    } else {
                        "knowledge.changed"
                    }
                }),
                change: "invalidated",
            },
            at,
        )
        .await
    }

    async fn read_knowledge(&self, command: ReadKnowledge) -> Result<TaskOutcome, TaskFailure> {
        let workspace_id = task::uuid_of(command.workspace_id);
        let knowledge_id = task::uuid_of(command.knowledge_id);
        let (mut tx, access, at, _) =
            task::begin(&self.pool, &command.proof, workspace_id, false).await?;
        let version = if let Some(version_id) = command.knowledge_version_id {
            match lock_version_read(
                &mut tx,
                workspace_id,
                knowledge_id,
                task::uuid_of(version_id),
            )
            .await?
            {
                Some(version) => version,
                None => return Err(TaskFailure::NotFound),
            }
        } else {
            match current_version(&mut tx, workspace_id, knowledge_id).await? {
                Some(version) => version,
                None => return Err(TaskFailure::NotFound),
            }
        };
        if version.archived {
            return Err(TaskFailure::NotFound);
        }
        task::apply_gate(see(&mut tx, &access, workspace_id, version.project_id, at).await?)?;
        let body = document(&mut tx, workspace_id, &version).await?;
        let body_json = serde_json::to_string(&body).map_err(|_| TaskFailure::Unavailable)?;
        tx.commit().await.map_err(task::unavailable)?;
        Ok(TaskOutcome {
            status: 200,
            body_json,
            replay: false,
        })
    }
}

async fn transition(
    adapter: &KnowledgeAdapter,
    command: KnowledgeTransition,
    from: &str,
    to: &str,
    kind: OperationKind,
    action: &str,
    change: &str,
) -> Result<TaskOutcome, TaskFailure> {
    checked_reason(&command.reason)?;
    if command.expected_revision < 1 {
        return Err(TaskFailure::InvalidRequest);
    }
    let workspace_id = task::uuid_of(command.workspace_id);
    let knowledge_id = task::uuid_of(command.knowledge_id);
    let version_id = task::uuid_of(command.knowledge_version_id);
    let operation_id = task::uuid_of(command.operation_id);
    let digest = transition_digest(kind, &command)?;
    let (mut tx, access, at, _) =
        task::begin(&adapter.pool, &command.proof, workspace_id, true).await?;
    if let Some(prior) = mutate::replay_authorized(
        &mut tx,
        &access,
        workspace_id,
        operation_id,
        &digest,
        at,
        Action::KnowledgeRead,
    )
    .await?
    {
        tx.commit().await.map_err(task::unavailable)?;
        return Ok(prior);
    }
    let item = lock_item(&mut tx, workspace_id, knowledge_id).await?;
    require_write(&mut tx, &access, workspace_id, item.project_id, at).await?;
    if item.revision != command.expected_revision {
        return reject(
            tx,
            &access,
            workspace_id,
            operation_id,
            &digest,
            knowledge_id,
            item,
            TaskFailure::Conflict(TaskConflict::Revision),
            action,
            at,
        )
        .await;
    }
    let version = lock_version(&mut tx, workspace_id, knowledge_id, version_id).await?;
    if version.state != from {
        return reject(
            tx,
            &access,
            workspace_id,
            operation_id,
            &digest,
            knowledge_id,
            item,
            TaskFailure::Conflict(TaskConflict::InvalidTransition),
            action,
            at,
        )
        .await;
    }
    sqlx::query(
        "UPDATE aw.knowledge_versions SET state = $3 WHERE workspace_id = $1 AND knowledge_version_id = $2",
    )
    .bind(workspace_id)
    .bind(version_id)
    .bind(to)
    .execute(&mut *tx)
    .await
    .map_err(task::unavailable)?;
    let revision = bump_item(&mut tx, workspace_id, knowledge_id).await?;
    let document = load_document(&mut tx, workspace_id, version_id).await?;
    mutate::commit(
        tx,
        &access,
        workspace_id,
        operation_id,
        Mutation {
            kind,
            fingerprint: &digest,
            target_type: "knowledge",
            target_id: knowledge_id,
            project_id: item.project_id,
            status: 200,
            body: document,
            succeeded: true,
            action,
            version: revision,
            reason: Some(command.reason.as_str()),
            event_type: item.project_id.map(|_| "knowledge.changed"),
            change,
        },
        at,
    )
    .await
}

fn transition_digest(
    kind: OperationKind,
    command: &KnowledgeTransition,
) -> Result<[u8; 32], TaskFailure> {
    task::fingerprint(
        kind.as_str(),
        &json!({
            "expected_revision": command.expected_revision,
            "knowledge_id": task::uuid_of(command.knowledge_id).to_string(),
            "knowledge_version_id": task::uuid_of(command.knowledge_version_id).to_string(),
            "reason": command.reason,
        }),
    )
}

#[allow(clippy::too_many_arguments)]
async fn reject(
    tx: Transaction<'_, Postgres>,
    access: &Access,
    workspace_id: Uuid,
    operation_id: Uuid,
    digest: &[u8],
    knowledge_id: Uuid,
    item: Item,
    failure: TaskFailure,
    action: &str,
    at: OffsetDateTime,
) -> Result<TaskOutcome, TaskFailure> {
    mutate::commit(
        tx,
        access,
        workspace_id,
        operation_id,
        Mutation {
            kind: OperationKind::PromoteKnowledge,
            fingerprint: digest,
            target_type: "knowledge",
            target_id: knowledge_id,
            project_id: item.project_id,
            status: failure.status(),
            body: task::failure_body(failure),
            succeeded: false,
            action,
            version: item.revision,
            reason: None,
            event_type: None,
            change: "updated",
        },
        at,
    )
    .await
}

impl Item {
    fn clone_header(&self) -> Self {
        Self {
            project_id: self.project_id,
            kind: self.kind.clone(),
            revision: self.revision,
            archived: self.archived,
        }
    }
}

async fn lock_item(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    knowledge_id: Uuid,
) -> Result<Item, TaskFailure> {
    let row = sqlx::query(
        "SELECT project_id, kind, revision, archived_at IS NOT NULL
         FROM aw.knowledge_items WHERE workspace_id = $1 AND knowledge_id = $2 FOR UPDATE",
    )
    .bind(workspace_id)
    .bind(knowledge_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(task::unavailable)?;
    let Some(row) = row else {
        return Err(TaskFailure::NotFound);
    };
    let item = Item {
        project_id: row.try_get(0).map_err(task::unavailable)?,
        kind: row.try_get(1).map_err(task::unavailable)?,
        revision: row.try_get(2).map_err(task::unavailable)?,
        archived: row.try_get(3).map_err(task::unavailable)?,
    };
    if item.archived {
        return Err(TaskFailure::NotFound);
    }
    Ok(item)
}

async fn lock_version(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    knowledge_id: Uuid,
    version_id: Uuid,
) -> Result<Version, TaskFailure> {
    match lock_version_read(tx, workspace_id, knowledge_id, version_id).await? {
        Some(version) => Ok(version),
        None => Err(TaskFailure::NotFound),
    }
}

async fn lock_version_read(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    knowledge_id: Uuid,
    version_id: Uuid,
) -> Result<Option<Version>, TaskFailure> {
    let row = sqlx::query(
        "SELECT v.knowledge_id, v.knowledge_version_id, v.version, i.revision, i.kind, v.state,
                v.title, v.content, v.sources, i.project_id, v.author_principal_id, v.created_at,
                v.replaced_by_knowledge_version_id, v.disposition_reason, v.artifact_version_id,
                i.archived_at IS NOT NULL
         FROM aw.knowledge_versions v
         JOIN aw.knowledge_items i ON i.workspace_id = v.workspace_id AND i.knowledge_id = v.knowledge_id
         WHERE v.workspace_id = $1 AND v.knowledge_id = $2 AND v.knowledge_version_id = $3
         FOR SHARE",
    )
    .bind(workspace_id)
    .bind(knowledge_id)
    .bind(version_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(task::unavailable)?;
    row.map(version_from).transpose()
}

async fn current_version(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    knowledge_id: Uuid,
) -> Result<Option<Version>, TaskFailure> {
    let row = sqlx::query(
        "SELECT v.knowledge_id, v.knowledge_version_id, v.version, i.revision, i.kind, v.state,
                v.title, v.content, v.sources, i.project_id, v.author_principal_id, v.created_at,
                v.replaced_by_knowledge_version_id, v.disposition_reason, v.artifact_version_id,
                i.archived_at IS NOT NULL
         FROM aw.knowledge_versions v
         JOIN aw.knowledge_items i ON i.workspace_id = v.workspace_id AND i.knowledge_id = v.knowledge_id
         WHERE v.workspace_id = $1 AND v.knowledge_id = $2
         ORDER BY (v.state = 'active') DESC, v.version DESC
         LIMIT 1",
    )
    .bind(workspace_id)
    .bind(knowledge_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(task::unavailable)?;
    row.map(version_from).transpose()
}

async fn latest_version(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    knowledge_id: Uuid,
) -> Result<Version, TaskFailure> {
    let row = sqlx::query(
        "SELECT v.knowledge_id, v.knowledge_version_id, v.version, i.revision, i.kind, v.state,
                v.title, v.content, v.sources, i.project_id, v.author_principal_id, v.created_at,
                v.replaced_by_knowledge_version_id, v.disposition_reason, v.artifact_version_id,
                i.archived_at IS NOT NULL
         FROM aw.knowledge_versions v
         JOIN aw.knowledge_items i ON i.workspace_id = v.workspace_id AND i.knowledge_id = v.knowledge_id
         WHERE v.workspace_id = $1 AND v.knowledge_id = $2
         ORDER BY v.version DESC LIMIT 1 FOR UPDATE OF v",
    )
    .bind(workspace_id)
    .bind(knowledge_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(task::unavailable)?;
    match row {
        Some(row) => version_from(row),
        None => Err(TaskFailure::NotFound),
    }
}

fn version_from(row: sqlx::postgres::PgRow) -> Result<Version, TaskFailure> {
    Ok(Version {
        knowledge_id: row.try_get(0).map_err(task::unavailable)?,
        version_id: row.try_get(1).map_err(task::unavailable)?,
        version: row.try_get(2).map_err(task::unavailable)?,
        item_revision: row.try_get(3).map_err(task::unavailable)?,
        kind: row.try_get(4).map_err(task::unavailable)?,
        state: row.try_get(5).map_err(task::unavailable)?,
        title: row.try_get(6).map_err(task::unavailable)?,
        content: row.try_get(7).map_err(task::unavailable)?,
        sources: row.try_get(8).map_err(task::unavailable)?,
        project_id: row.try_get(9).map_err(task::unavailable)?,
        author_id: row.try_get(10).map_err(task::unavailable)?,
        created_at: row.try_get(11).map_err(task::unavailable)?,
        replaced_by: row.try_get(12).map_err(task::unavailable)?,
        disposition: row.try_get(13).map_err(task::unavailable)?,
        artifact_version_id: row.try_get(14).map_err(task::unavailable)?,
        archived: row.try_get(15).map_err(task::unavailable)?,
    })
}

#[allow(clippy::too_many_arguments)]
async fn insert_version(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    version_id: Uuid,
    knowledge_id: Uuid,
    version: i64,
    title: &str,
    content: Option<&str>,
    sources: &Value,
    artifact_version_id: Option<Uuid>,
    author: Uuid,
    state: &str,
    at: OffsetDateTime,
) -> Result<(), TaskFailure> {
    sqlx::query(
        "INSERT INTO aw.knowledge_versions (
            workspace_id, knowledge_version_id, knowledge_id, version, title, content, sources,
            artifact_version_id, author_principal_id, state, created_at
         ) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11)",
    )
    .bind(workspace_id)
    .bind(version_id)
    .bind(knowledge_id)
    .bind(version)
    .bind(title)
    .bind(content)
    .bind(sources)
    .bind(artifact_version_id)
    .bind(author)
    .bind(state)
    .bind(at)
    .execute(&mut **tx)
    .await
    .map_err(task::unavailable)?;
    Ok(())
}

async fn bump_item(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    knowledge_id: Uuid,
) -> Result<i64, TaskFailure> {
    sqlx::query_scalar(
        "UPDATE aw.knowledge_items SET revision = revision + 1
         WHERE workspace_id = $1 AND knowledge_id = $2 RETURNING revision",
    )
    .bind(workspace_id)
    .bind(knowledge_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(task::unavailable)
}

async fn supersede_active(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    knowledge_id: Uuid,
    replacement: Uuid,
    reason: &str,
) -> Result<(), TaskFailure> {
    sqlx::query(
        "UPDATE aw.knowledge_versions
         SET state = 'superseded', replaced_by_knowledge_version_id = $3, disposition_reason = $4
         WHERE workspace_id = $1 AND knowledge_id = $2 AND state = 'active'",
    )
    .bind(workspace_id)
    .bind(knowledge_id)
    .bind(replacement)
    .bind(reason)
    .execute(&mut **tx)
    .await
    .map_err(task::unavailable)?;
    Ok(())
}

async fn cycle(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    origin: Uuid,
    start: Uuid,
) -> Result<bool, TaskFailure> {
    let mut cursor = Some(start);
    for _ in 0..64 {
        let Some(id) = cursor else {
            return Ok(false);
        };
        if id == origin {
            return Ok(true);
        }
        cursor = sqlx::query_scalar(
            "SELECT replaced_by_knowledge_version_id FROM aw.knowledge_versions
             WHERE workspace_id = $1 AND knowledge_version_id = $2",
        )
        .bind(workspace_id)
        .bind(id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(task::unavailable)?
        .flatten();
    }
    Ok(true)
}

async fn load_document(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    version_id: Uuid,
) -> Result<Value, TaskFailure> {
    let row = sqlx::query(
        "SELECT v.knowledge_id, v.knowledge_version_id, v.version, i.revision, i.kind, v.state,
                v.title, v.content, v.sources, i.project_id, v.author_principal_id, v.created_at,
                v.replaced_by_knowledge_version_id, v.disposition_reason, v.artifact_version_id,
                i.archived_at IS NOT NULL
         FROM aw.knowledge_versions v
         JOIN aw.knowledge_items i ON i.workspace_id = v.workspace_id AND i.knowledge_id = v.knowledge_id
         WHERE v.workspace_id = $1 AND v.knowledge_version_id = $2",
    )
    .bind(workspace_id)
    .bind(version_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(task::unavailable)?;
    let version = version_from(row)?;
    document(tx, workspace_id, &version).await
}

async fn document(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    version: &Version,
) -> Result<Value, TaskFailure> {
    let reason = version
        .sources
        .get("reason")
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
        .ok_or(TaskFailure::Unavailable)?;
    let author = author_json(tx, workspace_id, version.author_id).await?;
    let mut body = json!({
        "knowledge_id": version.knowledge_id.to_string(),
        "knowledge_version_id": version.version_id.to_string(),
        "revision": version.item_revision.to_string(),
        "kind": version.kind,
        "status": version.state,
        "title": version.title,
        "reason": reason,
        "author": author,
        "created_at": task::format_ts(version.created_at),
        "current": version.state == "active",
    });
    if let Some(project_id) = version.project_id {
        body["project_id"] = json!(project_id.to_string());
    }
    if let Some(text) = version.content.as_ref().filter(|text| !text.is_empty()) {
        body["body"] = json!(text);
    }
    if let Some(replaced) = version.replaced_by {
        body["replaced_by"] = json!(replaced.to_string());
    }
    if let Some(text) = version.disposition.as_ref().filter(|text| !text.is_empty()) {
        body["supersession_reason"] = json!(text);
    }
    if let Some(uris) = version
        .sources
        .get("uris")
        .filter(|value| value.as_array().is_some_and(|items| !items.is_empty()))
    {
        body["sources"] = uris.clone();
    }
    let _ = version.artifact_version_id;
    Ok(body)
}

async fn author_json(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    principal_id: Uuid,
) -> Result<Value, TaskFailure> {
    let row: Option<(String, Option<Uuid>)> = sqlx::query_as(
        "SELECT kind, owner_principal_id FROM aw.principals WHERE workspace_id = $1 AND principal_id = $2",
    )
    .bind(workspace_id)
    .bind(principal_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(task::unavailable)?;
    let Some((kind, owner)) = row else {
        return Err(TaskFailure::Unavailable);
    };
    let mut author = json!({"principal_id": principal_id.to_string(), "kind": kind});
    if let Some(owner) = owner {
        author["owner_id"] = json!(owner.to_string());
    }
    Ok(author)
}

fn independent(access: &Access, kind: &str, author: Uuid) -> Result<(), TaskFailure> {
    if kinds::requires_independent_human(kind)
        && (access.kind != PrincipalKind::Human || access.principal_id == author)
    {
        return Err(TaskFailure::PermissionDenied);
    }
    Ok(())
}

async fn require_write(
    tx: &mut Transaction<'_, Postgres>,
    access: &Access,
    workspace_id: Uuid,
    project_id: Option<Uuid>,
    at: OffsetDateTime,
) -> Result<Gate, TaskFailure> {
    require_action(
        tx,
        access,
        workspace_id,
        project_id,
        Action::KnowledgePublish,
        at,
    )
    .await
}

async fn require_action(
    tx: &mut Transaction<'_, Postgres>,
    access: &Access,
    workspace_id: Uuid,
    project_id: Option<Uuid>,
    action: Action,
    at: OffsetDateTime,
) -> Result<Gate, TaskFailure> {
    let gate = see_action(tx, access, workspace_id, project_id, action, at).await?;
    task::apply_gate(gate)?;
    Ok(gate)
}

async fn see(
    tx: &mut Transaction<'_, Postgres>,
    access: &Access,
    workspace_id: Uuid,
    project_id: Option<Uuid>,
    at: OffsetDateTime,
) -> Result<Gate, TaskFailure> {
    see_action(
        tx,
        access,
        workspace_id,
        project_id,
        Action::KnowledgeRead,
        at,
    )
    .await
}

async fn see_action(
    tx: &mut Transaction<'_, Postgres>,
    access: &Access,
    workspace_id: Uuid,
    project_id: Option<Uuid>,
    action: Action,
    at: OffsetDateTime,
) -> Result<Gate, TaskFailure> {
    task::disclosure::gate_scope(tx, access, workspace_id, project_id, action, at).await
}

/// `requested` marks a link named by the request. A link kept from the previous version
/// outlives the archiving of its artifact, or the knowledge could not be revised again.
async fn confirm_artifact(
    tx: &mut Transaction<'_, Postgres>,
    access: &Access,
    workspace_id: Uuid,
    artifact_version_id: Uuid,
    knowledge_project: Option<Uuid>,
    requested: bool,
    at: OffsetDateTime,
) -> Result<(), TaskFailure> {
    let row: Option<(Option<Uuid>, bool, bool)> = sqlx::query_as(
        "SELECT a.project_id, v.withdrawn_at IS NOT NULL, a.archived_at IS NOT NULL
         FROM aw.artifact_versions v
         JOIN aw.artifacts a ON a.workspace_id = v.workspace_id AND a.artifact_id = v.artifact_id
         WHERE v.workspace_id = $1 AND v.artifact_version_id = $2",
    )
    .bind(workspace_id)
    .bind(artifact_version_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(task::unavailable)?;
    let Some((project_id, withdrawn, archived)) = row else {
        return Err(TaskFailure::Unprocessable("invalid_reference"));
    };
    if withdrawn || (archived && requested) || project_id != knowledge_project {
        return Err(TaskFailure::Unprocessable("invalid_reference"));
    }
    if see_action(
        tx,
        access,
        workspace_id,
        project_id,
        Action::ArtifactsRead,
        at,
    )
    .await?
        != Gate::Allowed
    {
        return Err(TaskFailure::Unprocessable("invalid_reference"));
    }
    Ok(())
}

async fn confirm_related(
    tx: &mut Transaction<'_, Postgres>,
    access: &Access,
    workspace_id: Uuid,
    kind: &str,
    id: Uuid,
    at: OffsetDateTime,
) -> Result<(), TaskFailure> {
    if kind.len() > 64 || kind.contains('\0') {
        return Err(TaskFailure::InvalidRequest);
    }
    let project: Option<Option<Uuid>> = sqlx::query_scalar(
        "SELECT project_id FROM aw.workspace_objects
         WHERE workspace_id = $1 AND object_id = $2 AND object_type = $3 AND archived_at IS NULL",
    )
    .bind(workspace_id)
    .bind(id)
    .bind(kind)
    .fetch_optional(&mut **tx)
    .await
    .map_err(task::unavailable)?;
    let read_action = match kind {
        "knowledge" => Action::KnowledgeRead,
        "artifact" => Action::ArtifactsRead,
        "task" => Action::TasksRead,
        "project" => Action::ProjectsRead,
        _ => return Err(TaskFailure::Unprocessable("invalid_reference")),
    };
    let Some(project_id) = project else {
        return Err(TaskFailure::Unprocessable("invalid_reference"));
    };
    let scope = if kind == "project" {
        project_id.or(Some(id))
    } else {
        project_id
    };
    if see_action(tx, access, workspace_id, scope, read_action, at).await? != Gate::Allowed {
        return Err(TaskFailure::Unprocessable("invalid_reference"));
    }
    Ok(())
}

async fn link_related(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    version_id: Uuid,
    kind: &str,
    id: Uuid,
) -> Result<(), TaskFailure> {
    sqlx::query(
        "INSERT INTO aw.knowledge_links (workspace_id, knowledge_version_id, target_type, target_id, relation)
         VALUES ($1, $2, $3, $4, 'related')",
    )
    .bind(workspace_id)
    .bind(version_id)
    .bind(kind)
    .bind(id)
    .execute(&mut **tx)
    .await
    .map_err(task::unavailable)?;
    if kind == "task" {
        sqlx::query(
            "INSERT INTO aw.task_knowledge (workspace_id, task_id, knowledge_version_id, required)
             VALUES ($1, $2, $3, false)
             ON CONFLICT DO NOTHING",
        )
        .bind(workspace_id)
        .bind(id)
        .bind(version_id)
        .execute(&mut **tx)
        .await
        .map_err(task::unavailable)?;
    }
    Ok(())
}

struct CheckedText {
    title: String,
    reason: String,
    body: Option<String>,
}

fn checked_text(text: &KnowledgeText) -> Result<CheckedText, TaskFailure> {
    checked_line(&text.title, 200)?;
    checked_line(&text.reason, 1000)?;
    if let Some(body) = &text.body {
        checked_multiline(body, 16_000)?;
    }
    Ok(CheckedText {
        title: text.title.clone(),
        reason: text.reason.clone(),
        body: text.body.clone(),
    })
}

fn checked_reason(value: &str) -> Result<(), TaskFailure> {
    checked_line(value, 1000)
}

fn checked_line(value: &str, max_chars: usize) -> Result<(), TaskFailure> {
    let count = value.chars().count();
    if count == 0
        || count > max_chars
        || value.contains('\0')
        || value.chars().any(char::is_control)
    {
        return Err(TaskFailure::InvalidRequest);
    }
    Ok(())
}

fn checked_multiline(value: &str, max_chars: usize) -> Result<(), TaskFailure> {
    let count = value.chars().count();
    if count == 0
        || count > max_chars
        || value.contains('\0')
        || value
            .chars()
            .any(|char| char.is_control() && !matches!(char, '\n' | '\r' | '\t'))
    {
        return Err(TaskFailure::InvalidRequest);
    }
    Ok(())
}

fn source_uris(values: &[String]) -> Result<Vec<String>, TaskFailure> {
    if values.len() > 100 {
        return Err(TaskFailure::InvalidRequest);
    }
    for value in values {
        if value.len() > 2048 || !value.starts_with("https://") || value.contains('\0') {
            return Err(TaskFailure::InvalidRequest);
        }
    }
    Ok(values.to_vec())
}
