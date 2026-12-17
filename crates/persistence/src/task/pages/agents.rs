//! Conservative registry projection. Registration currently persists no delegated
//! child policy or verified process capability; never infer either from a name,
//! credential scope or reported session manifest.
use super::*;

/// Resolve the existing project policy *for agents.read*, not tasks.read.
/// A project filter is not a grant to enumerate another user's agents.
async fn filter_project(
    tx: &mut Transaction<'_, Postgres>,
    workspace: Uuid,
    actor: &Access,
    project: Uuid,
    at: OffsetDateTime,
    deadline: &mut OffsetDateTime,
) -> Result<(), TaskFailure> {
    let visibility: Option<String> = sqlx::query_scalar(
        "SELECT visibility FROM aw.projects WHERE workspace_id=$1 AND project_id=$2 AND archived_at IS NULL",
    ).bind(workspace).bind(project).fetch_optional(&mut **tx).await.map_err(unavailable)?;
    match visibility.as_deref() {
        Some("workspace") => return Ok(()),
        Some("restricted") => (),
        _ => return Err(TaskFailure::NotFound),
    }
    let principal = actor.owner_principal_id.unwrap_or(actor.principal_id);
    let grants: Vec<(Value, Option<Uuid>, Option<OffsetDateTime>)> = sqlx::query_as(
        "SELECT permission_scope, parent_grant_id, expires_at FROM aw.project_grants
         WHERE workspace_id=$1 AND project_id=$2 AND principal_id=$3 AND revoked_at IS NULL
           AND (expires_at IS NULL OR expires_at > $4)",
    )
    .bind(workspace)
    .bind(project)
    .bind(principal)
    .bind(at)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    if grants
        .iter()
        .any(|(v, parent, _)| parent.is_some() || !action_list_only(v))
    {
        return Err(TaskFailure::NotFound);
    }
    let expiry = grants
        .iter()
        .filter(|(v, _, _)| access::grant_covers(&read_scopes(v), Action::AgentsRead))
        .map(|(_, _, expiry)| *expiry)
        .max_by_key(|e| (e.is_none(), *e))
        .ok_or(TaskFailure::NotFound)?;
    if let Some(expiry) = expiry {
        *deadline = (*deadline).min(expiry);
    }
    Ok(())
}

pub(super) async fn project(
    query: &Page,
    tx: &mut Transaction<'_, Postgres>,
    actor: &Access,
    project: Option<Uuid>,
    at: OffsetDateTime,
    deadline: &mut OffsetDateTime,
    authority: Hmac<Sha256>,
) -> Result<String, TaskFailure> {
    if let Some(project) = project {
        filter_project(tx, query.workspace, actor, project, at, deadline).await?;
    }
    let page = BoundPage {
        workspace: query.workspace,
        limit: query.limit,
        scope: authority.finalize().into_bytes().into(),
        signer: &query.signer,
    };
    let after = query
        .cursor
        .as_deref()
        .map(|cursor| page.decode(cursor))
        .transpose()?;
    // Reuse the signed seek key's timestamp for the expiry of the entire walk.
    let mut until = after.as_ref().map_or(query.agent_cursor_until, |key| key.1);
    if until <= at {
        return Err(TaskFailure::Gone("cursor_expired"));
    }
    *deadline = (*deadline).min(until);
    // Current direct ownership/self is the same safe relationship used by the
    // existing task assignee filter. Do not expand private owners or descend
    // through a lineage whose delegation closure cannot yet be established.
    let rows = sqlx::query(
        "SELECT a.agent_id, a.display_name, a.lifecycle, a.revision, p.owner_principal_id,
                a.lifetime_ends_at, g.expires_at AS grant_until
         FROM aw.agents a JOIN aw.principals p
           ON (p.workspace_id,p.principal_id)=(a.workspace_id,a.agent_id)
         LEFT JOIN LATERAL (
             SELECT TRUE AS linked, pg.expires_at FROM aw.project_grants pg
              CROSS JOIN LATERAL (SELECT CASE WHEN jsonb_typeof(pg.permission_scope->'scopes')='array'
                THEN pg.permission_scope->'scopes' ELSE '[]'::jsonb END AS scopes) scope
              WHERE pg.workspace_id=a.workspace_id AND pg.project_id=$4
                AND pg.principal_id=a.agent_id AND pg.revoked_at IS NULL
                AND (pg.expires_at IS NULL OR pg.expires_at > $5)
                AND pg.parent_grant_id IS NULL
                AND jsonb_array_length(scope.scopes) > 0
                AND pg.permission_scope = jsonb_build_object('scopes',scope.scopes)
                AND NOT EXISTS (SELECT 1 FROM jsonb_array_elements(scope.scopes) s
                                WHERE jsonb_typeof(s) <> 'string')
              ORDER BY pg.expires_at DESC NULLS FIRST LIMIT 1
         ) g ON TRUE
         WHERE a.workspace_id=$1 AND p.disabled_at IS NULL
           AND a.parent_agent_id IS NULL AND a.lifecycle='active'
           AND (a.lifetime_ends_at IS NULL OR a.lifetime_ends_at > $5)
           AND ((p.owner_principal_id=$2 AND $3) OR (a.agent_id=$2 AND NOT $3))
           AND ($4::uuid IS NULL OR g.linked)
           AND ($6::uuid IS NULL OR a.agent_id > $6)
         ORDER BY a.agent_id LIMIT $7",
    ).bind(query.workspace).bind(actor.principal_id).bind(actor.kind==PrincipalKind::Human)
     .bind(project).bind(at).bind(after.map(|key| key.2)).bind(query.limit+1)
     .fetch_all(&mut **tx).await.map_err(unavailable)?;
    let more = rows.len() > query.limit as usize;
    let mut items = Vec::new();
    let mut last = None;
    for row in &rows {
        let lifetime: Option<OffsetDateTime> =
            row.try_get("lifetime_ends_at").map_err(unavailable)?;
        let grant: Option<OffsetDateTime> = row.try_get("grant_until").map_err(unavailable)?;
        for expiry in [lifetime, grant].into_iter().flatten() {
            *deadline = (*deadline).min(expiry);
            until = until.min(expiry);
        }
    }
    for row in rows.into_iter().take(query.limit as usize) {
        let id: Uuid = row.try_get("agent_id").map_err(unavailable)?;
        items.push(json!({
            "agent_id": id, "display_name": row.try_get::<String,_>("display_name").map_err(unavailable)?,
            "owner_id": row.try_get::<Uuid,_>("owner_principal_id").map_err(unavailable)?,
            "revision": row.try_get::<i64,_>("revision").map_err(unavailable)?.to_string(),
            "lifecycle": row.try_get::<String,_>("lifecycle").map_err(unavailable)?,
            "presence":"unknown", "work_state":"unknown", "availability":"unknown",
            "authority":{"scopes":[]}, "capabilities":[]
        }));
        last = Some(Key(0, until, id));
    }
    Ok(page.finish(items, if more { last.as_ref() } else { None }))
}
