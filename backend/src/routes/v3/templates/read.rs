//! GET /api/v3/templates        — paginated list with visibility filtering
//! GET /api/v3/templates/{id}   — single template with visibility check
use crate::http_error::ResultExt;

use axum::{
    Json,
    extract::{Path, Query, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use uuid::Uuid;

use crate::{
    AppState,
    models::{TemplateListQueryV3, TemplateSummary, TemplateV3},
};

use super::access::TemplateAccess;

/// Columns selected for a full TemplateV3 row.
const COLS: &str = r#"
    id, user_id, name, x, y, scale, scope, status,
    document, version, verified_by, verified_at,
    rejection_reason, clan_id, author, created_at
"#;

// ---------------------------------------------------------------------------
// GET /api/v3/templates/{id}
// ---------------------------------------------------------------------------

pub async fn get(
    access: TemplateAccess,
    State(state): State<AppState>,
    Path(id): Path<Uuid>,
    headers: HeaderMap,
) -> Result<Response, (StatusCode, String)> {
    let user_id = access.context.user_id;

    let (template, privileged) =
        super::access::load_by_id::<TemplateV3>(&state, &access.context, id, COLS).await?;

    let can_verify = match user_id {
        Some(uid) => super::verify::can_verify(&state.pool, uid, &template.scope, template.clan_id)
            .await
            .or_500()?,
        None => false,
    };
    // ETag: "<id>-v<version>"
    let etag_value = format!(
        "\"{}-v{}-{}-{}-{}\"",
        template.id,
        template.version,
        can_verify,
        privileged,
        user_id == Some(template.user_id)
    );

    let (resp_headers, unchanged) = super::access::conditional_headers(&headers, &etag_value);
    if unchanged {
        return Ok((StatusCode::NOT_MODIFIED, resp_headers).into_response());
    }

    // Anonymity: when the author chose to be anonymous, a viewer who is neither
    // the owner nor global staff must not be able to recover the creator — so
    // redact the identity columns (`author` username + `user_id`, which is
    // otherwise resolvable to a username). The document's own author field is
    // already "anon"/null and carries no identity.
    let viewer_is_owner = user_id == Some(template.user_id);
    let mut body = serde_json::to_value(&template).unwrap_or(serde_json::Value::Null);
    body["canVerify"] = serde_json::Value::Bool(can_verify);
    if !viewer_is_owner && !privileged && super::acl::author_hidden(&template.document) {
        if let Some(obj) = body.as_object_mut() {
            obj.insert("author".into(), serde_json::Value::Null);
            obj.insert("userId".into(), serde_json::Value::Null);
        }
    }

    Ok((StatusCode::OK, resp_headers, Json(body)).into_response())
}

// ---------------------------------------------------------------------------
// GET /api/v3/templates
// ---------------------------------------------------------------------------

pub async fn list(
    access: TemplateAccess,
    State(state): State<AppState>,
    Query(q): Query<TemplateListQueryV3>,
) -> Result<Json<Vec<TemplateSummary>>, (StatusCode, String)> {
    let limit = q.limit.unwrap_or(50).clamp(1, 200);
    let user_id = access.context.user_id;

    // Light projection — no `document` column in the result. `has_document`
    // and `template_count` are derived from it; the WHERE still references the
    // `document` column (visibility). `$6` = the caller's user id.
    let privileged = super::acl::is_privileged(&state.pool, user_id).await;
    let visibility = super::acl::view_sql(6, privileged);
    let rows = sqlx::query_as::<_, TemplateSummary>(&format!(
        r#"SELECT id,
                  -- Anonymity: hide the creator id on anonymous templates from
                  -- anyone but the owner or global staff (`$7`). An anon row is
                  -- one whose document.author is not a full object.
                  CASE WHEN (document -> 'author' IS NULL
                             OR jsonb_typeof(document -> 'author') <> 'object')
                            AND NOT $7
                            AND ($6::uuid IS NULL OR user_id <> $6)
                       THEN NULL ELSE user_id END AS user_id,
                  name, x, y, scale, scope, status,
                  version, clan_id, verified_at, created_at,
                  (document IS NOT NULL) AS has_document,
                  CASE WHEN jsonb_typeof(document -> 'templates') = 'array' THEN jsonb_array_length(document -> 'templates') ELSE 1 END AS template_count,
                  COALESCE(document @? '$.templates[*].layers[*].animation', false) AS animated
             FROM templates
            WHERE ($1::text IS NULL OR scope = $1)
              AND ($2::text IS NULL OR status = $2)
              AND ($3::uuid IS NULL OR user_id = $3)
              AND ($4::timestamptz IS NULL OR created_at < $4)
              AND {visibility}
            ORDER BY created_at DESC, id DESC
            LIMIT $5"#
    ))
    .bind(q.scope.as_deref())
    .bind(q.status.as_deref())
    .bind(q.author)
    .bind(q.cursor)
    .bind(limit)
    .bind(user_id)
    .bind(privileged)
    .fetch_all(&state.pool)
    .await
    .or_500()?;

    Ok(Json(rows))
}
