//! Workspace integration status and negotiated capabilities.
//! `managed_by_principal_id` and raw unvalidated manifests are never projected.
use super::*;
use crate::identity::ts;
use aw_application::task::SESSION_VERSION;

// Integrations carry no project or visibility attribute, so `workspace.read`,
// checked by the caller, admits every integration of the bound workspace.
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
    type Row = (
        Uuid,
        String,
        String,
        String,
        Option<String>,
        Value,
        i64,
        Option<OffsetDateTime>,
        Option<String>,
    );
    let rows: Vec<Row> = sqlx::query_as(
        "SELECT integration_id, name, kind, status, client_version,
                capability_manifest, revision, last_seen_at, status_reason
         FROM aw.integrations
         WHERE workspace_id = $1
           AND ($2::uuid IS NULL OR integration_id > $2)
         ORDER BY integration_id LIMIT $3",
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
        .map(
            |(id, name, kind, status, version, manifest, revision, last_seen_at, reason)| {
                last = Some(Key(0, until, id));
                project_row(
                    id,
                    name,
                    kind,
                    status,
                    version,
                    &manifest,
                    revision,
                    last_seen_at,
                    reason,
                    page.incarnation,
                )
            },
        )
        .collect();
    Ok(bound.finish(items, if more { last.as_ref() } else { None }))
}

#[allow(clippy::too_many_arguments)]
fn project_row(
    id: Uuid,
    name: String,
    kind: String,
    status: String,
    version: Option<String>,
    manifest: &Value,
    revision: i64,
    last_seen_at: Option<OffsetDateTime>,
    reason: Option<String>,
    incarnation: Uuid,
) -> Value {
    let mut item = json!({
        "integration_id": id,
        "name": name,
        "revision": revision.to_string(),
        "kind": kind,
        "status": status,
        "capabilities": project_negotiated(manifest, incarnation),
    });
    if let Some(version) = version {
        item["version"] = json!(version);
    }
    if let Some(last_seen_at) = last_seen_at {
        item["last_seen_at"] = json!(ts(last_seen_at));
    }
    if let Some(reason) = reason {
        item["reason"] = json!(reason);
    }
    item
}

fn empty_negotiated(incarnation: Uuid) -> Value {
    json!({
        "selected_version": SESSION_VERSION,
        "capabilities": {},
        "deployment_incarnation": incarnation,
    })
}

fn valid_contract_version(value: &str) -> bool {
    let Some(minor) = value.strip_prefix("1.") else {
        return false;
    };
    if minor == "0" {
        return true;
    }
    let bytes = minor.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 6
        && bytes[0].is_ascii_digit()
        && bytes[0] != b'0'
        && bytes.iter().all(u8::is_ascii_digit)
}

fn valid_capability_name(value: &str) -> bool {
    let bytes = value.as_bytes();
    (1..=100).contains(&bytes.len())
        && bytes[0].is_ascii_lowercase()
        && bytes.iter().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'_' | b'.' | b'-')
        })
}

fn valid_capability_entry(value: &Value) -> bool {
    let Some(map) = value.as_object() else {
        return false;
    };
    if !map.keys().all(|k| {
        matches!(
            k.as_str(),
            "status" | "permitted" | "reason" | "evidence_ref"
        )
    }) {
        return false;
    }
    let status_ok = map
        .get("status")
        .and_then(Value::as_str)
        .is_some_and(|s| matches!(s, "available" | "unsupported" | "unknown" | "disabled"));
    let permitted_ok = map.get("permitted").is_some_and(Value::is_boolean);
    let reason_ok = map.get("reason").is_none_or(|v| {
        v.as_str().is_some_and(|s| {
            let len = s.chars().count();
            (1..=1000).contains(&len)
        })
    });
    let evidence_ok = map.get("evidence_ref").is_none_or(|v| {
        v.as_str()
            .is_some_and(|s| s.starts_with("https://") && s.chars().count() <= 2048)
    });
    status_ok && permitted_ok && reason_ok && evidence_ok
}

/// Project `capability_manifest` truthfully against the `Negotiated` schema.
/// Anything missing, malformed, bound to a different deployment incarnation,
/// or containing undeclared properties falls back to an empty capability set
/// bound to the Hub's deployment incarnation.
fn project_negotiated(manifest: &Value, incarnation: Uuid) -> Value {
    let Some(map) = manifest.as_object() else {
        return empty_negotiated(incarnation);
    };
    if !map.keys().all(|k| {
        matches!(
            k.as_str(),
            "selected_version" | "capabilities" | "deployment_incarnation"
        )
    }) {
        return empty_negotiated(incarnation);
    }
    let Some(selected_version) = map
        .get("selected_version")
        .and_then(Value::as_str)
        .filter(|v| valid_contract_version(v))
    else {
        return empty_negotiated(incarnation);
    };
    let expected_incarnation = incarnation.to_string();
    if map.get("deployment_incarnation").and_then(Value::as_str)
        != Some(expected_incarnation.as_str())
    {
        return empty_negotiated(incarnation);
    }
    let Some(capabilities) = map.get("capabilities").and_then(Value::as_object) else {
        return empty_negotiated(incarnation);
    };
    if capabilities.len() > 100
        || !capabilities
            .iter()
            .all(|(k, v)| valid_capability_name(k) && valid_capability_entry(v))
    {
        return empty_negotiated(incarnation);
    }
    json!({
        "selected_version": selected_version,
        "capabilities": capabilities,
        "deployment_incarnation": incarnation,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_manifest_projects_conservative_negotiated() {
        let incarnation = Uuid::new_v4();
        assert_eq!(
            project_negotiated(&json!({}), incarnation),
            json!({
                "selected_version": SESSION_VERSION,
                "capabilities": {},
                "deployment_incarnation": incarnation,
            })
        );
    }

    #[test]
    fn valid_manifest_matching_incarnation_projects_capabilities() {
        let incarnation = Uuid::new_v4();
        let manifest = json!({
            "selected_version": "1.2",
            "capabilities": {
                "runner.exec": {
                    "status": "available",
                    "permitted": true
                },
                "quota.live": {
                    "status": "unsupported",
                    "permitted": false,
                    "reason": "no provider api",
                    "evidence_ref": "https://example.test/docs"
                }
            },
            "deployment_incarnation": incarnation,
        });
        assert_eq!(
            project_negotiated(&manifest, incarnation),
            json!({
                "selected_version": "1.2",
                "capabilities": {
                    "runner.exec": {
                        "status": "available",
                        "permitted": true
                    },
                    "quota.live": {
                        "status": "unsupported",
                        "permitted": false,
                        "reason": "no provider api",
                        "evidence_ref": "https://example.test/docs"
                    }
                },
                "deployment_incarnation": incarnation,
            })
        );
    }

    #[test]
    fn mismatched_or_non_canonical_incarnation_falls_back_to_empty() {
        let incarnation = Uuid::new_v4();
        let other_incarnation = Uuid::from_u128(incarnation.as_u128() ^ 1);
        let uppercase_incarnation = incarnation.to_string().to_ascii_uppercase();
        for stored in [other_incarnation.to_string(), uppercase_incarnation] {
            let manifest = json!({
                "selected_version": "1.2",
                "capabilities": {
                    "runner.exec": {
                        "status": "available",
                        "permitted": true
                    }
                },
                "deployment_incarnation": stored,
            });
            assert_eq!(
                project_negotiated(&manifest, incarnation),
                empty_negotiated(incarnation),
                "manifest with incarnation {stored} should fall back"
            );
        }
    }

    #[test]
    fn invalid_manifests_fall_back_without_fabricating_capabilities() {
        let incarnation = Uuid::new_v4();
        let cases = vec![
            json!({"selected_version": "2.0", "capabilities": {}, "deployment_incarnation": incarnation}),
            json!({"selected_version": "1.0", "capabilities": {}, "deployment_incarnation": "not-a-uuid"}),
            json!({"selected_version": "1.0", "capabilities": {}, "deployment_incarnation": incarnation, "extra": true}),
            json!({"selected_version": "1.0", "capabilities": {"BAD": {"status": "available", "permitted": true}}, "deployment_incarnation": incarnation}),
            json!({"selected_version": "1.0", "capabilities": {"cap": {"status": "active", "permitted": true}}, "deployment_incarnation": incarnation}),
            json!({"selected_version": "1.0", "capabilities": {"cap": {"status": "available"}}, "deployment_incarnation": incarnation}),
            json!({"selected_version": "1.0", "capabilities": {"cap": {"status": "available", "permitted": true, "extra": 1}}, "deployment_incarnation": incarnation}),
            json!({"selected_version": "1.0", "capabilities": {"cap": {"status": "available", "permitted": true, "evidence_ref": "http://insecure.test"}}, "deployment_incarnation": incarnation}),
            json!({"selected_version": "1.0", "capabilities": {"cap": {"status": "available", "permitted": true, "reason": ""}}, "deployment_incarnation": incarnation}),
        ];
        for manifest in cases {
            assert_eq!(
                project_negotiated(&manifest, incarnation),
                empty_negotiated(incarnation),
                "manifest should fall back: {manifest}"
            );
        }
    }

    #[test]
    fn project_row_omits_null_optionals_and_formats_present_ones() {
        let id = Uuid::new_v4();
        let incarnation = Uuid::new_v4();
        let minimal = project_row(
            id,
            "local-runner".to_owned(),
            "runner".to_owned(),
            "unknown".to_owned(),
            None,
            &json!({}),
            3,
            None,
            None,
            incarnation,
        );
        assert_eq!(
            minimal,
            json!({
                "integration_id": id,
                "name": "local-runner",
                "revision": "3",
                "kind": "runner",
                "status": "unknown",
                "capabilities": empty_negotiated(incarnation),
            })
        );
        assert!(minimal.get("version").is_none());
        assert!(minimal.get("last_seen_at").is_none());
        assert!(minimal.get("reason").is_none());
        assert!(minimal.get("managed_by_principal_id").is_none());

        let seen = OffsetDateTime::UNIX_EPOCH;
        let full = project_row(
            id,
            "local-runner".to_owned(),
            "adapter".to_owned(),
            "degraded".to_owned(),
            Some("0.4.1".to_owned()),
            &json!({}),
            4,
            Some(seen),
            Some("heartbeat timeout".to_owned()),
            incarnation,
        );
        assert_eq!(full["version"], json!("0.4.1"));
        assert_eq!(full["last_seen_at"], json!(ts(seen)));
        assert_eq!(full["reason"], json!("heartbeat timeout"));
        assert_eq!(full["revision"], json!("4"));
    }
}
