//! Flexible access control for V3 template read/export/render endpoints.
//!
//! Public approved templates are readable without any authentication. Clan and
//! private templates require one of:
//!   - Bearer JWT (Authorization: Bearer <token>)
//!   - API key (Authorization: Bearer <api-key> or X-Api-Key: <api-key>)
//!   - Session token passed as `?session=<token>`
//!   - Per-template password passed as `?password=<password>`
//!
//! Global moderators and admins can also read any template as part of their
//! moderation duties.

use crate::{auth::hash_token, http_error::ResultExt};
use axum::{
    extract::FromRequestParts,
    http::{HeaderMap, HeaderValue, StatusCode, request::Parts},
};
use serde::Deserialize;

use uuid::Uuid;

use crate::AppState;

#[derive(Debug, Clone, Deserialize)]
pub struct AccessQuery {
    pub session: Option<String>,
    pub password: Option<String>,
}

#[derive(Debug, Clone)]
pub struct AccessContext {
    pub user_id: Option<Uuid>,
    pub password: Option<String>,
}

/// Extractor that resolves optional authentication for template read paths.
/// Never rejects — a missing/invalid credential simply yields a context with
/// `user_id: None`, which is fine for public templates.
#[derive(Debug, Clone)]
pub struct TemplateAccess {
    pub context: AccessContext,
}

impl FromRequestParts<AppState> for TemplateAccess {
    type Rejection = (StatusCode, String);

    async fn from_request_parts(
        parts: &mut Parts,
        state: &AppState,
    ) -> Result<Self, Self::Rejection> {
        let query = parse_access_query(parts.uri.query());

        let auth_header = parts
            .headers
            .get(axum::http::header::AUTHORIZATION)
            .and_then(|v| v.to_str().ok());

        let api_key_header = parts.headers.get("x-api-key").and_then(|v| v.to_str().ok());

        let mut context = AccessContext {
            user_id: None,
            password: query.password,
        };

        // 1. Try Bearer JWT.
        if let Some(header) = auth_header {
            if let Some(token) = header.strip_prefix("Bearer ") {
                // Distinguish JWT from API key: JWTs contain two dots in the payload.
                if token.chars().filter(|&c| c == '.').count() >= 2 {
                    if let Ok(claims) = crate::auth::verify_token(token, &state.config.jwt_secret) {
                        if let Ok(uid) = Uuid::parse_str(&claims.sub) {
                            context.user_id = Some(uid);
                        }
                    }
                } else {
                    // Treat as API key.
                    if let Some(uid) = verify_api_key(&state.pool, token).await {
                        context.user_id = Some(uid);
                    }
                }
            }
        }

        // 2. Try API key header if no user resolved yet.
        if context.user_id.is_none() {
            if let Some(key) = api_key_header {
                if let Some(uid) = verify_api_key(&state.pool, key).await {
                    context.user_id = Some(uid);
                }
            }
        }

        // 3. Try session query param. `<img>`/`<gif>` tags can't send an
        //    Authorization header, so preview/animated URLs pass credentials
        //    here instead: either an opaque session token, or — as a fallback —
        //    a Bearer JWT (the extension only holds the JWT, not a session id).
        if context.user_id.is_none() {
            if let Some(token) = query.session.as_deref() {
                if let Some(uid) = verify_session(&state.pool, token).await {
                    context.user_id = Some(uid);
                } else if token.chars().filter(|&c| c == '.').count() >= 2 {
                    if let Ok(claims) = crate::auth::verify_token(token, &state.config.jwt_secret) {
                        if let Ok(uid) = Uuid::parse_str(&claims.sub) {
                            context.user_id = Some(uid);
                        }
                    }
                }
            }
        }

        Ok(TemplateAccess { context })
    }
}

fn parse_access_query(query: Option<&str>) -> AccessQuery {
    let mut session = None;
    let mut password = None;
    if let Some(q) = query {
        for (key, value) in url::form_urlencoded::parse(q.as_bytes()) {
            match key.as_ref() {
                "session" => session = Some(value.into_owned()),
                "password" => password = Some(value.into_owned()),
                _ => {}
            }
        }
    }
    AccessQuery { session, password }
}

async fn verify_api_key(pool: &sqlx::PgPool, key: &str) -> Option<Uuid> {
    let hash = hash_token(key);
    let row: Option<(Uuid,)> = sqlx::query_as("SELECT user_id FROM api_keys WHERE token_hash = $1")
        .bind(&hash)
        .fetch_optional(pool)
        .await
        .ok()
        .flatten();
    row.map(|(uid,)| uid)
}

async fn verify_session(pool: &sqlx::PgPool, token: &str) -> Option<Uuid> {
    let hash = hash_token(token);
    let row: Option<(Uuid,)> =
        sqlx::query_as("SELECT user_id FROM sessions WHERE token_hash = $1 AND expires_at > NOW()")
            .bind(&hash)
            .fetch_optional(pool)
            .await
            .ok()
            .flatten();
    row.map(|(uid,)| uid)
}

/// Read and check the share password in the same database snapshot. Only
/// internal column lists may be interpolated. The flag controls staff redaction.
pub(super) async fn load_by_id<T>(
    state: &AppState,
    access: &AccessContext,
    id: Uuid,
    columns: &'static str,
) -> Result<(T, bool), (StatusCode, String)>
where
    T: for<'r> sqlx::FromRow<'r, sqlx::postgres::PgRow> + Send + Unpin,
{
    let privileged = super::acl::is_privileged(&state.pool, access.user_id).await;
    let visibility = super::acl::view_sql(2, privileged);
    let password_hash = access
        .password
        .as_deref()
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(hash_token);
    let row = sqlx::query_as::<_, T>(&format!(
        "SELECT {columns} FROM templates WHERE id = $1 AND (({visibility}) OR access_password_hash = $3)"
    ))
    .bind(id)
    .bind(access.user_id)
    .bind(password_hash)
    .fetch_optional(&state.pool)
    .await
    .or_500()?
    .ok_or_else(|| (StatusCode::NOT_FOUND, "not found".to_owned()))?;
    Ok((row, privileged))
}

/// Only evaluate validators after authorization, including on a password change.
pub(super) fn conditional_headers(request: &HeaderMap, etag: &str) -> (HeaderMap, bool) {
    let mut headers = HeaderMap::new();
    headers.insert(
        "cache-control",
        HeaderValue::from_static("private, no-cache"),
    );
    headers.insert(
        "etag",
        HeaderValue::from_str(etag).expect("internally generated ETag"),
    );
    let unchanged = request
        .get_all("if-none-match")
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|s| s.split(','))
        .map(str::trim)
        .any(|tag| tag == "*" || tag.strip_prefix("W/").unwrap_or(tag) == etag);
    (headers, unchanged)
}
