//! Restrictions CRUD — granular per-user sanctions.
//!
//! Authorization:
//!   - scope='global' → caller must be global moderator+
//!   - scope='clan'   → caller must be global moderator+ OR clan moderator+
//!
//! GET  /api/v3/restrictions                   list_restrictions   (global mod+)
//! POST /api/v3/restrictions                   create_restriction
//! GET  /api/v3/restrictions/{id}              get_restriction
//! PATCH /api/v3/restrictions/{id}             update_restriction
//! DELETE /api/v3/restrictions/{id}            delete_restriction
//! GET  /api/v3/users/{user_ref}/restrictions  user_restrictions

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
    models::{
        RestrictionCreate, RestrictionPage, RestrictionRow, RestrictionUpdate, RestrictionView,
    },
    routes::v3::utils::{audit, permissions, users::resolve_user_ref},
};

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

fn expiry(minutes: i64) -> Result<Option<chrono::DateTime<chrono::Utc>>, (StatusCode, String)> {
    if minutes == 0 {
        return Ok(None);
    }
    chrono::Duration::try_minutes(minutes)
        .filter(|_| minutes > 0)
        .and_then(|d| chrono::Utc::now().checked_add_signed(d))
        .map(Some)
        .ok_or_else(|| (StatusCode::BAD_REQUEST, "invalid durationMinutes".into()))
}

/// Load a restriction row by id; returns `(404, ...)` if absent.
async fn load_restriction(
    pool: &sqlx::PgPool,
    id: Uuid,
) -> Result<RestrictionRow, (StatusCode, String)> {
    sqlx::query_as::<_, RestrictionRow>(
        r#"SELECT id, user_id, scope, clan_id, applied_by, applied_at, expires_at,
                  reason, s_mute, s_ban, s_publish_templates, s_invite_to_clan,
                  s_send_reports, s_send_modmail, removed_at, removed_by, created_at
             FROM restrictions WHERE id = $1"#,
    )
    .bind(id)
    .fetch_optional(pool)
    .await
    .or_500()?
    .ok_or_else(|| (StatusCode::NOT_FOUND, "restriction not found".to_string()))
}

/// Authorization check: may the caller manage a restriction of the given scope?
/// - global scope → caller must be global mod+
/// - clan scope   → caller must be global mod+ OR clan mod+ in the restriction's clan
async fn authorize_restriction(
    pool: &sqlx::PgPool,
    caller_id: Uuid,
    scope: &str,
    clan_id: Option<Uuid>,
) -> Result<(), (StatusCode, String)> {
    let global = permissions::global_role_of(pool, caller_id)
        .await
        .or_500()?;

    if global.is_moderator() {
        return Ok(());
    }

    if scope == "clan" {
        if let Some(cid) = clan_id {
            let effective = permissions::effective_clan_role(pool, caller_id, cid)
                .await
                .or_500()?;
            if effective.map(|r| r.is_moderator()).unwrap_or(false) {
                return Ok(());
            }
        }
    }

    Err((StatusCode::FORBIDDEN, "moderator required".to_string()))
}

// ---------------------------------------------------------------------------
// Clan-ban sync helper
// ---------------------------------------------------------------------------

/// Serialize changes for a target before reading all remaining bans.
/// Permanent wins over timed, then latest expiry wins.
async fn sync_clan_ban(
    pool: &mut sqlx::PgConnection,
    caller_id: Uuid,
    clan_id: Uuid,
    user_id: Uuid,
) -> Result<(), (StatusCode, String)> {
    sqlx::query("SELECT id FROM users WHERE id=$1 FOR NO KEY UPDATE")
        .bind(user_id)
        .execute(&mut *pool)
        .await
        .or_500()?;
    let active = sqlx::query_as::<
        _,
        (
            Option<Uuid>,
            Option<String>,
            Option<chrono::DateTime<chrono::Utc>>,
        ),
    >(
        "SELECT applied_by, reason, expires_at FROM restrictions
         WHERE user_id=$1 AND clan_id=$2 AND scope='clan' AND s_ban
           AND removed_at IS NULL AND (expires_at IS NULL OR expires_at > NOW())
         ORDER BY expires_at DESC NULLS FIRST, applied_at DESC, id DESC LIMIT 1",
    )
    .bind(user_id)
    .bind(clan_id)
    .fetch_optional(&mut *pool)
    .await
    .or_500()?;
    let Some((actor, reason, expires_at)) = active else {
        return remove_clan_ban(pool, caller_id, clan_id, user_id).await;
    };
    sqlx::query(
        r#"INSERT INTO clan_bans (clan_id, user_id, banned_by, reason, banned_at, expires_at)
           VALUES ($1, $2, $3, $4, NOW(), $5)
           ON CONFLICT (clan_id, user_id) WHERE removed_at IS NULL
           DO UPDATE SET
               banned_by = EXCLUDED.banned_by,
               reason = EXCLUDED.reason,
               banned_at = NOW(),
               expires_at = EXCLUDED.expires_at,
               removed_at = NULL,
               removed_by = NULL"#,
    )
    .bind(clan_id)
    .bind(user_id)
    .bind(actor.unwrap_or(caller_id))
    .bind(reason)
    .bind(expires_at)
    .execute(&mut *pool)
    .await
    .or_500()?;

    sqlx::query("DELETE FROM clan_memberships WHERE clan_id = $1 AND user_id = $2")
        .bind(clan_id)
        .bind(user_id)
        .execute(&mut *pool)
        .await
        .or_500()?;

    Ok(())
}

async fn remove_clan_ban(
    pool: &mut sqlx::PgConnection,
    caller_id: Uuid,
    clan_id: Uuid,
    user_id: Uuid,
) -> Result<(), (StatusCode, String)> {
    sqlx::query(
        r#"UPDATE clan_bans
              SET removed_at = NOW(), removed_by = $1
            WHERE clan_id = $2 AND user_id = $3 AND removed_at IS NULL"#,
    )
    .bind(caller_id)
    .bind(clan_id)
    .bind(user_id)
    .execute(&mut *pool)
    .await
    .or_500()?;
    Ok(())
}

// ---------------------------------------------------------------------------
// Query structs
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct ListRestrictionsQuery {
    pub page: Option<i64>,
    #[serde(alias = "perPage")]
    pub per_page: Option<i64>,
    pub scope: Option<String>,
    pub user_id: Option<Uuid>,
    pub active: Option<bool>,
}

#[derive(Debug, Deserialize)]
pub struct UserRestrictionsQuery {
    pub page: Option<i64>,
    #[serde(alias = "perPage")]
    pub per_page: Option<i64>,
    /// true → only active (not lifted, not expired); false → only inactive.
    pub active: Option<bool>,
}

/// SQL fragment implementing the active/inactive filter — shared semantics
/// with the global /restrictions list.
fn active_clause(active: Option<bool>) -> &'static str {
    match active {
        Some(true) => "AND removed_at IS NULL AND (expires_at IS NULL OR expires_at > NOW())",
        Some(false) => {
            "AND (removed_at IS NOT NULL OR (expires_at IS NOT NULL AND expires_at <= NOW()))"
        }
        None => "",
    }
}

// ---------------------------------------------------------------------------
// GET /api/v3/restrictions
// ---------------------------------------------------------------------------

pub async fn list_restrictions(
    auth: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<ListRestrictionsQuery>,
) -> Result<Json<RestrictionPage>, (StatusCode, String)> {
    let global = permissions::global_role_of(&state.pool, auth.user_id)
        .await
        .or_500()?;
    if !global.is_moderator() {
        return Err((StatusCode::FORBIDDEN, "moderator required".to_string()));
    }

    let pagination = crate::routes::v3::utils::pagination::PageParams::new(q.page, q.per_page, 50, 100)?;
    let (page, per_page, offset) = (pagination.page, pagination.per_page, pagination.offset);

    let active_clause = active_clause(q.active);

    let scope_filter = q.scope.as_deref();
    let user_filter = q.user_id;

    let count_sql = format!(
        r#"SELECT COUNT(*) FROM restrictions
            WHERE ($1::text IS NULL OR scope = $1)
              AND ($2::uuid IS NULL OR user_id = $2)
              {active_clause}"#
    );
    let total: i64 = sqlx::query_scalar(&count_sql)
        .bind(scope_filter)
        .bind(user_filter)
        .fetch_one(&state.pool)
        .await
        .or_500()?;

    let rows_sql = format!(
        r#"SELECT id, user_id, scope, clan_id, applied_by, applied_at, expires_at,
                  reason, s_mute, s_ban, s_publish_templates, s_invite_to_clan,
                  s_send_reports, s_send_modmail, removed_at, removed_by, created_at
             FROM restrictions
            WHERE ($1::text IS NULL OR scope = $1)
              AND ($2::uuid IS NULL OR user_id = $2)
              {active_clause}
            ORDER BY created_at DESC, id DESC
            LIMIT $3 OFFSET $4"#
    );
    let rows = sqlx::query_as::<_, RestrictionRow>(&rows_sql)
        .bind(scope_filter)
        .bind(user_filter)
        .bind(per_page)
        .bind(offset)
        .fetch_all(&state.pool)
        .await
        .or_500()?;

    let items = rows.into_iter().map(RestrictionView::from_row).collect();
    let total_pages = pagination.total_pages(total);

    Ok(Json(RestrictionPage {
        items,
        page,
        per_page,
        total,
        total_pages,
    }))
}

// ---------------------------------------------------------------------------
// POST /api/v3/restrictions
// ---------------------------------------------------------------------------

pub async fn create_restriction(
    auth: AuthUser,
    State(state): State<AppState>,
    Json(body): Json<RestrictionCreate>,
) -> Result<(StatusCode, Json<RestrictionView>), (StatusCode, String)> {
    if body.scope != "global" && body.scope != "clan" {
        return Err((
            StatusCode::BAD_REQUEST,
            "scope must be 'global' or 'clan'".to_string(),
        ));
    }
    if body.scope == "clan" && body.clan_id.is_none() {
        return Err((
            StatusCode::BAD_REQUEST,
            "clan_id required for clan scope".to_string(),
        ));
    }
    if let Some(ref r) = body.reason {
        if r.chars().count() > 1000 {
            return Err((
                StatusCode::BAD_REQUEST,
                "reason must be \u{2264}1000 characters".to_string(),
            ));
        }
    }

    authorize_restriction(&state.pool, auth.user_id, &body.scope, body.clan_id).await?;

    let expires_at = expiry(body.duration_minutes.unwrap_or(0))?;
    let mut tx = state.pool.begin().await.or_500()?;
    let row = sqlx::query_as::<_, RestrictionRow>(
        r#"INSERT INTO restrictions
               (id, user_id, scope, clan_id, applied_by, expires_at, reason,
                s_mute, s_ban, s_publish_templates, s_invite_to_clan,
                s_send_reports, s_send_modmail)
           VALUES (gen_random_uuid(), $1, $2, $3, $4, $5,
                   $6, $7, $8, $9, $10, $11, $12)
           RETURNING id, user_id, scope, clan_id, applied_by, applied_at, expires_at,
                     reason, s_mute, s_ban, s_publish_templates, s_invite_to_clan,
                     s_send_reports, s_send_modmail, removed_at, removed_by, created_at"#,
    )
    .bind(body.user_id)
    .bind(&body.scope)
    .bind(body.clan_id)
    .bind(auth.user_id)
    .bind(expires_at)
    .bind(body.reason.as_deref())
    .bind(body.sanctions.mute)
    .bind(body.sanctions.ban)
    .bind(body.sanctions.publish_templates)
    .bind(body.sanctions.invite_to_clan)
    .bind(body.sanctions.send_reports)
    .bind(body.sanctions.send_modmail)
    .fetch_one(&mut *tx)
    .await
    .or_500()?;

    if body.scope == "clan" && body.sanctions.ban {
        if let Some(cid) = body.clan_id {
            sync_clan_ban(&mut tx, auth.user_id, cid, body.user_id).await?;
        }
    }

    audit::log_action(
        &mut *tx,
        auth.user_id,
        "restriction_created",
        "user",
        &body.user_id.to_string(),
        json!({
            "restrictionId": row.id, "clanId": body.clan_id, "scope": body.scope,
            "sanctions": {
                "mute": body.sanctions.mute,
                "ban": body.sanctions.ban,
                "publishTemplates": body.sanctions.publish_templates,
                "inviteToClan": body.sanctions.invite_to_clan,
                "sendReports": body.sanctions.send_reports,
                "sendModmail": body.sanctions.send_modmail,
            },
            "expiresAt": row.expires_at,
        }),
    )
    .await
    .or_500()?;
    tx.commit().await.or_500()?;

    Ok((StatusCode::CREATED, Json(RestrictionView::from_row(row))))
}

// ---------------------------------------------------------------------------
// GET /api/v3/restrictions/{id}
// ---------------------------------------------------------------------------

pub async fn get_restriction(
    auth: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<RestrictionView>, (StatusCode, String)> {
    let row = load_restriction(&state.pool, id).await?;
    authorize_restriction(&state.pool, auth.user_id, &row.scope, row.clan_id).await?;
    Ok(Json(RestrictionView::from_row(row)))
}

// ---------------------------------------------------------------------------
// PATCH /api/v3/restrictions/{id}
// ---------------------------------------------------------------------------

pub async fn update_restriction(
    auth: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(body): Json<RestrictionUpdate>,
) -> Result<Json<RestrictionView>, (StatusCode, String)> {
    let existing = load_restriction(&state.pool, id).await?;
    authorize_restriction(&state.pool, auth.user_id, &existing.scope, existing.clan_id).await?;

    if let Some(ref r) = body.reason {
        if r.chars().count() > 1000 {
            return Err((
                StatusCode::BAD_REQUEST,
                "reason must be \u{2264}1000 characters".to_string(),
            ));
        }
    }

    if body.duration_minutes.is_none() && body.reason.is_none() && body.sanctions.is_none() {
        return Ok(Json(RestrictionView::from_row(existing)));
    }
    let expires = body.duration_minutes.map(expiry).transpose()?;
    let mut tx = state.pool.begin().await.or_500()?;
    // Lock before comparing old and new ban flags. A concurrent removal wins
    // over a stale edit and must never recreate a clan ban.
    let had_ban = sqlx::query_scalar::<_, bool>(
        "SELECT s_ban FROM restrictions WHERE id = $1 AND removed_at IS NULL FOR UPDATE",
    )
    .bind(id)
    .fetch_optional(&mut *tx)
    .await
    .or_500()?
    .ok_or_else(|| {
        (
            StatusCode::CONFLICT,
            "restriction already removed".to_string(),
        )
    })?;
    let flags = body.sanctions.as_ref();
    let updated = sqlx::query_as::<_, RestrictionRow>(
        r#"UPDATE restrictions SET
            expires_at = CASE WHEN $2 THEN $3 ELSE expires_at END,
            reason = COALESCE($4, reason),
            s_mute = COALESCE($5, s_mute), s_ban = COALESCE($6, s_ban),
            s_publish_templates = COALESCE($7, s_publish_templates),
            s_invite_to_clan = COALESCE($8, s_invite_to_clan),
            s_send_reports = COALESCE($9, s_send_reports),
            s_send_modmail = COALESCE($10, s_send_modmail)
          WHERE id = $1 RETURNING *"#,
    )
    .bind(id)
    .bind(expires.is_some())
    .bind(expires.flatten())
    .bind(&body.reason)
    .bind(flags.map(|s| s.mute))
    .bind(flags.map(|s| s.ban))
    .bind(flags.map(|s| s.publish_templates))
    .bind(flags.map(|s| s.invite_to_clan))
    .bind(flags.map(|s| s.send_reports))
    .bind(flags.map(|s| s.send_modmail))
    .fetch_one(&mut *tx)
    .await
    .or_500()?;

    if updated.scope == "clan" && (had_ban || updated.s_ban) {
        if let Some(cid) = updated.clan_id {
            sync_clan_ban(&mut tx, auth.user_id, cid, updated.user_id).await?;
        }
    }

    audit::log_action(
        &mut *tx,
        auth.user_id,
        "restriction_updated",
        "restriction",
        &id.to_string(),
        json!({ "changes": { "durationMinutes": body.duration_minutes, "reason": body.reason, "sanctions": body.sanctions } }),
    )
    .await.or_500()?;
    tx.commit().await.or_500()?;

    Ok(Json(RestrictionView::from_row(updated)))
}

// ---------------------------------------------------------------------------
// DELETE /api/v3/restrictions/{id}
// ---------------------------------------------------------------------------

pub async fn delete_restriction(
    auth: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
) -> Result<Json<serde_json::Value>, (StatusCode, String)> {
    let existing = load_restriction(&state.pool, id).await?;
    authorize_restriction(&state.pool, auth.user_id, &existing.scope, existing.clan_id).await?;

    let mut tx = state.pool.begin().await.or_500()?;
    let removed = sqlx::query_scalar::<_, bool>(
        "UPDATE restrictions SET removed_at = NOW(), removed_by = $1
         WHERE id = $2 AND removed_at IS NULL RETURNING s_ban",
    )
    .bind(auth.user_id)
    .bind(id)
    .fetch_optional(&mut *tx)
    .await
    .or_500()?;
    let Some(was_ban) = removed else {
        tx.rollback().await.or_500()?;
        return Ok(Json(
            json!({ "ok": true, "message": "restriction already removed" }),
        ));
    };

    if existing.scope == "clan" && was_ban {
        if let Some(cid) = existing.clan_id {
            sync_clan_ban(&mut tx, auth.user_id, cid, existing.user_id).await?;
        }
    }

    audit::log_action(
        &mut *tx,
        auth.user_id,
        "restriction_removed",
        "restriction",
        &id.to_string(),
        json!({ "userId": existing.user_id, "clanId": existing.clan_id, "scope": existing.scope }),
    )
    .await
    .or_500()?;
    tx.commit().await.or_500()?;

    Ok(Json(
        json!({ "ok": true, "message": "restriction removed" }),
    ))
}

// ---------------------------------------------------------------------------
// GET /api/v3/users/{user_ref}/restrictions
// ---------------------------------------------------------------------------

pub async fn user_restrictions(
    auth: AuthUser,
    State(state): State<AppState>,
    Path(user_ref): Path<String>,
    Query(q): Query<UserRestrictionsQuery>,
) -> Result<Json<RestrictionPage>, (StatusCode, String)> {
    let target_id = resolve_user_ref(&state.pool, &user_ref, auth.user_id).await?;

    if target_id != auth.user_id {
        let global = permissions::global_role_of(&state.pool, auth.user_id)
            .await
            .or_500()?;
        if !global.is_moderator() {
            return Err((
                StatusCode::FORBIDDEN,
                "moderator required to view another user's restrictions".to_string(),
            ));
        }
    }

    let pagination = crate::routes::v3::utils::pagination::PageParams::new(q.page, q.per_page, 50, 100)?;
    let (page, per_page, offset) = (pagination.page, pagination.per_page, pagination.offset);

    let active_clause = active_clause(q.active);

    let count_sql = format!("SELECT COUNT(*) FROM restrictions WHERE user_id = $1 {active_clause}");
    let total: i64 = sqlx::query_scalar(&count_sql)
        .bind(target_id)
        .fetch_one(&state.pool)
        .await
        .or_500()?;

    let rows_sql = format!(
        r#"SELECT id, user_id, scope, clan_id, applied_by, applied_at, expires_at,
                  reason, s_mute, s_ban, s_publish_templates, s_invite_to_clan,
                  s_send_reports, s_send_modmail, removed_at, removed_by, created_at
             FROM restrictions
            WHERE user_id = $1
            {active_clause}
            ORDER BY created_at DESC, id DESC
            LIMIT $2 OFFSET $3"#
    );
    let rows = sqlx::query_as::<_, RestrictionRow>(&rows_sql)
        .bind(target_id)
        .bind(per_page)
        .bind(offset)
        .fetch_all(&state.pool)
        .await
        .or_500()?;

    let items = rows.into_iter().map(RestrictionView::from_row).collect();
    let total_pages = pagination.total_pages(total);

    Ok(Json(RestrictionPage {
        items,
        page,
        per_page,
        total,
        total_pages,
    }))
}
