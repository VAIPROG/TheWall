import { BackendClient } from "./client";
import { Report } from "./types";

export interface CreateRestrictionRequest {
  userId: string;
  scope: "global" | "clan";
  clanId?: string;
  sanctions: RestrictionViewWire["sanctions"];
  reason?: string;
  durationMinutes?: number;
}

export interface CreateReportRequest {
  targetType: string;
  targetId: string;
  reason: string;
}

// ---------------------------------------------------------------------------
// Wire shapes — verified against backend/src/routes/v3/moderation/* + models.
// ---------------------------------------------------------------------------

/** `RestrictionView` (models/moderation.rs:74). A LIFTED restriction now
 *  carries `removedAt` (+ `removedBy`) — it is set when a moderator revoked
 *  the restriction ahead of any expiry (distinct from an expired `expiresAt`). */
export interface RestrictionViewWire {
  id: string;
  userId: string;
  scope: string;
  clanId?: string | null;
  appliedBy?: string | null;
  appliedAt: string;
  expiresAt?: string | null;
  /** Set when the restriction was lifted early (revoked by a moderator). */
  removedAt?: string | null;
  /** User id of the moderator who lifted it. */
  removedBy?: string | null;
  reason?: string | null;
  sanctions: {
    mute: boolean;
    ban: boolean;
    publishTemplates: boolean;
    inviteToClan: boolean;
    sendReports: boolean;
    sendModmail: boolean;
  };
}

export interface RestrictionPageWire {
  items: RestrictionViewWire[];
  page: number;
  perPage: number;
  total: number;
  totalPages: number;
}

/** `ReportView` (models/moderation.rs:182). */
export interface ReportViewWire {
  id: string;
  type: string;
  targetId: string;
  targetType: string;
  reporterId?: string | null;
  reporterUsername: string;
  reason: string;
  evidence?: string | null;
  status: "open" | "reviewing" | "resolved" | "dismissed";
  assignedModId?: string | null;
  resolution?: string | null;
  resolvedBy?: string | null;
  resolvedAt?: string | null;
  notes?: string | null;
  createdAt: string;
  updatedAt: string;
}

export interface ReportPageWire {
  items: ReportViewWire[];
  page: number;
  perPage: number;
  total: number;
  totalPages: number;
}

/** Valid `ReportResolve.resolution` values (reports.rs:252). */
export type ReportResolution =
  | "content_removed"
  | "no_action_needed"
  | "user_warned"
  | "user_restricted"
  | "other";

/** Valid `ReportDismiss.reason` values (reports.rs:343). */
export type ReportDismissReason = "duplicate" | "false_report" | "not_actionable" | "other";

/** `TemplateSummary` as returned by the moderation queue (models/templates.rs:94). */
export interface QueueTemplateWire {
  id: string;
  userId?: string | null;
  name: string;
  x: number;
  y: number;
  scale: number;
  scope: string;
  status: string;
  version: number;
  clanId?: string | null;
  verifiedAt?: string | null;
  createdAt: string;
  hasDocument: boolean;
}

export interface QueuePageWire {
  items: QueueTemplateWire[];
  page: number;
  perPage: number;
  total: number;
  totalPages: number;
}

export function buildModerationApi(client: BackendClient) {
  return {
    // Restrictions -------------------------------------------------------
    /** Moderator+; returns the RestrictionPage envelope (restrictions.rs:180). */
    listRestrictions: (params?: { userId?: string; scope?: string; active?: boolean; page?: number; perPage?: number }) =>
      client.get<RestrictionPageWire>("/restrictions", {
        user_id: params?.userId,
        scope: params?.scope,
        active: params?.active,
        page: params?.page,
        per_page: params?.perPage,
      }),

    createRestriction: (body: CreateRestrictionRequest) =>
      client.post<RestrictionViewWire>("/restrictions", body),

    getRestriction: (id: string) => client.get<RestrictionViewWire>(`/restrictions/${encodeURIComponent(id)}`),

    updateRestriction: (id: string, body: Partial<Pick<CreateRestrictionRequest, "durationMinutes" | "reason" | "sanctions">>) =>
      client.patch<RestrictionViewWire>(`/restrictions/${encodeURIComponent(id)}`, body),

    deleteRestriction: (id: string) => client.delete(`/restrictions/${encodeURIComponent(id)}`),

    /** Paginated envelope (restrictions.rs:494 returns RestrictionPage, not a
     *  bare array). `active` filters the set: true → only active (not lifted,
     *  not expired), false → only inactive; omitted → ALL rows newest-first. */
    userRestrictions: (
      userRef: string,
      params?: { page?: number; perPage?: number; active?: boolean },
    ) =>
      client.get<RestrictionPageWire>(`/users/${encodeURIComponent(userRef)}/restrictions`, {
        page: params?.page,
        per_page: params?.perPage,
        active: params?.active,
      }),

    // Reports ------------------------------------------------------------
    /** Creation interval is inclusive at the start, exclusive at the end. */
    listReports: (params?: {
      page?: number; perPage?: number; status?: string; type?: string;
      assignedModId?: string; unassigned?: boolean;
      createdFrom?: string; createdBefore?: string;
    }) =>
      client.get<ReportPageWire>("/moderation/reports", {
        page: params?.page,
        per_page: params?.perPage,
        status: params?.status,
        type: params?.type,
        assigned_mod_id: params?.assignedModId,
        unassigned: params?.unassigned,
        created_from: params?.createdFrom,
        created_before: params?.createdBefore,
      }),

    getReport: (id: string) => client.get<ReportViewWire>(`/moderation/reports/${encodeURIComponent(id)}`),

    /** PATCH: move status (open/reviewing/resolved/dismissed), assign, note.
     *  Setting `reviewing` with no assignee auto-assigns the caller. */
    updateReport: (id: string, body: { status?: string; assignedModId?: string; notes?: string }) =>
      client.patch<ReportViewWire>(`/moderation/reports/${encodeURIComponent(id)}`, body),

    /** Resolve with a typed resolution; `createRestriction` bans the resolved
     *  target's owning user (reports.rs:263). */
    resolveReport: (
      id: string,
      body: { resolution: ReportResolution; notes?: string; createRestriction?: boolean },
    ) => client.post<ReportViewWire>(`/moderation/reports/${encodeURIComponent(id)}/resolve`, body),

    dismissReport: (id: string, reason?: ReportDismissReason) =>
      client.post<ReportViewWire>(`/moderation/reports/${encodeURIComponent(id)}/dismiss`, { reason }),

    // NOTE: V3 has no generic create-report route — reports are filed per
    // entity (`/templates/{id}/report`, `/chats/.../report`, `/clans/{id}/report`).
    // TODO(phase3): route createReport through the entity-specific endpoints.
    createReport: (body: CreateReportRequest) => client.post<Report>("/reports", body),

    // Template approval queue ---------------------------------------------
    /** Pending templates, oldest first (queue.rs; snake_case `per_page`). */
    queue: (params?: { page?: number; perPage?: number }) =>
      client.get<QueuePageWire>("/moderation/queue", {
        page: params?.page,
        per_page: params?.perPage,
      }),

    approveTemplate: (id: string, notes?: string, expectedVersion?: number) =>
      client.post(`/moderation/queue/${encodeURIComponent(id)}/approve`, { notes, expectedVersion }),

    rejectTemplate: (id: string, notes?: string, expectedVersion?: number) =>
      client.post(`/moderation/queue/${encodeURIComponent(id)}/reject`, { notes, expectedVersion }),

    // Audit --------------------------------------------------------------
    /** Moderation-scoped audit list (audit_log.rs — page/per_page only; the
     *  admin console uses the richer filterable `/admin/audit` instead). */
    audit: (params?: { page?: number; perPage?: number }) =>
      client.get("/moderation/audit-log", { page: params?.page, per_page: params?.perPage }),
  };
}
