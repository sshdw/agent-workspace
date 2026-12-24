use super::{BoundPage, Key, OffsetDateTime, Postgres, TaskFailure, Transaction, Uuid, Value};
use super::{hex_encode, timestamp_micros, unavailable};
use crate::artifact::version_metadata;

pub(super) struct Target {
    id: Uuid,
    pub(super) project_id: Option<Uuid>,
    name: String,
    revision: i64,
}

pub(super) async fn target(
    tx: &mut Transaction<'_, Postgres>,
    workspace: Uuid,
    artifact: Uuid,
) -> Result<Target, TaskFailure> {
    // The exact-version read conceals archived artifacts. Where a folder is
    // assigned, require the same live, workspace/project-qualified binding as upload.
    let (project_id, name, revision) = sqlx::query_as(
        "SELECT a.project_id, a.name, a.revision FROM aw.artifacts a
         WHERE a.workspace_id = $1 AND a.artifact_id = $2 AND a.archived_at IS NULL
           AND (a.folder_id IS NULL OR EXISTS (
                SELECT 1 FROM aw.folders f
                WHERE f.workspace_id = a.workspace_id AND f.folder_id = a.folder_id
                  AND f.archived_at IS NULL AND f.project_id IS NOT DISTINCT FROM a.project_id))",
    )
    .bind(workspace)
    .bind(artifact)
    .fetch_optional(&mut **tx)
    .await
    .map_err(unavailable)?
    .ok_or(TaskFailure::NotFound)?;
    Ok(Target {
        id: artifact,
        project_id,
        name,
        revision,
    })
}

pub(super) async fn history(
    tx: &mut Transaction<'_, Postgres>,
    page: &BoundPage<'_>,
    after: Option<Key>,
    artifact: Target,
    until: OffsetDateTime,
) -> Result<String, TaskFailure> {
    use sqlx::Row;

    // Authorization is inherited from the admitted artifact. Include retained
    // tombstones even when their blob reference has been detached.
    let rows = sqlx::query(
        "SELECT artifact_version_id, sha256, byte_count, media_type, published_at, withdrawn_at
         FROM aw.artifact_versions
         WHERE workspace_id = $1 AND artifact_id = $2
           AND ($3::timestamptz IS NULL OR published_at < $3
                OR (published_at = $3 AND artifact_version_id > $4))
         ORDER BY published_at DESC, artifact_version_id ASC LIMIT $5",
    )
    .bind(page.workspace)
    .bind(artifact.id)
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
        let id = row.try_get("artifact_version_id").map_err(unavailable)?;
        let published = row.try_get("published_at").map_err(unavailable)?;
        let sha: Vec<u8> = row.try_get("sha256").map_err(unavailable)?;
        let media: Option<String> = row.try_get("media_type").map_err(unavailable)?;
        let size = row.try_get("byte_count").map_err(unavailable)?;
        let withdrawn = row.try_get("withdrawn_at").map_err(unavailable)?;
        // Match the exact-version read's artifact CAS revision. The immutable
        // version ordinal is separate persisted state.
        items.push(version_metadata(
            artifact.id,
            id,
            artifact.revision,
            &artifact.name,
            media.as_deref().unwrap_or("application/octet-stream"),
            size,
            &hex_encode(&sha),
            published,
            Value::Null,
            withdrawn,
        ));
        last = Some(Key(timestamp_micros(until), published, id));
    }
    Ok(page.finish(items, None))
}
