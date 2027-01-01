//! Pin / unpin / list pinned templates.
//!
//!   POST   /api/v3/templates/{id}/pin
//!   DELETE /api/v3/templates/{id}/pin
//!   GET    /api/v3/templates/pinned
use crate::http_error::ResultExt;

use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use serde::Deserialize;
use serde_json::json;
use uuid::Uuid;

use crate::{
    AppState,
    auth::AuthUser,
    models::{TemplatePage, TemplateSummary},
    routes::v3::utils::audit,
};

const SUMMARY_COLS: &str = r#"
    t.id, CASE WHEN NOT $4 AND t.user_id <> $1
        AND jsonb_typeof(t.document -> 'author') IS DISTINCT FROM 'object'
        THEN NULL ELSE t.user_id END AS user_id, t.name, t.x, t.y, t.scale, t.scope, t.status,
    t.version, t.clan_id, t.verified_at, t.created_at,
    (t.document IS NOT NULL) AS has_document,
    CASE WHEN jsonb_typeof(t.document -> 'templates') = 'array'
         THEN jsonb_array_length(t.document -> 'templates') ELSE 1 END AS template_count,
    COALESCE(t.document @? '$.templates[*].layers[*].animation', false) AS animated
"#;

#[derive(Debug, Deserialize)]
pub struct PinnedQuery {
    pub page: Option<i64>,
    #[serde(alias = "perPage")]
    pub per_page: Option<i64>,
}

pub async fn pin(
    auth: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    // Verify the template exists and caller can see it.
    let privileged = super::acl::is_privileged(&state.pool, Some(auth.user_id)).await;
    let visibility = super::acl::view_sql(2, privileged);
    let visible: Option<bool> = sqlx::query_scalar(&format!(
        "SELECT TRUE FROM templates WHERE id = $1 AND {visibility}"
    ))
    .bind(id)
    .bind(auth.user_id)
    .fetch_optional(&state.pool)
    .await
    .or_500()?;

    if visible.is_none() {
        return Err((StatusCode::NOT_FOUND, "template not found".to_string()));
    }

    // Slots are constrained to 1..=3 (max three pinned templates per user).
    // If this template is already pinned, refresh its timestamp and keep its
    // slot; otherwise assign the lowest free slot, rejecting when all are taken.
    let existing: Option<i32> = sqlx::query_scalar(
        "SELECT slot FROM pinned_templates WHERE user_id = $1 AND template_id = $2",
    )
    .bind(auth.user_id)
    .bind(id)
    .fetch_optional(&state.pool)
    .await
    .or_500()?;

    let slot: i32 = if let Some(slot) = existing {
        sqlx::query(
            "UPDATE pinned_templates SET pinned_at = NOW() WHERE user_id = $1 AND template_id = $2",
        )
        .bind(auth.user_id)
        .bind(id)
        .execute(&state.pool)
        .await
        .or_500()?;
        slot
    } else {
        let free: Option<i32> = sqlx::query_scalar(
            r#"SELECT s FROM generate_series(1, 3) s
                WHERE s NOT IN (SELECT slot FROM pinned_templates WHERE user_id = $1)
                ORDER BY s
                LIMIT 1"#,
        )
        .bind(auth.user_id)
        .fetch_optional(&state.pool)
        .await
        .or_500()?;

        let slot = free.ok_or((
            StatusCode::CONFLICT,
            "You can pin at most 3 templates. Unpin one first.".to_string(),
        ))?;

        sqlx::query("INSERT INTO pinned_templates (user_id, template_id, slot) VALUES ($1, $2, $3)")
            .bind(auth.user_id)
            .bind(id)
            .bind(slot)
            .execute(&state.pool)
            .await
            .or_500()?;
        slot
    };

    let _ = audit::log_action(
        &state.pool,
        auth.user_id,
        "template_pinned",
        "template",
        &id.to_string(),
        json!({ "slot": slot }),
    )
    .await;

    Ok(Json(json!({"ok": true, "message": "pinned"})))
}

pub async fn unpin(
    auth: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let result = sqlx::query(
        "DELETE FROM pinned_templates WHERE user_id = $1 AND template_id = $2",
    )
    .bind(auth.user_id)
    .bind(id)
    .execute(&state.pool)
    .await
    .or_500()?;

    if result.rows_affected() == 0 {
        return Err((StatusCode::NOT_FOUND, "not pinned".to_string()));
    }

    let _ = audit::log_action(
        &state.pool,
        auth.user_id,
        "template_unpinned",
        "template",
        &id.to_string(),
        json!({}),
    )
    .await;

    Ok(Json(json!({"ok": true, "message": "unpinned"})))
}

pub async fn list_pinned(
    auth: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<PinnedQuery>,
) -> Result<Json<TemplatePage>, (StatusCode, String)> {
    let pagination = crate::routes::v3::utils::pagination::PageParams::new(q.page, q.per_page, 20, 100)?;
    let (page, per_page, offset) = (pagination.page, pagination.per_page, pagination.offset);

    // A pin never grants access after the owner changes the ACL.
    let privileged = super::acl::is_privileged(&state.pool, Some(auth.user_id)).await;
    let visibility = super::acl::view_sql(1, privileged);
    let source = format!(
        "FROM pinned_templates p JOIN (SELECT * FROM templates WHERE {visibility}) t
         ON t.id = p.template_id WHERE p.user_id = $1"
    );
    let total: i64 = sqlx::query_scalar(&format!("SELECT COUNT(*) {source}"))
        .bind(auth.user_id)
        .fetch_one(&state.pool)
        .await
        .or_500()?;

    let rows = sqlx::query_as::<_, TemplateSummary>(
        &format!(
            r#"SELECT {SUMMARY_COLS}
                 {source}
                ORDER BY p.slot ASC, p.pinned_at DESC
                LIMIT $2 OFFSET $3"#
        ),
    )
    .bind(auth.user_id)
    .bind(per_page)
    .bind(offset)
    .bind(privileged)
    .fetch_all(&state.pool)
    .await
    .or_500()?;

    let total_pages = pagination.total_pages(total);

    Ok(Json(TemplatePage { items: rows, page, per_page, total, total_pages }))
}
