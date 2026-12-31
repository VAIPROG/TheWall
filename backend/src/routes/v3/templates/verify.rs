//! POST /api/v3/templates/{id}/verify
//!
//! Approve or reject a V3 template. Authorisation:
//!   - Global admin/owner may verify any template.
//!   - For clan-scoped templates, a clan moderator+ of the template's clan may verify.
//!   - Anyone else gets 403.
//!
//! On success the updated TemplateV3 row is returned and a transactional mailbox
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
    routes::v3::{
        notifications,
        utils::{audit, permissions},
    },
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
            .await?
            .is_some_and(|role| role.is_moderator()));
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
    let row: Option<(String, Option<Uuid>, i32)> =
        sqlx::query_as("SELECT scope, clan_id, version FROM templates WHERE id = $1")
            .bind(id)
            .fetch_optional(&state.pool)
            .await
            .or_500()?;

    let (scope, clan_id, version) = row.ok_or((StatusCode::NOT_FOUND, "not found".into()))?;

    // ── 3. Authorise ─────────────────────────────────────────────────────────
    if !can_verify(&state.pool, auth.user_id, &scope, clan_id)
        .await
        .or_500()?
    {
        return Err((StatusCode::FORBIDDEN, "forbidden".into()));
    }

    // ── 4. Apply the decision ─────────────────────────────────────────────────
    if body
        .expected_version
        .is_some_and(|expected| expected != version)
    {
        return Err((
            StatusCode::CONFLICT,
            "template changed; review the latest version".into(),
        ));
    }
    decide(
        &state,
        id,
        auth.user_id,
        body.decision == "approve",
        body.reason.as_deref(),
        Some(version),
    )
    .await
}

/// Caller has checked either global queue authority or the exact scope/version
/// reviewed by a clan moderator. Only one pending decision can commit.
pub(in crate::routes::v3) async fn decide(
    state: &AppState,
    id: Uuid,
    actor: Uuid,
    approve: bool,
    notes: Option<&str>,
    expected: Option<i32>,
) -> Result<Json<TemplateV3>, (StatusCode, String)> {
    if notes.is_some_and(|n| n.chars().count() > 1000) {
        return Err((
            StatusCode::BAD_REQUEST,
            "notes cannot exceed 1000 characters".into(),
        ));
    }
    let (status, reason) = if approve {
        ("approved", None)
    } else {
        ("rejected", notes)
    };
    let mut tx = state.pool.begin().await.or_500()?;
    let template = sqlx::query_as::<_, TemplateV3>(&format!(
        r#"UPDATE templates
              SET version = version + 1, status = $2,
                  verified_by = $3, verified_at = NOW(), rejection_reason = $4
            WHERE id = $1 AND status='pending' AND ($5::int IS NULL OR version=$5)
        RETURNING {COLS}"#
    ))
    .bind(id)
    .bind(status)
    .bind(actor)
    .bind(reason)
    .bind(expected)
    .fetch_optional(&mut *tx)
    .await
    .or_500()?;
    let Some(template) = template else {
        let exists: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM templates WHERE id=$1)")
            .bind(id)
            .fetch_one(&mut *tx)
            .await
            .or_500()?;
        return Err(if exists {
            (
                StatusCode::CONFLICT,
                "template changed or already reviewed".into(),
            )
        } else {
            (StatusCode::NOT_FOUND, "template not found".into())
        });
    };
    let owner_id = template.user_id;
    let action = if approve {
        "template_approved"
    } else {
        "template_rejected"
    };
    audit::log_action(&mut *tx,actor,action,"template",&id.to_string(),
        serde_json::json!({"previousStatus":"pending","notes":notes,"ownerId":owner_id,"version":template.version})).await.or_500()?;

    // ── 5. Mailbox + optional notification center ───────────────────────
    let (title, body_text, event_name) = if approve {
        (
            "Template approved",
            "Your template was approved.",
            "approved",
        )
    } else {
        (
            "Template rejected",
            "Your template was rejected.",
            "rejected",
        )
    };

    sqlx::query(
        r#"INSERT INTO mailbox_items (id, kind, sender_id, recipient_user_id, title, body, payload)
           VALUES (gen_random_uuid(), 'template_event', $1, $2,
                   $3, $4,
                   jsonb_build_object('template_id', ($5::uuid)::text, 'event', $6::text, 'rejectionReason', $7::text))"#,
    )
    .bind(actor)
    .bind(owner_id)
    .bind(title)
    .bind(body_text)
    .bind(id)
    .bind(event_name).bind(reason)
    .execute(&mut *tx).await.or_500()?;
    tx.commit().await.or_500()?;

    let action_url = format!("/templates/{id}");
    let metadata = serde_json::json!({
        "templateId": id.to_string(),
        "decision": if approve {"approve"} else {"reject"},
        "rejectionReason": reason,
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
