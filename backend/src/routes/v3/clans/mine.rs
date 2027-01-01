//! `GET /api/v3/clans/mine` — the caller's own clans, resolved directly instead
//! of scanning the paginated public list and filtering by membership.

use crate::models::ClanV3;
use axum::{Json, extract::State, http::StatusCode};

use super::build_clan_views;
use crate::http_error::ResultExt;
use crate::models::ClanView;
use crate::{AppState, auth::AuthUser};

// GET /api/v3/clans/mine — active memberships plus owned clans (usually 0–1).
pub async fn get_my_clans(
    auth: AuthUser,
    State(state): State<AppState>,
) -> Result<Json<Vec<ClanView>>, (StatusCode, String)> {
    let clans = sqlx::query_as::<_, ClanV3>(
        "SELECT c.* FROM clans c WHERE c.owner_id=$1 OR c.id IN
          (SELECT clan_id FROM clan_memberships WHERE user_id=$1 AND active)
         ORDER BY c.name, c.id",
    )
    .bind(auth.user_id)
    .fetch_all(&state.pool)
    .await
    .or_500()?;
    Ok(Json(
        build_clan_views(&state.pool, Some(auth.user_id), clans).await?,
    ))
}
