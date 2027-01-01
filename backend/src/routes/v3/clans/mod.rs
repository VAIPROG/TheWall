//! V3 Clan CRUD — list, create, get, update, members, lifecycle, join flows.
use crate::http_error::ResultExt;

mod applications;
mod create;
mod detail;
pub mod discord;
mod invites;
mod join;
mod lifecycle;
mod list;
mod media;
mod members;
mod mine;
mod report;
mod restrictions;
mod settings;
mod templates;

pub use applications::{list_applications, review_application};
pub use create::create_clan;
pub use detail::{get_clan, update_clan};
pub use discord::{
    create_from_guild, create_from_site, owned_guilds, site_suggestion, verify_ownership,
};
pub use invites::{create_invite, list_invites, revoke_invite};
pub use join::{apply_for_role, join_clan};
pub use lifecycle::{disband_clan, leave_clan};
pub use list::list_clans;
pub use media::{
    delete_clan_avatar, delete_clan_banner, get_clan_avatar, get_clan_banner, upload_clan_avatar,
    upload_clan_banner,
};
pub use members::{get_member, kick_member, list_members, update_member_role};
pub use mine::get_my_clans;
pub use report::report_clan;
pub use restrictions::list_clan_restrictions;
pub use settings::{get_settings, update_settings};
pub use templates::list_clan_templates;

use axum::http::StatusCode;
use sqlx::PgPool;
use uuid::Uuid;

use crate::{
    models::{ClanModerationState, ClanStats, ClanV3, ClanView, ClanViewerContext},
    routes::v3::utils::permissions::{ClanRole, GlobalRole, combine_roles},
};

pub(crate) const NATIVE_SOURCE: &str = "the-wall-dev";

/// Load a clan row by id; returns None if the clan doesn't exist.
pub(crate) async fn load_clan(
    pool: &PgPool,
    id: Uuid,
) -> Result<Option<ClanV3>, (StatusCode, String)> {
    sqlx::query_as::<_, ClanV3>(
        r#"SELECT id, source, external_id, name, display_name, discord_id, icon,
                  stats, created_at, updated_at,
                  avatar_url, banner_url, description, tag, verified, discoverable,
                  lang, max_members, owner_id, join_policy, settings, moderation,
                  owner_verified, owner_verified_via, owner_verified_at
           FROM clans WHERE id = $1"#,
    )
    .bind(id)
    .fetch_optional(pool)
    .await
    .or_500()
}

/// Build the full `ClanView` wire shape from a raw `ClanV3` row.
pub(crate) async fn build_clan_view(
    pool: &PgPool,
    viewer_id: Option<Uuid>,
    clan: ClanV3,
) -> Result<ClanView, (StatusCode, String)> {
    let mut views = build_clan_views(pool, viewer_id, vec![clan]).await?;
    views
        .pop()
        .ok_or_else(|| (StatusCode::NOT_FOUND, "clan not found".into()))
}

#[derive(sqlx::FromRow)]
struct ClanContext {
    member_count: i64,
    template_count: i64,
    chat_id: Option<Uuid>,
    actual_role: Option<String>,
    global_role: Option<String>,
    pending: bool,
    invited: bool,
}

/// One round trip per page. Ordinality keeps the results aligned with the
/// requested order, including ties in the caller's sort key.
async fn build_clan_views(
    pool: &PgPool,
    viewer_id: Option<Uuid>,
    clans: Vec<ClanV3>,
) -> Result<Vec<ClanView>, (StatusCode, String)> {
    if clans.is_empty() {
        return Ok(Vec::new());
    }
    let ids: Vec<_> = clans.iter().map(|c| c.id).collect();
    let contexts = sqlx::query_as::<_, ClanContext>(
        r#"WITH page AS (SELECT * FROM unnest($1::uuid[]) WITH ORDINALITY AS p(id, pos))
           SELECT
             (SELECT count(*) FROM clan_memberships WHERE clan_id=p.id AND active) AS member_count,
             (SELECT count(*) FROM templates WHERE clan_id=p.id AND scope='clan') AS template_count,
             (SELECT id FROM chats WHERE type='clan' AND clan_id=p.id ORDER BY id LIMIT 1) AS chat_id,
             (SELECT clan_role FROM clan_memberships WHERE user_id=$2 AND clan_id=p.id AND active LIMIT 1) AS actual_role,
             (SELECT global_role FROM users WHERE id=$2) AS global_role,
             EXISTS(SELECT 1 FROM clan_join_applications WHERE clan_id=p.id AND applicant_id=$2 AND status='pending') AS pending,
             EXISTS(SELECT 1 FROM clan_invites WHERE clan_id=p.id AND target_user_id=$2
                    AND (expires_at IS NULL OR expires_at>NOW())
                    AND (max_uses IS NULL OR use_count<max_uses)) AS invited
           FROM page p ORDER BY p.pos"#,
    )
    .bind(ids)
    .bind(viewer_id)
    .fetch_all(pool)
    .await
    .or_500()?;
    Ok(clans
        .into_iter()
        .zip(contexts)
        .map(|(clan, context)| clan_view(viewer_id, clan, context))
        .collect())
}

fn clan_view(viewer_id: Option<Uuid>, clan: ClanV3, context: ClanContext) -> ClanView {
    let ClanContext {
        member_count,
        template_count,
        chat_id,
        ..
    } = context;
    // ── moderation (parse jsonb) ──────────────────────────────────────────────
    let moderation: Option<ClanModerationState> = {
        let locked_fields: Vec<String> = clan
            .moderation
            .get("lockedFields")
            .and_then(|v| v.as_array())
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(|s| s.to_string()))
                    .collect()
            })
            .unwrap_or_default();

        if locked_fields.is_empty() {
            None
        } else {
            let locked_by: Option<Uuid> = clan
                .moderation
                .get("lockedBy")
                .and_then(|v| v.as_str())
                .and_then(|s| Uuid::parse_str(s).ok());
            let locked_at: Option<chrono::DateTime<chrono::Utc>> = clan
                .moderation
                .get("lockedAt")
                .and_then(|v| v.as_str())
                .and_then(|s| s.parse().ok());
            let reason: Option<String> = clan
                .moderation
                .get("reason")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string());
            Some(ClanModerationState {
                locked_fields,
                locked_by,
                locked_at,
                reason,
            })
        }
    };

    // ── links (from settings.links) ───────────────────────────────────────────
    let links: Vec<serde_json::Value> = clan
        .settings
        .get("links")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();

    // ── viewer context ────────────────────────────────────────────────────────
    let viewer: Option<ClanViewerContext> = if let Some(uid) = viewer_id {
        let actual_role = if clan.owner_id == Some(uid) {
            Some(ClanRole::Owner)
        } else {
            context.actual_role.as_deref().map(ClanRole::from_str)
        };
        let effective = context
            .global_role
            .as_deref()
            .and_then(|role| combine_roles(GlobalRole::from_str(role), actual_role));
        let membership_status = if actual_role.is_some() {
            "member"
        } else if context.pending {
            "pending"
        } else if context.invited {
            "invited"
        } else {
            "none"
        }
        .to_string();

        let role_str = actual_role.map(|r| r.as_str().to_string());
        let can_manage_members = effective.map(|r| r.is_admin()).unwrap_or(false);
        let can_manage_settings = effective.map(|r| r.is_admin()).unwrap_or(false);
        let can_moderate_chat = effective.map(|r| r.is_moderator()).unwrap_or(false);
        let can_post_templates = actual_role.is_some();

        Some(ClanViewerContext {
            role: role_str,
            membership_status,
            can_manage_members,
            can_manage_settings,
            can_moderate_chat,
            can_post_templates,
        })
    } else {
        None
    };

    ClanView {
        id: clan.id,
        name: clan.name,
        description: clan.description.unwrap_or_default(),
        avatar_url: clan.avatar_url,
        owner_id: clan.owner_id,
        member_count,
        chat_id,
        join_policy: clan.join_policy,
        created_at: clan.created_at,
        updated_at: clan.updated_at,
        tag: clan.tag,
        banner_url: clan.banner_url,
        verified: clan.verified,
        discoverable: clan.discoverable,
        lang: clan.lang,
        links,
        max_members: clan.max_members,
        stats: ClanStats {
            member_count,
            template_count,
            online_count: None,
        },
        owner_verified: clan.owner_verified,
        owner_verified_via: clan.owner_verified_via,
        owner_verified_at: clan.owner_verified_at,
        viewer,
        moderation,
    }
}
