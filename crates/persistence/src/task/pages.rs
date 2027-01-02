//! Authorized collections with scoped keyset pagination.
mod agents;
mod artifact_versions;
mod communication;
mod credentials;
mod dead_letters;
mod grants;
mod groups;
mod integrations;
mod messages;
mod recovery;
mod search;
mod send_message;
mod subscriptions;

use super::{disclosure::action_list_only, *};
use aw_application::task::{ListTaskPage, TaskCollection};

pub(super) use communication::mark as mark_inbox;
pub(super) use send_message::send as send_message;
pub(super) use subscriptions::{subscribe, unsubscribe};

pub(super) struct Page {
    agent_cursor_until: OffsetDateTime,
    incarnation: Uuid,
    workspace: Uuid,
    target: TaskCollection,
    cursor: Option<String>,
    limit: i64,
    authority: Hmac<Sha256>,
    signer: Hmac<Sha256>,
}

struct BoundPage<'a> {
    workspace: Uuid,
    limit: i64,
    signer: &'a Hmac<Sha256>,
    scope: [u8; 32],
}

// Signed seek keys refer only to an already disclosed row. Tasks use
// (-priority or 0, creation time, UUID). Checkpoints, results and artifact versions use
// (expiry, descending server timestamp, UUID).
struct Key(i64, OffsetDateTime, Uuid);

impl BoundPage<'_> {
    fn sign(&self, payload: &str) -> [u8; 32] {
        let mut mac = self.signer.clone();
        mac.update(payload.as_bytes());
        mac.finalize().into_bytes().into()
    }

    fn encode(&self, key: &Key) -> String {
        let payload = format!(
            "lp2.{}.{}.{}.{}",
            hex_encode(&self.scope),
            key.0,
            timestamp_micros(key.1),
            key.2
        );
        format!("{payload}.{}", hex_encode(&self.sign(&payload)))
    }

    fn decode(&self, cursor: &str) -> Result<Key, TaskFailure> {
        let invalid = TaskFailure::Cursor;
        if !(16..=2048).contains(&cursor.len()) {
            return Err(invalid);
        }
        let (payload, tag) = cursor.rsplit_once('.').ok_or(invalid)?;
        let signature = hex_decode::<32>(tag).ok_or(invalid)?;
        if !same_bytes(&signature, &self.sign(payload)) {
            return Err(invalid);
        }
        let mut fields = payload.split('.');
        if fields.next() != Some("lp2") {
            return Err(invalid);
        }
        let scope = hex_decode::<32>(fields.next().ok_or(invalid)?).ok_or(invalid)?;
        if !same_bytes(&scope, &self.scope) {
            return Err(TaskFailure::Conflict(TaskConflict::ScopeChanged));
        }
        let rank = fields.next().ok_or(invalid)?.parse().map_err(|_| invalid)?;
        let micros = fields.next().ok_or(invalid)?.parse().map_err(|_| invalid)?;
        let id = fields.next().ok_or(invalid)?.parse().map_err(|_| invalid)?;
        Ok(Key(rank, from_epoch_us(micros)?, id))
    }

    fn finish(&self, items: Vec<Value>, next: Option<&Key>) -> String {
        json!({"items": items, "next_cursor": next.map(|key| self.encode(key))}).to_string()
    }
}

/// The expiry of the caller's bearer. A ceiling with more than action names is refused.
async fn plain_token_expiry(
    tx: &mut Transaction<'_, Postgres>,
    workspace: Uuid,
    access: &Access,
) -> Result<Option<OffsetDateTime>, TaskFailure> {
    let Some(token) = access.token_id else {
        return Ok(None);
    };
    let (ceiling, expiry): (Value, OffsetDateTime) = sqlx::query_as(
        "SELECT permission_ceiling, expires_at FROM aw.api_tokens
         WHERE workspace_id = $1 AND api_token_id = $2 AND principal_id = $3",
    )
    .bind(workspace)
    .bind(token)
    .bind(access.principal_id)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?
    .ok_or(TaskFailure::InvalidCredential)?;
    if !action_list_only(&ceiling) {
        return Err(TaskFailure::PermissionDenied);
    }
    Ok(Some(expiry))
}

/// Whether a list of the caller's own rows is served to them at all. A write that must
/// agree with such a list starts here.
async fn serves(
    tx: &mut Transaction<'_, Postgres>,
    workspace: Uuid,
    actor: &Access,
    read: Action,
) -> Result<bool, TaskFailure> {
    if !actor.allows(read) {
        return Ok(false);
    }
    match plain_token_expiry(tx, workspace, actor).await {
        Ok(_) => (),
        Err(TaskFailure::PermissionDenied) => return Ok(false),
        Err(error) => return Err(error),
    }
    // Lists are not served to child agents: they have no delegation template yet.
    let child: bool = sqlx::query_scalar(
        "SELECT EXISTS (SELECT FROM aw.agents
         WHERE workspace_id = $1 AND agent_id = $2 AND parent_agent_id IS NOT NULL)",
    )
    .bind(workspace)
    .bind(actor.principal_id)
    .fetch_one(&mut **tx)
    .await
    .map_err(unavailable)?;
    Ok(!child)
}

impl Page {
    pub(super) fn new(
        command: ListTaskPage,
        access: &Access,
        epoch: i64,
        history: Uuid,
        digest: &CredentialDigest,
        prepared_at: OffsetDateTime,
    ) -> Result<Self, TaskFailure> {
        if !(1..=200).contains(&command.limit) {
            return Err(TaskFailure::InvalidRequest);
        }
        let scope = match &command.target {
            TaskCollection::Inbox => json!(["inbox"]),
            TaskCollection::DeadLetters => json!(["dead-letters"]),
            TaskCollection::Projects => json!(["projects"]),
            TaskCollection::Groups => json!(["groups"]),
            TaskCollection::Integrations => json!(["integrations"]),
            TaskCollection::Subscriptions => json!(["subscriptions"]),
            TaskCollection::Messages {
                project_id,
                task_id,
                before,
                after,
                oldest,
            } => json!(["messages", project_id, task_id, before, after, oldest]),
            TaskCollection::Message { message_id } => json!(["message", message_id]),
            TaskCollection::Credentials => json!(["credentials"]),
            TaskCollection::Project { project_id } => json!(["project", project_id]),
            TaskCollection::Repositories { project_id } => json!(["repositories", project_id]),
            TaskCollection::ProjectGrants { project_id } => json!(["project-grants", project_id]),
            TaskCollection::ExternalOperations {
                project_id,
                task_id,
            } => json!(["git-operations", project_id, task_id]),
            TaskCollection::Agents { project_id } => json!(["agents", project_id]),
            TaskCollection::Agent { agent_id } => json!(["agent", agent_id]),
            TaskCollection::AgentChildren { agent_id } => json!(["agent-children", agent_id]),
            TaskCollection::AgentSessions { agent_id } => json!(["agent-sessions", agent_id]),
            TaskCollection::AgentSession {
                agent_id,
                session_id,
            } => json!(["agent-session", agent_id, session_id]),
            TaskCollection::Tasks {
                project_id,
                status,
                agent_id,
                oldest,
            } => json!(["tasks", project_id, status, agent_id, oldest]),
            TaskCollection::Checkpoints { task_id } => json!(["checkpoints", task_id]),
            TaskCollection::Checkpoint {
                task_id,
                checkpoint_id,
            } => json!(["checkpoint", task_id, checkpoint_id]),
            TaskCollection::ArtifactUpload { upload_id } => {
                json!(["artifact-upload", upload_id])
            }
            TaskCollection::Folders { project_id } => json!(["folders", project_id]),
            TaskCollection::Artifacts {
                project_id,
                task_id,
            } => json!(["artifacts", project_id, task_id]),
            TaskCollection::Artifact { artifact_id } => json!(["artifact", artifact_id]),
            TaskCollection::ArtifactVersions { artifact_id } => {
                json!(["artifact-versions", artifact_id])
            }
            TaskCollection::Results { task_id } => json!(["results", task_id]),
            TaskCollection::Recoveries { task_id } => json!(["recoveries", task_id]),
            TaskCollection::Reviews { task_id } => json!(["reviews", task_id]),
            TaskCollection::Knowledge {
                project_id,
                kind,
                status,
                oldest,
            } => json!(["knowledge", project_id, kind, status, oldest]),
            TaskCollection::KnowledgeVersions { knowledge_id } => {
                json!(["knowledge-versions", knowledge_id])
            }
            TaskCollection::Search {
                query,
                kind,
                project_id,
            } => json!(["search", query, kind, project_id]),
        };
        let mut signer = Hmac::<Sha256>::new_from_slice(&command.cursor_key)
            .map_err(|_| TaskFailure::Unavailable)?;
        signer.update(b"aw/task-collection/v2\0");
        signer.update(&command.incarnation);
        signer.update(&command.workspace_id);
        signer.update(access.principal_id.as_bytes());
        signer.update(digest.as_storage_bytes());
        signer.update(&command.limit.to_le_bytes());
        signer.update(scope.to_string().as_bytes());
        // The outer MAC distinguishes an invalid handle from a valid handle
        // whose authority changed. Internal revisions never appear on the wire.
        let mut authority = signer.clone();
        authority.update(b"\0visibility\0");
        authority.update(&fingerprint(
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
        Ok(Self {
            // Mint once from PostgreSQL time. Reprojection at the transport
            // fence uses this same bound, but rechecks it and current authority.
            agent_cursor_until: prepared_at + Duration::minutes(15),
            incarnation: uuid_of(command.incarnation),
            workspace: uuid_of(command.workspace_id),
            target: command.target,
            cursor: command.cursor,
            limit: command.limit,
            authority,
            signer,
        })
    }

    pub(super) async fn project(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        access: &Access,
        at: OffsetDateTime,
        deadline: &mut OffsetDateTime,
    ) -> Result<String, TaskFailure> {
        if let TaskCollection::DeadLetters = self.target {
            let mut authority = self.authority.clone();
            if let Some(expiry) = plain_token_expiry(tx, self.workspace, access).await? {
                authority.update(&timestamp_micros(expiry).to_le_bytes());
            }
            return dead_letters::project(self, tx, access, at, deadline, authority).await;
        }
        let is_search = matches!(&self.target, TaskCollection::Search { .. });
        let reads: &[Action] = match &self.target {
            TaskCollection::Recoveries { .. } => &[Action::RecoveryRead],
            TaskCollection::Credentials => &[Action::CredentialsManage],
            TaskCollection::Inbox => &[Action::InboxRead],
            TaskCollection::DeadLetters => &[Action::AuditRead],
            TaskCollection::Subscriptions => &[Action::EventsRead],
            TaskCollection::Messages { .. } | TaskCollection::Message { .. } => {
                &[Action::MessagesRead]
            }
            TaskCollection::Projects | TaskCollection::Project { .. } => &[Action::ProjectsRead],
            TaskCollection::Repositories { .. } => &[Action::ProjectsRead, Action::GitRead],
            TaskCollection::ProjectGrants { .. } => &[Action::ProjectsManage],
            TaskCollection::ExternalOperations { .. } => &[Action::GitRead],
            TaskCollection::Agents { .. }
            | TaskCollection::Agent { .. }
            | TaskCollection::AgentChildren { .. }
            | TaskCollection::AgentSessions { .. }
            | TaskCollection::AgentSession { .. } => &[Action::AgentsRead],
            TaskCollection::Knowledge { .. } | TaskCollection::KnowledgeVersions { .. } => {
                &[Action::KnowledgeRead]
            }
            TaskCollection::Folders { .. }
            | TaskCollection::Artifacts { .. }
            | TaskCollection::Artifact { .. }
            | TaskCollection::ArtifactVersions { .. } => &[Action::ArtifactsRead],
            TaskCollection::Groups
            | TaskCollection::Integrations
            | TaskCollection::Search { .. } => &[Action::WorkspaceRead],
            TaskCollection::ArtifactUpload { .. } => &[Action::ArtifactsWrite],
            TaskCollection::Tasks { .. }
            | TaskCollection::Checkpoints { .. }
            | TaskCollection::Checkpoint { .. }
            | TaskCollection::Results { .. }
            | TaskCollection::Reviews { .. } => &[Action::TasksRead],
        };
        if reads.iter().any(|action| !access.allows(*action)) {
            return Err(TaskFailure::PermissionDenied);
        }
        let mut authority = self.authority.clone();
        if let Some(expiry) = plain_token_expiry(tx, self.workspace, access).await? {
            authority.update(&timestamp_micros(expiry).to_le_bytes());
        }
        if let TaskCollection::Inbox = self.target {
            return communication::inbox(self, tx, access, at, deadline, authority).await;
        }
        if let TaskCollection::Groups = self.target {
            return groups::project(self, tx, at, deadline, authority).await;
        }
        if let TaskCollection::ProjectGrants { project_id } = self.target {
            return grants::project(
                self,
                tx,
                access,
                uuid_of(project_id),
                at,
                deadline,
                authority,
            )
            .await;
        }
        if let TaskCollection::Integrations = self.target {
            return integrations::project(self, tx, at, deadline, authority).await;
        }
        if let TaskCollection::Subscriptions = self.target {
            return subscriptions::project(self, tx, access, at, deadline, authority).await;
        }
        if matches!(
            self.target,
            TaskCollection::Messages { .. } | TaskCollection::Message { .. }
        ) {
            return messages::project(self, tx, access, at, deadline, authority).await;
        }
        if let TaskCollection::Credentials = self.target {
            return credentials::project(self, tx, access, at, deadline, authority).await;
        }
        if matches!(
            self.target,
            TaskCollection::Agents { .. }
                | TaskCollection::Agent { .. }
                | TaskCollection::AgentChildren { .. }
                | TaskCollection::AgentSessions { .. }
                | TaskCollection::AgentSession { .. }
        ) {
            return agents::project(self, tx, access, at, deadline, authority).await;
        }
        let artifact_task_project = if let TaskCollection::Artifacts {
            task_id: Some(task_id),
            ..
        } = self.target
        {
            let task_project: Uuid = sqlx::query_scalar(
                "SELECT project_id FROM aw.tasks
                 WHERE workspace_id = $1 AND task_id = $2 AND archived_at IS NULL
                   AND task_scope = '{}'::jsonb",
            )
            .bind(self.workspace)
            .bind(uuid_of(task_id))
            .fetch_optional(&mut **tx)
            .await
            .map_err(unavailable)?
            .ok_or(TaskFailure::NotFound)?;
            match disclosure::gate_project_actions(
                tx,
                access,
                self.workspace,
                task_project,
                &[Action::TasksRead],
                at,
                deadline,
            )
            .await
            {
                Ok(()) => Some(task_project),
                Err(TaskFailure::PermissionDenied | TaskFailure::NotFound) => {
                    return Err(TaskFailure::NotFound);
                }
                Err(error) => return Err(error),
            }
        } else {
            None
        };
        let upload = if let TaskCollection::ArtifactUpload { upload_id } = self.target {
            Some(
                crate::artifact::upload_target(tx, access, self.workspace, uuid_of(upload_id))
                    .await?,
            )
        } else {
            None
        };
        let artifact_detail = if let TaskCollection::Artifact { artifact_id } = self.target {
            Some(crate::artifact::artifact_target(tx, self.workspace, uuid_of(artifact_id)).await?)
        } else {
            None
        };
        let artifact = if let TaskCollection::ArtifactVersions { artifact_id } = self.target {
            Some(artifact_versions::target(tx, self.workspace, uuid_of(artifact_id)).await?)
        } else {
            None
        };
        let knowledge = if let TaskCollection::KnowledgeVersions { knowledge_id } = self.target {
            Some(
                crate::knowledge::knowledge_target(tx, self.workspace, uuid_of(knowledge_id))
                    .await?,
            )
        } else {
            None
        };
        // Unsupported task-specific policy is not an implicit grant. Reject
        // nonempty scope equally on list rows, direct targets and linked IDs.
        let filter = match &self.target {
            TaskCollection::ArtifactUpload { .. } => {
                upload.as_ref().and_then(|target| target.project_id)
            }
            // Folders gate every project, so that a parent in another project is
            // judged by the same set as the listed rows. The filter applies below.
            TaskCollection::Projects | TaskCollection::Folders { .. } => None,
            TaskCollection::Artifact { .. } => artifact_detail
                .as_ref()
                .and_then(|target| target.project_id),
            TaskCollection::ArtifactVersions { .. } => {
                artifact.as_ref().and_then(|target| target.project_id)
            }
            TaskCollection::KnowledgeVersions { .. } => {
                knowledge.as_ref().and_then(|target| target.project_id)
            }
            TaskCollection::Project { project_id }
            | TaskCollection::Repositories { project_id } => Some(uuid_of(*project_id)),
            TaskCollection::ExternalOperations {
                project_id,
                task_id,
            } => {
                let project = project_id.map(uuid_of);
                if let Some(task_id) = task_id {
                    let actual: Uuid = sqlx::query_scalar("SELECT project_id FROM aw.tasks
                        WHERE workspace_id=$1 AND task_id=$2 AND archived_at IS NULL AND task_scope='{}'::jsonb")
                        .bind(self.workspace).bind(uuid_of(*task_id)).fetch_optional(&mut **tx)
                        .await.map_err(unavailable)?.ok_or(TaskFailure::NotFound)?;
                    if project.is_some_and(|p| p != actual) {
                        return Err(TaskFailure::NotFound);
                    }
                    Some(actual)
                } else {
                    project
                }
            }
            TaskCollection::Inbox
            | TaskCollection::DeadLetters
            | TaskCollection::Groups
            | TaskCollection::ProjectGrants { .. }
            | TaskCollection::Integrations
            | TaskCollection::Subscriptions
            | TaskCollection::Messages { .. }
            | TaskCollection::Message { .. }
            | TaskCollection::Credentials
            | TaskCollection::Agents { .. }
            | TaskCollection::Agent { .. }
            | TaskCollection::AgentChildren { .. }
            | TaskCollection::AgentSessions { .. }
            | TaskCollection::AgentSession { .. } => {
                return Err(TaskFailure::InvalidRequest);
            }
            TaskCollection::Tasks { project_id, .. }
            | TaskCollection::Artifacts { project_id, .. }
            | TaskCollection::Knowledge { project_id, .. }
            | TaskCollection::Search { project_id, .. } => project_id.map(uuid_of),
            TaskCollection::Checkpoints { task_id }
            | TaskCollection::Checkpoint { task_id, .. }
            | TaskCollection::Results { task_id }
            | TaskCollection::Reviews { task_id }
            | TaskCollection::Recoveries { task_id } => Some(
                sqlx::query_scalar(
                    "SELECT project_id FROM aw.tasks
                 WHERE workspace_id = $1 AND task_id = $2 AND archived_at IS NULL
                   AND task_scope = '{}'::jsonb",
                )
                .bind(self.workspace)
                .bind(uuid_of(*task_id))
                .fetch_optional(&mut **tx)
                .await
                .map_err(unavailable)?
                .ok_or(TaskFailure::NotFound)?,
            ),
        };
        let candidates = match filter {
            Some(id) => vec![id],
            None if artifact.is_some()
                || artifact_detail.is_some()
                || upload.is_some()
                || knowledge.is_some() =>
            {
                Vec::new()
            }
            None => sqlx::query_scalar(
                "SELECT project_id FROM aw.projects WHERE workspace_id = $1 AND archived_at IS NULL ORDER BY project_id")
                .bind(self.workspace).fetch_all(&mut **tx).await.map_err(unavailable)?,
        };
        if artifact_detail
            .as_ref()
            .is_some_and(|target| target.project_id.is_none())
        {
            apply_gate(disclosure::evaluate_workspace_visibility(
                access,
                &[Action::ArtifactsRead],
            ))?;
        }
        if upload
            .as_ref()
            .is_some_and(|target| target.project_id.is_none())
        {
            apply_gate(disclosure::evaluate_workspace_visibility(
                access,
                &[Action::ArtifactsWrite],
            ))?;
        }
        if knowledge
            .as_ref()
            .is_some_and(|target| target.project_id.is_none())
        {
            apply_gate(disclosure::evaluate_workspace_visibility(
                access,
                &[Action::KnowledgeRead],
            ))?;
        }
        // Apply the shared, owner-bounded gate before sorting, including the
        // overflow row. Hidden explicit targets are not empty successful pages.
        let mut searchable = search::Projects::new(self.workspace);
        let mut projects = Vec::new();
        let mut git_task_projects = Vec::new();
        for id in candidates {
            if let TaskCollection::Search { kind, .. } = &self.target {
                if searchable
                    .admit(tx, access, id, kind.as_deref(), at, deadline)
                    .await?
                {
                    projects.push(id);
                }
                continue;
            }
            let required = if matches!(self.target, TaskCollection::Recoveries { .. }) {
                &[Action::RecoveryRead, Action::TasksRead][..]
            } else {
                reads
            };
            match disclosure::gate_project_actions(
                tx,
                access,
                self.workspace,
                id,
                required,
                at,
                deadline,
            )
            .await
            {
                Ok(()) => projects.push(id),
                Err(TaskFailure::NotFound) if filter.is_none() => continue,
                Err(error) => return Err(error),
            }
            if let TaskCollection::ExternalOperations { task_id, .. } = &self.target {
                match disclosure::gate_project_actions(
                    tx,
                    access,
                    self.workspace,
                    id,
                    &[Action::TasksRead],
                    at,
                    deadline,
                )
                .await
                {
                    Ok(()) => git_task_projects.push(id),
                    Err(TaskFailure::PermissionDenied | TaskFailure::NotFound)
                        if task_id.is_none() => {}
                    Err(TaskFailure::PermissionDenied) => return Err(TaskFailure::NotFound),
                    Err(error) => return Err(error),
                }
            }
        }
        // Grant expiry can narrow the effective project set without changing
        // the workspace epoch. Bind only currently applicable, ordered grants.
        let mut grant_projects = projects.clone();
        if let Some(task_project) = artifact_task_project
            && !grant_projects.contains(&task_project)
        {
            grant_projects.push(task_project);
        }
        let grants = sqlx::query(
            "SELECT project_id, grant_id, principal_id, permission_scope, revision, expires_at,
                    parent_grant_id
             FROM aw.project_grants
             WHERE workspace_id = $1 AND project_id = ANY($2)
               AND (principal_id = $3 OR principal_id = $4) AND revoked_at IS NULL
               AND (expires_at IS NULL OR expires_at > $5)
             ORDER BY project_id, grant_id",
        )
        .bind(self.workspace)
        .bind(&grant_projects)
        .bind(access.principal_id)
        .bind(access.owner_principal_id)
        .bind(at)
        .fetch_all(&mut **tx)
        .await
        .map_err(unavailable)?;
        let mut unsupported = std::collections::BTreeSet::new();
        let mut active = Vec::new();
        for row in grants {
            let project: Uuid = row.try_get("project_id").map_err(unavailable)?;
            let scope: Value = row.try_get("permission_scope").map_err(unavailable)?;
            if !action_list_only(&scope)
                || row
                    .try_get::<Option<Uuid>, _>("parent_grant_id")
                    .map_err(unavailable)?
                    .is_some()
            {
                unsupported.insert(project);
                continue;
            }
            let expiry: Option<OffsetDateTime> = row.try_get("expires_at").map_err(unavailable)?;
            let grant = fingerprint(
                "grant",
                &json!([
                    project,
                    row.try_get::<Uuid, _>("grant_id").map_err(unavailable)?,
                    row.try_get::<Uuid, _>("principal_id")
                        .map_err(unavailable)?,
                    row.try_get::<i64, _>("revision").map_err(unavailable)?,
                    scope,
                    expiry.map(timestamp_micros),
                ]),
            )?;
            active.push((project, grant, expiry));
        }
        if !is_search
            && (filter.is_some_and(|id| unsupported.contains(&id))
                || artifact_task_project.is_some_and(|id| unsupported.contains(&id)))
        {
            return Err(TaskFailure::NotFound);
        }
        projects.retain(|id| !unsupported.contains(id));
        if is_search {
            searchable.retain(|id| !unsupported.contains(id));
            authority.update(&fingerprint("search-projects", &json!(searchable.by_kind))?);
        }
        if matches!(self.target, TaskCollection::ExternalOperations { .. }) {
            git_task_projects.retain(|id| !unsupported.contains(id));
            authority.update(&fingerprint(
                "git-task-projects",
                &json!(git_task_projects),
            )?);
        }
        let folder_project = match self.target {
            TaskCollection::Folders { project_id } => project_id.map(uuid_of),
            _ => None,
        };
        if folder_project.is_some_and(|id| !projects.contains(&id)) {
            return Err(TaskFailure::NotFound);
        }
        let include_workspace_folders = matches!(self.target, TaskCollection::Folders { .. })
            && disclosure::evaluate_workspace_visibility(access, &[Action::ArtifactsRead])
                == Gate::Allowed;
        if matches!(self.target, TaskCollection::Folders { .. }) {
            authority.update(&fingerprint(
                "folders-workspace",
                &json!(include_workspace_folders),
            )?);
        }
        let include_workspace_artifacts = matches!(self.target, TaskCollection::Artifacts { .. })
            && filter.is_none()
            && disclosure::evaluate_workspace_visibility(access, &[Action::ArtifactsRead])
                == Gate::Allowed;
        if matches!(self.target, TaskCollection::Artifacts { .. }) {
            authority.update(&fingerprint(
                "artifacts-workspace",
                &json!(include_workspace_artifacts),
            )?);
            authority.update(&fingerprint(
                "artifacts-task-project",
                &json!(artifact_task_project),
            )?);
        }
        let include_workspace_knowledge = matches!(self.target, TaskCollection::Knowledge { .. })
            && filter.is_none()
            && disclosure::evaluate_workspace_visibility(access, &[Action::KnowledgeRead])
                == Gate::Allowed;
        if matches!(self.target, TaskCollection::Knowledge { .. }) {
            authority.update(&fingerprint(
                "knowledge-workspace",
                &json!(include_workspace_knowledge),
            )?);
        }
        authority.update(&fingerprint("projects", &json!(projects))?);
        for (project, grant, expiry) in active {
            if !unsupported.contains(&project) {
                authority.update(&grant);
                if let Some(expiry) = expiry {
                    *deadline = (*deadline).min(expiry);
                }
            }
        }
        let page = BoundPage {
            workspace: self.workspace,
            limit: self.limit,
            signer: &self.signer,
            scope: authority.finalize().into_bytes().into(),
        };
        let after = self
            .cursor
            .as_deref()
            .map(|raw| page.decode(raw))
            .transpose()?;
        match &self.target {
            TaskCollection::Project { .. } => {
                let rows =
                    crate::identity::project_page_rows(tx, self.workspace, &projects, None, 1)
                        .await?;
                rows.into_iter()
                    .next()
                    .map(|(_, project)| project.to_string())
                    .ok_or(TaskFailure::NotFound)
            }
            TaskCollection::Projects
            | TaskCollection::Repositories { .. }
            | TaskCollection::ExternalOperations { .. }
            | TaskCollection::Recoveries { .. } => {
                let until = after.as_ref().map_or(self.agent_cursor_until, |k| k.1);
                if until <= at {
                    return Err(TaskFailure::Gone("cursor_expired"));
                }
                *deadline = (*deadline).min(until);
                let after_id = after.map(|k| k.2);
                let rows = match &self.target {
                    TaskCollection::Projects => {
                        crate::identity::project_page_rows(
                            tx,
                            self.workspace,
                            &projects,
                            after_id,
                            self.limit + 1,
                        )
                        .await?
                    }
                    TaskCollection::Repositories { project_id } => {
                        crate::git::repository_page_rows(
                            tx,
                            self.workspace,
                            uuid_of(*project_id),
                            after_id,
                            self.limit + 1,
                        )
                        .await?
                    }
                    TaskCollection::ExternalOperations { task_id, .. } => {
                        crate::git::operation_page_rows(
                            tx,
                            crate::git::OperationPage {
                                workspace: self.workspace,
                                reader: access.principal_id,
                                projects: &projects,
                                task_projects: &git_task_projects,
                                task_filter: task_id.map(uuid_of),
                                after: after_id,
                                limit: self.limit + 1,
                            },
                        )
                        .await?
                    }
                    TaskCollection::Recoveries { task_id } => {
                        recovery::rows(
                            tx,
                            self.workspace,
                            uuid_of(*task_id),
                            after_id,
                            self.limit + 1,
                        )
                        .await?
                    }
                    _ => unreachable!(),
                };
                let more = rows.len() > self.limit as usize;
                let mut key = None;
                let items = rows
                    .into_iter()
                    .take(self.limit as usize)
                    .map(|(id, item)| {
                        key = Some(Key(0, until, id));
                        item
                    })
                    .collect();
                Ok(page.finish(items, if more { key.as_ref() } else { None }))
            }
            TaskCollection::Inbox
            | TaskCollection::DeadLetters
            | TaskCollection::Groups
            | TaskCollection::ProjectGrants { .. }
            | TaskCollection::Integrations
            | TaskCollection::Subscriptions
            | TaskCollection::Messages { .. }
            | TaskCollection::Message { .. }
            | TaskCollection::Credentials
            | TaskCollection::Agents { .. }
            | TaskCollection::Agent { .. }
            | TaskCollection::AgentChildren { .. }
            | TaskCollection::AgentSessions { .. }
            | TaskCollection::AgentSession { .. } => Err(TaskFailure::InvalidRequest),
            TaskCollection::Tasks {
                status,
                agent_id,
                oldest,
                ..
            } => {
                let agent = agent_id.map(uuid_of);
                if let Some(agent) = agent {
                    self.check_agent(tx, access, agent, at, deadline).await?;
                }
                tasks(
                    tx,
                    &page,
                    after,
                    &projects,
                    status.as_deref(),
                    agent,
                    *oldest,
                )
                .await
            }
            TaskCollection::Checkpoints { task_id } | TaskCollection::Results { task_id } => {
                let until = match &after {
                    Some(key) => from_epoch_us(i128::from(key.0))?,
                    None => self.agent_cursor_until,
                };
                if until <= at {
                    return Err(TaskFailure::Gone("cursor_expired"));
                }
                *deadline = (*deadline).min(until);
                let task_id = uuid_of(*task_id);
                if matches!(self.target, TaskCollection::Checkpoints { .. }) {
                    checkpoints(tx, &page, after, task_id, until).await
                } else {
                    results(tx, &page, after, task_id, until).await
                }
            }
            TaskCollection::Checkpoint {
                task_id,
                checkpoint_id,
            } => {
                checkpoint(
                    tx,
                    self.workspace,
                    uuid_of(*task_id),
                    uuid_of(*checkpoint_id),
                )
                .await
            }
            TaskCollection::ArtifactUpload { .. } => {
                let target = upload.ok_or(TaskFailure::NotFound)?;
                Ok(target.project(at, deadline))
            }
            TaskCollection::Folders { .. } => {
                let until = cursor_until(after.as_ref(), self.agent_cursor_until, at)?;
                *deadline = (*deadline).min(until);
                let (rows, has_more) = crate::artifact::folder_page_rows(
                    tx,
                    crate::artifact::FolderPage {
                        workspace: self.workspace,
                        projects: &projects,
                        include_workspace_level: include_workspace_folders,
                        project_id: folder_project,
                        after: after.map(|key| (key.1, key.2)),
                        limit: self.limit,
                    },
                )
                .await?;
                let mut last = None;
                let mut items = Vec::with_capacity(rows.len());
                for (created_at, id, body) in rows {
                    last = Some(Key(timestamp_micros(until), created_at, id));
                    items.push(body);
                }
                Ok(page.finish(items, if has_more { last.as_ref() } else { None }))
            }
            TaskCollection::Artifacts { task_id, .. } => {
                let until = cursor_until(after.as_ref(), self.agent_cursor_until, at)?;
                *deadline = (*deadline).min(until);
                let (rows, has_more) = crate::artifact::artifact_page_rows(
                    tx,
                    access,
                    at,
                    deadline,
                    crate::artifact::ArtifactPage {
                        workspace: self.workspace,
                        projects: &projects,
                        include_workspace_level: include_workspace_artifacts,
                        task_id: task_id.map(uuid_of),
                        after: after.map(|key| (key.1, key.2)),
                        limit: self.limit,
                    },
                )
                .await?;
                let mut last = None;
                let mut items = Vec::with_capacity(rows.len());
                for (created_at, id, body) in rows {
                    last = Some(Key(timestamp_micros(until), created_at, id));
                    items.push(body);
                }
                Ok(page.finish(items, if has_more { last.as_ref() } else { None }))
            }
            TaskCollection::Artifact { .. } => {
                let target = artifact_detail.ok_or(TaskFailure::NotFound)?;
                crate::artifact::artifact_detail(tx, access, self.workspace, &target, at, deadline)
                    .await
            }
            TaskCollection::ArtifactVersions { .. } => {
                let until = match &after {
                    Some(key) => from_epoch_us(i128::from(key.0))?,
                    None => self.agent_cursor_until,
                };
                if until <= at {
                    return Err(TaskFailure::Gone("cursor_expired"));
                }
                *deadline = (*deadline).min(until);
                let artifact = artifact.ok_or(TaskFailure::NotFound)?;
                artifact_versions::history(tx, &page, after, artifact, until).await
            }
            TaskCollection::Reviews { task_id } => {
                reviews(tx, &page, after, uuid_of(*task_id)).await
            }
            TaskCollection::Knowledge {
                kind,
                status,
                oldest,
                ..
            } => {
                let until = match &after {
                    Some(key) => from_epoch_us(i128::from(key.0))?,
                    None => self.agent_cursor_until,
                };
                if until <= at {
                    return Err(TaskFailure::Gone("cursor_expired"));
                }
                *deadline = (*deadline).min(until);
                let (rows, has_more) = crate::knowledge::knowledge_page_rows(
                    tx,
                    crate::knowledge::KnowledgePage {
                        workspace: self.workspace,
                        projects: &projects,
                        include_workspace_level: include_workspace_knowledge,
                        kind: kind.as_deref(),
                        status: status.as_deref(),
                        oldest: *oldest,
                        after: after.map(|key| (key.1, key.2)),
                        limit: self.limit,
                    },
                )
                .await?;
                let mut last = None;
                let mut items = Vec::with_capacity(rows.len());
                for (created_at, id, body) in rows {
                    last = Some(Key(timestamp_micros(until), created_at, id));
                    items.push(body);
                }
                Ok(page.finish(items, if has_more { last.as_ref() } else { None }))
            }
            TaskCollection::KnowledgeVersions { .. } => {
                let until = cursor_until(after.as_ref(), self.agent_cursor_until, at)?;
                *deadline = (*deadline).min(until);
                let target = knowledge.ok_or(TaskFailure::NotFound)?;
                let (rows, has_more) = crate::knowledge::knowledge_version_page_rows(
                    tx,
                    access,
                    at,
                    deadline,
                    crate::knowledge::KnowledgeVersionPage {
                        workspace: self.workspace,
                        knowledge_id: target.knowledge_id,
                        after: after.map(|key| (key.1, key.2)),
                        limit: self.limit,
                    },
                )
                .await?;
                let mut last = None;
                let mut items = Vec::with_capacity(rows.len());
                for (created_at, id, body) in rows {
                    last = Some(Key(timestamp_micros(until), created_at, id));
                    items.push(body);
                }
                Ok(page.finish(items, if has_more { last.as_ref() } else { None }))
            }
            TaskCollection::Search { query, kind, .. } => {
                search::hits(
                    tx,
                    &page,
                    after,
                    &searchable,
                    access,
                    search::Filter {
                        project: filter,
                        query,
                        kind: kind.as_deref(),
                    },
                )
                .await
            }
        }
    }

    // A guessed ID must not disclose another actor's assignments. The
    // supported relationships are self and an authorized, directly owned agent.
    async fn check_agent(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        access: &Access,
        agent: Uuid,
        at: OffsetDateTime,
        deadline: &mut OffsetDateTime,
    ) -> Result<(), TaskFailure> {
        if access.kind == PrincipalKind::Agent && agent == access.principal_id {
            return Ok(());
        }
        if access.kind != PrincipalKind::Human || !access.allows(Action::AgentsRead) {
            return Err(TaskFailure::NotFound);
        }
        let expires: Option<OffsetDateTime> = sqlx::query_scalar(
            "SELECT a.lifetime_ends_at FROM aw.agents a JOIN aw.principals p
               ON (a.workspace_id, a.agent_id) = (p.workspace_id, p.principal_id)
             WHERE a.workspace_id = $1 AND a.agent_id = $2 AND p.owner_principal_id = $3
               AND p.disabled_at IS NULL AND a.parent_agent_id IS NULL AND a.lifecycle = 'active'
               AND (a.lifetime_ends_at IS NULL OR a.lifetime_ends_at > $4)",
        )
        .bind(self.workspace)
        .bind(agent)
        .bind(access.principal_id)
        .bind(at)
        .fetch_optional(&mut **tx)
        .await
        .map_err(unavailable)?
        .ok_or(TaskFailure::NotFound)?;
        if let Some(expiry) = expires {
            *deadline = (*deadline).min(expiry);
        }
        Ok(())
    }
}

async fn tasks(
    tx: &mut Transaction<'_, Postgres>,
    page: &BoundPage<'_>,
    after: Option<Key>,
    projects: &[Uuid],
    status: Option<&str>,
    agent: Option<Uuid>,
    oldest: bool,
) -> Result<String, TaskFailure> {
    let rows: Vec<(i64, OffsetDateTime, Uuid)> = sqlx::query_as(
        "SELECT rank_key, created_at, task_id FROM (
            SELECT CASE WHEN $5 THEN 0 ELSE -t.priority::bigint END AS rank_key,
                   t.created_at, t.task_id
            FROM aw.tasks t
            WHERE t.workspace_id = $1 AND t.project_id = ANY($2) AND t.archived_at IS NULL
              AND t.task_scope = '{}'::jsonb
              AND ($3::text IS NULL OR t.state = $3)
              AND ($4::uuid IS NULL OR EXISTS (
                SELECT 1 FROM aw.task_assignments a JOIN aw.agents g
                  ON (g.workspace_id, g.agent_id) = (a.workspace_id, a.assignee_principal_id)
                WHERE (a.workspace_id, a.task_id) = (t.workspace_id, t.task_id)
                  AND a.ended_at IS NULL AND a.assignee_principal_id = $4))
         ) visible
         WHERE $6::bigint IS NULL OR (rank_key, created_at, task_id) > ($6, $7, $8)
         ORDER BY rank_key, created_at, task_id LIMIT $9",
    )
    .bind(page.workspace)
    .bind(projects)
    .bind(status)
    .bind(agent)
    .bind(oldest)
    .bind(after.as_ref().map(|k| k.0))
    .bind(after.as_ref().map(|k| k.1))
    .bind(after.map(|k| k.2))
    .bind(page.limit + 1)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    let mut items = Vec::new();
    let mut last = None;
    for (rank, created_at, id) in rows {
        if items.len() == page.limit as usize {
            return Ok(page.finish(items, last.as_ref()));
        }
        let record = load_task(tx, page.workspace, id, false)
            .await?
            .ok_or(TaskFailure::NotFound)?;
        let mut body = task_document(tx, page.workspace, id, &record).await?;
        // Only link live tasks in the authorized projection. Assignment and
        // actor fields are nullable; do not expand private principal data.
        if record.parent_task_id.is_some()
            || body["dependency_ids"]
                .as_array()
                .is_some_and(|a| !a.is_empty())
        {
            let links: Vec<Uuid> = sqlx::query_scalar(
                "SELECT task_id FROM aw.tasks
                 WHERE workspace_id = $1 AND project_id = ANY($2) AND archived_at IS NULL
                   AND task_scope = '{}'::jsonb AND (task_id = $3 OR task_id IN (SELECT predecessor_task_id
                     FROM aw.task_dependencies WHERE workspace_id = $1 AND task_id = $4))
                 ORDER BY task_id",
            )
            .bind(page.workspace)
            .bind(projects)
            .bind(record.parent_task_id)
            .bind(id)
            .fetch_all(&mut **tx)
            .await
            .map_err(unavailable)?;
            let visible = |value: &Value| links.iter().any(|link| value == &link.to_string());
            if let Some(dependencies) = body["dependency_ids"].as_array_mut() {
                dependencies.retain(visible);
            }
            if !visible(&body["parent_task_id"])
                && let Some(obj) = body.as_object_mut()
            {
                obj.remove("parent_task_id");
            }
        }
        // tasks.read is not an authority to expand actors, owners or
        // assignments. The optional agent filter is independently authorized.
        body["author"] = Value::Null;
        body["assigned_principal_id"] = json!(agent);
        if !body["hold"].is_null() {
            body["hold"]["placed_by"] = Value::Null;
        }
        last = Some(Key(rank, created_at, id));
        items.push(body);
    }
    Ok(page.finish(items, None))
}

async fn checkpoints(
    tx: &mut Transaction<'_, Postgres>,
    page: &BoundPage<'_>,
    after: Option<Key>,
    task: Uuid,
    until: OffsetDateTime,
) -> Result<String, TaskFailure> {
    // Each checkpoint's attempt and generation are bound to the authorized
    // task by a composite foreign key. Historical attempts remain visible.
    let rows = sqlx::query(
        "SELECT checkpoint_id, attempt_id, generation, version, recovery_completeness,
                created_at, progress
         FROM aw.checkpoints
         WHERE workspace_id = $1 AND task_id = $2
           AND ($3::timestamptz IS NULL OR created_at < $3
                OR (created_at = $3 AND checkpoint_id > $4))
         ORDER BY created_at DESC, checkpoint_id ASC LIMIT $5",
    )
    .bind(page.workspace)
    .bind(task)
    .bind(after.as_ref().map(|key| key.1))
    .bind(after.map(|key| key.2))
    .bind(page.limit + 1)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    let mut items = Vec::new();
    let mut last = None;
    for row in rows {
        if items.len() == page.limit as usize {
            return Ok(page.finish(items, last.as_ref()));
        }
        let (id, created_at, item) = checkpoint_item(&row, task)?;
        last = Some(Key(timestamp_micros(until), created_at, id));
        items.push(item);
    }
    Ok(page.finish(items, None))
}

async fn checkpoint(
    tx: &mut Transaction<'_, Postgres>,
    workspace: Uuid,
    task: Uuid,
    checkpoint: Uuid,
) -> Result<String, TaskFailure> {
    // The task is already authorized. A checkpoint of another task is
    // indistinguishable from one that does not exist.
    let row = sqlx::query(
        "SELECT checkpoint_id, attempt_id, generation, version, recovery_completeness,
                created_at, progress
         FROM aw.checkpoints
         WHERE workspace_id = $1 AND task_id = $2 AND checkpoint_id = $3",
    )
    .bind(workspace)
    .bind(task)
    .bind(checkpoint)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?
    .ok_or(TaskFailure::NotFound)?;
    Ok(checkpoint_item(&row, task)?.2.to_string())
}

// The one projection for listed and single checkpoints.
fn checkpoint_item(
    row: &sqlx::postgres::PgRow,
    task: Uuid,
) -> Result<(Uuid, OffsetDateTime, Value), TaskFailure> {
    let id: Uuid = row.try_get("checkpoint_id").map_err(unavailable)?;
    let created_at = row.try_get("created_at").map_err(unavailable)?;
    let mut item = json!({
        "checkpoint_id": id,
        "task_id": task,
        "attempt_id": row.try_get::<Uuid, _>("attempt_id").map_err(unavailable)?,
        "generation": row.try_get::<i64, _>("generation").map_err(unavailable)?.to_string(),
        "revision": row.try_get::<i64, _>("version").map_err(unavailable)?.to_string(),
        "created_at": format_ts(created_at),
        "completeness": row.try_get::<String, _>("recovery_completeness").map_err(unavailable)?,
        "author": null,
    });
    // tasks.read covers task progress. Actor and evidence references need
    // their own authorization, so project only the saved task fields.
    let mut progress: Value = row.try_get("progress").map_err(unavailable)?;
    for field in [
        "completed",
        "current",
        "remaining",
        "dirty_state",
        "blocker",
    ] {
        let value = progress[field].take();
        if !value.is_null() {
            item[field] = value;
        }
    }
    Ok((id, created_at, item))
}

async fn results(
    tx: &mut Transaction<'_, Postgres>,
    page: &BoundPage<'_>,
    after: Option<Key>,
    task: Uuid,
    until: OffsetDateTime,
) -> Result<String, TaskFailure> {
    let rows: Vec<(Uuid, Uuid, i64, String, OffsetDateTime)> = sqlx::query_as(
        "SELECT result_id, attempt_id, version, summary, published_at
         FROM aw.task_results
         WHERE workspace_id = $1 AND task_id = $2
           AND ($3::timestamptz IS NULL OR published_at < $3
                OR (published_at = $3 AND result_id > $4))
         ORDER BY published_at DESC, result_id ASC LIMIT $5",
    )
    .bind(page.workspace)
    .bind(task)
    .bind(after.as_ref().map(|key| key.1))
    .bind(after.map(|key| key.2))
    .bind(page.limit + 1)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    let mut items = Vec::new();
    let mut last = None;
    for (id, attempt, version, summary, published_at) in rows {
        if items.len() == page.limit as usize {
            return Ok(page.finish(items, last.as_ref()));
        }
        last = Some(Key(timestamp_micros(until), published_at, id));
        // Task read authority covers the result summary and its task-bound
        // attempt. Separate actor and evidence fields require their own visibility.
        items.push(result_document(
            id,
            task,
            attempt,
            version,
            summary,
            Value::Null,
            published_at,
        ));
    }
    Ok(page.finish(items, None))
}

async fn reviews(
    tx: &mut Transaction<'_, Postgres>,
    page: &BoundPage<'_>,
    after: Option<Key>,
    task: Uuid,
) -> Result<String, TaskFailure> {
    // The task/result foreign key is workspace-qualified. Only return the review
    // summary, never nested Git/artifact evidence under a tasks.read grant.
    let rows = sqlx::query(
        "SELECT r.review_id, r.result_id, r.state, r.policy_snapshot, r.requested_at,
                r.verdict, r.resolved_at, r.review_kind,
                t.current_result_id
         FROM aw.reviews r JOIN aw.tasks t USING (workspace_id, task_id)
         WHERE r.workspace_id = $1 AND r.task_id = $2 AND t.archived_at IS NULL
              AND t.task_scope = '{}'::jsonb
           AND ($3::uuid IS NULL OR r.review_id > $3)
         ORDER BY r.review_id LIMIT $4",
    )
    .bind(page.workspace)
    .bind(task)
    .bind(after.map(|k| k.2))
    .bind(page.limit + 1)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    let mut items = Vec::new();
    let mut last = None;
    for row in rows {
        if items.len() == page.limit as usize {
            return Ok(page.finish(items, last.as_ref()));
        }
        let id: Uuid = row.try_get("review_id").map_err(unavailable)?;
        let result: Uuid = row.try_get("result_id").map_err(unavailable)?;
        let current: Option<Uuid> = row.try_get("current_result_id").map_err(unavailable)?;
        let requested_at: OffsetDateTime = row.try_get("requested_at").map_err(unavailable)?;
        let policy: Value = row.try_get("policy_snapshot").map_err(unavailable)?;
        let mut item = json!({
            "review_id": id, "task_id": task, "result_id": result, "revision":"1",
            "status": row.try_get::<String,_>("state").map_err(unavailable)?,
            "criteria_ids": string_list_named(&policy, "criteria_ids"),
            "created_at": format_ts(requested_at),
            "requested_by": null,
            "validity": if current == Some(result) { "current" } else { "obsolete" },
        });
        if let Some(verdict) = row
            .try_get::<Option<String>, _>("verdict")
            .map_err(unavailable)?
        {
            item["verdict"] = json!(verdict);
            item["kind"] = json!(
                row.try_get::<String, _>("review_kind")
                    .map_err(unavailable)?
            );
            item["reviewed_at"] =
                json!(format_ts(row.try_get("resolved_at").map_err(unavailable)?));
        }
        last = Some(Key(0, OffsetDateTime::UNIX_EPOCH, id));
        items.push(item);
    }
    Ok(page.finish(items, None))
}

fn cursor_until(
    after: Option<&Key>,
    default_until: OffsetDateTime,
    at: OffsetDateTime,
) -> Result<OffsetDateTime, TaskFailure> {
    let until = match after {
        Some(key) => from_epoch_us(i128::from(key.0))?,
        None => default_until,
    };
    if until <= at {
        return Err(TaskFailure::Gone("cursor_expired"));
    }
    Ok(until)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collection_authority_requires_supported_dimensions() {
        assert!(action_list_only(&json!({"scopes":["tasks.read"]})));
        assert!(!action_list_only(
            &json!({"scopes":["tasks.read"], "project_ids":[]})
        ));
        assert!(!action_list_only(
            &json!({"scopes":["tasks.read"], "task_ids":[]})
        ));
        assert!(!action_list_only(&json!({"scopes":["tasks.read", null]})));
    }

    #[test]
    fn knowledge_cursor_binds_filters_sort_and_authority_scope() {
        let now = OffsetDateTime::UNIX_EPOCH + Duration::days(40);
        let workspace = Uuid::from_u128(10);
        let access = Access {
            principal_id: Uuid::from_u128(20),
            kind: PrincipalKind::Agent,
            class: ProofClass::Bearer,
            role: None,
            owner_role: Some(aw_domain::workspace::Role::Member),
            owner_principal_id: Some(Uuid::from_u128(30)),
            scopes: vec!["knowledge.read".to_owned()],
            token_id: Some(Uuid::from_u128(40)),
            user_id: None,
            web_session_id: None,
        };
        let digest = CredentialDigest::from_storage([7; 32]);
        let make_page = |kind: Option<&str>, status: Option<&str>, oldest: bool| {
            Page::new(
                ListTaskPage {
                    proof: Proof {
                        class: ProofClass::Bearer,
                        hex: "fixture-secret".to_owned(),
                    },
                    workspace_id: *workspace.as_bytes(),
                    target: TaskCollection::Knowledge {
                        project_id: None,
                        kind: kind.map(str::to_owned),
                        status: status.map(str::to_owned),
                        oldest,
                    },
                    limit: 10,
                    cursor: None,
                    cursor_key: [3; 32],
                    incarnation: [5; 16],
                },
                &access,
                1,
                Uuid::from_u128(50),
                &digest,
                now,
            )
            .unwrap()
        };

        let base = make_page(Some("note"), Some("active"), false);
        let bound_a = BoundPage {
            workspace,
            limit: base.limit,
            signer: &base.signer,
            scope: [1; 32],
        };
        let until = now + Duration::minutes(15);
        let item_id = Uuid::from_u128(99);
        let cursor = bound_a.encode(&Key(timestamp_micros(until), now, item_id));

        let decoded = bound_a.decode(&cursor).unwrap();
        assert_eq!(decoded.0, timestamp_micros(until));
        assert_eq!(decoded.1, now);
        assert_eq!(decoded.2, item_id);

        // Changing authority scope (e.g. revoked project grant) yields scope_changed.
        let bound_changed = BoundPage {
            workspace,
            limit: base.limit,
            signer: &base.signer,
            scope: [2; 32],
        };
        assert!(matches!(
            bound_changed.decode(&cursor),
            Err(TaskFailure::Conflict(TaskConflict::ScopeChanged))
        ));

        // Replaying cursor under different kind, status, or sort yields cursor_invalid.
        for other in [
            make_page(Some("decision"), Some("active"), false),
            make_page(Some("note"), Some("draft"), false),
            make_page(Some("note"), Some("active"), true),
        ] {
            let bound_other = BoundPage {
                workspace,
                limit: other.limit,
                signer: &other.signer,
                scope: [1; 32],
            };
            assert!(matches!(
                bound_other.decode(&cursor),
                Err(TaskFailure::Cursor)
            ));
        }
    }

    #[test]
    fn knowledge_versions_cursor_binds_target_limit_and_authority_scope() {
        let now = OffsetDateTime::UNIX_EPOCH + Duration::days(40);
        let workspace = Uuid::from_u128(10);
        let knowledge_a = Uuid::from_u128(101);
        let knowledge_b = Uuid::from_u128(102);
        let access = Access {
            principal_id: Uuid::from_u128(20),
            kind: PrincipalKind::Agent,
            class: ProofClass::Bearer,
            role: None,
            owner_role: Some(aw_domain::workspace::Role::Member),
            owner_principal_id: Some(Uuid::from_u128(30)),
            scopes: vec!["knowledge.read".to_owned()],
            token_id: Some(Uuid::from_u128(40)),
            user_id: None,
            web_session_id: None,
        };
        let digest = CredentialDigest::from_storage([7; 32]);
        let make_page = |knowledge_id: Uuid, limit: i64| {
            Page::new(
                ListTaskPage {
                    proof: Proof {
                        class: ProofClass::Bearer,
                        hex: "fixture-secret".to_owned(),
                    },
                    workspace_id: *workspace.as_bytes(),
                    target: TaskCollection::KnowledgeVersions {
                        knowledge_id: *knowledge_id.as_bytes(),
                    },
                    limit,
                    cursor: None,
                    cursor_key: [3; 32],
                    incarnation: [5; 16],
                },
                &access,
                1,
                Uuid::from_u128(50),
                &digest,
                now,
            )
            .unwrap()
        };

        let base = make_page(knowledge_a, 10);
        let bound_a = BoundPage {
            workspace,
            limit: base.limit,
            signer: &base.signer,
            scope: [1; 32],
        };
        let until = now + Duration::minutes(15);
        let version_id = Uuid::from_u128(201);
        let cursor = bound_a.encode(&Key(timestamp_micros(until), now, version_id));

        let decoded = bound_a.decode(&cursor).unwrap();
        assert_eq!(decoded.0, timestamp_micros(until));
        assert_eq!(decoded.1, now);
        assert_eq!(decoded.2, version_id);

        // Authority scope change yields scope_changed.
        let bound_changed = BoundPage {
            workspace,
            limit: base.limit,
            signer: &base.signer,
            scope: [2; 32],
        };
        assert!(matches!(
            bound_changed.decode(&cursor),
            Err(TaskFailure::Conflict(TaskConflict::ScopeChanged))
        ));

        // Replaying cursor on a different knowledge_id or limit yields cursor_invalid.
        for other in [make_page(knowledge_b, 10), make_page(knowledge_a, 5)] {
            let bound_other = BoundPage {
                workspace,
                limit: other.limit,
                signer: &other.signer,
                scope: [1; 32],
            };
            assert!(matches!(
                bound_other.decode(&cursor),
                Err(TaskFailure::Cursor)
            ));
        }

        // Tampered cursor yields cursor_invalid.
        let mut tampered = cursor.clone();
        tampered.pop();
        tampered.push(if cursor.ends_with('a') { 'b' } else { 'a' });
        assert!(matches!(
            bound_a.decode(&tampered),
            Err(TaskFailure::Cursor)
        ));

        // Expired cursor yields 410 cursor_expired; unexpired cursor succeeds.
        assert_eq!(
            cursor_until(Some(&decoded), base.agent_cursor_until, now).unwrap(),
            until
        );
        for expired_until in [now, now - Duration::seconds(1)] {
            let expired_cursor =
                bound_a.encode(&Key(timestamp_micros(expired_until), now, version_id));
            let expired_key = bound_a.decode(&expired_cursor).unwrap();
            assert!(matches!(
                cursor_until(Some(&expired_key), base.agent_cursor_until, now),
                Err(TaskFailure::Gone("cursor_expired"))
            ));
        }
    }

    #[test]
    fn artifacts_cursor_binds_filters_limit_and_authority_scope() {
        let now = OffsetDateTime::UNIX_EPOCH + Duration::days(40);
        let workspace = Uuid::from_u128(10);
        let project_a = Uuid::from_u128(301);
        let task_a = Uuid::from_u128(401);
        let access = Access {
            principal_id: Uuid::from_u128(20),
            kind: PrincipalKind::Agent,
            class: ProofClass::Bearer,
            role: None,
            owner_role: Some(aw_domain::workspace::Role::Member),
            owner_principal_id: Some(Uuid::from_u128(30)),
            scopes: vec!["artifacts.read".to_owned()],
            token_id: Some(Uuid::from_u128(40)),
            user_id: None,
            web_session_id: None,
        };
        let digest = CredentialDigest::from_storage([7; 32]);
        let make_page = |project_id: Option<Uuid>, task_id: Option<Uuid>, limit: i64| {
            Page::new(
                ListTaskPage {
                    proof: Proof {
                        class: ProofClass::Bearer,
                        hex: "fixture-secret".to_owned(),
                    },
                    workspace_id: *workspace.as_bytes(),
                    target: TaskCollection::Artifacts {
                        project_id: project_id.map(|id| *id.as_bytes()),
                        task_id: task_id.map(|id| *id.as_bytes()),
                    },
                    limit,
                    cursor: None,
                    cursor_key: [3; 32],
                    incarnation: [5; 16],
                },
                &access,
                1,
                Uuid::from_u128(50),
                &digest,
                now,
            )
            .unwrap()
        };

        let base = make_page(Some(project_a), Some(task_a), 10);
        let bound_a = BoundPage {
            workspace,
            limit: base.limit,
            signer: &base.signer,
            scope: [1; 32],
        };
        let until = now + Duration::minutes(15);
        let artifact_id = Uuid::from_u128(501);
        let cursor = bound_a.encode(&Key(timestamp_micros(until), now, artifact_id));

        let decoded = bound_a.decode(&cursor).unwrap();
        assert_eq!(decoded.0, timestamp_micros(until));
        assert_eq!(decoded.1, now);
        assert_eq!(decoded.2, artifact_id);

        // Authority scope change yields 409 scope_changed.
        let bound_changed = BoundPage {
            workspace,
            limit: base.limit,
            signer: &base.signer,
            scope: [2; 32],
        };
        assert!(matches!(
            bound_changed.decode(&cursor),
            Err(TaskFailure::Conflict(TaskConflict::ScopeChanged))
        ));

        // Replaying cursor under different project_id, task_id, or limit yields 400 cursor_invalid.
        for other in [
            make_page(None, Some(task_a), 10),
            make_page(Some(project_a), None, 10),
            make_page(Some(project_a), Some(task_a), 5),
        ] {
            let bound_other = BoundPage {
                workspace,
                limit: other.limit,
                signer: &other.signer,
                scope: [1; 32],
            };
            assert!(matches!(
                bound_other.decode(&cursor),
                Err(TaskFailure::Cursor)
            ));
        }

        // Tampered cursor yields 400 cursor_invalid.
        let mut tampered = cursor.clone();
        tampered.pop();
        tampered.push(if cursor.ends_with('a') { 'b' } else { 'a' });
        assert!(matches!(
            bound_a.decode(&tampered),
            Err(TaskFailure::Cursor)
        ));

        // Expired cursor yields 410 cursor_expired.
        for expired_until in [now, now - Duration::seconds(1)] {
            let expired_cursor =
                bound_a.encode(&Key(timestamp_micros(expired_until), now, artifact_id));
            let expired_key = bound_a.decode(&expired_cursor).unwrap();
            assert!(matches!(
                cursor_until(Some(&expired_key), base.agent_cursor_until, now),
                Err(TaskFailure::Gone("cursor_expired"))
            ));
        }
    }
}
