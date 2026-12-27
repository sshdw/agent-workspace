//! Conversation history and single messages, both through one visibility rule.
//!
//! A scoped message is read with `messages.read` and current access to its
//! project or task (`workspace.read` for a workspace one). An addressed message
//! is read by its author, an explicit recipient, or a group recipient who is in
//! both the send-time snapshot and the current group. A message is disclosed
//! whole or not at all: redaction, a hidden link, mention or parent, or a row the
//! wire schema cannot carry omits it before the page limit, so hidden and unknown
//! messages are indistinguishable.
use super::*;
use time::format_description::well_known::Rfc3339;

pub(super) async fn project(
    page: &Page,
    tx: &mut Transaction<'_, Postgres>,
    access: &Access,
    at: OffsetDateTime,
    deadline: &mut OffsetDateTime,
    mut authority: Hmac<Sha256>,
) -> Result<String, TaskFailure> {
    let (single, project, task, before, newer, oldest) = match &page.target {
        TaskCollection::Message { message_id } => {
            (Some(uuid_of(*message_id)), None, None, None, None, false)
        }
        TaskCollection::Messages {
            project_id,
            task_id,
            before,
            after,
            oldest,
        } => (
            None,
            project_id.map(uuid_of),
            task_id.map(uuid_of),
            before.as_deref().map(time_bound).transpose()?,
            after.as_deref().map(time_bound).transpose()?,
            *oldest,
        ),
        _ => return Err(TaskFailure::InvalidRequest),
    };
    let [projects, task_projects, message_projects, _] =
        communication::scopes(tx, page.workspace, access, at, deadline, &mut authority).await?;
    // A named filter the caller cannot read is absent, not an empty page.
    if project.is_some_and(|id| !message_projects.contains(&id)) {
        return Err(TaskFailure::NotFound);
    }
    if let Some(task) = task {
        let actual: Option<Uuid> = sqlx::query_scalar(
            "SELECT project_id FROM aw.tasks WHERE workspace_id=$1 AND task_id=$2
               AND archived_at IS NULL AND task_scope='{}'::jsonb",
        )
        .bind(page.workspace)
        .bind(task)
        .fetch_optional(&mut **tx)
        .await
        .map_err(unavailable)?;
        if !actual.is_some_and(|actual| {
            task_projects.contains(&actual)
                && message_projects.contains(&actual)
                && project.is_none_or(|named| named == actual)
        }) {
            return Err(TaskFailure::NotFound);
        }
    }
    let groups: Vec<Uuid> = sqlx::query_scalar(
        "SELECT m.group_id FROM aw.workspace_group_members m
         JOIN aw.workspace_groups g USING(workspace_id,group_id)
         WHERE m.workspace_id=$1 AND m.principal_id=$2 AND g.archived_at IS NULL ORDER BY m.group_id",
    )
    .bind(page.workspace)
    .bind(access.principal_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    authority.update(&fingerprint("message-groups", &json!(groups))?);
    let bound = BoundPage {
        workspace: page.workspace,
        limit: page.limit,
        signer: &page.signer,
        scope: authority.finalize().into_bytes().into(),
    };
    let after = page
        .cursor
        .as_deref()
        .map(|raw| bound.decode(raw))
        .transpose()?;
    let until = cursor_until(after.as_ref(), page.agent_cursor_until, at)?;
    *deadline = (*deadline).min(until);
    let rows = sqlx::query(MESSAGES)
        .bind(bound.workspace)
        .bind(access.principal_id)
        .bind(access.allows(Action::WorkspaceRead))
        .bind(&projects)
        .bind(&task_projects)
        .bind(&message_projects)
        .bind(&groups)
        .bind(single)
        .bind(project)
        .bind(task)
        .bind(before)
        .bind(newer)
        .bind(after.as_ref().map(|key| key.1))
        .bind(after.as_ref().map(|key| key.2))
        .bind(oldest)
        .bind(bound.limit + 1)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)?;
    let more = rows.len() > bound.limit as usize;
    let mut items = Vec::new();
    let mut last = None;
    for row in rows.iter().take(bound.limit as usize) {
        let (id, created_at, item) = document(row)?;
        last = Some(Key(timestamp_micros(until), created_at, id));
        items.push(item);
    }
    if single.is_some() {
        return items
            .pop()
            .map(|item| item.to_string())
            .ok_or(TaskFailure::NotFound);
    }
    Ok(bound.finish(items, if more { last.as_ref() } else { None }))
}

/// The same document `getMessage` would return, if this caller may see it now.
pub(super) async fn visible_document(
    tx: &mut Transaction<'_, Postgres>,
    workspace: Uuid,
    access: &Access,
    at: OffsetDateTime,
    deadline: &mut OffsetDateTime,
    message_id: Uuid,
) -> Result<Option<Value>, TaskFailure> {
    let mut authority =
        Hmac::<Sha256>::new_from_slice(&[0; 32]).map_err(|_| TaskFailure::Unavailable)?;
    let [projects, task_projects, message_projects, _] =
        communication::scopes(tx, workspace, access, at, deadline, &mut authority).await?;
    let groups: Vec<Uuid> = sqlx::query_scalar(
        "SELECT m.group_id FROM aw.workspace_group_members m
         JOIN aw.workspace_groups g USING(workspace_id,group_id)
         WHERE m.workspace_id=$1 AND m.principal_id=$2 AND g.archived_at IS NULL ORDER BY m.group_id",
    )
    .bind(workspace)
    .bind(access.principal_id)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    let rows = sqlx::query(MESSAGES)
        .bind(workspace)
        .bind(access.principal_id)
        .bind(access.allows(Action::WorkspaceRead))
        .bind(&projects)
        .bind(&task_projects)
        .bind(&message_projects)
        .bind(&groups)
        .bind(Some(message_id))
        .bind(None::<Uuid>)
        .bind(None::<Uuid>)
        .bind(None::<OffsetDateTime>)
        .bind(None::<OffsetDateTime>)
        .bind(None::<OffsetDateTime>)
        .bind(None::<Uuid>)
        .bind(false)
        .bind(1_i64)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)?;
    rows.first()
        .map(document)
        .transpose()
        .map(|row| row.map(|(_, _, item)| item))
}

// The contract's `date-time` pattern: UTC with `Z`, at most microseconds.
fn time_bound(value: &str) -> Result<OffsetDateTime, TaskFailure> {
    if value.len() > 27 || value.as_bytes().get(10) != Some(&b'T') || !value.ends_with('Z') {
        return Err(TaskFailure::InvalidRequest);
    }
    OffsetDateTime::parse(value, &Rfc3339).map_err(|_| TaskFailure::InvalidRequest)
}

fn document(row: &sqlx::postgres::PgRow) -> Result<(Uuid, OffsetDateTime, Value), TaskFailure> {
    let id: Uuid = row.try_get("message_id").map_err(unavailable)?;
    let created_at: OffsetDateTime = row.try_get("created_at").map_err(unavailable)?;
    let project: Option<Uuid> = row.try_get("project_id").map_err(unavailable)?;
    let task: Option<Uuid> = row.try_get("task_id").map_err(unavailable)?;
    let addressed = row.try_get::<String, _>("audience").map_err(unavailable)? == "addressed";
    let mut scope = json!({"kind": if addressed { "direct" } else if task.is_some() { "task" }
        else if project.is_some() { "project" } else { "workspace" }});
    if let Some(project) = project {
        scope["project_id"] = json!(project);
    }
    if let Some(task) = task {
        scope["task_id"] = json!(task);
    }
    for key in ["recipient_ids", "group_ids"] {
        let ids: Vec<Uuid> = row.try_get(key).map_err(unavailable)?;
        if !ids.is_empty() {
            scope[key] = json!(ids);
        }
    }
    let mut item = json!({
        "message_id": id,
        "scope": scope,
        "kind": row.try_get::<String, _>("kind").map_err(unavailable)?,
        "body": row.try_get::<String, _>("body").map_err(unavailable)?,
        "created_at": format_ts(created_at),
        "author": {
            "principal_id": row.try_get::<Uuid, _>("author_principal_id").map_err(unavailable)?,
            "kind": row.try_get::<String, _>("author_kind").map_err(unavailable)?,
        },
    });
    if let Some(parent) = row
        .try_get::<Option<Uuid>, _>("parent_message_id")
        .map_err(unavailable)?
    {
        item["reply_to_id"] = json!(parent);
    }
    for key in ["mentions", "related"] {
        let references: Value = row.try_get(key).map_err(unavailable)?;
        if references.as_array().is_some_and(|list| !list.is_empty()) {
            item[key] = references;
        }
    }
    Ok((id, created_at, item))
}

// Readable link targets and message eligibility follow the Inbox query. The
// audience arrays hold what this reader may see: everything for the author,
// otherwise the reader's own ID and own eligible groups. An addressed message
// with both arrays empty is therefore not readable.
// ponytail: a list evaluates every message of the workspace before the limit,
// as the parent chain requires; bound it when histories make that slow.
const MESSAGES: &str = "
WITH RECURSIVE entities(kind,id,project) AS (
    SELECT 'workspace'::text,$1::uuid,NULL::uuid WHERE $3
    UNION ALL SELECT 'project',p.project_id,p.project_id FROM aw.projects p
      WHERE p.workspace_id=$1 AND p.project_id=ANY($4) AND p.archived_at IS NULL
    UNION ALL SELECT 'task',t.task_id,t.project_id FROM aw.tasks t
      WHERE t.workspace_id=$1 AND t.project_id=ANY($5) AND t.archived_at IS NULL AND t.task_scope='{}'::jsonb
), targets AS (
    SELECT e.* FROM entities e JOIN aw.workspace_objects o ON o.workspace_id=$1 AND o.object_type=e.kind
      AND o.object_id=e.id AND o.archived_at IS NULL AND
      (o.project_id IS NOT DISTINCT FROM e.project OR (e.kind='project' AND o.project_id IS NULL))
), needed(id) AS (
    SELECT message_id FROM aw.messages WHERE workspace_id=$1 AND ($8::uuid IS NULL OR message_id=$8)
    UNION SELECT m.parent_message_id FROM aw.messages m JOIN needed n ON m.message_id=n.id
      WHERE m.workspace_id=$1 AND m.parent_message_id IS NOT NULL
), eligible AS (
    SELECT m.message_id,m.parent_message_id,a.recipient_ids,a.group_ids
    FROM aw.messages m JOIN needed n ON n.id=m.message_id
    CROSS JOIN LATERAL (SELECT
        ARRAY(SELECT r.recipient_principal_id FROM aw.message_recipients r
              WHERE r.workspace_id=$1 AND r.message_id=m.message_id
                AND (m.author_principal_id=$2 OR r.recipient_principal_id=$2)
              ORDER BY r.recipient_principal_id) AS recipient_ids,
        ARRAY(SELECT g.group_id FROM aw.message_recipient_groups g
              WHERE g.workspace_id=$1 AND g.message_id=m.message_id
                AND (m.author_principal_id=$2 OR (g.group_id=ANY($7) AND EXISTS (
                    SELECT FROM aw.message_group_recipient_snapshots s WHERE s.workspace_id=$1
                      AND s.message_id=m.message_id AND s.group_id=g.group_id
                      AND s.recipient_principal_id=$2)))
              ORDER BY g.group_id) AS group_ids
    ) a
    WHERE m.workspace_id=$1 AND m.redacted_at IS NULL AND char_length(m.body) BETWEEN 1 AND 16000
      AND NOT EXISTS (SELECT FROM aw.workspace_objects o WHERE o.workspace_id=$1
        AND o.object_type='message' AND o.object_id=m.message_id AND o.archived_at IS NOT NULL)
      AND (m.project_id IS NULL OR m.project_id=ANY($6))
      AND (m.task_id IS NULL OR EXISTS (SELECT FROM entities t WHERE t.kind='task'
        AND t.id=m.task_id AND t.project=m.project_id))
      AND ((m.audience='scope' AND (m.project_id IS NOT NULL OR $3)) OR
        (m.audience='addressed' AND cardinality(a.recipient_ids)+cardinality(a.group_ids)>0
          AND cardinality(a.recipient_ids)<=100 AND cardinality(a.group_ids)<=100))
      AND NOT EXISTS (SELECT FROM (
        SELECT target_type,target_id FROM aw.message_links WHERE workspace_id=$1 AND message_id=m.message_id
        UNION ALL SELECT target_type,target_id FROM aw.message_mentions WHERE workspace_id=$1 AND message_id=m.message_id
      ) l WHERE NOT EXISTS (SELECT FROM targets t WHERE t.kind=l.target_type AND t.id=l.target_id))
      AND (SELECT count(*) FROM aw.message_links l WHERE l.workspace_id=$1 AND l.message_id=m.message_id) <= 100
      AND (SELECT count(*) FROM aw.message_mentions l WHERE l.workspace_id=$1 AND l.message_id=m.message_id) <= 100
), safe(id) AS (
    SELECT message_id FROM eligible WHERE parent_message_id IS NULL
    UNION SELECT e.message_id FROM eligible e JOIN safe p ON e.parent_message_id=p.id
)
SELECT m.message_id,m.created_at,m.kind,m.body,m.project_id,m.task_id,m.audience,m.parent_message_id,
    m.author_principal_id,p.kind AS author_kind,e.recipient_ids,e.group_ids,
    (SELECT COALESCE(jsonb_agg(jsonb_build_object('kind',l.target_type,'id',l.target_id)
         ORDER BY l.target_type,l.target_id),'[]')
     FROM aw.message_mentions l WHERE l.workspace_id=$1 AND l.message_id=m.message_id) AS mentions,
    (SELECT COALESCE(jsonb_agg(jsonb_build_object('kind',l.target_type,'id',l.target_id)
         ORDER BY l.target_type,l.target_id),'[]')
     FROM aw.message_links l WHERE l.workspace_id=$1 AND l.message_id=m.message_id) AS related
FROM safe s
JOIN eligible e ON e.message_id=s.id
JOIN aw.messages m ON m.workspace_id=$1 AND m.message_id=s.id
JOIN aw.principals p ON p.workspace_id=$1 AND p.principal_id=m.author_principal_id
WHERE ($8::uuid IS NULL OR m.message_id=$8)
  AND ($9::uuid IS NULL OR m.project_id=$9)
  AND ($10::uuid IS NULL OR m.task_id=$10)
  AND ($11::timestamptz IS NULL OR m.created_at<$11)
  AND ($12::timestamptz IS NULL OR m.created_at>=$12)
  AND ($13::timestamptz IS NULL
    OR (CASE WHEN $15 THEN m.created_at>$13 ELSE m.created_at<$13 END)
    OR (m.created_at=$13 AND m.message_id>$14))
ORDER BY CASE WHEN $15 THEN m.created_at END ASC, CASE WHEN NOT $15 THEN m.created_at END DESC,
    m.message_id
LIMIT $16";
