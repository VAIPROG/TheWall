//! Run with DATABASE_URL pointing to a migrated local test database and JWT_SECRET set.
//! Every table in this fixture is temporary and bound to one connection.
use super::*;
use crate::{
    AppState,
    auth::AuthUser,
    config::AppConfig,
    routes::v3::{chats, utils::permissions},
};
use axum::extract::{Query, State};
use uuid::Uuid;

#[tokio::test]
#[ignore = "requires migrated PostgreSQL"]
async fn clan_visibility_and_pins() {
    let config = AppConfig::load();
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect(&config.database_url)
        .await
        .unwrap();
    for table in [
        "users",
        "clans",
        "clan_memberships",
        "templates",
        "pinned_templates",
        "chats",
        "messages",
        "chat_reads",
    ] {
        sqlx::query(&format!(
            "CREATE TEMP TABLE {table} (LIKE public.{table} INCLUDING DEFAULTS)"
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
    let user = Uuid::new_v4();
    let clan = Uuid::new_v4();
    let owner = Uuid::new_v4();
    let tid = Uuid::new_v4();
    sqlx::query("INSERT INTO pg_temp.users(id,external_id,username,global_role) VALUES ($1,'a','a','user'),($2,'b','b','user')")
        .bind(user).bind(owner).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO pg_temp.clans(id,source,external_id,name,owner_id) VALUES ($1,'wall','x','x',$2)")
        .bind(clan).bind(owner).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO pg_temp.clan_memberships(user_id,clan_id,clan_role,active) VALUES ($1,$2,'moderator',TRUE)")
        .bind(user).bind(clan).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO pg_temp.chats(type,clan_id) VALUES ('clan',$1),('clan',$2)")
        .bind(clan)
        .bind(Uuid::new_v4())
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO pg_temp.templates(id,user_id,name,x,y,share,scope,clan_id,document)
        VALUES ($1,$2,'sample',0,0,'','clan',$3,'{\"templates\":[{}],\"author\":\"anon\"}')",
    )
    .bind(tid)
    .bind(owner)
    .bind(clan)
    .execute(&pool)
    .await
    .unwrap();
    sqlx::query("INSERT INTO pg_temp.pinned_templates(user_id,template_id,slot) VALUES ($1,$2,1)")
        .bind(user)
        .bind(tid)
        .execute(&pool)
        .await
        .unwrap();
    let role = permissions::effective_clan_role(&pool, owner, clan)
        .await
        .unwrap();
    assert_eq!(role, Some(permissions::ClanRole::Owner));
    // An older tab acknowledging a message late must never move the cursor back.
    sqlx::query("CREATE UNIQUE INDEX ON pg_temp.chat_reads(chat_id,account_id)")
        .execute(&pool)
        .await
        .unwrap();
    let chat: Uuid = sqlx::query_scalar("SELECT id FROM pg_temp.chats WHERE clan_id=$1")
        .bind(clan)
        .fetch_one(&pool)
        .await
        .unwrap();
    let older = Uuid::from_u128(1);
    let newer = Uuid::from_u128(2);
    sqlx::query(
        "INSERT INTO pg_temp.messages(id,chat_id,content,created_at,author_id)
        VALUES ($1,$3,'older',NOW(),$4),($2,$3,'newer',NOW(),$4)",
    )
    .bind(older)
    .bind(newer)
    .bind(chat)
    .bind(owner)
    .execute(&pool)
    .await
    .unwrap();
    for id in [older, newer, older] {
        let _ = chats::mark_read(
            AuthUser { user_id: user },
            State(state.clone()),
            axum::extract::Path(chat.to_string()),
            axum::Json(crate::models::ChatReadRequest {
                message_id: Some(id),
            }),
        )
        .await
        .unwrap();
    }
    let last: Uuid = sqlx::query_scalar("SELECT last_read_message_id FROM pg_temp.chat_reads")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(last, newer);
    for active in [true, false] {
        sqlx::query("UPDATE pg_temp.clan_memberships SET active=$1")
            .bind(active)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(
            verify::can_verify(&pool, user, "clan", Some(clan))
                .await
                .unwrap(),
            active
        );
        assert!(
            !verify::can_verify(&pool, user, "public", None)
                .await
                .unwrap()
        );
        let auth = || AuthUser { user_id: user };
        let chats = chats::list_chats(
            auth(),
            State(state.clone()),
            Query(chats::list::ChatListQuery { clan_id: None }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(chats.len(), active as usize);
        let pins = list_pinned(
            auth(),
            State(state.clone()),
            Query(pin::PinnedQuery {
                page: None,
                per_page: None,
            }),
        )
        .await
        .unwrap()
        .0;
        assert_eq!(pins.total, active as i64);
        assert_eq!(pins.items.len(), active as usize);
        if active {
            assert_eq!(pins.items[0].user_id, None);
        }
    }
}
