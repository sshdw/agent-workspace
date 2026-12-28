//! Git links, worktree observations, and the external intent ledger.
//! Hub does not open a checkout or call a provider.

use aw_application::{
    git::{
        EvidenceRef, GitStore, ListGitLinks, MarkExternalSubmitted, ReadExternal, ReadGitLink,
        ReconcileExternal, RecordExternalIntent, ReportGitLink, VerifyGitLink,
    },
    operation::OperationKind,
    task::{TaskConflict, TaskFailure, TaskOutcome},
};
use aw_domain::{
    external::{self, StoredState},
    git::{self, LinkDisposition},
    identity::{Action, PrincipalKind},
};
use serde_json::{Value, json};
use sqlx::{PgPool, Postgres, Row, Transaction};
use time::OffsetDateTime;
use uuid::Uuid;

use crate::mutate::{self, Mutation};
use crate::outbox::{self, Audit, Fact, Receipt};
use crate::task::{self, Access};

#[derive(Clone)]
pub struct GitAdapter {
    pool: PgPool,
}

impl GitAdapter {
    pub fn new(pool: PgPool) -> Self {
        Self { pool }
    }
}

fn chars_ok(value: &str, max: usize) -> bool {
    !value.is_empty() && value.chars().count() <= max && !value.contains('\0')
}

fn commit_ok(value: &str) -> bool {
    let bytes = value.as_bytes();
    (bytes.len() == 40 || bytes.len() == 64)
        && bytes
            .iter()
            .all(|byte| byte.is_ascii_hexdigit() && !byte.is_ascii_uppercase())
}

fn https_url(value: &str) -> bool {
    value.starts_with("https://")
        && value.len() <= 2048
        && !value
            .chars()
            .any(|char| char.is_whitespace() || char == '\0')
}

fn evidence_json(items: &[EvidenceRef]) -> Value {
    json!(
        items
            .iter()
            .map(|item| json!({"kind": item.kind, "id": uuid_of(item.id).to_string()}))
            .collect::<Vec<_>>()
    )
}

fn uuid_of(id: [u8; 16]) -> Uuid {
    Uuid::from_bytes(id)
}

fn canonical_branch(value: Option<&str>) -> Option<String> {
    value
        .filter(|branch| branch.starts_with("refs/heads/") && chars_ok(branch, 200))
        .map(str::to_owned)
}

async fn actor(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    principal_id: Uuid,
) -> Result<Value, TaskFailure> {
    let row: Option<(String, Option<Uuid>)> = sqlx::query_as(
        "SELECT kind, owner_principal_id FROM aw.principals
         WHERE workspace_id = $1 AND principal_id = $2",
    )
    .bind(workspace_id)
    .bind(principal_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(task::unavailable)?;
    let Some((kind, owner)) = row else {
        return Ok(Value::Null);
    };
    let mut value = json!({"principal_id": principal_id.to_string(), "kind": kind});
    if let Some(owner) = owner {
        value["owner_id"] = json!(owner.to_string());
    }
    Ok(value)
}

async fn projects_for_repo(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    repository_id: Uuid,
) -> Result<Vec<Uuid>, TaskFailure> {
    sqlx::query_scalar(
        "SELECT project_id FROM aw.project_repositories
         WHERE workspace_id = $1 AND repository_id = $2 AND archived_at IS NULL
         ORDER BY project_id",
    )
    .bind(workspace_id)
    .bind(repository_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(task::unavailable)
}

/// The requested project must already have passed the collection disclosure gate.
pub(crate) async fn repository_page_rows(
    tx: &mut Transaction<'_, Postgres>,
    workspace: Uuid,
    project: Uuid,
    after: Option<Uuid>,
    limit: i64,
) -> Result<Vec<(Uuid, Value)>, TaskFailure> {
    let rows = sqlx::query_as::<_, (Uuid, String, i64, Option<String>)>(
        "SELECT r.repository_id, r.name, pr.revision, r.external_identity
         FROM aw.project_repositories pr
         JOIN aw.repositories r USING (workspace_id, repository_id)
         WHERE pr.workspace_id = $1 AND pr.project_id = $2 AND r.archived_at IS NULL
           AND pr.archived_at IS NULL
           AND char_length(r.name) BETWEEN 1 AND 200
           AND ($3::uuid IS NULL OR pr.repository_id > $3)
         ORDER BY pr.repository_id LIMIT $4",
    )
    .bind(workspace)
    .bind(project)
    .bind(after)
    .bind(limit)
    .fetch_all(&mut **tx)
    .await
    .map_err(task::unavailable)?;
    Ok(rows
        .into_iter()
        .map(|(id, name, revision, remote_url)| {
            let mut body = json!({
                "repository_id": id,
                "project_id": project,
                "name": name,
                "revision": revision.to_string(),
                "status": "active",
            });
            if let Some(remote_url) = remote_url.filter(|url| url.starts_with("https://")) {
                body["remote_url"] = json!(remote_url);
            }
            (id, body)
        })
        .collect())
}

async fn choose_project(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    repository_id: Uuid,
    task_id: Option<Uuid>,
) -> Result<Uuid, TaskFailure> {
    let projects = projects_for_repo(tx, workspace_id, repository_id).await?;
    if projects.is_empty() {
        return Err(TaskFailure::Unprocessable("invalid_reference"));
    }
    if let Some(task_id) = task_id {
        let project: Option<Uuid> = sqlx::query_scalar(
            "SELECT project_id FROM aw.tasks WHERE workspace_id = $1 AND task_id = $2",
        )
        .bind(workspace_id)
        .bind(task_id)
        .fetch_optional(&mut **tx)
        .await
        .map_err(task::unavailable)?;
        let Some(project) = project else {
            return Err(TaskFailure::Unprocessable("invalid_reference"));
        };
        if !projects.contains(&project) {
            return Err(TaskFailure::Unprocessable("invalid_reference"));
        }
        return Ok(project);
    }
    if projects.len() == 1 {
        Ok(projects[0])
    } else {
        Err(TaskFailure::Unprocessable("invalid_reference"))
    }
}

type GitLinkRow = (
    Uuid,
    Uuid,
    Option<Uuid>,
    String,
    Value,
    String,
    OffsetDateTime,
    Option<OffsetDateTime>,
    Uuid,
);

struct LinkView<'a> {
    id: Uuid,
    repository_id: Uuid,
    kind: &'a str,
    state: &'a str,
    reported_by: Value,
    reported_at: OffsetDateTime,
    evidence: &'a Value,
    verified_at: Option<OffsetDateTime>,
    task_id: Option<Uuid>,
}

fn link_body(link: LinkView<'_>) -> Value {
    let LinkView {
        id,
        repository_id,
        kind,
        state,
        reported_by,
        reported_at,
        evidence,
        verified_at,
        task_id,
    } = link;
    let mut body = json!({
        "git_link_id": id.to_string(),
        "repository_id": repository_id.to_string(),
        "kind": kind,
        "revision": git::LINK_REVISION.to_string(),
        "state": state,
        "reported_by": reported_by,
        "reported_at": task::format_ts(reported_at),
    });
    if let Some(url) = evidence.get("url").and_then(Value::as_str) {
        body["url"] = json!(url);
    }
    if let Some(commit) = evidence.get("commit").and_then(Value::as_str) {
        body["commit"] = json!(commit);
    }
    if let Some(branch) = evidence.get("branch").and_then(Value::as_str) {
        body["branch"] = json!(branch);
    }
    if evidence.get("worktree").is_some() {
        body["worktree"] = evidence["worktree"].clone();
    }
    if let Some(task_id) = task_id {
        body["task_id"] = json!(task_id.to_string());
    }
    if let Some(items) = evidence.get("verification") {
        body["evidence"] = items.clone();
    }
    if let Some(verified_at) = verified_at {
        body["verified_at"] = json!(task::format_ts(verified_at));
    }
    body
}

async fn take_replay(
    tx: &mut Transaction<'_, Postgres>,
    access: &Access,
    workspace_id: Uuid,
    operation_id: Uuid,
    fingerprint: &[u8],
    at: OffsetDateTime,
) -> Result<Option<TaskOutcome>, TaskFailure> {
    task::replay(tx, access, workspace_id, operation_id, fingerprint, at).await
}

fn reference_of(command: &ReportGitLink) -> String {
    command
        .url
        .clone()
        .or_else(|| command.commit.clone())
        .or_else(|| command.branch.clone())
        .unwrap_or_else(|| command.summary.clone())
}

fn report_evidence(command: &ReportGitLink) -> Value {
    let mut evidence = json!({"summary": command.summary});
    if let Some(url) = &command.url {
        evidence["url"] = json!(url);
    }
    if let Some(commit) = &command.commit {
        evidence["commit"] = json!(commit);
    }
    if let Some(branch) = &command.branch {
        evidence["branch"] = json!(branch);
    }
    if let Some(worktree_id) = command.worktree_id {
        evidence["worktree"] = json!({
            "repository_id": uuid_of(command.worktree_repository_id.unwrap_or(command.repository_id)).to_string(),
            "worktree_id": uuid_of(worktree_id).to_string(),
            "branch": command.worktree_branch,
            "commit": command.worktree_commit,
            "dirty_paths": command.dirty_paths,
            "evidence_id": command.evidence_id.map(|id| uuid_of(id).to_string()),
        });
    }
    evidence
}

impl GitStore for GitAdapter {
    async fn report_link(&self, command: ReportGitLink) -> Result<TaskOutcome, TaskFailure> {
        if !chars_ok(&command.summary, 200)
            || command.url.as_ref().is_some_and(|url| !https_url(url))
            || command
                .commit
                .as_ref()
                .is_some_and(|commit| !commit_ok(commit))
            || command
                .branch
                .as_ref()
                .is_some_and(|branch| !chars_ok(branch, 200))
            || command
                .worktree_branch
                .as_ref()
                .is_some_and(|branch| !chars_ok(branch, 200))
            || command
                .worktree_commit
                .as_ref()
                .is_some_and(|commit| !commit_ok(commit))
            || command.dirty_paths.len() > 100
            || command
                .dirty_paths
                .iter()
                .any(|path| git::patch_path(path).is_err())
        {
            return Err(TaskFailure::InvalidRequest);
        }
        let disposition = git::disposition(&command.kind);
        let workspace_id = uuid_of(command.workspace_id);
        let repository_id = uuid_of(command.repository_id);
        let operation_id = uuid_of(command.operation_id);
        let task_id = command.task_id.map(uuid_of);
        let digest = task::fingerprint(
            OperationKind::ReportGitLink.as_str(),
            &json!({
                "branch": command.branch,
                "commit": command.commit,
                "kind": command.kind,
                "repository_id": repository_id.to_string(),
                "summary": command.summary,
                "task_id": task_id.map(|id| id.to_string()),
                "url": command.url,
                "worktree_id": command.worktree_id.map(|id| uuid_of(id).to_string()),
            }),
        )?;
        let (mut tx, access, at, _) =
            task::begin(&self.pool, &command.proof, workspace_id, true).await?;
        let project_id = choose_project(&mut tx, workspace_id, repository_id, task_id).await?;
        task::apply_gate(
            task::gate_project(
                &mut tx,
                &access,
                workspace_id,
                project_id,
                Action::GitReport,
                at,
            )
            .await?,
        )?;
        if let Some(prior) =
            take_replay(&mut tx, &access, workspace_id, operation_id, &digest, at).await?
        {
            tx.commit().await.map_err(task::unavailable)?;
            return Ok(prior);
        }
        if disposition == LinkDisposition::Reject {
            return Err(TaskFailure::Unprocessable("invalid_reference"));
        }
        let evidence = report_evidence(&command);
        let (id, kind, body) = match disposition {
            LinkDisposition::Worktree => {
                let Some(worktree_id) = command.worktree_id else {
                    return Err(TaskFailure::Unprocessable("invalid_reference"));
                };
                let worktree_id = uuid_of(worktree_id);
                let worktree_repo = command
                    .worktree_repository_id
                    .map(uuid_of)
                    .unwrap_or(repository_id);
                if worktree_repo != repository_id {
                    return Err(TaskFailure::Unprocessable("invalid_reference"));
                }
                let inserted = sqlx::query(
                    "INSERT INTO aw.worktrees (
                        workspace_id, worktree_id, repository_id, identity_evidence, canonical_branch,
                        observed_at, verification_status
                     ) VALUES ($1,$2,$3,$4,$5,$6,'reported')",
                )
                .bind(workspace_id)
                .bind(worktree_id)
                .bind(repository_id)
                .bind(&evidence)
                .bind(canonical_branch(command.worktree_branch.as_deref()))
                .bind(at)
                .execute(&mut *tx)
                .await;
                if inserted.is_err() {
                    return Err(TaskFailure::Unprocessable("invalid_reference"));
                }
                let reported_by = actor(&mut tx, workspace_id, access.principal_id).await?;
                let body = link_body(LinkView {
                    id: worktree_id,
                    repository_id,
                    kind: "worktree",
                    state: "reported",
                    reported_by,
                    reported_at: at,
                    evidence: &evidence,
                    verified_at: None,
                    task_id,
                });
                (worktree_id, "worktree", body)
            }
            LinkDisposition::Link(kind) => {
                let id = Uuid::new_v4();
                sqlx::query(
                    "INSERT INTO aw.git_links (
                        workspace_id, git_link_id, project_id, repository_id, task_id,
                        recorded_by_principal_id, kind, external_reference, evidence,
                        verification_status, recorded_at
                     ) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,'reported',$10)",
                )
                .bind(workspace_id)
                .bind(id)
                .bind(project_id)
                .bind(repository_id)
                .bind(task_id)
                .bind(access.principal_id)
                .bind(kind)
                .bind(reference_of(&command))
                .bind(&evidence)
                .bind(at)
                .execute(&mut *tx)
                .await
                .map_err(task::unavailable)?;
                let reported_by = actor(&mut tx, workspace_id, access.principal_id).await?;
                let body = link_body(LinkView {
                    id,
                    repository_id,
                    kind,
                    state: "reported",
                    reported_by,
                    reported_at: at,
                    evidence: &evidence,
                    verified_at: None,
                    task_id,
                });
                (id, kind, body)
            }
            LinkDisposition::Reject => return Err(TaskFailure::Unprocessable("invalid_reference")),
        };
        let _ = kind;
        mutate::commit(
            tx,
            &access,
            workspace_id,
            operation_id,
            Mutation {
                kind: OperationKind::ReportGitLink,
                fingerprint: &digest,
                target_type: "git_link",
                target_id: id,
                project_id: Some(project_id),
                status: 201,
                body,
                succeeded: true,
                action: "git.report",
                version: git::LINK_REVISION,
                reason: None,
                event_type: Some("git.reported"),
                change: "created",
            },
            at,
        )
        .await
    }

    async fn verify_link(&self, command: VerifyGitLink) -> Result<TaskOutcome, TaskFailure> {
        if !chars_ok(&command.reason, 1000) || command.evidence.len() > 100 {
            return Err(TaskFailure::InvalidRequest);
        }
        if command
            .evidence
            .iter()
            .any(|item| !chars_ok(&item.kind, 100))
        {
            return Err(TaskFailure::InvalidRequest);
        }
        let workspace_id = uuid_of(command.workspace_id);
        let link_id = uuid_of(command.git_link_id);
        let operation_id = uuid_of(command.operation_id);
        let digest = task::fingerprint(
            OperationKind::VerifyGitLink.as_str(),
            &json!({
                "evidence": evidence_json(&command.evidence),
                "expected_revision": command.expected_revision,
                "git_link_id": link_id.to_string(),
                "outcome": command.outcome,
                "reason": command.reason,
            }),
        )?;
        let (mut tx, access, at, _) =
            task::begin(&self.pool, &command.proof, workspace_id, true).await?;
        if let Some(prior) =
            take_replay(&mut tx, &access, workspace_id, operation_id, &digest, at).await?
        {
            tx.commit().await.map_err(task::unavailable)?;
            return Ok(prior);
        }
        if !git::accept_link_revision(command.expected_revision) {
            return Err(TaskFailure::Conflict(TaskConflict::Revision));
        }
        if command.outcome != "confirmed" || command.evidence.is_empty() {
            return Err(TaskFailure::Unprocessable("invalid_reference"));
        }
        let link: Option<GitLinkRow> = sqlx::query_as(
            "SELECT project_id, repository_id, task_id, kind, evidence, verification_status,
                        recorded_at, verified_at, recorded_by_principal_id
                 FROM aw.git_links
                 WHERE workspace_id = $1 AND git_link_id = $2
                 FOR UPDATE",
        )
        .bind(workspace_id)
        .bind(link_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        if let Some((
            project_id,
            repository_id,
            task_id,
            kind,
            mut evidence,
            status,
            recorded_at,
            verified_at,
            author,
        )) = link
        {
            task::apply_gate(
                task::gate_project(
                    &mut tx,
                    &access,
                    workspace_id,
                    project_id,
                    Action::GitManage,
                    at,
                )
                .await?,
            )?;
            let reported_by = actor(&mut tx, workspace_id, author).await?;
            if status != "verified" {
                evidence["verification"] = evidence_json(&command.evidence);
                evidence["verification_reason"] = json!(command.reason);
                sqlx::query(
                    "UPDATE aw.git_links
                     SET verification_status = 'verified', verified_at = $3, evidence = $4
                     WHERE workspace_id = $1 AND git_link_id = $2",
                )
                .bind(workspace_id)
                .bind(link_id)
                .bind(at)
                .bind(&evidence)
                .execute(&mut *tx)
                .await
                .map_err(task::unavailable)?;
            }
            let verified_at = verified_at.unwrap_or(at);
            let body = link_body(LinkView {
                id: link_id,
                repository_id,
                kind: &kind,
                state: "verified",
                reported_by,
                reported_at: recorded_at,
                evidence: &evidence,
                verified_at: Some(verified_at),
                task_id,
            });
            return mutate::commit(
                tx,
                &access,
                workspace_id,
                operation_id,
                Mutation {
                    kind: OperationKind::VerifyGitLink,
                    fingerprint: &digest,
                    target_type: "git_link",
                    target_id: link_id,
                    project_id: Some(project_id),
                    status: 200,
                    body,
                    succeeded: true,
                    action: "git.manage",
                    version: git::LINK_REVISION,
                    reason: Some(&command.reason),
                    event_type: Some("git.verified"),
                    change: "updated",
                },
                at,
            )
            .await;
        }
        let worktree: Option<(Uuid, Value, String, OffsetDateTime)> = sqlx::query_as(
            "SELECT repository_id, identity_evidence, verification_status, observed_at
             FROM aw.worktrees
             WHERE workspace_id = $1 AND worktree_id = $2
             FOR UPDATE",
        )
        .bind(workspace_id)
        .bind(link_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        let Some((repository_id, mut evidence, status, observed_at)) = worktree else {
            return Err(TaskFailure::NotFound);
        };
        let project_id = choose_project(&mut tx, workspace_id, repository_id, None).await?;
        task::apply_gate(
            task::gate_project(
                &mut tx,
                &access,
                workspace_id,
                project_id,
                Action::GitManage,
                at,
            )
            .await?,
        )?;
        if status != "verified" {
            evidence["verification"] = evidence_json(&command.evidence);
            evidence["verification_reason"] = json!(command.reason);
            sqlx::query(
                "UPDATE aw.worktrees
                 SET verification_status = 'verified', identity_evidence = $3, observed_at = $4
                 WHERE workspace_id = $1 AND worktree_id = $2",
            )
            .bind(workspace_id)
            .bind(link_id)
            .bind(&evidence)
            .bind(at)
            .execute(&mut *tx)
            .await
            .map_err(task::unavailable)?;
        }
        let reported_by = actor(&mut tx, workspace_id, access.principal_id).await?;
        let body = link_body(LinkView {
            id: link_id,
            repository_id,
            kind: "worktree",
            state: "verified",
            reported_by,
            reported_at: observed_at,
            evidence: &evidence,
            verified_at: Some(at),
            task_id: None,
        });
        mutate::commit(
            tx,
            &access,
            workspace_id,
            operation_id,
            Mutation {
                kind: OperationKind::VerifyGitLink,
                fingerprint: &digest,
                target_type: "worktree",
                target_id: link_id,
                project_id: Some(project_id),
                status: 200,
                body,
                succeeded: true,
                action: "git.manage",
                version: git::LINK_REVISION,
                reason: Some(&command.reason),
                event_type: Some("git.verified"),
                change: "updated",
            },
            at,
        )
        .await
    }

    async fn get_link(&self, command: ReadGitLink) -> Result<TaskOutcome, TaskFailure> {
        let workspace_id = uuid_of(command.workspace_id);
        let link_id = uuid_of(command.git_link_id);
        let (mut tx, access, at, _) =
            task::begin(&self.pool, &command.proof, workspace_id, false).await?;
        let link: Option<GitLinkRow> = sqlx::query_as(
            "SELECT project_id, repository_id, task_id, kind, evidence, verification_status,
                        recorded_at, verified_at, recorded_by_principal_id
                 FROM aw.git_links WHERE workspace_id = $1 AND git_link_id = $2",
        )
        .bind(workspace_id)
        .bind(link_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        if let Some((
            project_id,
            repository_id,
            task_id,
            kind,
            evidence,
            status,
            recorded_at,
            verified_at,
            author,
        )) = link
        {
            task::apply_gate(
                task::gate_project(
                    &mut tx,
                    &access,
                    workspace_id,
                    project_id,
                    Action::GitRead,
                    at,
                )
                .await?,
            )?;
            let reported_by = actor(&mut tx, workspace_id, author).await?;
            let body = link_body(LinkView {
                id: link_id,
                repository_id,
                kind: &kind,
                state: &status,
                reported_by,
                reported_at: recorded_at,
                evidence: &evidence,
                verified_at,
                task_id,
            });
            let body_json = serde_json::to_string(&body).map_err(|_| TaskFailure::Unavailable)?;
            tx.commit().await.map_err(task::unavailable)?;
            return Ok(TaskOutcome {
                status: 200,
                body_json,
                replay: false,
            });
        }
        let worktree: Option<(Uuid, Value, String, OffsetDateTime)> = sqlx::query_as(
            "SELECT repository_id, identity_evidence, verification_status, observed_at
             FROM aw.worktrees WHERE workspace_id = $1 AND worktree_id = $2",
        )
        .bind(workspace_id)
        .bind(link_id)
        .fetch_optional(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        let Some((repository_id, evidence, status, observed_at)) = worktree else {
            return Err(TaskFailure::NotFound);
        };
        let project_id = choose_project(&mut tx, workspace_id, repository_id, None).await?;
        task::apply_gate(
            task::gate_project(
                &mut tx,
                &access,
                workspace_id,
                project_id,
                Action::GitRead,
                at,
            )
            .await?,
        )?;
        let reported_by = actor(&mut tx, workspace_id, access.principal_id).await?;
        let verified_at = (status == "verified").then_some(observed_at);
        let body = link_body(LinkView {
            id: link_id,
            repository_id,
            kind: "worktree",
            state: &status,
            reported_by,
            reported_at: observed_at,
            evidence: &evidence,
            verified_at,
            task_id: None,
        });
        let body_json = serde_json::to_string(&body).map_err(|_| TaskFailure::Unavailable)?;
        tx.commit().await.map_err(task::unavailable)?;
        Ok(TaskOutcome {
            status: 200,
            body_json,
            replay: false,
        })
    }

    async fn list_links(&self, command: ListGitLinks) -> Result<TaskOutcome, TaskFailure> {
        if !(1..=100).contains(&command.limit) {
            return Err(TaskFailure::InvalidRequest);
        }
        let workspace_id = uuid_of(command.workspace_id);
        let project_filter = command.project_id.map(uuid_of);
        let task_filter = command.task_id.map(uuid_of);
        let (mut tx, access, at, _) =
            task::begin(&self.pool, &command.proof, workspace_id, false).await?;
        let rows = sqlx::query(
            "SELECT git_link_id, project_id, repository_id, task_id, kind, evidence, verification_status,
                    recorded_at, verified_at, recorded_by_principal_id
             FROM aw.git_links
             WHERE workspace_id = $1
               AND ($2::uuid IS NULL OR project_id = $2)
               AND ($3::uuid IS NULL OR task_id = $3)
               AND EXISTS (
                    SELECT 1 FROM aw.project_repositories pr
                    WHERE pr.workspace_id = git_links.workspace_id
                      AND pr.project_id = git_links.project_id
                      AND pr.repository_id = git_links.repository_id
                      AND pr.archived_at IS NULL)
             ORDER BY recorded_at DESC, git_link_id
             LIMIT $4",
        )
        .bind(workspace_id)
        .bind(project_filter)
        .bind(task_filter)
        .bind(command.limit)
        .fetch_all(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        let mut items = Vec::new();
        for row in rows {
            let project_id: Uuid = row.try_get(1).map_err(task::unavailable)?;
            let gate = task::gate_project(
                &mut tx,
                &access,
                workspace_id,
                project_id,
                Action::GitRead,
                at,
            )
            .await?;
            if gate != task::Gate::Allowed {
                continue;
            }
            let author: Uuid = row.try_get(9).map_err(task::unavailable)?;
            let reported_by = actor(&mut tx, workspace_id, author).await?;
            let kind: String = row.try_get(4).map_err(task::unavailable)?;
            let state: String = row.try_get(6).map_err(task::unavailable)?;
            let evidence: Value = row.try_get(5).map_err(task::unavailable)?;
            items.push(link_body(LinkView {
                id: row.try_get(0).map_err(task::unavailable)?,
                repository_id: row.try_get(2).map_err(task::unavailable)?,
                kind: &kind,
                state: &state,
                reported_by,
                reported_at: row.try_get(7).map_err(task::unavailable)?,
                evidence: &evidence,
                verified_at: row.try_get(8).map_err(task::unavailable)?,
                task_id: row.try_get(3).map_err(task::unavailable)?,
            }));
        }
        let body_json = serde_json::to_string(&json!({"items": items}))
            .map_err(|_| TaskFailure::Unavailable)?;
        tx.commit().await.map_err(task::unavailable)?;
        Ok(TaskOutcome {
            status: 200,
            body_json,
            replay: false,
        })
    }

    async fn record_intent(
        &self,
        command: RecordExternalIntent,
    ) -> Result<TaskOutcome, TaskFailure> {
        if !chars_ok(&command.reason, 1000)
            || command
                .target_ref
                .as_ref()
                .is_some_and(|value| !chars_ok(value, 200))
        {
            return Err(TaskFailure::InvalidRequest);
        }
        if !matches!(
            command.action.as_str(),
            "create_branch"
                | "create_worktree"
                | "create_pull_request"
                | "merge"
                | "rebase"
                | "force_push"
                | "reset"
                | "delete_branch"
                | "deploy"
                | "revert"
        ) {
            return Err(TaskFailure::InvalidRequest);
        }
        if command.action == "deploy" {
            return Err(TaskFailure::Unprocessable("capability_unavailable"));
        }
        let confirmation = command.confirmation_id.map(|_| "present");
        if external::destructive(&command.action)
            && !external::confirmation_present(confirmation, command.target_ref.as_deref())
        {
            return Err(TaskFailure::Unprocessable("invalid_reference"));
        }
        let workspace_id = uuid_of(command.workspace_id);
        let repository_id = uuid_of(command.repository_id);
        let operation_id = uuid_of(command.operation_id);
        let task_id = command.task_id.map(uuid_of);
        let confirmation = command.confirmation_id.map(uuid_of);
        let digest = task::fingerprint(
            OperationKind::RecordExternalIntent.as_str(),
            &json!({
                "action": command.action,
                "confirmation_id": confirmation.map(|id| id.to_string()),
                "reason": command.reason,
                "repository_id": repository_id.to_string(),
                "target_ref": command.target_ref,
                "task_id": task_id.map(|id| id.to_string()),
            }),
        )?;
        let (mut tx, access, at, _) =
            task::begin(&self.pool, &command.proof, workspace_id, true).await?;
        if external::destructive(&command.action) && access.kind != PrincipalKind::Human {
            return Err(TaskFailure::PermissionDenied);
        }
        let project_id = choose_project(&mut tx, workspace_id, repository_id, task_id).await?;
        task::apply_gate(
            task::gate_project(
                &mut tx,
                &access,
                workspace_id,
                project_id,
                Action::GitManage,
                at,
            )
            .await?,
        )?;
        if let Some(prior) =
            take_replay(&mut tx, &access, workspace_id, operation_id, &digest, at).await?
        {
            tx.commit().await.map_err(task::unavailable)?;
            return Ok(prior);
        }
        let blocked: bool = sqlx::query_scalar(
            "SELECT EXISTS (
                SELECT 1 FROM aw.external_operations
                WHERE workspace_id = $1 AND repository_id = $2 AND action = $3 AND state = 'unknown'
                  AND safe_target->>'target_ref' IS NOT DISTINCT FROM $4
             )",
        )
        .bind(workspace_id)
        .bind(repository_id)
        .bind(&command.action)
        .bind(&command.target_ref)
        .fetch_one(&mut *tx)
        .await
        .map_err(task::unavailable)?;
        if blocked {
            return Err(TaskFailure::Conflict(TaskConflict::ExternalUnknown));
        }
        let external_id = Uuid::new_v4();
        let safe_target = json!({
            "reason": command.reason,
            "target_ref": command.target_ref,
            "confirmation_id": confirmation.map(|id| id.to_string()),
            "provider": "unverified",
            "executed_by_hub": false,
        });
        let body = external_body(ExternalView {
            id: external_id,
            revision: 1,
            state: StoredState::Pending,
            action: &command.action,
            repository_id,
            created_at: at,
            actor: actor(&mut tx, workspace_id, access.principal_id).await?,
            task_id,
            reason: &command.reason,
            evidence: None,
            reconciled_at: None,
        });
        finish_external(
            tx,
            &access,
            ExternalReceipt {
                workspace_id,
                operation_id,
                fingerprint: &digest,
                project_id,
            },
            ExternalWrite {
                external_id,
                repository_id,
                task_id,
                action: &command.action,
                safe_target,
                state: StoredState::Pending,
                evidence: None,
                revision: 1,
                body,
                event_type: "external.intent",
                change: "created",
            },
            at,
        )
        .await
    }

    async fn mark_submitted(
        &self,
        command: MarkExternalSubmitted,
    ) -> Result<TaskOutcome, TaskFailure> {
        let workspace_id = uuid_of(command.workspace_id);
        let external_id = uuid_of(command.external_operation_id);
        let operation_id = uuid_of(command.operation_id);
        let digest = task::fingerprint(
            OperationKind::MarkExternalSubmitted.as_str(),
            &json!({
                "expected_revision": command.expected_revision,
                "external_operation_id": external_id.to_string(),
            }),
        )?;
        let (mut tx, access, at, _) =
            task::begin(&self.pool, &command.proof, workspace_id, true).await?;
        if let Some(prior) =
            take_replay(&mut tx, &access, workspace_id, operation_id, &digest, at).await?
        {
            tx.commit().await.map_err(task::unavailable)?;
            return Ok(prior);
        }
        let row = load_external(&mut tx, workspace_id, external_id).await?;
        let Some(row) = row else {
            return Err(TaskFailure::NotFound);
        };
        let Some(project_id) = row.project_id else {
            return Err(TaskFailure::Unprocessable("invalid_reference"));
        };
        task::apply_gate(
            task::gate_project(
                &mut tx,
                &access,
                workspace_id,
                project_id,
                Action::GitManage,
                at,
            )
            .await?,
        )?;
        if row.revision != command.expected_revision {
            return Err(TaskFailure::Conflict(TaskConflict::Revision));
        }
        let state = StoredState::parse(&row.state).ok_or(TaskFailure::Unavailable)?;
        if !matches!(state, StoredState::Pending | StoredState::Dispatching) {
            return Err(TaskFailure::Conflict(TaskConflict::InvalidTransition));
        }
        let next = StoredState::Acknowledged;
        let body = external_body(ExternalView {
            id: external_id,
            revision: row.revision + 1,
            state: next,
            action: &row.action,
            repository_id: row.repository_id.ok_or(TaskFailure::Unavailable)?,
            created_at: row.created_at,
            actor: actor(&mut tx, workspace_id, row.actor_id).await?,
            task_id: row.task_id,
            reason: row
                .safe_target
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or(""),
            evidence: None,
            reconciled_at: None,
        });
        update_external(&mut tx, workspace_id, external_id, next, None, at).await?;
        mutate::commit(
            tx,
            &access,
            workspace_id,
            operation_id,
            Mutation {
                kind: OperationKind::MarkExternalSubmitted,
                fingerprint: &digest,
                target_type: "external_operation",
                target_id: external_id,
                project_id: Some(project_id),
                status: 200,
                body,
                succeeded: true,
                action: "git.manage",
                version: row.revision + 1,
                reason: None,
                event_type: Some("external.submitted"),
                change: "updated",
            },
            at,
        )
        .await
    }

    async fn reconcile(&self, command: ReconcileExternal) -> Result<TaskOutcome, TaskFailure> {
        if !chars_ok(&command.reason, 1000)
            || !matches!(command.outcome.as_str(), "confirmed" | "failed" | "unknown")
            || command.evidence.len() > 100
        {
            return Err(TaskFailure::InvalidRequest);
        }
        if command.outcome == "confirmed" && command.evidence.is_empty() {
            return Err(TaskFailure::Unprocessable("invalid_reference"));
        }
        let workspace_id = uuid_of(command.workspace_id);
        let external_id = uuid_of(command.external_operation_id);
        let operation_id = uuid_of(command.operation_id);
        let digest = task::fingerprint(
            OperationKind::ReconcileExternalOperation.as_str(),
            &json!({
                "evidence": evidence_json(&command.evidence),
                "expected_revision": command.expected_revision,
                "external_operation_id": external_id.to_string(),
                "outcome": command.outcome,
                "reason": command.reason,
            }),
        )?;
        let (mut tx, access, at, _) =
            task::begin(&self.pool, &command.proof, workspace_id, true).await?;
        if let Some(prior) =
            take_replay(&mut tx, &access, workspace_id, operation_id, &digest, at).await?
        {
            tx.commit().await.map_err(task::unavailable)?;
            return Ok(prior);
        }
        let row = load_external(&mut tx, workspace_id, external_id).await?;
        let Some(row) = row else {
            return Err(TaskFailure::NotFound);
        };
        let Some(project_id) = row.project_id else {
            return Err(TaskFailure::Unprocessable("invalid_reference"));
        };
        task::apply_gate(
            task::gate_project(
                &mut tx,
                &access,
                workspace_id,
                project_id,
                Action::RecoveryReconcile,
                at,
            )
            .await?,
        )?;
        if row.revision != command.expected_revision {
            return Err(TaskFailure::Conflict(TaskConflict::Revision));
        }
        let current = StoredState::parse(&row.state).ok_or(TaskFailure::Unavailable)?;
        let next = match command.outcome.as_str() {
            "confirmed" => StoredState::Confirmed,
            "failed" => StoredState::Failed,
            "unknown" => external::lost_ack(current),
            _ => return Err(TaskFailure::InvalidRequest),
        };
        if matches!(current, StoredState::Confirmed | StoredState::Failed) && current != next {
            return Err(TaskFailure::Conflict(TaskConflict::InvalidTransition));
        }
        let evidence = if command.evidence.is_empty() && next != StoredState::Confirmed {
            json!({"reason": command.reason, "items": []})
        } else {
            json!({"reason": command.reason, "items": evidence_json(&command.evidence)})
        };
        let revision = if current == next {
            row.revision
        } else {
            update_external(
                &mut tx,
                workspace_id,
                external_id,
                next,
                Some(&evidence),
                at,
            )
            .await?;
            row.revision + 1
        };
        let body = external_body(ExternalView {
            id: external_id,
            revision,
            state: next,
            action: &row.action,
            repository_id: row.repository_id.ok_or(TaskFailure::Unavailable)?,
            created_at: row.created_at,
            actor: actor(&mut tx, workspace_id, row.actor_id).await?,
            task_id: row.task_id,
            reason: row
                .safe_target
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or(""),
            evidence: Some(evidence_json(&command.evidence)),
            reconciled_at: Some(at),
        });
        mutate::commit(
            tx,
            &access,
            workspace_id,
            operation_id,
            Mutation {
                kind: OperationKind::ReconcileExternalOperation,
                fingerprint: &digest,
                target_type: "external_operation",
                target_id: external_id,
                project_id: Some(project_id),
                status: 200,
                body,
                succeeded: true,
                action: "recovery.reconcile",
                version: revision,
                reason: Some(&command.reason),
                event_type: Some("external.reconciled"),
                change: "updated",
            },
            at,
        )
        .await
    }

    async fn get_operation(&self, command: ReadExternal) -> Result<TaskOutcome, TaskFailure> {
        let workspace_id = uuid_of(command.workspace_id);
        let external_id = uuid_of(command.external_operation_id);
        let (mut tx, access, at, _) =
            task::begin(&self.pool, &command.proof, workspace_id, false).await?;
        let Some(row) = load_external(&mut tx, workspace_id, external_id).await? else {
            return Err(TaskFailure::NotFound);
        };
        let Some(project_id) = row.project_id else {
            return Err(TaskFailure::NotFound);
        };
        task::apply_gate(
            task::gate_project(
                &mut tx,
                &access,
                workspace_id,
                project_id,
                Action::GitRead,
                at,
            )
            .await?,
        )?;
        let state = StoredState::parse(&row.state).ok_or(TaskFailure::Unavailable)?;
        let reconciled = matches!(
            state,
            StoredState::Confirmed | StoredState::Failed | StoredState::Unknown
        )
        .then_some(row.updated_at);
        let body = external_body(ExternalView {
            id: external_id,
            revision: row.revision,
            state,
            action: &row.action,
            repository_id: row.repository_id.ok_or(TaskFailure::Unavailable)?,
            created_at: row.created_at,
            actor: actor(&mut tx, workspace_id, row.actor_id).await?,
            task_id: row.task_id,
            reason: row
                .safe_target
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or(""),
            evidence: row
                .evidence
                .as_ref()
                .and_then(|value| value.get("items").cloned()),
            reconciled_at: reconciled,
        });
        let body_json = serde_json::to_string(&body).map_err(|_| TaskFailure::Unavailable)?;
        tx.commit().await.map_err(task::unavailable)?;
        Ok(TaskOutcome {
            status: 200,
            body_json,
            replay: false,
        })
    }
}

struct ExternalRow {
    actor_id: Uuid,
    project_id: Option<Uuid>,
    repository_id: Option<Uuid>,
    task_id: Option<Uuid>,
    action: String,
    safe_target: Value,
    state: String,
    evidence: Option<Value>,
    revision: i64,
    created_at: OffsetDateTime,
    updated_at: OffsetDateTime,
}

async fn load_external(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    external_id: Uuid,
) -> Result<Option<ExternalRow>, TaskFailure> {
    let row = sqlx::query(
        "SELECT actor_principal_id, project_id, repository_id, task_id, action, safe_target, state,
                evidence, revision, created_at, updated_at
         FROM aw.external_operations
         WHERE workspace_id = $1 AND external_operation_id = $2
         FOR UPDATE",
    )
    .bind(workspace_id)
    .bind(external_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(task::unavailable)?;
    let Some(row) = row else {
        return Ok(None);
    };
    Ok(Some(ExternalRow {
        actor_id: row.try_get(0).map_err(task::unavailable)?,
        project_id: row.try_get(1).map_err(task::unavailable)?,
        repository_id: row.try_get(2).map_err(task::unavailable)?,
        task_id: row.try_get(3).map_err(task::unavailable)?,
        action: row.try_get(4).map_err(task::unavailable)?,
        safe_target: row.try_get(5).map_err(task::unavailable)?,
        state: row.try_get(6).map_err(task::unavailable)?,
        evidence: row.try_get(7).map_err(task::unavailable)?,
        revision: row.try_get(8).map_err(task::unavailable)?,
        created_at: row.try_get(9).map_err(task::unavailable)?,
        updated_at: row.try_get(10).map_err(task::unavailable)?,
    }))
}

async fn update_external(
    tx: &mut Transaction<'_, Postgres>,
    workspace_id: Uuid,
    external_id: Uuid,
    state: StoredState,
    evidence: Option<&Value>,
    at: OffsetDateTime,
) -> Result<(), TaskFailure> {
    sqlx::query(
        "UPDATE aw.external_operations
         SET state = $3, evidence = COALESCE($4, evidence), revision = revision + 1, updated_at = $5
         WHERE workspace_id = $1 AND external_operation_id = $2",
    )
    .bind(workspace_id)
    .bind(external_id)
    .bind(state.as_str())
    .bind(evidence)
    .bind(at)
    .execute(&mut **tx)
    .await
    .map_err(task::unavailable)?;
    Ok(())
}

struct ExternalView<'a> {
    id: Uuid,
    revision: i64,
    state: StoredState,
    action: &'a str,
    repository_id: Uuid,
    created_at: OffsetDateTime,
    actor: Value,
    task_id: Option<Uuid>,
    reason: &'a str,
    evidence: Option<Value>,
    reconciled_at: Option<OffsetDateTime>,
}

fn external_body(operation: ExternalView<'_>) -> Value {
    let ExternalView {
        id,
        revision,
        state,
        action,
        repository_id,
        created_at,
        actor,
        task_id,
        reason,
        evidence,
        reconciled_at,
    } = operation;
    let mut body = json!({
        "external_operation_id": id.to_string(),
        "revision": revision.to_string(),
        "state": external::project(state).as_str(),
        "action": action,
        "repository_id": repository_id.to_string(),
        "created_at": task::format_ts(created_at),
        "actor": actor,
    });
    if !reason.is_empty() {
        body["reason"] = json!(reason);
    }
    if let Some(task_id) = task_id {
        body["task_id"] = json!(task_id.to_string());
    }
    if let Some(evidence) = evidence {
        body["evidence"] = evidence;
    }
    if let Some(reconciled_at) = reconciled_at {
        body["reconciled_at"] = json!(task::format_ts(reconciled_at));
    }
    body
}

struct ExternalReceipt<'a> {
    workspace_id: Uuid,
    operation_id: Uuid,
    fingerprint: &'a [u8],
    project_id: Uuid,
}

struct ExternalWrite<'a> {
    external_id: Uuid,
    repository_id: Uuid,
    task_id: Option<Uuid>,
    action: &'a str,
    safe_target: Value,
    state: StoredState,
    evidence: Option<Value>,
    revision: i64,
    body: Value,
    event_type: &'a str,
    change: &'a str,
}

async fn finish_external(
    mut tx: Transaction<'_, Postgres>,
    access: &Access,
    receipt: ExternalReceipt<'_>,
    write: ExternalWrite<'_>,
    at: OffsetDateTime,
) -> Result<TaskOutcome, TaskFailure> {
    let ExternalReceipt {
        workspace_id,
        operation_id,
        fingerprint,
        project_id,
    } = receipt;
    outbox::insert_receipt(
        &mut tx,
        Receipt {
            workspace_id,
            actor_id: access.principal_id,
            operation_id,
            kind: OperationKind::RecordExternalIntent,
            fingerprint,
            target_type: "external_operation",
            target_id: write.external_id,
            status: 201,
            body: &write.body,
            succeeded: true,
            at,
        },
    )
    .await
    .map_err(task::unavailable)?;
    let (user_id, web_session_id, token_id) = match access.class {
        aw_application::task::ProofClass::WebSession => {
            (access.user_id, access.web_session_id, None)
        }
        aw_application::task::ProofClass::Bearer => (None, None, access.token_id),
    };
    sqlx::query(
        "INSERT INTO aw.external_operations (
            workspace_id, external_operation_id, actor_principal_id, operation_id, project_id,
            repository_id, task_id, api_token_id, user_id, web_session_id, destination_kind, action,
            safe_target, state, evidence, revision, created_at, updated_at
         ) VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,'git',$11,$12,$13,$14,$15,$16,$16)",
    )
    .bind(workspace_id)
    .bind(write.external_id)
    .bind(access.principal_id)
    .bind(operation_id)
    .bind(project_id)
    .bind(write.repository_id)
    .bind(write.task_id)
    .bind(token_id)
    .bind(user_id)
    .bind(web_session_id)
    .bind(write.action)
    .bind(&write.safe_target)
    .bind(write.state.as_str())
    .bind(&write.evidence)
    .bind(write.revision)
    .bind(at)
    .execute(&mut *tx)
    .await
    .map_err(task::unavailable)?;
    outbox::insert_audit(
        &mut tx,
        Audit {
            workspace_id,
            project_id: Some(project_id),
            actor_id: access.principal_id,
            session_id: None,
            operation_id: Some(operation_id),
            target_type: "external_operation",
            target_id: write.external_id,
            target_version: write.revision,
            action: "git.manage",
            result: "succeeded",
            reason: None,
            at,
            request_id: access.request_id,
        },
    )
    .await
    .map_err(task::unavailable)?;
    let facts = [Fact {
        event_type: write.event_type,
        aggregate_type: "external_operation",
        aggregate_id: write.external_id,
        aggregate_version: write.revision.max(1),
        change: write.change,
    }];
    outbox::insert_facts(
        &mut tx,
        outbox::OutboxWrite {
            workspace_id,
            project_id: Some(project_id),
            actor_id: access.principal_id,
            session_id: None,
            operation_id,
            at,
            facts: &facts,
        },
    )
    .await
    .map_err(task::unavailable)?;
    let body_json = serde_json::to_string(&write.body).map_err(|_| TaskFailure::Unavailable)?;
    tx.commit().await.map_err(task::unavailable)?;
    Ok(TaskOutcome {
        status: 201,
        body_json,
        replay: false,
    })
}

pub(crate) struct OperationPage<'a> {
    pub workspace: Uuid,
    pub reader: Uuid,
    pub projects: &'a [Uuid],
    pub task_projects: &'a [Uuid],
    pub task_filter: Option<Uuid>,
    pub after: Option<Uuid>,
    pub limit: i64,
}

/// Finite summaries only. An operation grant does not disclose an unrelated
/// principal, its owner, or a referenced evidence object; include only self.
pub(crate) async fn operation_page_rows(
    tx: &mut Transaction<'_, Postgres>,
    page: OperationPage<'_>,
) -> Result<Vec<(Uuid, Value)>, TaskFailure> {
    let rows = sqlx::query(
        "SELECT e.external_operation_id, e.revision, e.state, e.action, e.repository_id,
                e.created_at, e.updated_at, e.task_id, e.safe_target->>'reason' AS reason,
                CASE WHEN p.principal_id IS NOT NULL
                     THEN jsonb_build_object('principal_id',p.principal_id,'kind',p.kind)
                     ELSE 'null'::jsonb END AS actor
         FROM aw.external_operations e
         LEFT JOIN aw.principals p ON (p.workspace_id,p.principal_id)=(e.workspace_id,e.actor_principal_id)
              AND p.principal_id=$7
         JOIN aw.repositories r ON (r.workspace_id,r.repository_id)=(e.workspace_id,e.repository_id)
         WHERE e.workspace_id=$1 AND e.project_id=ANY($2) AND r.archived_at IS NULL
           AND (e.task_id IS NULL OR (e.project_id=ANY($3) AND EXISTS
                (SELECT 1 FROM aw.tasks t WHERE (t.workspace_id,t.project_id,t.task_id)=
                    (e.workspace_id,e.project_id,e.task_id) AND t.archived_at IS NULL
                    AND t.task_scope='{}'::jsonb)))
           AND ($4::uuid IS NULL OR e.task_id=$4) AND ($5::uuid IS NULL OR e.external_operation_id>$5)
         ORDER BY e.external_operation_id LIMIT $6",
    ).bind(page.workspace).bind(page.projects).bind(page.task_projects).bind(page.task_filter)
     .bind(page.after).bind(page.limit).bind(page.reader)
     .fetch_all(&mut **tx).await.map_err(task::unavailable)?;
    rows.into_iter()
        .map(|row| {
            let id: Uuid = row
                .try_get("external_operation_id")
                .map_err(task::unavailable)?;
            let state = StoredState::parse(row.try_get("state").map_err(task::unavailable)?)
                .ok_or(TaskFailure::Unavailable)?;
            let reconciled_at = matches!(
                state,
                StoredState::Confirmed | StoredState::Failed | StoredState::Unknown
            )
            .then_some(row.try_get("updated_at").map_err(task::unavailable)?);
            Ok((
                id,
                external_body(ExternalView {
                    id,
                    state,
                    reconciled_at,
                    revision: row.try_get("revision").map_err(task::unavailable)?,
                    action: row.try_get("action").map_err(task::unavailable)?,
                    repository_id: row.try_get("repository_id").map_err(task::unavailable)?,
                    created_at: row.try_get("created_at").map_err(task::unavailable)?,
                    actor: row.try_get("actor").map_err(task::unavailable)?,
                    task_id: row.try_get("task_id").map_err(task::unavailable)?,
                    reason: row
                        .try_get::<Option<&str>, _>("reason")
                        .map_err(task::unavailable)?
                        .unwrap_or(""),
                    evidence: None,
                }),
            ))
        })
        .collect()
}
