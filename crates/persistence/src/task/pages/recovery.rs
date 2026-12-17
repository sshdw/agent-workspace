//! Read the required recovery projection only. Optional references require
//! their own current disclosure decision and are not included in the index.
use super::*;

pub(super) async fn rows(
    tx: &mut Transaction<'_, Postgres>,
    workspace: Uuid,
    task: Uuid,
    after: Option<Uuid>,
    limit: i64,
) -> Result<Vec<(Uuid, Value)>, TaskFailure> {
    let rows = sqlx::query(
        "SELECT recovery_package_id, attempt_id, revision, state, completeness,
                observed_loss_cause, missing_evidence, created_at
         FROM aw.recovery_packages
         WHERE workspace_id=$1 AND task_id=$2 AND ($3::uuid IS NULL OR recovery_package_id>$3)
         ORDER BY recovery_package_id LIMIT $4",
    )
    .bind(workspace)
    .bind(task)
    .bind(after)
    .bind(limit)
    .fetch_all(&mut **tx)
    .await
    .map_err(unavailable)?;
    rows.into_iter()
        .map(|row| {
            let id: Uuid = row.try_get("recovery_package_id").map_err(unavailable)?;
            let gaps: Value = row.try_get("missing_evidence").map_err(unavailable)?;
            // Only public, product-generated category labels; do not copy raw notes,
            // refs, paths, or even the number of omitted unavailable components.
            let missing: Vec<&str> = gaps["items"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .filter(|v| {
                    matches!(
                        *v,
                        "artifact bytes were not verified" | "git evidence is absent"
                    )
                })
                .take(100)
                .collect();
            let cause: String = row.try_get("observed_loss_cause").map_err(unavailable)?;
            Ok((
                id,
                json!({
                    "recovery_id": id,
                    "task_id": task,
                    "attempt_id": row.try_get::<Uuid,_>("attempt_id").map_err(unavailable)?,
                    "revision": row.try_get::<i64,_>("revision").map_err(unavailable)?.to_string(),
                    "status": row.try_get::<String,_>("state").map_err(unavailable)?,
                    "completeness": row.try_get::<String,_>("completeness").map_err(unavailable)?,
                    "cause": loss_cause(&cause),
                    "missing": missing,
                    "created_at": format_ts(row.try_get("created_at").map_err(unavailable)?),
                }),
            ))
        })
        .collect()
}
