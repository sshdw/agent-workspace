//! Conservative registry projection. Registration currently persists no delegated
//! child policy or verified process capability; never infer either from a name,
//! credential scope or reported session manifest.
use super::*;
use crate::identity::ts;
use aw_application::task::SESSION_VERSION;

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
    disclosure::gate_project_actions(
        tx,
        actor,
        workspace,
        project,
        &[Action::AgentsRead],
        at,
        deadline,
    )
    .await?;
    let grants: Vec<(Value, Option<Uuid>)> = sqlx::query_as(
        "SELECT permission_scope, parent_grant_id FROM aw.project_grants
         WHERE workspace_id=$1 AND project_id=$2
           AND (principal_id=$3 OR principal_id=$4) AND revoked_at IS NULL
           AND (expires_at IS NULL OR expires_at > $5)",
    )
    .bind(workspace)
    .bind(project)
    .bind(actor.principal_id)
    .bind(actor.owner_principal_id)
    .bind(at)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    if grants
        .iter()
        .any(|(v, parent)| parent.is_some() || !action_list_only(v))
    {
        return Err(TaskFailure::NotFound);
    }
    Ok(())
}

fn cursor_until(
    query: &Page,
    after: Option<&Key>,
    at: OffsetDateTime,
) -> Result<OffsetDateTime, TaskFailure> {
    // Reuse the signed seek key's timestamp for the expiry of the entire walk.
    let until = after.map_or(query.agent_cursor_until, |key| key.1);
    if until <= at {
        return Err(TaskFailure::Gone("cursor_expired"));
    }
    Ok(until)
}

pub(super) async fn project(
    query: &Page,
    tx: &mut Transaction<'_, Postgres>,
    actor: &Access,
    at: OffsetDateTime,
    deadline: &mut OffsetDateTime,
    authority: Hmac<Sha256>,
) -> Result<String, TaskFailure> {
    // A single read applies the same row predicate as the list.
    let (project, only) = match query.target {
        TaskCollection::Agents { project_id } => (project_id.map(uuid_of), None),
        TaskCollection::Agent { agent_id }
        | TaskCollection::AgentChildren { agent_id }
        | TaskCollection::AgentSessions { agent_id }
        | TaskCollection::AgentSession { agent_id, .. } => (None, Some(uuid_of(agent_id))),
        _ => return Err(TaskFailure::InvalidRequest),
    };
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
    let mut until = cursor_until(query, after.as_ref(), at)?;
    *deadline = (*deadline).min(until);
    // A child or session cursor seeks over child/session IDs, never over the parent agent.
    let children_of = matches!(query.target, TaskCollection::AgentChildren { .. });
    let sessions_of = matches!(
        query.target,
        TaskCollection::AgentSessions { .. } | TaskCollection::AgentSession { .. }
    );
    let agent_after = after
        .as_ref()
        .filter(|_| !children_of && !sessions_of)
        .map(|key| key.2);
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
           AND ($8::uuid IS NULL OR a.agent_id = $8)
         ORDER BY a.agent_id LIMIT $7",
    ).bind(query.workspace).bind(actor.principal_id).bind(actor.kind==PrincipalKind::Human)
     .bind(project).bind(at).bind(agent_after).bind(query.limit+1)
     .bind(only)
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
    if children_of {
        // Direct children are readable only when getAgent would disclose the parent.
        if rows.is_empty() {
            return Err(TaskFailure::NotFound);
        }
        let parent = only.ok_or(TaskFailure::InvalidRequest)?;
        return children(query, tx, &page, actor, parent, after, until, at, deadline).await;
    }
    if sessions_of {
        // Sessions are readable exactly when getAgent would disclose the agent.
        if rows.is_empty() {
            return Err(TaskFailure::NotFound);
        }
        let agent = only.ok_or(TaskFailure::InvalidRequest)?;
        return sessions(query, tx, &page, agent, after, until, at, deadline).await;
    }
    for row in rows.into_iter().take(query.limit as usize) {
        let id: Uuid = row.try_get("agent_id").map_err(unavailable)?;
        let observed = observed_agent(tx, query.workspace, id, at).await?;
        items.push(json!({
            "agent_id": id, "display_name": row.try_get::<String,_>("display_name").map_err(unavailable)?,
            "owner_id": row.try_get::<Uuid,_>("owner_principal_id").map_err(unavailable)?,
            "revision": row.try_get::<i64,_>("revision").map_err(unavailable)?.to_string(),
            "lifecycle": row.try_get::<String,_>("lifecycle").map_err(unavailable)?,
            "presence": observed.0, "work_state": observed.1, "availability":"unknown",
            "authority":{"scopes": stored_scopes(tx, query.workspace, id).await?}, "capabilities":[]
        }));
        last = Some(Key(0, until, id));
    }
    if only.is_some() {
        // Hidden and unknown agents are indistinguishable.
        return items
            .pop()
            .map(|item| item.to_string())
            .ok_or(TaskFailure::NotFound);
    }
    Ok(page.finish(items, if more { last.as_ref() } else { None }))
}

/// Project direct child agents of a visible parent. Each child must also satisfy
/// the same direct-owner/self visibility predicate so children owned by another
/// principal are never disclosed.
#[allow(clippy::too_many_arguments)]
async fn children(
    query: &Page,
    tx: &mut Transaction<'_, Postgres>,
    page: &BoundPage<'_>,
    actor: &Access,
    parent: Uuid,
    after: Option<Key>,
    mut until: OffsetDateTime,
    at: OffsetDateTime,
    deadline: &mut OffsetDateTime,
) -> Result<String, TaskFailure> {
    let rows = sqlx::query(
        "SELECT a.agent_id, a.display_name, a.lifecycle, a.revision, p.owner_principal_id,
                a.lifetime_ends_at
         FROM aw.agents a JOIN aw.principals p
           ON (p.workspace_id, p.principal_id) = (a.workspace_id, a.agent_id)
         WHERE a.workspace_id = $1 AND p.disabled_at IS NULL
           AND a.parent_agent_id = $2 AND a.lifecycle = 'active'
           AND (a.lifetime_ends_at IS NULL OR a.lifetime_ends_at > $5)
           AND ((p.owner_principal_id = $3 AND $4) OR (a.agent_id = $3 AND NOT $4))
           AND ($6::uuid IS NULL OR a.agent_id > $6)
         ORDER BY a.agent_id LIMIT $7",
    )
    .bind(query.workspace)
    .bind(parent)
    .bind(actor.principal_id)
    .bind(actor.kind == PrincipalKind::Human)
    .bind(at)
    .bind(after.map(|key| key.2))
    .bind(query.limit + 1)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    let more = rows.len() > query.limit as usize;
    for row in &rows {
        if let Some(expiry) = row
            .try_get::<Option<OffsetDateTime>, _>("lifetime_ends_at")
            .map_err(unavailable)?
        {
            *deadline = (*deadline).min(expiry);
            until = until.min(expiry);
        }
    }
    let mut items = Vec::new();
    let mut last = None;
    for row in rows.into_iter().take(query.limit as usize) {
        let id: Uuid = row.try_get("agent_id").map_err(unavailable)?;
        let observed = observed_agent(tx, query.workspace, id, at).await?;
        items.push(json!({
            "agent_id": id,
            "display_name": row.try_get::<String, _>("display_name").map_err(unavailable)?,
            "owner_id": row.try_get::<Uuid, _>("owner_principal_id").map_err(unavailable)?,
            "parent_agent_id": parent,
            "revision": row.try_get::<i64, _>("revision").map_err(unavailable)?.to_string(),
            "lifecycle": row.try_get::<String, _>("lifecycle").map_err(unavailable)?,
            "presence": observed.0, "work_state": observed.1, "availability": "unknown",
            "authority": {"scopes": stored_scopes(tx, query.workspace, id).await?}, "capabilities": []
        }));
        last = Some(Key(0, until, id));
    }
    Ok(page.finish(items, if more { last.as_ref() } else { None }))
}

async fn stored_scopes(
    tx: &mut Transaction<'_, Postgres>,
    workspace: Uuid,
    agent: Uuid,
) -> Result<Vec<String>, TaskFailure> {
    let ceiling: Option<Value> = sqlx::query_scalar(
        "SELECT permission_ceiling FROM aw.agents WHERE workspace_id = $1 AND agent_id = $2",
    )
    .bind(workspace)
    .bind(agent)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?
    .flatten();
    Ok(ceiling.as_ref().map(read_scopes).unwrap_or_default())
}

/// Latest heartbeat on a live session. Open alone is not an observation.
async fn observed_agent(
    tx: &mut Transaction<'_, Postgres>,
    workspace: Uuid,
    agent: Uuid,
    at: OffsetDateTime,
) -> Result<(&'static str, String), TaskFailure> {
    let row: Option<(String,)> = sqlx::query_as(
        "SELECT s.reported_work_state
         FROM aw.agent_sessions s
         JOIN aw.api_tokens t
           ON (t.workspace_id, t.principal_id, t.api_token_id)
              = (s.workspace_id, s.agent_id, s.api_token_id)
         WHERE s.workspace_id = $1 AND s.agent_id = $2
           AND s.ended_at IS NULL AND t.revoked_at IS NULL AND t.expires_at > $3
           AND s.reported_work_state IS NOT NULL
         ORDER BY s.last_seen_at DESC NULLS LAST
         LIMIT 1",
    )
    .bind(workspace)
    .bind(agent)
    .bind(at)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?;
    Ok(match row {
        Some((work_state,)) => ("online", work_state),
        None => ("unknown", "unknown".to_owned()),
    })
}

/// Project recorded sessions. The stored manifest is the client's raw request,
/// not a negotiated result. Presence stays `unknown` until a heartbeat records
/// `reported_work_state`. Lifecycle follows the session end and the validity of
/// the credential that bounds it.
#[allow(clippy::too_many_arguments)]
async fn sessions(
    query: &Page,
    tx: &mut Transaction<'_, Postgres>,
    page: &BoundPage<'_>,
    agent: Uuid,
    after: Option<Key>,
    until: OffsetDateTime,
    at: OffsetDateTime,
    deadline: &mut OffsetDateTime,
) -> Result<String, TaskFailure> {
    let only = match query.target {
        TaskCollection::AgentSession { session_id, .. } => Some(uuid_of(session_id)),
        _ => None,
    };
    let rows = sqlx::query(
        "SELECT s.session_id, s.capability_revision::bigint AS revision, s.last_seen_at,
                s.ended_at, s.reported_work_state, t.revoked_at, t.expires_at
         FROM aw.agent_sessions s JOIN aw.api_tokens t
           ON (t.workspace_id,t.principal_id,t.api_token_id)
              =(s.workspace_id,s.agent_id,s.api_token_id)
         WHERE s.workspace_id=$1 AND s.agent_id=$2
           AND ($3::uuid IS NULL OR s.session_id > $3)
           AND ($4::uuid IS NULL OR s.session_id = $4)
         ORDER BY s.session_id LIMIT $5",
    )
    .bind(query.workspace)
    .bind(agent)
    .bind(after.map(|key| key.2))
    .bind(only)
    .bind(query.limit + 1)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    let more = rows.len() > query.limit as usize;
    let mut items = Vec::new();
    let mut last = None;
    for row in rows.into_iter().take(query.limit as usize) {
        let id: Uuid = row.try_get("session_id").map_err(unavailable)?;
        let ended: Option<OffsetDateTime> = row.try_get("ended_at").map_err(unavailable)?;
        let reported: Option<String> = row.try_get("reported_work_state").map_err(unavailable)?;
        let revoked: Option<OffsetDateTime> = row.try_get("revoked_at").map_err(unavailable)?;
        let expires: OffsetDateTime = row.try_get("expires_at").map_err(unavailable)?;
        let lifecycle = if ended.is_some() || revoked.is_some() {
            "stopped"
        } else if expires <= at {
            "expired"
        } else {
            *deadline = (*deadline).min(expires);
            "active"
        };
        let presence = if lifecycle != "active" {
            "offline"
        } else if reported.is_some() {
            "online"
        } else {
            "unknown"
        };
        // The contract requires an observation time; never substitute one.
        let seen: Option<OffsetDateTime> = row.try_get("last_seen_at").map_err(unavailable)?;
        let mut item = json!({
            "session_id": id,
            "agent_id": agent,
            "revision": row.try_get::<i64,_>("revision").map_err(unavailable)?.to_string(),
            "presence": presence,
            "lifecycle": lifecycle,
            "capabilities": {
                "selected_version": SESSION_VERSION,
                "capabilities": {},
                "deployment_incarnation": query.incarnation,
            },
            "last_seen_at": ts(seen.ok_or(TaskFailure::Unavailable)?),
        });
        if let Some(ended) = ended {
            item["ended_at"] = json!(ts(ended));
        }
        items.push(item);
        last = Some(Key(0, until, id));
    }
    if only.is_some() {
        return items
            .pop()
            .map(|item| item.to_string())
            .ok_or(TaskFailure::NotFound);
    }
    Ok(page.finish(items, if more { last.as_ref() } else { None }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agents_cursor_uses_database_sample_and_does_not_extend_on_handoff() {
        let access = Access {
            principal_id: Uuid::from_u128(1),
            kind: PrincipalKind::Human,
            class: ProofClass::WebSession,
            role: None,
            owner_role: None,
            owner_principal_id: None,
            scopes: Vec::new(),
            token_id: None,
            user_id: None,
            web_session_id: None,
            request_id: None,
        };
        let page = |prepared_at| {
            Page::new(
                ListTaskPage {
                    proof: Proof {
                        class: ProofClass::WebSession,
                        hex: String::new(),
                        request_id: None,
                    },
                    workspace_id: [2; 16],
                    target: TaskCollection::Agents { project_id: None },
                    limit: 1,
                    cursor: None,
                    cursor_key: [3; 32],
                    incarnation: [4; 16],
                },
                &access,
                0,
                Uuid::from_u128(5),
                &CredentialDigest::from_storage([6; 32]),
                prepared_at,
            )
            .expect("prepare page")
        };

        // A synthetic PostgreSQL clock far from the process wall clock catches
        // any host-time bound, with no sleeps or operating system clock changes.
        let prepared = OffsetDateTime::UNIX_EPOCH + Duration::days(1);
        let initially = page(prepared);
        let cutoff = prepared + Duration::minutes(15);
        let later = prepared + Duration::minutes(4);
        assert_eq!(
            cursor_until(&initially, None, prepared).expect("initial"),
            cutoff
        );
        assert_eq!(
            cursor_until(&initially, None, later).expect("handoff"),
            cutoff
        );
        assert!(matches!(
            cursor_until(&initially, None, cutoff),
            Err(TaskFailure::Gone("cursor_expired"))
        ));

        let key = Key(0, cutoff, Uuid::from_u128(7));
        let continuation = page(later);
        assert_eq!(
            cursor_until(&continuation, Some(&key), later).expect("continuation"),
            cutoff
        );
        assert!(matches!(
            cursor_until(&continuation, Some(&key), cutoff),
            Err(TaskFailure::Gone("cursor_expired"))
        ));

        // Child-agent cursors use the same database-sampled cutoff and scope binding.
        let child_page = Page::new(
            ListTaskPage {
                proof: Proof {
                    class: ProofClass::WebSession,
                    hex: String::new(),
                    request_id: None,
                },
                workspace_id: [2; 16],
                target: TaskCollection::AgentChildren { agent_id: [9; 16] },
                limit: 1,
                cursor: None,
                cursor_key: [3; 32],
                incarnation: [4; 16],
            },
            &access,
            0,
            Uuid::from_u128(5),
            &CredentialDigest::from_storage([6; 32]),
            prepared,
        )
        .expect("prepare child page");
        assert_eq!(
            cursor_until(&child_page, None, prepared).expect("child initial"),
            cutoff
        );
        assert!(matches!(
            cursor_until(&child_page, None, cutoff),
            Err(TaskFailure::Gone("cursor_expired"))
        ));
    }
}
