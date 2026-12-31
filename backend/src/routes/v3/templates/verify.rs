//! POST /api/v3/templates/{id}/verify
//!
//! Approve or reject a V3 template. Authorisation:
//!   - Global admin/owner may verify any template.
//!   - For clan-scoped templates, a clan moderator+ of the template's clan may verify.
//!   - Anyone else gets 403.
//!
//! On success the updated TemplateV3 row is returned and a best-effort mailbox
//! `template_event` is inserted to notify the template owner.
use crate::http_error::ResultExt;

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
};
use uuid::Uuid;

use crate::{
    AppState,
    auth::AuthUser,
    models::{TemplateV3, TemplateVerifyRequest},
    routes::v3::{notifications, utils::permissions},
};

/// Columns for every TemplateV3 RETURNING clause (mirrors read.rs).
const COLS: &str = r#"
    id, user_id, name, x, y, scale, scope, status,
    document, version, verified_by, verified_at,
    rejection_reason, clan_id, author, created_at
"#;

pub(super) async fn can_verify(
    pool: &sqlx::PgPool,
    user_id: Uuid,
    scope: &str,
    clan_id: Option<Uuid>,
) -> Result<bool, sqlx::Error> {
    if let ("clan", Some(cid)) = (scope, clan_id) {
        return Ok(permissions::effective_clan_role(pool, user_id, cid)
            .await?.is_some_and(|role| role.is_moderator()));
    }
    Ok(permissions::global_role_of(pool, user_id).await?.is_admin())
}

pub async fn verify(
    auth: AuthUser,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    Json(body): Json<TemplateVerifyRequest>,
) -> Result<Json<TemplateV3>, (StatusCode, String)> {
    // ── 1. Validate decision ─────────────────────────────────────────────────
    if !matches!(body.decision.as_str(), "approve" | "reject") {
        return Err((
            StatusCode::BAD_REQUEST,
            "decision must be \"approve\" or \"reject\"".to_string(),
        ));
    }

    // ── 2. Load the template ─────────────────────────────────────────────────
    let row: Option<(Uuid, String, Option<Uuid>, i32)> = sqlx::query_as(
        "SELECT user_id, scope, clan_id, version FROM templates WHERE id = $1",
    )
    .bind(id)
    .fetch_optional(&state.pool)
    .await
    .or_500()?;

    let (owner_id, scope, clan_id, version) = row.ok_or((StatusCode::NOT_FOUND, "not found".into()))?;

    // ── 3. Authorise ─────────────────────────────────────────────────────────
    if !can_verify(&state.pool, auth.user_id, &scope, clan_id).await.or_500()? {
        return Err((StatusCode::FORBIDDEN, "forbidden".into()));
    }

    // ── 4. Apply the decision ─────────────────────────────────────────────────
    if body.expected_version.is_some_and(|expected| expected != version) {
        return Err((StatusCode::CONFLICT, "template changed; review the latest version".into()));
    }
    let (status, reason) = if body.decision == "approve" {
        ("approved", None)
    } else {
        ("rejected", body.reason.as_deref())
    };
    let template = sqlx::query_as::<_, TemplateV3>(&format!(
        r#"UPDATE templates
              SET version = version + 1, status = $2,
                  verified_by = $3, verified_at = NOW(), rejection_reason = $4
            WHERE id = $1 AND version = $5
        RETURNING {COLS}"#
    ))
    .bind(id)
    .bind(status)
    .bind(auth.user_id)
    .bind(reason)
    .bind(version)
    .fetch_optional(&state.pool)
    .await
    .or_500()?
    .ok_or((StatusCode::CONFLICT, "template changed; review the latest version".into()))?;

    // ── 5. Mailbox + notification center (best-effort) ───────────────────────
    let (title, body_text, event_name) = if body.decision == "approve" {
        ("Template approved", "Your template was approved.", "approved")
    } else {
        ("Template rejected", "Your template was rejected.", "rejected")
    };

    sqlx::query(
        r#"INSERT INTO mailbox_items (id, kind, sender_id, recipient_user_id, title, body, payload)
           VALUES (gen_random_uuid(), 'template_event', $1, $2,
                   $3, $4,
                   jsonb_build_object('template_id', ($5::uuid)::text, 'event', $6::text))"#,
    )
    .bind(auth.user_id)
    .bind(owner_id)
    .bind(title)
    .bind(body_text)
    .bind(id)
    .bind(event_name)
    .execute(&state.pool)
    .await
    .ok();

    let action_url = format!("/templates/{id}");
    let metadata = serde_json::json!({
        "templateId": id.to_string(),
        "decision": body.decision,
        "rejectionReason": body.reason,
    });
    let _ = notifications::notify(
        &state.pool,
        owner_id,
        "template_status_change",
        title,
        Some(body_text),
        Some(&action_url),
        metadata,
    )
    .await;

    Ok(Json(template))
}
