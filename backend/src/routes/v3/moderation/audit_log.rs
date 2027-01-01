//! Moderation audit log — list endpoint.
//!
//!   GET /api/v3/moderation/audit-log
//!
//! Authorization: global moderator+.

use axum::{
    Json,
    extract::{Query, State},
    http::StatusCode,
};
use serde::Deserialize;
use crate::http_error::ResultExt;

use crate::{
    AppState,
    auth::AuthUser,
    models::{AuditLogEntry, AuditLogPage, AuditLogRow},
    routes::v3::utils::permissions,
};

#[derive(Debug, Deserialize)]
pub struct AuditLogQuery {
    pub page: Option<i64>,
    #[serde(alias = "perPage")]
    pub per_page: Option<i64>,
}

pub async fn get_audit_log(
    auth: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<AuditLogQuery>,
) -> Result<Json<AuditLogPage>, (StatusCode, String)> {
    permissions::require_moderator(&auth, &state.pool).await?;

    let pagination = crate::routes::v3::utils::pagination::PageParams::new(q.page, q.per_page, 50, 100)?;
    let (page, per_page, offset) = (pagination.page, pagination.per_page, pagination.offset);

    let total: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM mod_audit_log")
        .fetch_one(&state.pool)
        .await
        .or_500()?;

    let rows = sqlx::query_as::<_, AuditLogRow>(
        r#"SELECT a.id, a.moderator_id, a.action, a.target_type, a.target_id,
                  a.details, a.created_at, u.username AS moderator_username
             FROM mod_audit_log a
             LEFT JOIN users u ON u.id = a.moderator_id
            ORDER BY a.created_at DESC, a.id DESC
            LIMIT $1 OFFSET $2"#,
    )
    .bind(per_page)
    .bind(offset)
    .fetch_all(&state.pool)
    .await
    .or_500()?;

    let items = rows.into_iter().map(AuditLogEntry::from_row).collect();
    let total_pages = pagination.total_pages(total);

    Ok(Json(AuditLogPage { items, page, per_page, total, total_pages }))
}
