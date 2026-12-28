//! Current project grants visible to a grant administrator.
use super::*;

/// Owner, or an admin with a live direct `projects.manage` grant on this project.
/// Callers who cannot manage the project see `NotFound` when the project is hidden.
pub(super) async fn project(
    page: &Page,
    tx: &mut Transaction<'_, Postgres>,
    access: &Access,
    project_id: Uuid,
    at: OffsetDateTime,
    deadline: &mut OffsetDateTime,
    authority: Hmac<Sha256>,
) -> Result<String, TaskFailure> {
    if access.kind != PrincipalKind::Human || !access.allows(Action::ProjectsManage) {
        return Err(TaskFailure::PermissionDenied);
    }
    let exists: Option<Uuid> = sqlx::query_scalar(
        "SELECT project_id FROM aw.projects
         WHERE workspace_id = $1 AND project_id = $2 AND archived_at IS NULL",
    )
    .bind(page.workspace)
    .bind(project_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?;
    if exists.is_none() {
        return Err(TaskFailure::NotFound);
    }
    if access.role != Some(Role::Owner) {
        let grants: Vec<(sqlx::types::Json<Value>, Option<OffsetDateTime>)> = sqlx::query_as(
            "SELECT permission_scope, expires_at FROM aw.project_grants
             WHERE workspace_id = $1 AND project_id = $2 AND principal_id = $3
               AND parent_grant_id IS NULL AND revoked_at IS NULL
               AND (expires_at IS NULL OR expires_at > $4)",
        )
        .bind(page.workspace)
        .bind(project_id)
        .bind(access.principal_id)
        .bind(at)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)?;
        let mut matching_expiry: Option<Option<OffsetDateTime>> = None;
        for (scope, expires) in grants {
            let allows_manage = action_list_only(&scope.0)
                && scope
                    .0
                    .get("scopes")
                    .and_then(Value::as_array)
                    .is_some_and(|items| {
                        items
                            .iter()
                            .any(|item| item.as_str() == Some(Action::ProjectsManage.scope()))
                    });
            if allows_manage {
                matching_expiry = match (matching_expiry, expires) {
                    (None, next) => Some(next),
                    (Some(None), _) | (Some(_), None) => Some(None),
                    (Some(Some(prev)), Some(next)) => Some(Some(prev.max(next))),
                };
            }
        }
        let Some(expires) = matching_expiry else {
            return Err(TaskFailure::NotFound);
        };
        if let Some(expires) = expires {
            *deadline = (*deadline).min(expires);
        }
    }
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
    let until = after.as_ref().map_or(page.agent_cursor_until, |key| key.1);
    if until <= at {
        return Err(TaskFailure::Gone("cursor_expired"));
    }
    *deadline = (*deadline).min(until);
    let rows: Vec<(Uuid, Uuid, i64, sqlx::types::Json<Value>)> = sqlx::query_as(
        "SELECT grant_id, principal_id, revision, permission_scope
         FROM aw.project_grants
         WHERE workspace_id = $1 AND project_id = $2 AND revoked_at IS NULL
           AND (expires_at IS NULL OR expires_at > $4)
           AND ($3::uuid IS NULL OR grant_id > $3)
         ORDER BY grant_id LIMIT $5",
    )
    .bind(bound.workspace)
    .bind(project_id)
    .bind(after.map(|key| key.2))
    .bind(at)
    .bind(bound.limit + 1)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    let more = rows.len() > bound.limit as usize;
    let mut last = None;
    let mut items = Vec::new();
    for (grant_id, principal_id, revision, scope) in rows.into_iter().take(bound.limit as usize) {
        if !action_list_only(&scope.0) {
            return Err(TaskFailure::Unavailable);
        }
        let scopes = scope
            .0
            .get("scopes")
            .and_then(Value::as_array)
            .ok_or(TaskFailure::Unavailable)?;
        let mut listed = Vec::with_capacity(scopes.len());
        for item in scopes {
            listed.push(item.as_str().ok_or(TaskFailure::Unavailable)?);
        }
        last = Some(Key(0, until, grant_id));
        items.push(json!({
            "project_grant_id": grant_id,
            "project_id": project_id,
            "principal_id": principal_id,
            "revision": revision.to_string(),
            "authority": { "scopes": listed },
            "status": "active",
        }));
    }
    Ok(bound.finish(items, if more { last.as_ref() } else { None }))
}
