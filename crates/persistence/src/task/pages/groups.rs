//! Workspace group identities. Membership is deliberately not projected.
use super::*;

// Groups carry no project or visibility attribute, so `workspace.read`, checked
// by the caller, admits every unarchived group of the bound workspace.
pub(super) async fn project(
    page: &Page,
    tx: &mut Transaction<'_, Postgres>,
    at: OffsetDateTime,
    deadline: &mut OffsetDateTime,
    authority: Hmac<Sha256>,
) -> Result<String, TaskFailure> {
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
    let rows: Vec<(Uuid, String, i64)> = sqlx::query_as(
        "SELECT group_id, name, revision FROM aw.workspace_groups
         WHERE workspace_id = $1 AND archived_at IS NULL
           AND ($2::uuid IS NULL OR group_id > $2)
         ORDER BY group_id LIMIT $3",
    )
    .bind(bound.workspace)
    .bind(after.map(|key| key.2))
    .bind(bound.limit + 1)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    let more = rows.len() > bound.limit as usize;
    let mut last = None;
    let items = rows
        .into_iter()
        .take(bound.limit as usize)
        .map(|(id, name, revision)| {
            last = Some(Key(0, until, id));
            json!({"group_id": id, "name": name, "revision": revision.to_string()})
        })
        .collect();
    Ok(bound.finish(items, if more { last.as_ref() } else { None }))
}
