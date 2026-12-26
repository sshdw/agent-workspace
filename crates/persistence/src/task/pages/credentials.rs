//! Credential metadata for the caller and the agents the caller directly owns.
//! The secret digest is never selected.
use super::*;
use crate::identity::ts;

// The row predicate is the issue and rotate rule (`may_issue_for`), limited to
// enabled principals like those paths. No workspace role widens it. The caller
// has already been admitted for `credentials.manage` on a web session.
pub(super) async fn project(
    page: &Page,
    tx: &mut Transaction<'_, Postgres>,
    actor: &Access,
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
    type Row = (Uuid, Uuid, Value, OffsetDateTime, Option<OffsetDateTime>);
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT t.api_token_id, t.principal_id, t.permission_ceiling, t.expires_at, t.revoked_at
         FROM aw.api_tokens t JOIN aw.principals p
           ON (p.workspace_id,p.principal_id)=(t.workspace_id,t.principal_id)
         WHERE t.workspace_id = $1 AND p.disabled_at IS NULL
           AND (p.principal_id = $2 OR (p.kind = 'agent' AND p.owner_principal_id = $2))
           AND ($3::uuid IS NULL OR t.api_token_id > $3)
         ORDER BY t.api_token_id LIMIT $4",
    )
    .bind(bound.workspace)
    .bind(actor.principal_id)
    .bind(after.map(|key| key.2))
    .bind(bound.limit + 1)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    let more = rows.len() > bound.limit as usize;
    let mut items = Vec::new();
    let mut last = None;
    for (id, principal, ceiling, expires, revoked) in rows.into_iter().take(bound.limit as usize) {
        // Writers store only an action list. Anything else could narrow the
        // grant, so it is not reported as if it were the scopes alone.
        if !action_list_only(&ceiling) {
            return Err(TaskFailure::Unavailable);
        }
        let status = if revoked.is_some() {
            "revoked"
        } else if expires <= at {
            "expired"
        } else {
            *deadline = (*deadline).min(expires);
            "active"
        };
        // A credential row is inserted once and afterwards only ever gains
        // `revoked_at`, once, so its revision follows from that column.
        let revision = if revoked.is_some() { "2" } else { "1" };
        items.push(json!({
            "credential_id": id,
            "principal_id": principal,
            "revision": revision,
            "expires_at": ts(expires),
            "authority": {"scopes": ceiling["scopes"]},
            "status": status,
        }));
        last = Some(Key(0, until, id));
    }
    Ok(bound.finish(items, if more { last.as_ref() } else { None }))
}
