//! Chat list handler:
//!   GET /api/v3/chats — all chats visible to the caller with unread counts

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
    models::{ChatSummaryView, ChatV3},
    routes::v3::utils::chat_messages,
};

use super::resolve::can_access_chat;

#[derive(Debug, Deserialize)]
pub struct ChatListQuery {
    #[serde(alias = "clanId")]
    pub clan_id: Option<uuid::Uuid>,
}

// ---------------------------------------------------------------------------
// GET /api/v3/chats
// ---------------------------------------------------------------------------

pub async fn list_chats(
    auth: AuthUser,
    State(state): State<AppState>,
    Query(q): Query<ChatListQuery>,
) -> Result<Json<Vec<ChatSummaryView>>, (StatusCode, String)> {
    // EXISTS keeps each chat unique and enforces active membership in the same
    // snapshot. Only include the caller's own modmail in their personal inbox.
    let chats: Vec<ChatV3> = sqlx::query_as(
        r#"SELECT c.id, c.type, c.clan_id, c.dm_key, c.topic, c.slowmode_seconds,
                  c.created_at, c.opener_id
           FROM chats c
           WHERE c.type = 'global'
              OR (c.type = 'modmail' AND c.opener_id = $1)
              OR (c.type = 'clan' AND ($2::uuid IS NULL OR c.clan_id = $2)
                  AND EXISTS (SELECT 1 FROM clan_memberships m
                              WHERE m.clan_id = c.clan_id AND m.user_id = $1 AND m.active))
              OR (c.type = 'dm' AND ($1::uuid)::text IN
                  (split_part(c.dm_key, ':', 1), split_part(c.dm_key, ':', 2)))"#,
    )
    .bind(auth.user_id)
    .bind(q.clan_id)
    .fetch_all(&state.pool)
    .await
    .or_500()?;
    let mut accessible = Vec::with_capacity(chats.len());
    for chat in chats {
        // Reject malformed DM keys with the same parser as the detail route.
        if chat.chat_type != "dm" || can_access_chat(&state.pool, auth.user_id, &chat).await? {
            accessible.push(chat);
        }
    }

    // Batch compute unread counts and last message timestamps.
    let chat_ids: Vec<uuid::Uuid> = accessible.iter().map(|c| c.id).collect();
    let read_states =
        chat_messages::batch_chat_unread_and_last_message(&state.pool, &chat_ids, auth.user_id).await?;

    let mut summaries: Vec<ChatSummaryView> = accessible
        .into_iter()
        .map(|chat| {
            let (unread_count, last_message_at) = read_states
                .get(&chat.id)
                .copied()
                .unwrap_or((0, None));
            ChatSummaryView {
                id: chat.id,
                chat_type: chat.chat_type,
                clan_id: chat.clan_id,
                dm_key: chat.dm_key,
                topic: chat.topic,
                slowmode_seconds: chat.slowmode_seconds,
                created_at: chat.created_at,
                unread_count,
                last_message_at,
            }
        })
        .collect();

    // Sort by last message desc, then creation desc.
    summaries.sort_by(|a, b| {
        b.last_message_at
            .cmp(&a.last_message_at)
            .then_with(|| b.created_at.cmp(&a.created_at))
            .then_with(|| b.id.cmp(&a.id))
    });

    Ok(Json(summaries))
}
