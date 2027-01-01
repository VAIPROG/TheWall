//! Moderation template-approval queue — list pending, approve, reject.
//!
//! Authorization: global moderator+ only. This is the global moderation
//! queue, distinct from the per-template `/templates/{id}/verify` endpoint
//! which also permits clan moderators for clan-scoped templates.
//!
//!   GET  /api/v3/moderation/queue
//!   POST /api/v3/moderation/queue/{templateId}/approve
//!   POST /api/v3/moderation/queue/{templateId}/reject

use crate::http_error::ResultExt;
use axum::{
    Json,
    extract::{Path, Query, State},
    http::StatusCode,
};
use serde::Deserialize;

use uuid::Uuid;

use crate::{
    AppState,
    auth::AuthUser,
    models::{ModAction, TemplatePage, TemplateSummary, TemplateV3},
    routes::v3::{templates::verify::decide, utils::permissions},
};

#[derive(Debug, Deserialize)]
pub struct QueueQuery {
    pub page: Option<i64>,
    #[serde(alias = "perPage")]
    pub per_page: Option<i64>,
}

// ---------------------------------------------------------------------------
// GET /api/v3/moderation/queue — pending templates, oldest first
// ---------------------------------------------------------------------------

pub async fn get_queue(
    auth: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<QueueQuery>,
) -> Result<Json<TemplatePage>, (StatusCode, String)> {
    permissions::require_moderator(&auth, &state.pool).await?;

    let pagination = crate::routes::v3::utils::pagination::PageParams::new(q.page, q.per_page, 20, 100)?;
    let (page, per_page, offset) = (pagination.page, pagination.per_page, pagination.offset);

    let total: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM templates WHERE status = 'pending'")
        .fetch_one(&state.pool)
        .await
        .or_500()?;

    let rows = sqlx::query_as::<_, TemplateSummary>(
        r#"SELECT id, user_id, name, x, y, scale, scope, status,
                  version, clan_id, verified_at, created_at,
                  (document IS NOT NULL) AS has_document
             FROM templates
            WHERE status = 'pending'
            ORDER BY created_at ASC, id ASC
            LIMIT $1 OFFSET $2"#,
    )
    .bind(per_page)
    .bind(offset)
    .fetch_all(&state.pool)
    .await
    .or_500()?;

    let total_pages = pagination.total_pages(total);

    Ok(Json(TemplatePage {
        items: rows,
        page,
        per_page,
        total,
        total_pages,
    }))
}

// ---------------------------------------------------------------------------
// POST /api/v3/moderation/queue/{templateId}/approve
// ---------------------------------------------------------------------------

pub async fn approve_template(
    auth: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(body): Json<ModAction>,
) -> Result<Json<TemplateV3>, (StatusCode, String)> {
    permissions::require_moderator(&auth, &state.pool).await?;
    decide(
        &state,
        id,
        auth.user_id,
        true,
        body.notes.as_deref(),
        body.expected_version,
    )
    .await
}

// ---------------------------------------------------------------------------
// POST /api/v3/moderation/queue/{templateId}/reject
// ---------------------------------------------------------------------------

pub async fn reject_template(
    auth: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(body): Json<ModAction>,
) -> Result<Json<TemplateV3>, (StatusCode, String)> {
    permissions::require_moderator(&auth, &state.pool).await?;
    decide(
        &state,
        id,
        auth.user_id,
        false,
        body.notes.as_deref(),
        body.expected_version,
    )
    .await
}
