import { cfg, saveCfg } from "./config";
import { $, esc, errMsg, guildIcon, avatarSrcs, avImg, wireAvatars } from "./helpers";
import { ic } from "./icons";
import { t, setRemoteDict } from "./i18n";
import { log } from "./log";
import { notify, toast } from "./notify";
import { siteApi, siteToken } from "./site-api";
import { getMe, setMe, getActiveClient, api } from "./backend/index";
import { refreshTemplates } from "./ui/templates/shell";
import { roleFromMe } from "./ui/community/api";

import { errorDlg } from "./dialog";
import { triggerEvent } from "./achievements";
import { ANNOUNCEMENT_POLL_MS } from "./constants";
import { applyCursorMode } from "./cursors";
import { updateAdminVisibility } from "./ui/admin-ui";

export interface SiteProfile {
  username: string;
  id: string | number;
  discord_id?: string;
  discord_username?: string;
  role?: string;
  clan_role?: string;
  cursor_id?: string;
  preferred_lang?: string;
  has_custom_avatar?: boolean;
  unread_notifications?: Array<{ id?: string; title: string; body?: string }>;
  country_code?: string;
  clan?: {
    id?: string;
    name?: string;
    display_name?: string;
    discord_id?: string;
    icon?: string;
    stat_pixels_changed?: number;
    stat_member_count?: number;
    stat_paint_visible?: number;
    approx_discord_members?: number;
  };
}

export interface DiscordGuild {
  id: string;
  name: string;
  icon?: string;
  owner?: boolean;
  approximate_member_count?: number;
}

export interface ClanMember {
  id: string;
  username: string;
  discord_id?: string;
  role?: string;
  clan_role?: string;
  cursor_id?: string;
  has_custom_avatar?: boolean;
}

export interface MailboxItem {
  id?: string;
  uid?: string;
  title?: string;
  author?: string;
  authorName?: string;
  text?: string;
  body?: string;
  created_at?: string;
  read?: boolean;
  kind?: string;
}

export function asMailboxItems(items: unknown[]): MailboxItem[] {
  return items.map((m) => m as MailboxItem);
}

function roleBadge(role: string | undefined): string {
  const r = String(role || "member").toLowerCase();
  if (r === "just a dev" || r === "dev")
    return `<span class="wp-badge dev">${esc(t("justDev"))}</span>`;
  if (r === "owner")
    return `<span class="wp-badge owner">Clan Owner</span>`;
  if (r === "moderator" || r === "mod")
    return `<span class="wp-badge mod">Clan Moderator</span>`;
  if (r === "admin") return `<span class="wp-badge owner">Admin</span>`;
  return `<span class="wp-badge member">${esc(role || "member")}</span>`;
}

function displayRole(prof: SiteProfile | null): string {
  const me = getMe();
  if (me?.clanRole || me?.clan_role) return me.clanRole || me.clan_role!;
  return (prof && prof.role) || "member";
}

export function canModerate(): boolean {
  const me = getMe();
  return ["moderator", "mod", "admin", "owner"].includes(roleFromMe(me));
}

export async function syncProfile(): Promise<void> {
  updateAdminVisibility();
  const prof = (await siteApi("me")) as SiteProfile | null;
  const card = $("profile-card");
  const status = $("wp-status");
  const bar = $("wp-drag");
  if (!prof) {
    if (card) card.innerHTML = `<div style="padding:6px">${t("guest")}</div>`;
    if (status) status.textContent = t("offline");
    return;
  }
  if (status) status.textContent = prof.username;
  if (bar) bar.classList.add("on");
  const role = displayRole(prof);
  if (card) {
    const discordTag = prof.discord_username ? `@${esc(prof.discord_username)}` : (prof.discord_id ? `discord #${esc(prof.discord_id)}` : "");
    const client = getActiveClient();
    card.innerHTML = `<div class="wp-card">
      ${avImg(avatarSrcs(prof.id, prof.discord_id, client?.rootUrl ?? "", !!(getMe() && getMe()!.has_custom_avatar)))}
      <div style="flex:1">
        <div class="nm">${esc(prof.username)} <span class="sub">#${prof.id}</span>${roleBadge(role)}</div>
        <div class="sub">wall: <b>${esc(prof.username)}</b>${discordTag ? ` · discord: <b>${discordTag}</b>` : ""}</div>
        <div class="sub">region: ${esc(prof.country_code || "Global")} · cursor: ${prof.cursor_id}</div>
      </div>
    </div>`;
    wireAvatars(card);
  }

  const clanCard = $("clan-card");
  if (clanCard) {
    if (prof.clan) {
      const icon = guildIcon(prof.clan.discord_id || "", prof.clan.icon);
      clanCard.innerHTML = `<div class="wp-card">
        ${icon ? `<img src="${icon}">` : '<div class="ph"></div>'}
        <div><div class="nm">${esc(prof.clan.display_name || prof.clan.name)}</div>
        <div class="sub">${t("pixels")}: ${(prof.clan.stat_pixels_changed || 0).toLocaleString()} · ${t("members")}: ${prof.clan.stat_member_count || 0}</div>
        <div class="sub">${t("visible")}: ${(prof.clan.stat_paint_visible || 0).toLocaleString()} · discord ~${(prof.clan.approx_discord_members || 0).toLocaleString()}</div></div></div>`;
    } else {
      clanCard.innerHTML = `<div style="padding:6px;color:var(--sub)">${t("noClan")}</div>`;
    }
  }
  renderNotifications(prof.unread_notifications || []);

  // Show announce group for mods/admins
  const announceGroup = $("clan-announce-group");
  if (announceGroup) {
    announceGroup.style.display = canModerate() ? "" : "none";
  }
  // Store clan id for announcement sending
  if (prof.clan && prof.clan.id) {
    (window as any).__wallClanId = prof.clan.id;
  }

  const client = getActiveClient();
  // Fetch the v2-rich profile (bio, social_links, pinned_templates, etc.)
  // and dispatch so the Profile pane wire-up can refresh.
  if (client?.on) {
    client.get("/v2/auth/me").then((v2) => {
      document.dispatchEvent(new CustomEvent("wd:profile-loaded", { detail: v2 }));
    }).catch(() => {});
  }
}

export async function loadGuilds(): Promise<void> {
  const guilds = (await siteApi("discordGuilds")) as DiscordGuild[] | null;
  const box = $("social-guilds");
  if (!box) return;
  if (!Array.isArray(guilds)) {
    box.innerHTML = `<div style="padding:6px;color:#b33">guild list offline</div>`;
    return;
  }
  box.innerHTML = guilds
    .sort((a, b) => (b.approximate_member_count || 0) - (a.approximate_member_count || 0))
    .map((g) => {
      const ic2 = guildIcon(g.id, g.icon);
      return `<div class="wp-li">${ic2 ? `<img src="${ic2}">` : '<div class="ph"></div>'}
        <div><b>${esc(g.name)}</b><br><span class="sub">${(g.approximate_member_count || 0).toLocaleString()} ${t("members").toLowerCase()}${g.owner ? " · crown" : ""}</span></div></div>`;
    })
    .join("");
  log("GUILDS", "OK", `${guilds.length} guilds`);
}

export async function loadRoster(): Promise<void> {
  const box = $("clan-roster");
  const client = getActiveClient();
  if (!box || !client?.on) return;
  try {
    const ms = await api(client).mailbox.clanMembers();
    box.innerHTML =
      (ms || [])
        .map((m) => {
          const member = m as ClanMember;
          return `<div class="wp-li">${avImg(avatarSrcs(member.id, member.discord_id, client.rootUrl, !!member.has_custom_avatar), "")}
          <div><b>${esc(member.username)}</b> ${roleBadge(member.clan_role || member.role)}<br><span class="sub">cursor ${esc(member.cursor_id || "?")}</span></div></div>`;
        })
        .join("") ||
      `<div style="padding:6px;color:var(--sub)">— empty —</div>`;
    wireAvatars(box);
  } catch (e: any) {
    box.innerHTML = `<div style="color:#b33;padding:6px">roster error: ${esc(errMsg(e))}</div>`;
  }
}

function renderNotifications(list: Array<Partial<MailboxItem> & { title: string }>): void {
  knownNotifs = list || [];
  const box = $("notif-list");
  if (!box) {
    // Still update the seen set so we don't re-notify if the panel is closed.
    knownNotifs.forEach((n) => notifiedIds.add(String(n.id ?? n.title)));
    persistSeen();
    return;
  }
  if (!knownNotifs.length) {
    box.innerHTML = `<div style="padding:6px;color:var(--sub)">— no unread —</div>`;
    return;
  }
  box.innerHTML = knownNotifs
    .map((n) => `<div class="wp-li"><div style="flex:none">${ic("bell", 18)}</div>
      <div><b>${esc(n.title)}</b><br><span class="sub">${esc(n.body || "")}</span></div></div>`)
    .join("");
  // Notify only items we haven't seen this session (or previous sessions).
  let newCount = 0;
  knownNotifs.forEach((n) => {
    const key = String(n.id ?? n.title);
    if (notifiedIds.has(key)) return;
    notifiedIds.add(key);
    notify(n.title, n.body || "");
    newCount++;
  });
  if (newCount) persistSeen();
}

let knownNotifs: Array<Partial<MailboxItem> & { title: string }> = [];

const notifiedIds = new Set<string>();
const SEEN_KEY = "walldev_notif_seen";
try {
  const stored = JSON.parse(localStorage.getItem(SEEN_KEY) || "[]");
  if (Array.isArray(stored)) stored.forEach((k) => notifiedIds.add(String(k)));
} catch {}

function persistSeen(): void {
  // Cap the stored set so it never grows unboundedly.
  const arr = Array.from(notifiedIds).slice(-500);
  localStorage.setItem(SEEN_KEY, JSON.stringify(arr));
}

export async function refreshNotifications(): Promise<void> {
  const client = getActiveClient();
  if (client?.on) {
    try {
      const ext = await api(client).notifications.list();
      if (Array.isArray(ext) && ext.length)
        renderNotifications([...(knownNotifs || []), ...ext]);
    } catch {}
  }
}

export function markAllRead(): void {
  const ids = knownNotifs.map((n) => n.id).filter((id): id is string => !!id);
  renderNotifications([]);
  const client = getActiveClient();
  if (client?.on) api(client).notifications.ack(ids).catch(() => {});
  toast(t("notifs"), "cleared");
}

export async function backendConnect(): Promise<void> {
  cfg.backendUrl = (($("cfg-backend-url") as HTMLInputElement)?.value || "").trim() || cfg.backendUrl;
  saveCfg();
  const client = getActiveClient();
  if (!client) return;
  // Connected ⇄ disconnected toggle. The CLIENT token is the truth (the
  // multi-backend store); cfg.backendToken is just a legacy mirror kept in
  // sync by multi.ts. Clearing via setToken("") drives the mirror + the
  // wd:backend-state event so every status surface repaints.
  if (client.token) {
    client.setToken("", "");
    client.setMe(undefined);
    setMe(undefined);
    updateAdminVisibility();
    refreshTemplates();
    const btn = $("btn-backend-connect");
    if (btn) btn.textContent = t("connect");
    toast(t("backend"), t("disconnect"));
    return;
  }
  if (!cfg.backendUrl) { await errorDlg("Set backend URL first"); return; }
  try {
    const a = api(client);
    const token = siteToken();
    if (!token) { await errorDlg("Site login requires an active session on filianislost.com."); return; }
    await a.auth.loginWithSiteToken("filianislost", token);
    try { setMe(await a.auth.me()); } catch {}
    const btn = $("btn-backend-connect");
    if (btn) btn.textContent = t("disconnect");
    toast(t("backend"), "connected");
    // First handshake = the "extension_installed" achievement.
    triggerEvent("extension_installed").catch(() => {});
    if (cfg.remoteI18n) loadRemoteI18n();
    loadAnnouncements();
    refreshTemplates();
    loadRoster();
    refreshNotifications();
    if (cfg.cursorMode === "clan") applyCursorMode();
    syncProfile();
  } catch (e: any) {
    log("BACKEND", "ERR", e.toString());
    await errorDlg("Backend connect failed: " + errMsg(e));
  }
}

export async function loadRemoteI18n(): Promise<void> {
  const client = getActiveClient();
  if (!client?.on) return;
  try {
    const d = await api(client).mailbox.i18n(localStorage.getItem("wall_overlay_lang") || "en");
    if (d && typeof d === "object" && !Array.isArray(d)) {
      setRemoteDict(d as Record<string, string>);
      log("I18N", "OK", "remote loaded");
    }
  } catch (e: any) { log("I18N", "WARN", e.toString()); }
}

/**
 * Pop a toast for every NEW announcement since the last time we ran. We
 * remember the highest seen id in a tiny localStorage cache so old signals
 * don't re-fire on every reload.
 */
const ANNOUNCE_SEEN_KEY = "wd_announce_seen_v1";

function loadAnnounceSeenIds(): Set<string> {
  try {
    const raw = localStorage.getItem(ANNOUNCE_SEEN_KEY);
    if (!raw) return new Set();
    const arr = JSON.parse(raw);
    return new Set(Array.isArray(arr) ? arr.map(String) : []);
  } catch { return new Set(); }
}

function saveAnnounceSeenIds(ids: Set<string>): void {
  try {
    // Keep at most the 200 most recent — list ordering is server-defined.
    const arr = [...ids].slice(-200);
    localStorage.setItem(ANNOUNCE_SEEN_KEY, JSON.stringify(arr));
  } catch { /* quota or json error — ignore */ }
}

export async function loadAnnouncements(): Promise<void> {
  const client = getActiveClient();
  if (!client?.on) return;
  try {
    const list = asMailboxItems((await api(client).mailbox.listMailbox("announcement")) || []);
    const seen = loadAnnounceSeenIds();
    const firstTime = seen.size === 0;
    let added = 0;
    for (const item of list) {
      const id = String(item.id ?? item.uid ?? item.created_at ?? item.title);
      if (seen.has(id)) continue;
      seen.add(id);
      added += 1;
      // On the very first run we silently absorb everything into "seen"
      // — old signals shouldn't pop notifications on a fresh install.
      if (!firstTime) notify(item.title || "Announcement", item.body || "");
    }
    if (added) saveAnnounceSeenIds(seen);
  } catch (e: any) { log("ANNOUNCE", "WARN", e.toString()); }
}

let notifPollTimer: number | null = null;

export function startNotifPolling(): void {
  if (notifPollTimer != null) return;
  const tick = async () => {
    try {
      const prof = await siteApi("me");
      const list = (prof && prof.unread_notifications) || [];
      // Funnel through renderNotifications so we share a single de-dupe set.
      renderNotifications(list);
    } catch {}
  };
  tick();
  notifPollTimer = window.setInterval(tick, 60_000);
}

/**
 * Background poll for new mailbox announcements. The `seen ids` cache in
 * loadAnnouncements() prevents toast spam on reload; this just makes sure we
 * surface fresh announcements without the user opening any UI.
 */
let announcePollTimer: number | null = null;

export function startAnnouncementPolling(): void {
  if (announcePollTimer !== null) return;
  log("ANNOUNCE_POLL", "OK", `every ${ANNOUNCEMENT_POLL_MS / 1000}s`);
  announcePollTimer = window.setInterval(() => {
    loadAnnouncements().catch(() => { /* surfaced as a warn inside */ });
  }, ANNOUNCEMENT_POLL_MS);
}

export function clearNotifSeen(): void {
  notifiedIds.clear();
  localStorage.removeItem(SEEN_KEY);
}

export async function resetAvatar(): Promise<void> {
  const client = getActiveClient();
  if (!client?.on) { await errorDlg("Connect to VAI-PROG backend first"); return; }
  try {
    // V3 DELETE /api/v3/users/me/avatar. (The old `client.delete("/me/avatar")`
    // resolved against the V3 base → /api/v3/me/avatar, an unregistered path.)
    await api(client).users.deleteAvatar();
    toast(t("customAvatar"), "reset to Discord avatar");
    syncProfile();
  } catch (e: any) {
    await errorDlg("Reset avatar failed: " + errMsg(e));
  }
}
