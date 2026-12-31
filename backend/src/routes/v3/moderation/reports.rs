//! Moderation report queue — list/get/update/resolve/dismiss.
//!
//! Authorization: global moderator+ for every operation. Regular users
//! submit reports via the resource-specific endpoints (chats/.../report,
//! clans/.../report, templates/.../report); this module is the
//! moderator-facing review surface.
//!
//!   GET   /api/v3/moderation/reports
//!   GET   /api/v3/moderation/reports/{id}
//!   PATCH /api/v3/moderation/reports/{id}
//!   POST  /api/v3/moderation/reports/{id}/resolve
//!   POST  /api/v3/moderation/reports/{id}/dismiss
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
    models::{ReportDismiss, ReportPage, ReportResolve, ReportRow, ReportUpdate, ReportView},
    routes::v3::utils::{audit, permissions},
};

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

/// Column list shared by every report SELECT.
const REPORT_COLS: &str = r#"
    r.id, r.type, r.target_id, r.clan_id, r.reporter_id, r.reason, r.evidence,
    r.status, r.assigned_mod_id, r.resolution, r.notes, r.created_at, r.updated_at,
    r.resolved_by, r.resolved_at, u.username AS reporter_username
"#;

/// Load a single report by id (with reporter username joined).
async fn load_report<'a>(
    pool: impl sqlx::Executor<'a, Database = sqlx::Postgres>,
    id: Uuid,
    lock: bool,
) -> Result<ReportRow, (StatusCode, String)> {
    let locking = if lock { "FOR UPDATE OF r" } else { "" };
    let sql = format!(
        r#"SELECT {REPORT_COLS}
             FROM reports r
             LEFT JOIN users u ON u.id = r.reporter_id
            WHERE r.id = $1 {locking}"#
    );
    sqlx::query_as::<_, ReportRow>(&sql)
        .bind(id)
        .fetch_optional(pool)
        .await
        .or_500()?
        .ok_or_else(|| (StatusCode::NOT_FOUND, "report not found".to_string()))
}

/// Resolve a `target_id` to the user account that should be restricted when a
/// report is resolved with `createRestriction: true`.
///
/// - `user`   → the target_id itself is the user UUID.
/// - `message`→ the message author.
/// - `template`→ the template owner.
/// - `clan`   → 422 (clans are actioned via takedown, not user restrictions).
async fn resolve_restriction_target(
    pool: &mut sqlx::PgConnection,
    report_type: &str,
    target_id: &str,
) -> Result<Uuid, (StatusCode, String)> {
    let invalid = || {
        (
            StatusCode::UNPROCESSABLE_ENTITY,
            "report has no restrictable user".to_string(),
        )
    };
    let id = Uuid::parse_str(target_id).map_err(|_| invalid())?;
    let sql = match report_type {
        "user" => "SELECT id FROM users WHERE id=$1",
        "message" => "SELECT u.id FROM messages m JOIN users u ON m.author_id=u.id WHERE m.id=$1",
        "template" => "SELECT u.id FROM templates t JOIN users u ON t.user_id=u.id WHERE t.id=$1",
        _ => return Err(invalid()),
    };
    sqlx::query_scalar(sql)
        .bind(id)
        .fetch_optional(pool)
        .await
        .or_500()?
        .ok_or_else(invalid)
}

fn ensure_pending(row: &ReportRow) -> Result<(), (StatusCode, String)> {
    if matches!(row.status.as_str(), "open" | "reviewing") {
        Ok(())
    } else {
        Err((StatusCode::CONFLICT, "report already closed".into()))
    }
}

// ---------------------------------------------------------------------------
// Query structs
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct ListReportsQuery {
    pub page: Option<i64>,
    #[serde(alias = "perPage")]
    pub per_page: Option<i64>,
    pub status: Option<String>,
    #[serde(rename = "type")]
    pub report_type: Option<String>,
    pub assigned_mod_id: Option<Uuid>,
    pub unassigned: Option<bool>,
    pub created_from: Option<chrono::DateTime<chrono::Utc>>,
    pub created_before: Option<chrono::DateTime<chrono::Utc>>,
}

// ---------------------------------------------------------------------------
// GET /api/v3/moderation/reports
// ---------------------------------------------------------------------------

pub async fn list_reports(
    auth: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<ListReportsQuery>,
) -> Result<Json<ReportPage>, (StatusCode, String)> {
    permissions::require_moderator(&auth, &state.pool).await?;

    let page = q.page.unwrap_or(1).max(1);
    let per_page = q.per_page.unwrap_or(20).clamp(1, 100);
    let bad = |msg: &str| (StatusCode::BAD_REQUEST, msg.to_owned());
    let offset = (page - 1)
        .checked_mul(per_page)
        .ok_or_else(|| bad("page too large"))?;
    if q.assigned_mod_id.is_some() && q.unassigned == Some(true) {
        return Err(bad("assigned_mod_id conflicts with unassigned"));
    }
    if matches!((q.created_from,q.created_before),(Some(a),Some(b)) if a>=b) {
        return Err(bad("invalid time range"));
    }
    let filter = "WHERE ($1::text IS NULL OR r.status=$1)
        AND ($2::text IS NULL OR r.type=$2)
        AND ($3::uuid IS NULL OR r.assigned_mod_id=$3)
        AND ($4::boolean IS NULL OR (r.assigned_mod_id IS NULL)=$4)
        AND ($5::timestamptz IS NULL OR r.created_at >= $5)
        AND ($6::timestamptz IS NULL OR r.created_at < $6)";
    let count_sql = format!("SELECT COUNT(*) FROM reports r {filter}");
    let rows_sql = format!(
        "SELECT {REPORT_COLS} FROM reports r
        LEFT JOIN users u ON u.id=r.reporter_id {filter}
        ORDER BY r.created_at DESC, r.id DESC LIMIT $7 OFFSET $8"
    );
    let total: i64 = sqlx::query_scalar(&count_sql)
        .bind(&q.status)
        .bind(&q.report_type)
        .bind(q.assigned_mod_id)
        .bind(q.unassigned)
        .bind(q.created_from)
        .bind(q.created_before)
        .fetch_one(&state.pool)
        .await
        .or_500()?;
    let rows = sqlx::query_as::<_, ReportRow>(&rows_sql)
        .bind(&q.status)
        .bind(&q.report_type)
        .bind(q.assigned_mod_id)
        .bind(q.unassigned)
        .bind(q.created_from)
        .bind(q.created_before)
        .bind(per_page)
        .bind(offset)
        .fetch_all(&state.pool)
        .await
        .or_500()?;

    let items = rows.into_iter().map(ReportView::from_row).collect();
    let total_pages = if per_page > 0 {
        (total + per_page - 1) / per_page
    } else {
        0
    };

    Ok(Json(ReportPage {
        items,
        page,
        per_page,
        total,
        total_pages,
    }))
}

// ---------------------------------------------------------------------------
// GET /api/v3/moderation/reports/{id}
// ---------------------------------------------------------------------------

pub async fn get_report(
    auth: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<ReportView>, (StatusCode, String)> {
    permissions::require_moderator(&auth, &state.pool).await?;
    let row = load_report(&state.pool, id, false).await?;
    Ok(Json(ReportView::from_row(row)))
}

// ---------------------------------------------------------------------------
// PATCH /api/v3/moderation/reports/{id}
// ---------------------------------------------------------------------------

pub async fn update_report(
    auth: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(body): Json<ReportUpdate>,
) -> Result<Json<ReportView>, (StatusCode, String)> {
    permissions::require_moderator(&auth, &state.pool).await?;

    if let Some(ref s) = body.status {
        if !matches!(s.as_str(), "open" | "reviewing" | "resolved" | "dismissed") {
            return Err((StatusCode::BAD_REQUEST, "invalid status".to_string()));
        }
    }
    if let Some(ref n) = body.notes {
        if n.chars().count() > 1000 {
            return Err((
                StatusCode::BAD_REQUEST,
                "notes must be \u{2264}1000 characters".to_string(),
            ));
        }
    }

    if let Some(uid) = body.assigned_mod_id {
        if !permissions::global_role_of(&state.pool, uid)
            .await
            .or_500()?
            .is_moderator()
        {
            return Err((
                StatusCode::BAD_REQUEST,
                "assignee must be a moderator".into(),
            ));
        }
    }
    let mut tx = state.pool.begin().await.or_500()?;
    let existing = load_report(&mut *tx, id, true).await?;
    if body.status.is_some() || body.assigned_mod_id.is_some() {
        ensure_pending(&existing)?;
    }
    let reviewing = body.status.as_deref() == Some("reviewing");
    if reviewing
        && body.assigned_mod_id.is_none()
        && existing
            .assigned_mod_id
            .is_some_and(|uid| uid != auth.user_id)
    {
        return Err((StatusCode::CONFLICT, "report already assigned".into()));
    }
    let assignee = body
        .assigned_mod_id
        .or_else(|| reviewing.then_some(auth.user_id));
    let closing = matches!(body.status.as_deref(), Some("resolved" | "dismissed"));
    sqlx::query(
        "UPDATE reports SET updated_at=NOW(), status=COALESCE($2,status),
        assigned_mod_id=COALESCE($3,assigned_mod_id),notes=COALESCE($4,notes),
        resolved_by=CASE WHEN $5 THEN $6 ELSE resolved_by END,
        resolved_at=CASE WHEN $5 THEN NOW() ELSE resolved_at END WHERE id=$1",
    )
    .bind(id)
    .bind(&body.status)
    .bind(assignee)
    .bind(&body.notes)
    .bind(closing)
    .bind(auth.user_id)
    .execute(&mut *tx)
    .await
    .or_500()?;

    let row = load_report(&mut *tx, id, false).await?;
    audit::log_action(
        &mut *tx,
        auth.user_id,
        "report_updated",
        "report",
        &id.to_string(),
        json!({ "status": body.status, "assignedModId": row.assigned_mod_id }),
    )
    .await
    .or_500()?;
    tx.commit().await.or_500()?;

    Ok(Json(ReportView::from_row(row)))
}

// ---------------------------------------------------------------------------
// POST /api/v3/moderation/reports/{id}/resolve
// ---------------------------------------------------------------------------

pub async fn resolve_report(
    auth: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(body): Json<ReportResolve>,
) -> Result<Json<ReportView>, (StatusCode, String)> {
    permissions::require_moderator(&auth, &state.pool).await?;

    if !matches!(
        body.resolution.as_str(),
        "content_removed" | "no_action_needed" | "user_warned" | "user_restricted" | "other"
    ) {
        return Err((StatusCode::BAD_REQUEST, "invalid resolution".to_string()));
    }
    if let Some(ref n) = body.notes {
        if n.chars().count() > 1000 {
            return Err((
                StatusCode::BAD_REQUEST,
                "notes must be \u{2264}1000 characters".to_string(),
            ));
        }
    }

    let mut tx = state.pool.begin().await.or_500()?;
    let existing = load_report(&mut *tx, id, true).await?;
    ensure_pending(&existing)?;
    let mut restriction_id = None;
    if body.create_restriction {
        let target_uid =
            resolve_restriction_target(&mut tx, &existing.report_type, &existing.target_id).await?;
        let reason_text = format!("resolved report {} as {}", existing.id, body.resolution);
        let new_id: Uuid = sqlx::query_scalar(
            r#"INSERT INTO restrictions
                       (id, user_id, scope, applied_by, reason, s_ban)
                   VALUES (gen_random_uuid(), $1, 'global', $2, $3, TRUE)
                   RETURNING id"#,
        )
        .bind(target_uid)
        .bind(auth.user_id)
        .bind(reason_text)
        .fetch_one(&mut *tx)
        .await
        .or_500()?;
        restriction_id = Some(new_id);
    }

    sqlx::query(
        r#"UPDATE reports
              SET status = 'resolved',
                  resolution = $2,
                  notes = COALESCE($3, notes),
                  resolved_by = $4,
                  resolved_at = NOW(),
                  updated_at = NOW()
            WHERE id = $1"#,
    )
    .bind(id)
    .bind(&body.resolution)
    .bind(body.notes.as_deref())
    .bind(auth.user_id)
    .execute(&mut *tx)
    .await
    .or_500()?;

    let row = load_report(&mut *tx, id, false).await?;
    audit::log_action(
        &mut *tx,
        auth.user_id,
        "report_resolved",
        "report",
        &id.to_string(),
        json!({
            "resolution": body.resolution,
            "restrictionId": restriction_id,
            "reportType": existing.report_type,
            "targetId": existing.target_id,
        }),
    )
    .await
    .or_500()?;
    tx.commit().await.or_500()?;

    Ok(Json(ReportView::from_row(row)))
}

// ---------------------------------------------------------------------------
// POST /api/v3/moderation/reports/{id}/dismiss
// ---------------------------------------------------------------------------

pub async fn dismiss_report(
    auth: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(body): Json<ReportDismiss>,
) -> Result<Json<ReportView>, (StatusCode, String)> {
    permissions::require_moderator(&auth, &state.pool).await?;

    if let Some(ref r) = body.reason {
        if !matches!(
            r.as_str(),
            "duplicate" | "false_report" | "not_actionable" | "other"
        ) {
            return Err((
                StatusCode::BAD_REQUEST,
                "invalid dismiss reason".to_string(),
            ));
        }
    }

    let mut tx = state.pool.begin().await.or_500()?;
    let existing = load_report(&mut *tx, id, true).await?;
    ensure_pending(&existing)?;
    let dismiss_note = body.reason.unwrap_or_else(|| "other".to_string());
    sqlx::query(
        r#"UPDATE reports
              SET status = 'dismissed',
                  resolution = $2,
                  resolved_by = $3,
                  resolved_at = NOW(),
                  updated_at = NOW()
            WHERE id = $1"#,
    )
    .bind(id)
    .bind(&dismiss_note)
    .bind(auth.user_id)
    .execute(&mut *tx)
    .await
    .or_500()?;

    let row = load_report(&mut *tx, id, false).await?;
    audit::log_action(
        &mut *tx,
        auth.user_id,
        "report_dismissed",
        "report",
        &id.to_string(),
        json!({ "reason": dismiss_note, "reportType": existing.report_type }),
    )
    .await
    .or_500()?;
    tx.commit().await.or_500()?;

    Ok(Json(ReportView::from_row(row)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;

    #[tokio::test]
    #[ignore = "requires migrated local PostgreSQL with CREATE SCHEMA"]
    async fn report_decision_is_atomic() {
        let config = AppConfig::load();
        let schema = format!("report_test_{}", Uuid::new_v4().simple());
        let db = sqlx::PgPool::connect(&config.database_url).await.unwrap();
        sqlx::query(&format!("CREATE SCHEMA {schema}"))
            .execute(&db)
            .await
            .unwrap();
        let path = format!("SET search_path TO {schema}");
        let pool = sqlx::postgres::PgPoolOptions::new()
            .min_connections(2)
            .max_connections(2)
            .after_connect(move |conn, _| {
                let path = path.clone();
                Box::pin(async move {
                    sqlx::query(&path).execute(conn).await?;
                    Ok(())
                })
            })
            .connect(&config.database_url)
            .await
            .unwrap();
        for table in ["users", "reports", "restrictions", "mod_audit_log"] {
            sqlx::query(&format!(
                "CREATE TABLE {table} (LIKE public.{table} INCLUDING DEFAULTS)"
            ))
            .execute(&pool)
            .await
            .unwrap();
        }
        let state = AppState {
            pool: pool.clone(),
            config,
            started_at: std::time::SystemTime::now(),
            session_cache: std::sync::Arc::new(crate::session_cache::SessionCache::new()),
            guild_cache: std::sync::Arc::new(crate::guild_cache::GuildCache::new()),
            callback_store: std::sync::Arc::new(crate::bots::core::callbacks::CallbackStore::new()),
        };
        let actor = Uuid::new_v4();
        let other = Uuid::new_v4();
        let target = Uuid::new_v4();
        let id = Uuid::new_v4();
        sqlx::query("INSERT INTO users(id,external_id,username,global_role) VALUES ($1,'a','a','moderator'),($2,'b','b','admin'),($3,'c','c','user')")
            .bind(actor).bind(other).bind(target).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO reports(id,type,target_id,reason) VALUES ($1,'user',$2,'test')")
            .bind(id)
            .bind(target.to_string())
            .execute(&pool)
            .await
            .unwrap();
        let claim = |user_id| {
            update_report(
                AuthUser { user_id },
                State(state.clone()),
                Path(id),
                Json(ReportUpdate {
                    status: Some("reviewing".into()),
                    assigned_mod_id: None,
                    notes: None,
                }),
            )
        };
        assert_eq!(claim(target).await.unwrap_err().0, StatusCode::FORBIDDEN);
        let _ = claim(actor).await.unwrap();
        assert_eq!(claim(other).await.unwrap_err().0, StatusCode::CONFLICT);
        let list = |q| {
            list_reports(
                AuthUser { user_id: actor },
                State(state.clone()),
                Query(serde_json::from_value(q).unwrap()),
            )
        };
        let Json(page) = list(
            json!({"assigned_mod_id":actor,"created_from":"2020-01-01T00:00:00Z","perPage":1}),
        )
        .await
        .unwrap();
        assert_eq!((page.total, page.items[0].id), (1, id));
        assert_eq!(list(json!({"unassigned":true})).await.unwrap().0.total, 0);
        assert_eq!(
            list(json!({"assigned_mod_id":actor,"unassigned":true}))
                .await
                .unwrap_err()
                .0,
            StatusCode::BAD_REQUEST
        );
        let resolve = |user_id| {
            resolve_report(
                AuthUser { user_id },
                State(state.clone()),
                Path(id),
                Json(ReportResolve {
                    resolution: "user_restricted".into(),
                    notes: None,
                    create_restriction: true,
                }),
            )
        };
        sqlx::query("ALTER TABLE mod_audit_log ADD CONSTRAINT reject_resolution CHECK(action <> 'report_resolved')").execute(&pool).await.unwrap();
        assert_eq!(
            resolve(actor).await.unwrap_err().0,
            StatusCode::INTERNAL_SERVER_ERROR
        );
        let count =
            || sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM restrictions").fetch_one(&pool);
        assert_eq!(count().await.unwrap(), 0);
        sqlx::query("ALTER TABLE mod_audit_log DROP CONSTRAINT reject_resolution")
            .execute(&pool)
            .await
            .unwrap();
        let (first, second) = tokio::join!(resolve(actor), resolve(other));
        let results = [first, second];
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
        let winner = results.iter().find_map(|r| r.as_ref().ok()).unwrap();
        assert!(winner.resolved_at.is_some());
        assert_eq!(
            winner.resolved_by,
            Some(if results[0].is_ok() { actor } else { other })
        );
        assert_eq!(
            results.into_iter().find_map(Result::err).unwrap().0,
            StatusCode::CONFLICT
        );
        assert_eq!(count().await.unwrap(), 1);
        assert_eq!(
            dismiss_report(
                AuthUser { user_id: actor },
                State(state),
                Path(id),
                Json(ReportDismiss { reason: None })
            )
            .await
            .unwrap_err()
            .0,
            StatusCode::CONFLICT
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM mod_audit_log WHERE action='report_resolved'"
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
            1
        );
        pool.close().await;
        sqlx::query(&format!("DROP SCHEMA {schema} CASCADE"))
            .execute(&db)
            .await
            .unwrap();
    }
}
