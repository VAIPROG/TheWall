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

async fn fixture() -> (AppState, sqlx::PgPool) {
    let config = AppConfig::load();
    let pool = sqlx::postgres::PgPoolOptions::new()
        .max_connections(1)
        .connect(&config.database_url)
        .await
        .unwrap();
    for table in [
        "users",
        "clans",
        "clan_invites",
        "clan_join_applications",
        "clan_memberships",
        "templates",
        "server_config",
        "notification_settings",
        "notifications",
        "mailbox_items",
        "pinned_templates",
        "pinned_messages",
        "mod_audit_log",
        "restrictions",
        "clan_bans",
        "chats",
        "messages",
        "message_reactions",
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
    (state, pool)
}

#[tokio::test]
#[ignore = "requires migrated PostgreSQL"]
async fn clan_visibility_and_pins() {
    let (state, pool) = fixture().await;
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
    use axum::{extract::Path, http::StatusCode};
    sqlx::query("CREATE UNIQUE INDEX ON pg_temp.pinned_messages(chat_id,message_id)")
        .execute(&pool)
        .await
        .unwrap();
    let pin = |uid| {
        chats::pin_message(
            AuthUser { user_id: uid },
            State(state.clone()),
            Path((chat, older)),
        )
    };
    let unpin = || {
        chats::unpin_message(
            AuthUser { user_id: user },
            State(state.clone()),
            Path((chat, older)),
        )
    };
    let _ = pin(user).await.unwrap();
    let _ = unpin().await.unwrap();
    let _ = pin(user).await.unwrap();
    sqlx::query("UPDATE pg_temp.clan_memberships SET clan_role='member'")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(pin(user).await.unwrap_err().0, StatusCode::FORBIDDEN);
    assert_eq!(unpin().await.unwrap_err().0, StatusCode::FORBIDDEN);
    // Ownership alone does not grant access to a members-only chat.
    assert_eq!(pin(owner).await.unwrap_err().0, StatusCode::FORBIDDEN);
    sqlx::query("UPDATE pg_temp.clan_memberships SET clan_role='moderator'")
        .execute(&pool)
        .await
        .unwrap();
    let _ = chats::delete_message(
        AuthUser { user_id: user },
        State(state.clone()),
        Path((chat, older)),
    )
    .await
    .unwrap();
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM pg_temp.pinned_messages")
            .fetch_one(&pool)
            .await
            .unwrap(),
        0
    );
    assert_eq!(pin(user).await.unwrap_err().0, StatusCode::NOT_FOUND);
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

#[tokio::test]
#[ignore = "requires migrated PostgreSQL"]
async fn share_password_rotation_and_anonymous_exports() {
    use access::{AccessContext, TemplateAccess};
    use axum::{
        extract::Path,
        http::{HeaderMap, StatusCode},
    };
    let (state, pool) = fixture().await;
    let id = Uuid::new_v4();
    let old = "а &?";
    sqlx::query(
        r#"INSERT INTO pg_temp.templates
        (id,user_id,name,x,y,share,scope,document,author,access_password_hash)
        VALUES ($1,$2,'sample',0,0,'','private','{"templates":[{}],"author":"anon"}','hidden',$3)"#,
    )
    .bind(id)
    .bind(Uuid::new_v4())
    .bind(crate::auth::hash_token(old))
    .execute(&pool)
    .await
    .unwrap();
    let access = |password: &str| TemplateAccess {
        context: AccessContext {
            user_id: None,
            password: Some(password.to_owned()),
        },
    };
    let get = |password: &str, headers| {
        read::get(access(password), State(state.clone()), Path(id), headers)
    };
    let export = |password: &str, headers| {
        wall_dev(access(password), State(state.clone()), Path(id), headers)
    };
    let validators = |response: axum::response::Response| {
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(response.headers()["cache-control"], "private, no-cache");
        let mut headers = HeaderMap::new();
        headers.insert(
            "if-none-match",
            format!(
                r#""stale", W/{}"#,
                response.headers()["etag"].to_str().unwrap()
            )
            .parse()
            .unwrap(),
        );
        headers
    };
    let read_headers = validators(get(old, HeaderMap::new()).await.unwrap());
    let export_headers = validators(export(old, HeaderMap::new()).await.unwrap());
    assert_eq!(
        get(old, read_headers.clone()).await.unwrap().status(),
        StatusCode::NOT_MODIFIED
    );
    assert_eq!(
        export(old, export_headers.clone()).await.unwrap().status(),
        StatusCode::NOT_MODIFIED
    );
    let response = charity(access(old), State(state.clone()), Path(id))
        .await
        .unwrap();
    let bytes = axum::body::to_bytes(response.into_body(), 8192)
        .await
        .unwrap();
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()["contact"],
        "anonymous"
    );
    sqlx::query("UPDATE pg_temp.templates SET access_password_hash=$1 WHERE id=$2")
        .bind(crate::auth::hash_token("new"))
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        get(old, read_headers).await.unwrap_err().0,
        StatusCode::NOT_FOUND
    );
    assert_eq!(
        export(old, export_headers).await.unwrap_err().0,
        StatusCode::NOT_FOUND
    );
    assert!(get("new", HeaderMap::new()).await.is_ok());
    sqlx::query("UPDATE pg_temp.templates SET access_password_hash=NULL WHERE id=$1")
        .bind(id)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        export("new", HeaderMap::new()).await.unwrap_err().0,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
#[ignore = "requires migrated PostgreSQL"]
async fn restriction_audit_and_repeated_removal() {
    use crate::routes::v3::moderation::*;
    use axum::{Json, extract::Path, http::StatusCode};
    let (state, pool) = fixture().await;
    let actor = Uuid::new_v4();
    let target = Uuid::new_v4();
    sqlx::query("INSERT INTO pg_temp.users(id,external_id,username,global_role) VALUES ($1,'a','a','moderator'),($2,'b','b','user')")
        .bind(actor).bind(target).execute(&pool).await.unwrap();
    let create = |user_id, minutes: i64| {
        create_restriction(AuthUser{user_id},State(state.clone()),Json(serde_json::from_value(serde_json::json!({
        "userId":target,"scope":"global","durationMinutes":minutes,"sanctions":{"mute":true}
    })).unwrap()))
    };
    assert_eq!(
        create(target, 5).await.unwrap_err().0,
        StatusCode::FORBIDDEN
    );
    for minutes in [-1, i64::MAX] {
        assert_eq!(
            create(actor, minutes).await.unwrap_err().0,
            StatusCode::BAD_REQUEST
        );
    }
    let (_, Json(view)) = create(actor, 5).await.unwrap();
    let id = view.id;
    let update = || {
        update_restriction(
            AuthUser { user_id: actor },
            State(state.clone()),
            Path(id),
            Json(serde_json::from_value(serde_json::json!({"reason":"updated"})).unwrap()),
        )
    };
    let Json(updated) = update().await.unwrap();
    assert_eq!(updated.expires_at, view.expires_at);
    assert!(updated.sanctions.mute);
    let remove = || delete_restriction(AuthUser { user_id: actor }, State(state.clone()), Path(id));
    sqlx::query("ALTER TABLE pg_temp.mod_audit_log ADD CONSTRAINT reject_remove CHECK (action <> 'restriction_removed')").execute(&pool).await.unwrap();
    assert_eq!(
        remove().await.unwrap_err().0,
        StatusCode::INTERNAL_SERVER_ERROR
    );
    assert!(
        sqlx::query_scalar::<_, bool>("SELECT removed_at IS NULL FROM pg_temp.restrictions")
            .fetch_one(&pool)
            .await
            .unwrap()
    );
    sqlx::query("ALTER TABLE pg_temp.mod_audit_log DROP CONSTRAINT reject_remove")
        .execute(&pool)
        .await
        .unwrap();
    let _ = remove().await.unwrap();
    let _ = remove().await.unwrap();
    assert_eq!(update().await.unwrap_err().0, StatusCode::CONFLICT);
    assert_eq!(
        sqlx::query_scalar::<_, i64>("SELECT count(*) FROM pg_temp.mod_audit_log")
            .fetch_one(&pool)
            .await
            .unwrap(),
        3
    );

    let clan = Uuid::new_v4();
    sqlx::query(
        "CREATE UNIQUE INDEX ON pg_temp.clan_bans(clan_id,user_id) WHERE removed_at IS NULL",
    )
    .execute(&pool)
    .await
    .unwrap();
    let ban = |minutes: i64| {
        create_restriction(AuthUser{user_id:actor},State(state.clone()),Json(serde_json::from_value(serde_json::json!({
        "userId":target,"scope":"clan","clanId":clan,"durationMinutes":minutes,"sanctions":{"ban":true}
    })).unwrap()))
    };
    let (_, Json(permanent)) = ban(0).await.unwrap();
    let (_, Json(timed)) = ban(60).await.unwrap();
    let active = || {
        sqlx::query_scalar::<_, Option<chrono::DateTime<chrono::Utc>>>(
            "SELECT expires_at FROM pg_temp.clan_bans WHERE removed_at IS NULL",
        )
        .fetch_optional(&pool)
    };
    assert_eq!(active().await.unwrap(), Some(None));
    let lift = |id| delete_restriction(AuthUser { user_id: actor }, State(state.clone()), Path(id));
    let _ = lift(permanent.id).await.unwrap();
    assert_eq!(active().await.unwrap(), Some(timed.expires_at));
    let _ = lift(timed.id).await.unwrap();
    assert_eq!(active().await.unwrap(), None);
}

#[tokio::test]
#[ignore = "requires migrated PostgreSQL"]
async fn template_review_version_and_delivery() {
    use crate::{
        models::{ModAction, TemplateVerifyRequest},
        routes::v3::moderation,
    };
    use axum::{Json, extract::Path, http::StatusCode};
    let (state, pool) = fixture().await;
    let owner = Uuid::new_v4();
    let actor = Uuid::new_v4();
    let id = Uuid::new_v4();
    sqlx::query("INSERT INTO pg_temp.users(id,external_id,username,global_role) VALUES ($1,'a','a','user'),($2,'b','b','admin')")
        .bind(owner).bind(actor).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO pg_temp.templates(id,user_id,name,x,y,share,scope,status,version,document) VALUES ($1,$2,'test',0,0,'','private','approved',1,'{\"templates\":[{}]}')").bind(id).bind(owner).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO pg_temp.notification_settings(user_id,template_status_changes) VALUES ($1,false)").bind(owner).execute(&pool).await.unwrap();
    let edit = |body| {
        update(
            AuthUser { user_id: owner },
            State(state.clone()),
            Path(id),
            Json(serde_json::from_value(body).unwrap()),
        )
    };
    let approve = |uid, expected_version| {
        moderation::approve_template(
            AuthUser { user_id: uid },
            State(state.clone()),
            Path(id),
            Json(ModAction {
                notes: None,
                expected_version,
            }),
        )
    };
    let reject = |version| {
        verify(
            AuthUser { user_id: actor },
            State(state.clone()),
            Path(id),
            Json(TemplateVerifyRequest {
                decision: "reject".into(),
                reason: Some("needs work".into()),
                expected_version: Some(version),
            }),
        )
    };
    let Json(public) = edit(serde_json::json!({"scope":"public","expectedVersion":1}))
        .await
        .unwrap();
    assert_eq!(public.status, "pending");
    assert_eq!(
        approve(owner, Some(2)).await.unwrap_err().0,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        approve(actor, Some(1)).await.unwrap_err().0,
        StatusCode::CONFLICT
    );
    sqlx::query("ALTER TABLE pg_temp.mod_audit_log ADD CONSTRAINT fail_review CHECK(false)")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(
        approve(actor, Some(2)).await.unwrap_err().0,
        StatusCode::INTERNAL_SERVER_ERROR
    );
    sqlx::query("ALTER TABLE pg_temp.mod_audit_log DROP CONSTRAINT fail_review")
        .execute(&pool)
        .await
        .unwrap();
    let Json(approved) = approve(actor, Some(2)).await.unwrap();
    assert_eq!(approved.version, 3);
    assert_eq!(approved.status, "approved");
    assert_eq!(reject(3).await.unwrap_err().0, StatusCode::CONFLICT);
    let Json(password) = edit(serde_json::json!({"accessPassword":"fixture","expectedVersion":3}))
        .await
        .unwrap();
    assert_eq!(password.status, "approved");
    let Json(revised) = edit(serde_json::json!({"doc":{"notes":["changed"]},"expectedVersion":4}))
        .await
        .unwrap();
    assert_eq!(revised.status, "pending");
    assert_eq!(revised.verified_by, None);
    assert_eq!(reject(4).await.unwrap_err().0, StatusCode::CONFLICT);
    let Json(rejected) = reject(5).await.unwrap();
    assert_eq!(rejected.rejection_reason.as_deref(), Some("needs work"));
    assert_eq!(
        approve(actor, None).await.unwrap_err().0,
        StatusCode::CONFLICT
    );
    let counts:(i64,i64,i64)=sqlx::query_as("SELECT (SELECT count(*) FROM pg_temp.mailbox_items),(SELECT count(*) FROM pg_temp.mod_audit_log),(SELECT count(*) FROM pg_temp.notifications)").fetch_one(&pool).await.unwrap();
    assert_eq!(counts, (2, 2, 0));
}

#[tokio::test]
#[ignore = "requires migrated PostgreSQL"]
async fn clan_directory_and_roster_pages() {
    use crate::routes::v3::clans;
    use axum::{extract::Path, http::StatusCode};
    use serde_json::json;
    let (state, pool) = fixture().await;
    let owner = Uuid::new_v4();
    let member = Uuid::new_v4();
    let clan = Uuid::from_u128(1);
    let other = Uuid::from_u128(2);
    sqlx::query("INSERT INTO pg_temp.users(id,external_id,username,global_role) VALUES ($1,'a','a','user'),($2,'b','b','user')")
        .bind(owner).bind(member).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO pg_temp.clans(id,source,external_id,name,owner_id,discoverable) VALUES ($1,'wall','x','test',$3,true),($2,'wall','y','test',NULL,true)")
        .bind(clan).bind(other).bind(owner).execute(&pool).await.unwrap();
    sqlx::query("INSERT INTO pg_temp.clan_memberships(user_id,clan_id,clan_role,active,joined_at) VALUES ($1,$3,'member',true,now()),($2,$3,'member',true,now()-interval '1 day')")
        .bind(owner).bind(member).bind(clan).execute(&pool).await.unwrap();
    sqlx::query(
        "INSERT INTO pg_temp.clan_invites(clan_id,target_user_id,code) VALUES($1,$2,'test')",
    )
    .bind(other)
    .bind(owner)
    .execute(&pool)
    .await
    .unwrap();
    let auth = || AuthUser { user_id: owner };
    let list = |q| {
        clans::list_clans(
            auth(),
            State(state.clone()),
            Query(serde_json::from_value(q).unwrap()),
        )
    };
    let page = list(json!({"per_page":2,"sortBy":"name"})).await.unwrap().0;
    assert_eq!(page.per_page, 2);
    assert_eq!(page.items[0].id, clan);
    assert_eq!(page.items[0].member_count, 2);
    assert!(page.items[0].viewer.as_ref().unwrap().can_manage_members);
    assert_eq!(
        page.items[1].viewer.as_ref().unwrap().membership_status,
        "invited"
    );
    assert_eq!(
        list(json!({"page":i64::MAX,"perPage":2}))
            .await
            .unwrap_err()
            .0,
        StatusCode::BAD_REQUEST
    );
    sqlx::query("INSERT INTO pg_temp.clan_join_applications(clan_id,applicant_id) VALUES($1,$2)")
        .bind(other)
        .bind(owner)
        .execute(&pool)
        .await
        .unwrap();
    let page = list(json!({"search":"test","perPage":1,"page":2,"sortBy":"name"}))
        .await
        .unwrap()
        .0;
    assert_eq!(page.total_pages, 2);
    assert_eq!(
        page.items[0].viewer.as_ref().unwrap().membership_status,
        "pending"
    );
    let mine = clans::get_my_clans(auth(), State(state.clone()))
        .await
        .unwrap()
        .0;
    assert_eq!(mine.len(), 1);
    assert_eq!(mine[0].id, clan);
    let roster = |q| {
        clans::list_members(
            auth(),
            State(state.clone()),
            Path(clan),
            Query(serde_json::from_value(q).unwrap()),
        )
    };
    assert_eq!(
        roster(json!({"perPage":1})).await.unwrap().0.items[0].user_id,
        owner
    );
    assert_eq!(
        roster(json!({"per_page":1,"page":2}))
            .await
            .unwrap()
            .0
            .items[0]
            .user_id,
        member
    );
}

#[tokio::test]
#[ignore = "requires migrated PostgreSQL"]
async fn chat_edits_and_unread_cursor() {
    use crate::{
        models::EditMessageReq, routes::v3::utils::chat_messages::chat_unread_and_last_message,
    };
    use axum::{Json, extract::Path, http::StatusCode};
    let (state, pool) = fixture().await;
    let chat = Uuid::new_v4();
    let clan = Uuid::new_v4();
    let user = Uuid::new_v4();
    let other = Uuid::new_v4();
    let first = Uuid::from_u128(1);
    let second = Uuid::from_u128(2);
    let mine = Uuid::from_u128(3);
    sqlx::query("INSERT INTO pg_temp.chats(id,type,clan_id) VALUES ($1,'clan',$2)")
        .bind(chat)
        .bind(clan)
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("INSERT INTO pg_temp.clan_memberships(user_id,clan_id,clan_role,active) VALUES ($1,$2,'member',true)").bind(user).bind(clan).execute(&pool).await.unwrap();
    sqlx::query(
        "INSERT INTO pg_temp.messages(id,chat_id,content,created_at,author_id)
        VALUES ($1,$4,'first',NOW(),$5),($2,$4,'second',NOW(),$5),($3,$4,'original',NOW(),$6)",
    )
    .bind(first)
    .bind(second)
    .bind(mine)
    .bind(chat)
    .bind(other)
    .bind(user)
    .execute(&pool)
    .await
    .unwrap();
    let unread = || chat_unread_and_last_message(&pool, chat, user);
    assert_eq!(unread().await.unwrap().0, 2);
    sqlx::query(
        "INSERT INTO pg_temp.chat_reads(chat_id,account_id,last_read_message_id) VALUES ($1,$2,$3)",
    )
    .bind(chat)
    .bind(user)
    .bind(first)
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(unread().await.unwrap().0, 1);
    sqlx::query("UPDATE pg_temp.messages SET deleted_at=now() WHERE id=$1")
        .bind(second)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(unread().await.unwrap().0, 0);
    sqlx::query(
        "INSERT INTO pg_temp.message_reactions(message_id,account_id,emoji) VALUES ($1,$2,'ok')",
    )
    .bind(mine)
    .bind(other)
    .execute(&pool)
    .await
    .unwrap();
    let edit = |id, version| {
        chats::edit_message(
            AuthUser { user_id: user },
            State(state.clone()),
            Path((chat, id)),
            Json(EditMessageReq {
                content: "updated".into(),
                expected_version: Some(version),
            }),
        )
    };
    assert_eq!(edit(first, 1).await.unwrap_err().0, StatusCode::FORBIDDEN);
    let Json(saved) = edit(mine, 1).await.unwrap();
    assert_eq!(saved.content, "updated");
    assert_eq!(
        (saved.version, saved.edit_count, saved.reactions.len()),
        (2, 1, 1)
    );
    assert_eq!(edit(mine, 1).await.unwrap_err().0, StatusCode::CONFLICT);
    sqlx::query(
        "INSERT INTO pg_temp.restrictions(user_id,scope,clan_id,s_mute) VALUES ($1,'clan',$2,true)",
    )
    .bind(user)
    .bind(clan)
    .execute(&pool)
    .await
    .unwrap();
    assert_eq!(edit(mine, 2).await.unwrap_err().0, StatusCode::FORBIDDEN);
    sqlx::query("UPDATE pg_temp.restrictions SET removed_at=now()")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE pg_temp.clan_memberships SET active=false")
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(edit(mine, 2).await.unwrap_err().0, StatusCode::FORBIDDEN);
    sqlx::query("UPDATE pg_temp.clan_memberships SET active=true")
        .execute(&pool)
        .await
        .unwrap();
    sqlx::query("UPDATE pg_temp.messages SET deleted_at=now() WHERE id=$1")
        .bind(mine)
        .execute(&pool)
        .await
        .unwrap();
    assert_eq!(edit(mine, 2).await.unwrap_err().0, StatusCode::CONFLICT);
}
