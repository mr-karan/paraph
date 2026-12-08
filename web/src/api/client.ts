import {
  LoroDoc,
  paraphCoreVersion,
  VersionVector,
  type Subscription,
  type WasmDocSummary,
  type WasmSuggestOpResult,
} from "loro-prosemirror/wasm";
import { CursorEphemeralStore } from "loro-prosemirror/presence";
import type {
  CommentAnchor,
  CursorUser,
  DocRole,
  EditorInteractionMode,
  LoroDocType,
} from "loro-prosemirror";
import { apiFetch, getServerUrl, HTTPS_REQUIRED, isNativeMobile, openSocket, probeServer, resolveWsUrl, shareApiDownload } from "../mobile/native";
import {
  clampModeForRole,
  type ConnectionStatus,
  type PeerPresenceItem,
} from "../stores/session";
import {
  type WasmSuggestFormatMarkType,
  type WasmSuggestFormatOp,
  type WasmVerifiedActor,
} from "../wasm/bridge";

const MSG_SYNC = 0x00;
const MSG_EPHEMERAL = 0x01;
const MSG_AUTH_STATUS = 0x02;
const MSG_DOC_EVENT = 0x03;

const SYNC_STEP_1 = 0x00;
const SYNC_STEP_2 = 0x01;
const SYNC_UPDATE = 0x02;
const SYNC_FULL_RESET = 0x03;
const SYNC_INITIAL_OFFER_ACCEPTED = 0x02;
const MAX_UPGRADE_STEP1_BYTES = 768;

const IDB_NAME = "paraph_offline_v1";
const IDB_STORE = "doc_snapshots";
const IDB_DEBOUNCE_MS = 500;
const WASM_INSPECTION_DEBOUNCE_MS = 200;
const WS_CLOSE_ACCESS_REVOKED = 4401;
const WS_CLOSE_WRITE_REJECTED = 4403;
const WS_CLOSE_DOC_TRASHED = 4410;

export interface HealthInfo {
  status: string;
  version: string;
  db: "sqlite" | "postgres";
}

export interface UserRecord {
  id: string;
  email: string;
  displayName: string;
  avatarUrl: string | null;
  colorIndex: number;
  isInstanceAdmin: boolean;
}

export interface AuthMeResponse {
  demo: { resetAt: number; remainingSeconds: number; interval: number } | null;
  authenticated: boolean;
  user: UserRecord | null;
  oidcEnabled: boolean;
  oidcDisplayName: string | null;
  localAuthEnabled: boolean;
  devOpenAccess: boolean;
}

export interface UnlockShareLinkResponse {
  redirectTo: string;
  docId: string;
  slug: string;
  role: DocRole;
}

export type ShareLinkRole = Exclude<DocRole, "owner">;

export interface DocMemberRecord {
  docId: string;
  userId: string;
  email: string;
  displayName: string;
  avatarUrl: string | null;
  colorIndex: number;
  role: DocRole;
  isOwner: boolean;
  createdAt: string;
}

export interface AddDocMemberInput {
  ifMissing?: boolean;
  userId?: string;
  email?: string;
  role: DocRole;
}

export interface ShareLinkRecord {
  id: string;
  docId: string;
  label: string;
  role: ShareLinkRole;
  requireLogin: boolean;
  hasPassword: boolean;
  expiresAt: string | null;
  maxUses: number | null;
  useCount: number;
  createdBy: string;
  createdAt: string;
  revokedAt: string | null;
}

export interface CreateShareLinkInput {
  label?: string;
  role: ShareLinkRole;
  requireLogin?: boolean;
  password?: string;
  expiresAt?: string;
  expiresInSecs?: number;
  maxUses?: number;
}

export interface CreatedShareLinkResponse {
  link: ShareLinkRecord;
  rawToken: string;
  url: string;
}

export interface AuditLogEntry {
  id: number;
  occurredAt: string;
  actorTokenId: string | null;
  actorUserId: string | null;
  actorEmail: string | null;
  actorDisplayName: string | null;
  actorLinkId: string | null;
  actorAnonId: string | null;
  ipAddr: string | null;
  userAgent: string | null;
  docId: string | null;
  action: string;
  metadata: Record<string, unknown>;
}

export interface AuditLogPage {
  items: AuditLogEntry[];
  total: number;
}

export type DocStatusFilter =
  | "all"
  | "draft"
  | "in_review"
  | "approved"
  | "approved_outdated"
  | "changes_requested"
  | "trash";

export interface DocRecord {
  id: string;
  slug: string;
  title: string;
  tags: string[];
  reviewStatus: string;
  restoreEpoch: number;
  openSuggestionsCount: number;
  openCommentsCount: number;
  excerpt: string;
  teamId: string | null;
  folderId: string | null;
  teamSlug: string | null;
  teamName: string | null;
  ownerId?: string;
  ownerName: string;
  ownerColorIndex: number;
  effectiveRole?: DocRole;
  createdAt: string;
  updatedAt: string;
  trashedAt: string | null;
}

export interface DocListPage {
  items: DocRecord[];
  total: number;
  availableTags: string[];
}

export interface CommentMessage {
  id: string;
  authorTokenId: string | null;
  authorUserId: string | null;
  authorAnonId: string | null;
  displayName: string;
  bodyMd: string;
  colorIndex: number | null;
  createdAt: string;
  editedAt: string | null;
}

export interface CommentThread {
  id: string;
  docId: string;
  suggestionId?: string | null;
  status: "open" | "resolved";
  startCursor: string | null;
  endCursor: string | null;
  startContainerId: string | null;
  endContainerId: string | null;
  quotedText: string;
  anchorOrphaned: boolean;
  createdAt: string;
  resolvedAt: string | null;
  messages: CommentMessage[];
}

export interface MentionTarget {
  userId: string;
  displayName: string;
  colorIndex: number;
  isCollaborator: boolean;
}

type CommentEventType = "comment.upserted" | "comment.resolved" | "comment.reopened";

export type DocEventMessage =
  | { type: "doc.updated"; data: DocRecord }
  | { type: "doc.trashed"; data: { id: string } }
  | { type: "version.created"; data: { id: string; versionId: string } }
  | { type: "approval.updated"; data: { id: string; reviewStatus: ReviewStatus } }
  | { type: CommentEventType; data: { comment: CommentThread } };

export class ApiClientError extends Error {
  readonly status: number;
  readonly code: string;

  constructor(status: number, code: string, message: string) {
    super(message);
    this.name = "ApiClientError";
    this.status = status;
    this.code = code;
  }
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return value !== null && typeof value === "object" && !Array.isArray(value);
}

function expectString(
  rec: Record<string, unknown>,
  field: string,
  context: string,
): string {
  const val = rec[field];
  if (typeof val !== "string") {
    throw new ApiClientError(
      502,
      "INVALID_RESPONSE",
      `Invalid ${context}: expected string for '${field}'`,
    );
  }
  return val;
}

function expectNumber(
  rec: Record<string, unknown>,
  field: string,
  context: string,
): number {
  const val = rec[field];
  if (typeof val !== "number" || !Number.isFinite(val)) {
    throw new ApiClientError(
      502,
      "INVALID_RESPONSE",
      `Invalid ${context}: expected finite number for '${field}'`,
    );
  }
  return val;
}

function expectNullableString(
  rec: Record<string, unknown>,
  field: string,
  context: string,
): string | null {
  const val = rec[field];
  if (val === null) {
    return null;
  }
  if (typeof val !== "string") {
    throw new ApiClientError(
      502,
      "INVALID_RESPONSE",
      `Invalid ${context}: expected string or null for '${field}'`,
    );
  }
  return val;
}

function expectBoolean(
  rec: Record<string, unknown>,
  field: string,
  context: string,
): boolean {
  const val = rec[field];
  if (typeof val !== "boolean") {
    throw new ApiClientError(
      502,
      "INVALID_RESPONSE",
      `Invalid ${context}: expected boolean for '${field}'`,
    );
  }
  return val;
}

function expectNullableNumber(
  rec: Record<string, unknown>,
  field: string,
  context: string,
): number | null {
  const val = rec[field];
  if (val === null) {
    return null;
  }
  if (typeof val !== "number" || !Number.isFinite(val)) {
    throw new ApiClientError(
      502,
      "INVALID_RESPONSE",
      `Invalid ${context}: expected finite number or null for '${field}'`,
    );
  }
  return val;
}

function expectStringArray(
  rec: Record<string, unknown>,
  field: string,
  context: string,
): string[] {
  const val = rec[field];
  if (!Array.isArray(val)) {
    throw new ApiClientError(
      502,
      "INVALID_RESPONSE",
      `Invalid ${context}: expected array for '${field}'`,
    );
  }
  const out: string[] = [];
  for (const item of val) {
    if (typeof item !== "string") {
      throw new ApiClientError(
        502,
        "INVALID_RESPONSE",
        `Invalid ${context}: expected string items in '${field}'`,
      );
    }
    out.push(item);
  }
  return out;
}

export function parseApiError(raw: unknown, status: number): ApiClientError {
  if (isRecord(raw) && isRecord(raw["error"])) {
    const errObj = raw["error"];
    const code =
      typeof errObj["code"] === "string" && errObj["code"].length > 0
        ? errObj["code"]
        : `HTTP_${status}`;
    const message =
      typeof errObj["message"] === "string" && errObj["message"].length > 0
        ? errObj["message"]
        : `Request failed with status ${status}`;
    if (code === "DEMO_FULL") window.dispatchEvent(new Event("paraph:demo-full"));
    return new ApiClientError(status, code, message);
  }
  return new ApiClientError(
    status,
    `HTTP_${status}`,
    `Request failed with status ${status}`,
  );
}

export function parseHealthInfo(raw: unknown): HealthInfo {
  if (!isRecord(raw)) {
    throw new ApiClientError(
      502,
      "INVALID_RESPONSE",
      "Invalid health response: expected object",
    );
  }
  const status = expectString(raw, "status", "health response");
  const version = expectString(raw, "version", "health response");
  const dbRaw = expectString(raw, "db", "health response");
  if (dbRaw !== "sqlite" && dbRaw !== "postgres") {
    throw new ApiClientError(
      502,
      "INVALID_RESPONSE",
      `Invalid health response: unsupported db backend '${dbRaw}'`,
    );
  }
  return { status, version, db: dbRaw };
}

export function parseDocRecord(raw: unknown): DocRecord {
  if (!isRecord(raw)) {
    throw new ApiClientError(
      502,
      "INVALID_RESPONSE",
      "Invalid document response: expected object",
    );
  }
  const ownerIdRaw = raw["ownerId"];
  const effectiveRoleRaw = raw["effectiveRole"];
  let effectiveRole: DocRole | undefined;
  if (effectiveRoleRaw !== undefined && effectiveRoleRaw !== null) {
    if (!isDocRole(effectiveRoleRaw)) {
      throw new ApiClientError(
        502,
        "INVALID_RESPONSE",
        `Invalid document: unsupported effectiveRole '${String(effectiveRoleRaw)}'`,
      );
    }
    effectiveRole = effectiveRoleRaw;
  }
  const record: DocRecord = {
    id: expectString(raw, "id", "document"),
    slug: expectString(raw, "slug", "document"),
    title: expectString(raw, "title", "document"),
    tags: expectStringArray(raw, "tags", "document"),
    reviewStatus: expectString(raw, "reviewStatus", "document"),
    restoreEpoch: expectNumber(raw, "restoreEpoch", "document"),
    openSuggestionsCount: expectNumber(raw, "openSuggestionsCount", "document"),
    openCommentsCount: expectNumber(raw, "openCommentsCount", "document"),
    excerpt: expectString(raw, "excerpt", "document"),
    teamId: raw["teamId"] === undefined ? null : expectNullableString(raw, "teamId", "document"),
    folderId: raw.folderId === undefined ? null : expectNullableString(raw, "folderId", "document"),
    teamSlug: raw["teamSlug"] === undefined ? null : expectNullableString(raw, "teamSlug", "document"),
    teamName: raw["teamName"] === undefined ? null : expectNullableString(raw, "teamName", "document"),
    ownerName: expectString(raw, "ownerName", "document"),
    ownerColorIndex: expectNumber(raw, "ownerColorIndex", "document"),
    createdAt: expectString(raw, "createdAt", "document"),
    updatedAt: expectString(raw, "updatedAt", "document"),
    trashedAt: expectNullableString(raw, "trashedAt", "document"),
  };
  if (typeof ownerIdRaw === "string") {
    record.ownerId = ownerIdRaw;
  }
  if (effectiveRole !== undefined) {
    record.effectiveRole = effectiveRole;
  }
  return record;
}

function isShareLinkRole(val: unknown): val is ShareLinkRole {
  return (
    val === "view" ||
    val === "comment" ||
    val === "suggest" ||
    val === "edit"
  );
}

function parseDocRoleField(
  rec: Record<string, unknown>,
  field: string,
  context: string,
): DocRole {
  const val = rec[field];
  if (!isDocRole(val)) {
    throw new ApiClientError(
      502,
      "INVALID_RESPONSE",
      `Invalid ${context}: unsupported role '${String(val)}'`,
    );
  }
  return val;
}

function parseShareLinkRoleField(
  rec: Record<string, unknown>,
  field: string,
  context: string,
): ShareLinkRole {
  const val = rec[field];
  if (!isShareLinkRole(val)) {
    throw new ApiClientError(
      502,
      "INVALID_RESPONSE",
      `Invalid ${context}: unsupported share link role '${String(val)}'`,
    );
  }
  return val;
}

export function parseUserRecord(raw: unknown): UserRecord {
  if (!isRecord(raw)) {
    throw new ApiClientError(
      502,
      "INVALID_RESPONSE",
      "Invalid user response: expected object",
    );
  }
  return {
    id: expectString(raw, "id", "user"),
    email: expectString(raw, "email", "user"),
    displayName: expectString(raw, "displayName", "user"),
    avatarUrl: expectNullableString(raw, "avatarUrl", "user"),
    colorIndex: expectNumber(raw, "colorIndex", "user"),
    isInstanceAdmin: expectBoolean(raw, "isInstanceAdmin", "user"),
  };
}

export function parseAuthMeResponse(raw: unknown): AuthMeResponse {
  if (!isRecord(raw)) {
    throw new ApiClientError(
      502,
      "INVALID_RESPONSE",
      "Invalid auth/me response: expected object",
    );
  }
  const userRaw = raw["user"];
  return {
    demo: raw["demoRemainingSeconds"] == null ? null : {
      resetAt: expectNumber(raw, "demoResetAt", "auth/me"),
      remainingSeconds: expectNumber(raw, "demoRemainingSeconds", "auth/me"),
      interval: expectNumber(raw, "demoResetInterval", "auth/me"),
    },
    authenticated: expectBoolean(raw, "authenticated", "auth/me"),
    user: userRaw === null ? null : parseUserRecord(userRaw),
    oidcEnabled: expectBoolean(raw, "oidcEnabled", "auth/me"),
    oidcDisplayName: raw["oidcDisplayName"] === undefined ? null : expectNullableString(raw, "oidcDisplayName", "auth/me"),
    localAuthEnabled: expectBoolean(raw, "localAuthEnabled", "auth/me"),
    devOpenAccess: expectBoolean(raw, "devOpenAccess", "auth/me"),
  };
}

function parseLocalLoginResponse(raw: unknown): UserRecord {
  if (!isRecord(raw)) {
    throw new ApiClientError(
      502,
      "INVALID_RESPONSE",
      "Invalid local login response: expected object",
    );
  }
  return parseUserRecord(raw["user"]);
}

function parseLogoutResponse(raw: unknown): { loggedOut: boolean } {
  if (!isRecord(raw)) {
    throw new ApiClientError(
      502,
      "INVALID_RESPONSE",
      "Invalid logout response: expected object",
    );
  }
  return {
    loggedOut: expectBoolean(raw, "loggedOut", "logout"),
  };
}

function parseUnlockShareLinkResponse(raw: unknown): UnlockShareLinkResponse {
  if (!isRecord(raw)) {
    throw new ApiClientError(
      502,
      "INVALID_RESPONSE",
      "Invalid unlock response: expected object",
    );
  }
  return {
    redirectTo: expectString(raw, "redirectTo", "share link unlock"),
    docId: expectString(raw, "docId", "share link unlock"),
    slug: expectString(raw, "slug", "share link unlock"),
    role: parseDocRoleField(raw, "role", "share link unlock"),
  };
}

function parseUserList(raw: unknown): UserRecord[] {
  if (!isRecord(raw) || !Array.isArray(raw["items"])) {
    throw new ApiClientError(
      502,
      "INVALID_RESPONSE",
      "Invalid user list response: expected items array",
    );
  }
  return raw["items"].map((item) => parseUserRecord(item));
}

export function parseDocMemberRecord(raw: unknown): DocMemberRecord {
  if (!isRecord(raw)) {
    throw new ApiClientError(
      502,
      "INVALID_RESPONSE",
      "Invalid member response: expected object",
    );
  }
  return {
    docId: expectString(raw, "docId", "member"),
    userId: expectString(raw, "userId", "member"),
    email: expectString(raw, "email", "member"),
    displayName: expectString(raw, "displayName", "member"),
    avatarUrl: expectNullableString(raw, "avatarUrl", "member"),
    colorIndex: expectNumber(raw, "colorIndex", "member"),
    role: parseDocRoleField(raw, "role", "member"),
    isOwner: expectBoolean(raw, "isOwner", "member"),
    createdAt: expectString(raw, "createdAt", "member"),
  };
}

function parseDocMemberList(raw: unknown): DocMemberRecord[] {
  if (!isRecord(raw) || !Array.isArray(raw["items"])) {
    throw new ApiClientError(
      502,
      "INVALID_RESPONSE",
      "Invalid member list response: expected items array",
    );
  }
  return raw["items"].map((item) => parseDocMemberRecord(item));
}

function parseRemoveDocMemberResponse(raw: unknown): {
  removed: boolean;
  userId: string;
} {
  if (!isRecord(raw)) {
    throw new ApiClientError(
      502,
      "INVALID_RESPONSE",
      "Invalid remove member response: expected object",
    );
  }
  return {
    removed: expectBoolean(raw, "removed", "remove member"),
    userId: expectString(raw, "userId", "remove member"),
  };
}

export function parseShareLinkRecord(raw: unknown): ShareLinkRecord {
  if (!isRecord(raw)) {
    throw new ApiClientError(
      502,
      "INVALID_RESPONSE",
      "Invalid share link response: expected object",
    );
  }
  return {
    id: expectString(raw, "id", "share link"),
    docId: expectString(raw, "docId", "share link"),
    label: expectString(raw, "label", "share link"),
    role: parseShareLinkRoleField(raw, "role", "share link"),
    requireLogin: expectBoolean(raw, "requireLogin", "share link"),
    hasPassword: expectBoolean(raw, "hasPassword", "share link"),
    expiresAt: expectNullableString(raw, "expiresAt", "share link"),
    maxUses: expectNullableNumber(raw, "maxUses", "share link"),
    useCount: expectNumber(raw, "useCount", "share link"),
    createdBy: expectString(raw, "createdBy", "share link"),
    createdAt: expectString(raw, "createdAt", "share link"),
    revokedAt: expectNullableString(raw, "revokedAt", "share link"),
  };
}

function parseShareLinkList(raw: unknown): ShareLinkRecord[] {
  if (!isRecord(raw) || !Array.isArray(raw["items"])) {
    throw new ApiClientError(
      502,
      "INVALID_RESPONSE",
      "Invalid share link list response: expected items array",
    );
  }
  return raw["items"].map((item) => parseShareLinkRecord(item));
}

function parseCreatedShareLinkResponse(raw: unknown): CreatedShareLinkResponse {
  if (!isRecord(raw)) {
    throw new ApiClientError(
      502,
      "INVALID_RESPONSE",
      "Invalid created share link response: expected object",
    );
  }
  return {
    link: parseShareLinkRecord(raw["link"]),
    rawToken: expectString(raw, "rawToken", "created share link"),
    url: expectString(raw, "url", "created share link"),
  };
}

function parseRevokeShareLinkResponse(raw: unknown): {
  revoked: boolean;
  linkId: string;
} {
  if (!isRecord(raw)) {
    throw new ApiClientError(
      502,
      "INVALID_RESPONSE",
      "Invalid revoke share link response: expected object",
    );
  }
  return {
    revoked: expectBoolean(raw, "revoked", "revoke share link"),
    linkId: expectString(raw, "linkId", "revoke share link"),
  };
}

export function parseAuditLogEntry(raw: unknown): AuditLogEntry {
  if (!isRecord(raw)) {
    throw new ApiClientError(
      502,
      "INVALID_RESPONSE",
      "Invalid audit log entry: expected object",
    );
  }
  const metaRaw = raw["metadata"];
  const metadata = isRecord(metaRaw) ? metaRaw : {};
  return {
    id: expectNumber(raw, "id", "audit log"),
    occurredAt: expectString(raw, "occurredAt", "audit log"),
    actorTokenId: raw["actorTokenId"] === undefined ? null : expectNullableString(raw, "actorTokenId", "audit log"),
    actorUserId: expectNullableString(raw, "actorUserId", "audit log"),
    actorEmail: expectNullableString(raw, "actorEmail", "audit log"),
    actorDisplayName: expectNullableString(
      raw,
      "actorDisplayName",
      "audit log",
    ),
    actorLinkId: expectNullableString(raw, "actorLinkId", "audit log"),
    actorAnonId: expectNullableString(raw, "actorAnonId", "audit log"),
    ipAddr: expectNullableString(raw, "ipAddr", "audit log"),
    userAgent: expectNullableString(raw, "userAgent", "audit log"),
    docId: expectNullableString(raw, "docId", "audit log"),
    action: expectString(raw, "action", "audit log"),
    metadata,
  };
}

export function parseAuditLogPage(raw: unknown): AuditLogPage {
  if (!isRecord(raw) || !Array.isArray(raw["items"])) {
    throw new ApiClientError(
      502,
      "INVALID_RESPONSE",
      "Invalid audit log page: expected items array",
    );
  }
  return {
    items: raw["items"].map((item) => parseAuditLogEntry(item)),
    total: expectNumber(raw, "total", "audit log page"),
  };
}

export function parseDocListPage(raw: unknown): DocListPage {
  if (!isRecord(raw)) {
    throw new ApiClientError(
      502,
      "INVALID_RESPONSE",
      "Invalid document list response: expected object",
    );
  }
  const itemsRaw = raw["items"];
  if (!Array.isArray(itemsRaw)) {
    throw new ApiClientError(
      502,
      "INVALID_RESPONSE",
      "Invalid document list response: expected array for 'items'",
    );
  }
  const items = itemsRaw.map((entry) => parseDocRecord(entry));
  const total = expectNumber(raw, "total", "document list");
  const availableTags = expectStringArray(
    raw,
    "availableTags",
    "document list",
  );
  return { items, total, availableTags };
}

function parseCommentMessage(raw: unknown): CommentMessage {
  if (!isRecord(raw)) {
    throw new ApiClientError(502, "INVALID_RESPONSE", "Invalid comment message");
  }
  return {
    id: expectString(raw, "id", "comment message"),
    authorTokenId: raw["authorTokenId"] === undefined ? null : expectNullableString(raw, "authorTokenId", "comment message"),
    authorUserId: expectNullableString(raw, "authorUserId", "comment message"),
    authorAnonId: expectNullableString(raw, "authorAnonId", "comment message"),
    displayName: expectString(raw, "displayName", "comment message"),
    bodyMd: expectString(raw, "bodyMd", "comment message"),
    colorIndex: raw["colorIndex"] === null ? null : expectNumber(raw, "colorIndex", "comment message"),
    createdAt: expectString(raw, "createdAt", "comment message"),
    editedAt: expectNullableString(raw, "editedAt", "comment message"),
  };
}

function parseComment(raw: unknown): CommentThread {
  if (!isRecord(raw) || !Array.isArray(raw["messages"]) || raw["messages"].length === 0) {
    throw new ApiClientError(502, "INVALID_RESPONSE", "Invalid comment thread");
  }
  const status = raw["status"];
  if (status !== "open" && status !== "resolved") {
    throw new ApiClientError(502, "INVALID_RESPONSE", "Invalid comment status");
  }
  return {
    id: expectString(raw, "id", "comment"),
    docId: expectString(raw, "docId", "comment"),
    suggestionId: raw["suggestionId"] === undefined ? null : expectNullableString(raw, "suggestionId", "comment"),
    status,
    startCursor: expectNullableString(raw, "startCursor", "comment"),
    endCursor: expectNullableString(raw, "endCursor", "comment"),
    startContainerId: expectNullableString(raw, "startContainerId", "comment"),
    endContainerId: expectNullableString(raw, "endContainerId", "comment"),
    quotedText: expectString(raw, "quotedText", "comment"),
    anchorOrphaned: expectBoolean(raw, "anchorOrphaned", "comment"),
    createdAt: expectString(raw, "createdAt", "comment"),
    resolvedAt: expectNullableString(raw, "resolvedAt", "comment"),
    messages: raw["messages"].map(parseCommentMessage),
  };
}

function parseCommentData(raw: unknown): { comment: CommentThread } {
  if (!isRecord(raw)) {
    throw new ApiClientError(502, "INVALID_RESPONSE", "Invalid comment response");
  }
  return { comment: parseComment(raw["comment"]) };
}

function parseCommentList(raw: unknown): CommentThread[] {
  if (!isRecord(raw) || !Array.isArray(raw["comments"])) {
    throw new ApiClientError(502, "INVALID_RESPONSE", "Invalid comment list");
  }
  return raw["comments"].map(parseComment);
}

function parseMentionTargets(raw: unknown): MentionTarget[] {
  if (!Array.isArray(raw)) {
    throw new ApiClientError(502, "INVALID_RESPONSE", "Invalid mention list");
  }
  return raw.map((entry: unknown) => {
    if (!isRecord(entry)) {
      throw new ApiClientError(502, "INVALID_RESPONSE", "Invalid mention target");
    }
    return {
      userId: expectString(entry, "userId", "mention target"),
      displayName: expectString(entry, "displayName", "mention target"),
      colorIndex: expectNumber(entry, "colorIndex", "mention target"),
      isCollaborator: expectBoolean(entry, "isCollaborator", "mention target"),
    };
  });
}

function parseDocEventMessage(raw: unknown): DocEventMessage | null {
  if (!isRecord(raw)) {
    return null;
  }
  const type = raw["type"];
  if (type === "comment.upserted" || type === "comment.resolved" || type === "comment.reopened") {
    return { type, data: parseCommentData(raw["data"]) };
  }
  if (type === "doc.updated") {
    try {
      return { type: "doc.updated", data: parseDocRecord(raw["data"]) };
    } catch {
      return null;
    }
  }
  if (type === "doc.trashed") {
    const data = raw["data"];
    if (isRecord(data) && typeof data["id"] === "string") {
      return { type: "doc.trashed", data: { id: data["id"] } };
    }
    return null;
  }
  if (type === "version.created" || type === "approval.updated") {
    const data = responseRecord(raw["data"], type);
    const id = expectString(data, "id", type);
    return type === "version.created"
      ? { type, data: { id, versionId: expectString(data, "versionId", type) } }
      : { type, data: { id, reviewStatus: expectChoice(data, "reviewStatus", type, REVIEW_STATUSES) } };
  }
  return null;
}

async function requestEnvelope<T>(
  url: string,
  init: RequestInit,
  parseData: (raw: unknown) => T,
): Promise<T> {
  const headers = new Headers(init.headers);
  headers.set("Accept", "application/json");
  if (init.body !== undefined && !headers.has("Content-Type")) {
    headers.set("Content-Type", "application/json");
  }

  let response: Response;
  try {
    response = await apiFetch(url, {
      ...init,
      headers,
    });
  } catch (err) {
    if (isNativeMobile() && typeof err === "object" && err !== null &&
        "code" in err && err.code === "SECURE_COOKIE_REJECTED") {
      throw new ApiClientError(0, err.code, HTTPS_REQUIRED);
    }
    const detail = err instanceof Error ? err.message : String(err);
    throw new ApiClientError(0, "NETWORK_ERROR", `Network error: ${detail}`);
  }

  let body: unknown = null;
  const contentType = response.headers.get("content-type") ?? "";
  if (contentType.includes("application/json")) {
    try {
      body = await response.json();
    } catch {
      body = null;
    }
  }

  if (!response.ok) {
    throw parseApiError(body, response.status);
  }

  if (!isRecord(body) || !("data" in body)) {
    throw new ApiClientError(
      502,
      "INVALID_RESPONSE",
      "Server response missing 'data' envelope",
    );
  }

  return parseData(body["data"]);
}

export async function fetchHealth(): Promise<HealthInfo> {
  return requestEnvelope("/api/v1/health", { method: "GET" }, parseHealthInfo);
}

export async function checkNativeServer(base: string): Promise<HealthInfo> {
  const [liveness, health] = await Promise.all([
    probeServer(base, "/healthz"),
    probeServer(base, "/api/v1/health"),
  ]);
  if (!liveness.ok || (await liveness.text()).trim() !== "ok") {
    throw new Error("The server did not return a Paraph health check.");
  }
  const raw: unknown = await health.json();
  if (!health.ok) throw parseApiError(raw, health.status);
  if (!isRecord(raw)) throw new Error("The server returned an invalid health check.");
  const status = parseHealthInfo(raw.data);
  if (status.status !== "ok") throw new Error("The Paraph server is unavailable.");
  return status;
}

export function startNativeOidc() {
  return requestEnvelope("/api/v1/auth/mobile/oidc/start", { method: "POST" }, (raw) => {
    const flow = responseRecord(raw, "mobile sign-in response");
    return {
      flowId: expectString(flow, "flowId", "mobile sign-in response"),
      authorizeUrl: expectString(flow, "authorizeUrl", "mobile sign-in response"),
    };
  });
}

export function completeNativeOidc(flowId: string, code: string, state: string): Promise<UserRecord> {
  return requestEnvelope("/api/v1/auth/mobile/oidc/complete", {
    method: "POST",
    body: JSON.stringify({ flowId, code, state }),
  }, parseLocalLoginResponse);
}

export async function redeemNativeShare(path: string): Promise<string> {
  const response = await apiFetch(path);
  if (response.status === 303) {
    const target = response.headers.get("location") ?? "";
    if (/^\/d\/[a-zA-Z0-9_-]+$/.test(target) ||
        target === "/link-password" || target === "/login?next=/s/resume&oidc=required") return target;
    throw new Error("The server returned an invalid share link destination.");
  }
  const raw: unknown = await response.json().catch(() => null);
  throw parseApiError(raw, response.status);
}

export interface ListDocsParams {
  q?: string;
  status?: DocStatusFilter;
  tag?: string;
  limit?: number;
  offset?: number;
  teamId?: string;
  scope?: "personal" | "all";
}

function takeEmbeddedData<T>(id: string, parseData: (raw: unknown) => T, sameUser: boolean): T | undefined {
  const block = document.getElementById(id);
  if (!block) return;
  block.remove();
  if (!sameUser) return;
  try {
    const payload: unknown = JSON.parse(block.textContent ?? "");
    if (isRecord(payload) && "data" in payload) return parseData(payload.data);
  } catch {
    // The home page fetches any missing list from the API.
  }
}

export function takeEmbeddedHomeData(userId: string | undefined) {
  if (isNativeMobile()) return {};
  const owner = document.getElementById("paraph-home-user");
  owner?.remove();
  const sameUser = userId !== undefined && owner?.getAttribute("content") === userId;
  return {
    docs: takeEmbeddedData("paraph-home-docs", parseDocListPage, sameUser),
    folders: takeEmbeddedData("paraph-home-folders", parseFolderList, sameUser),
    teams: takeEmbeddedData("paraph-home-teams", parseTeamList, sameUser),
  };
}

export async function listDocs(params?: ListDocsParams): Promise<DocListPage> {
  const search = new URLSearchParams();
  if (params?.q !== undefined && params.q.trim().length > 0) {
    search.set("q", params.q.trim());
  }
  if (params?.status !== undefined && params.status !== "all") {
    search.set("status", params.status);
  }
  if (params?.tag !== undefined && params.tag.trim().length > 0) {
    search.set("tag", params.tag.trim());
  }
  if (params?.limit !== undefined) {
    search.set("limit", String(params.limit));
  }
  if (params?.offset !== undefined && params.offset > 0) {
    search.set("offset", String(params.offset));
  }
  if (params?.teamId) search.set("teamId", params.teamId);
  if (params?.scope) search.set("scope", params.scope);
  const qs = search.toString();
  const url = qs.length > 0 ? `/api/v1/docs?${qs}` : "/api/v1/docs";
  return requestEnvelope(url, { method: "GET" }, parseDocListPage);
}

export interface CreateDocInput {
  title?: string;
  tags?: string[];
  slug?: string;
  teamId?: string | null;
  templateId?: string;
}

export async function createDoc(input?: CreateDocInput): Promise<DocRecord> {
  return requestEnvelope(
    "/api/v1/docs",
    { method: "POST", body: JSON.stringify(input ?? {}) },
    parseDocRecord,
  );
}

export interface TemplateItem {
  id: string;
  name: string;
  description: string;
  category: string;
  bodyMd: string;
  builtin: boolean;
  teamId: string | null;
  teamName: string | null;
  createdBy: string | null;
  createdAt: string;
  updatedAt: string;
}

export interface SaveTemplateInput {
  name: string;
  description?: string;
  category?: string;
  teamId?: string;
}

const templatesPath = "/api/v1/templates";

function parseTemplate(raw: unknown): TemplateItem {
  const context = "template";
  const data = responseRecord(raw, context);
  return {
    id: expectString(data, "id", context),
    name: expectString(data, "name", context),
    description: expectString(data, "description", context),
    category: expectString(data, "category", context),
    bodyMd: expectString(data, "bodyMd", context),
    builtin: expectBoolean(data, "builtin", context),
    teamId: expectNullableString(data, "teamId", context),
    teamName: expectNullableString(data, "teamName", context),
    createdBy: expectNullableString(data, "createdBy", context),
    createdAt: expectString(data, "createdAt", context),
    updatedAt: expectString(data, "updatedAt", context),
  };
}

function parseSavedTemplate(raw: unknown): TemplateItem {
  return parseTemplate(responseRecord(raw, "saved template")["template"]);
}

export function listTemplates(teamId?: string): Promise<TemplateItem[]> {
  return requestEnvelope(withQuery(templatesPath, { teamId }), { method: "GET" }, (raw) =>
    parseList(responseRecord(raw, "template list")["items"], "templates", parseTemplate));
}

export function createTemplate(input: SaveTemplateInput & { bodyMd: string }): Promise<TemplateItem> {
  return requestEnvelope(templatesPath, { method: "POST", body: JSON.stringify(input) }, parseSavedTemplate);
}

export function saveDocAsTemplate(docId: string, input: SaveTemplateInput): Promise<TemplateItem> {
  return requestEnvelope(docResource(docId, "save-template"), {
    method: "POST", body: JSON.stringify(input),
  }, parseSavedTemplate);
}

export function deleteTemplate(id: string): Promise<{ deleted: true }> {
  return requestEnvelope(`${templatesPath}/${encodeURIComponent(id)}`, { method: "DELETE" }, (raw) => {
    if (responseRecord(raw, "template deletion")["deleted"] !== true) {
      throw new ApiClientError(502, "INVALID_RESPONSE", "Server did not confirm template deletion");
    }
    return { deleted: true };
  });
}

export async function getDoc(idOrSlug: string): Promise<DocRecord> {
  return requestEnvelope(
    `/api/v1/docs/${encodeURIComponent(idOrSlug)}`,
    { method: "GET" },
    parseDocRecord,
  );
}

export async function updateDocMeta(
  id: string,
  patch: { title?: string; tags?: string[]; folderId?: string | null },
): Promise<DocRecord> {
  return requestEnvelope(
    `/api/v1/docs/${encodeURIComponent(id)}`,
    { method: "PATCH", body: JSON.stringify(patch) },
    parseDocRecord,
  );
}

export async function trashDoc(id: string): Promise<DocRecord> {
  return requestEnvelope(
    `/api/v1/docs/${encodeURIComponent(id)}`,
    { method: "DELETE" },
    parseDocRecord,
  );
}

export async function restoreDoc(id: string): Promise<DocRecord> {
  return requestEnvelope(
    `/api/v1/docs/${encodeURIComponent(id)}/restore`,
    { method: "POST" },
    parseDocRecord,
  );
}

export async function fetchAuthMe(signal?: AbortSignal): Promise<AuthMeResponse> {
  return requestEnvelope(
    "/api/v1/auth/me",
    { method: "GET", signal, cache: "no-store" },
    parseAuthMeResponse,
  );
}

export function enterDemo(): Promise<UserRecord> {
  return requestEnvelope("/api/v1/auth/guest", { method: "POST" }, parseLocalLoginResponse);
}

export async function loginLocal(
  email: string,
  password: string,
): Promise<UserRecord> {
  return requestEnvelope(
    "/api/v1/auth/local/login",
    {
      method: "POST",
      body: JSON.stringify({ email, password }),
    },
    parseLocalLoginResponse,
  );
}

export async function logout(): Promise<{ loggedOut: boolean }> {
  return requestEnvelope(
    "/api/v1/auth/logout",
    { method: "POST" },
    parseLogoutResponse,
  );
}

export async function unlockShareLink(
  password: string,
): Promise<UnlockShareLinkResponse> {
  return requestEnvelope(
    "/api/v1/share-links/unlock",
    {
      method: "POST",
      body: JSON.stringify({ password }),
    },
    parseUnlockShareLinkResponse,
  );
}

export async function searchUsers(
  q: string,
  limit?: number,
): Promise<UserRecord[]> {
  const search = new URLSearchParams();
  if (q.trim().length > 0) {
    search.set("q", q.trim());
  }
  if (limit !== undefined) {
    search.set("limit", String(limit));
  }
  const qs = search.toString();
  const url = qs.length > 0 ? `/api/v1/users?${qs}` : "/api/v1/users";
  return requestEnvelope(url, { method: "GET" }, parseUserList);
}

function commentPath(docId: string, commentId?: string): string {
  const path = `/api/v1/docs/${encodeURIComponent(docId)}/comments`;
  return commentId === undefined ? path : `${path}/${encodeURIComponent(commentId)}`;
}

export function listComments(docId: string): Promise<CommentThread[]> {
  return requestEnvelope(commentPath(docId), { method: "GET" }, parseCommentList);
}

async function mutateComment(path: string, method: string, body?: object): Promise<CommentThread> {
  const data = await requestEnvelope(path, { method, body: JSON.stringify(body) }, parseCommentData);
  return data.comment;
}

export function createComment(
  docId: string,
  anchor: CommentAnchor | null,
  bodyMd: string,
  suggestionId?: string | null,
) {
  return mutateComment(commentPath(docId), "POST", { ...anchor, bodyMd, suggestionId });
}

export function replyToComment(docId: string, commentId: string, bodyMd: string) {
  return mutateComment(`${commentPath(docId, commentId)}/messages`, "POST", { bodyMd });
}

export function editCommentMessage(docId: string, commentId: string, messageId: string, bodyMd: string) {
  return mutateComment(`${commentPath(docId, commentId)}/messages/${encodeURIComponent(messageId)}`, "PATCH", { bodyMd });
}

export function deleteCommentMessage(docId: string, commentId: string, messageId: string) {
  return mutateComment(`${commentPath(docId, commentId)}/messages/${encodeURIComponent(messageId)}`, "DELETE");
}

export function setCommentStatus(docId: string, commentId: string, status: CommentThread["status"]) {
  const action = status === "resolved" ? "resolve" : "reopen";
  return mutateComment(`${commentPath(docId, commentId)}/${action}`, "POST");
}

export type CommentAnchorUpdate =
  | { anchorOrphaned: true }
  | ({ anchorOrphaned: false } & Pick<CommentAnchor, "startCursor" | "endCursor">);

export function refreshCommentAnchor(docId: string, commentId: string, update: CommentAnchorUpdate) {
  return mutateComment(`${commentPath(docId, commentId)}/anchor`, "PATCH", update);
}

export interface MentionTeamTarget {
  teamId: string;
  slug: string;
  name: string;
  colorIndex: number;
  memberCount: number;
  hasDocAccess: boolean;
}

interface MentionResults {
  items: MentionTarget[];
  teams: MentionTeamTarget[];
}

export function searchMentionTargets(docId: string, query: string): Promise<MentionResults> {
  const params = new URLSearchParams({ q: query });
  return requestEnvelope(docResource(docId, `mentions?${params}`), { method: "GET" }, (raw) => {
    if (Array.isArray(raw)) return { items: parseMentionTargets(raw), teams: [] };
    const data = responseRecord(raw, "mention results");
    return {
      items: parseMentionTargets(data["items"]),
      teams: data["teams"] === undefined ? [] : parseList(data["teams"], "mention teams", (entry) => {
        const context = "mention team";
        const team = responseRecord(entry, context);
        return {
          teamId: expectString(team, "teamId", context),
          slug: expectString(team, "slug", context),
          name: expectString(team, "name", context),
          colorIndex: expectNumber(team, "colorIndex", context),
          memberCount: expectNumber(team, "memberCount", context),
          hasDocAccess: expectBoolean(team, "hasDocAccess", context),
        };
      }),
    };
  });
}

export async function listDocMembers(
  docId: string,
): Promise<DocMemberRecord[]> {
  return requestEnvelope(
    `/api/v1/docs/${encodeURIComponent(docId)}/members`,
    { method: "GET" },
    parseDocMemberList,
  );
}

export async function addDocMember(
  docId: string,
  input: AddDocMemberInput,
): Promise<DocMemberRecord> {
  const payload: Record<string, unknown> = {
    role: input.role,
    ifMissing: input.ifMissing,
  };
  if (input.userId !== undefined) {
    payload["userId"] = input.userId;
  }
  if (input.email !== undefined) {
    payload["email"] = input.email;
  }
  return requestEnvelope(
    `/api/v1/docs/${encodeURIComponent(docId)}/members`,
    {
      method: "POST",
      body: JSON.stringify(payload),
    },
    parseDocMemberRecord,
  );
}

export async function updateDocMemberRole(
  docId: string,
  userId: string,
  role: DocRole,
): Promise<DocMemberRecord> {
  return requestEnvelope(
    `/api/v1/docs/${encodeURIComponent(docId)}/members/${encodeURIComponent(userId)}`,
    {
      method: "PATCH",
      body: JSON.stringify({ role }),
    },
    parseDocMemberRecord,
  );
}

export async function removeDocMember(
  docId: string,
  userId: string,
): Promise<{ removed: boolean; userId: string }> {
  return requestEnvelope(
    `/api/v1/docs/${encodeURIComponent(docId)}/members/${encodeURIComponent(userId)}`,
    { method: "DELETE" },
    parseRemoveDocMemberResponse,
  );
}

export async function listShareLinks(
  docId: string,
): Promise<ShareLinkRecord[]> {
  return requestEnvelope(
    `/api/v1/docs/${encodeURIComponent(docId)}/share-links`,
    { method: "GET" },
    parseShareLinkList,
  );
}

export async function createShareLink(
  docId: string,
  input: CreateShareLinkInput,
): Promise<CreatedShareLinkResponse> {
  const payload: Record<string, unknown> = {
    role: input.role,
  };
  if (input.label !== undefined) {
    payload["label"] = input.label;
  }
  if (input.requireLogin !== undefined) {
    payload["requireLogin"] = input.requireLogin;
  }
  if (input.password !== undefined && input.password.length > 0) {
    payload["password"] = input.password;
  }
  if (input.expiresAt !== undefined) {
    payload["expiresAt"] = input.expiresAt;
  }
  if (input.expiresInSecs !== undefined) {
    payload["expiresInSecs"] = input.expiresInSecs;
  }
  if (input.maxUses !== undefined) {
    payload["maxUses"] = input.maxUses;
  }
  return requestEnvelope(
    `/api/v1/docs/${encodeURIComponent(docId)}/share-links`,
    {
      method: "POST",
      body: JSON.stringify(payload),
    },
    parseCreatedShareLinkResponse,
  );
}

export async function revokeShareLink(
  docId: string,
  linkId: string,
): Promise<{ revoked: boolean; linkId: string }> {
  return requestEnvelope(
    `/api/v1/docs/${encodeURIComponent(docId)}/share-links/${encodeURIComponent(linkId)}`,
    { method: "DELETE" },
    parseRevokeShareLinkResponse,
  );
}

export async function listDocAuditLogs(
  docId: string,
  params?: {
    action?: string;
    limit?: number;
    offset?: number;
  },
): Promise<AuditLogPage> {
  const search = new URLSearchParams();
  if (params?.action !== undefined && params.action.trim().length > 0) {
    search.set("action", params.action.trim());
  }
  if (params?.limit !== undefined) {
    search.set("limit", String(params.limit));
  }
  if (params?.offset !== undefined && params.offset > 0) {
    search.set("offset", String(params.offset));
  }
  const qs = search.toString();
  const base = `/api/v1/docs/${encodeURIComponent(docId)}/audit-logs`;
  const url = qs.length > 0 ? `${base}?${qs}` : base;
  return requestEnvelope(url, { method: "GET" }, parseAuditLogPage);
}

export function docAuditExportUrl(
  docId: string,
  format: "jsonl" | "csv",
): string {
  return `/api/v1/docs/${encodeURIComponent(docId)}/audit-logs?format=${encodeURIComponent(format)}`;
}

export interface AuthStatusMessage {
  ephemeralKey: string;
  actorKey: string;
  displayName?: string;
  colorIndex?: number;
  role: DocRole;
  canEdit: boolean;
  canSuggest: boolean;
  canComment: boolean;
  snapshotEpoch: number;
  restoreEpoch: number;
  errorCode?: string | null;
  reason?: string | null;
  baselineMarkdown?: string;
}

export interface EpochConflict {
  errorCode: "ERR_EPOCH_STALE" | "ERR_RESTORE_EPOCH" | "ERR_WRITE_REVOKED";
  snapshotEpoch: number;
  restoreEpoch: number;
  reason: string | null;
  baselineMarkdown?: string;
  localMarkdown: string | null;
}

export interface CollabClientCallbacks {
  onStatusChange: (status: ConnectionStatus) => void;
  onHydrationChange: (hydrated: boolean) => void;
  onAuthStatus: (msg: AuthStatusMessage) => void;
  onPeersChange: (peers: PeerPresenceItem[]) => void;
  onWasmSummary: (
    valid: boolean,
    summary: WasmDocSummary,
    version: string,
  ) => void;
  onFullReset?: (
    snapshotBytes: Uint8Array,
    snapshotEpoch: number,
    restoreEpoch: number,
  ) => void;
  onDocEvent?: (event: DocEventMessage) => void;
  onAccessRevoked?: (reason?: string) => void;
  onWriteRejected?: (reason: string) => void;
  onEpochConflict?: (conflict: EpochConflict) => void;
}

type DevSocketIdentity = {
  name: string;
  role: DocRole;
  colorIndex: number;
};

interface DocumentSocketHandlers {
  open: () => void;
  message: (event: MessageEvent) => void;
  close: (event: CloseEvent) => void;
}

function documentSocketUrl(slug: string, devIdentity?: DevSocketIdentity, sync?: string): string {
  const path = `/api/v1/docs/${encodeURIComponent(slug)}/ws`;
  const params = new URLSearchParams();
  if (devIdentity) {
    params.set("name", devIdentity.name);
    params.set("role", devIdentity.role);
    params.set("color", String(devIdentity.colorIndex));
  }
  if (sync !== undefined) params.set("sync", sync);
  const query = params.toString();
  return resolveWsUrl(query ? `${path}?${query}` : path);
}

export function openDocumentSocket(
  slug: string,
  { devIdentity, initialSync }: {
    devIdentity?: DevSocketIdentity;
    initialSync?: "fresh" | Uint8Array;
  } = {},
) {
  let sync: string | undefined;
  if (!isNativeMobile()) {
    if (initialSync === "fresh") {
      sync = "";
    } else if (initialSync && initialSync.byteLength <= MAX_UPGRADE_STEP1_BYTES) {
      sync = btoa(String.fromCharCode(...initialSync)).replace(/=+$/, "");
    }
  }
  const socket = openSocket(documentSocketUrl(slug, devIdentity, sync));
  let handlers: DocumentSocketHandlers | null = null;
  let pending: ((handlers: DocumentSocketHandlers) => void)[] | null = [];

  function dispatch(deliver: (handlers: DocumentSocketHandlers) => void): void {
    if (handlers) deliver(handlers);
    else pending?.push(deliver);
  }

  socket.addEventListener("open", () => dispatch((next) => next.open()));
  socket.addEventListener("message", (event) => dispatch((next) => next.message(event)));
  socket.addEventListener("close", (event) => dispatch((next) => next.close(event)));

  return {
    socket,
    offeredInitialSync: sync !== undefined,
    attach(next: DocumentSocketHandlers): void {
      const queued = pending;
      pending = null;
      handlers = next;
      for (const deliver of queued ?? []) deliver(next);
    },
    cancel(): void {
      if (!pending) return;
      pending = null;
      socket.close(1000, "session not mounted");
    },
  };
}

interface ConnectSessionOptions {
  slug: string;
  documentId: string | null;
  name: string;
  role: DocRole;
  colorIndex: number;
  mode: EditorInteractionMode;
  devIdentity?: DevSocketIdentity;
  initialSnapshot?: Uint8Array;
  initialSnapshotEpoch?: number;
  initialRestoreEpoch?: number;
  callbacks: CollabClientCallbacks;
}

function isDocRole(val: unknown): val is DocRole {
  return (
    val === "view" ||
    val === "comment" ||
    val === "suggest" ||
    val === "edit" ||
    val === "owner"
  );
}

function parseAuthStatusMessage(raw: unknown): AuthStatusMessage | null {
  if (!isRecord(raw)) {
    return null;
  }
  const rec = raw;
  if (
    typeof rec["ephemeralKey"] !== "string" ||
    typeof rec["actorKey"] !== "string" ||
    !isDocRole(rec["role"]) ||
    typeof rec["canEdit"] !== "boolean" ||
    typeof rec["canSuggest"] !== "boolean" ||
    typeof rec["canComment"] !== "boolean" ||
    typeof rec["snapshotEpoch"] !== "number" ||
    typeof rec["restoreEpoch"] !== "number"
  ) {
    return null;
  }
  const msg: AuthStatusMessage = {
    ephemeralKey: rec["ephemeralKey"],
    actorKey: rec["actorKey"],
    role: rec["role"],
    canEdit: rec["canEdit"],
    canSuggest: rec["canSuggest"],
    canComment: rec["canComment"],
    snapshotEpoch: rec["snapshotEpoch"],
    restoreEpoch: rec["restoreEpoch"],
  };
  if (typeof rec["displayName"] === "string") {
    msg.displayName = rec["displayName"];
  }
  if (typeof rec["colorIndex"] === "number") {
    msg.colorIndex = rec["colorIndex"];
  }
  if (typeof rec["errorCode"] === "string" || rec["errorCode"] === null) {
    msg.errorCode = rec["errorCode"];
  }
  if (typeof rec["reason"] === "string" || rec["reason"] === null) {
    msg.reason = rec["reason"];
  }
  if (typeof rec["baselineMarkdown"] === "string") {
    msg.baselineMarkdown = rec["baselineMarkdown"];
  }
  return msg;
}

function canRoleMutate(role: DocRole): boolean {
  return role === "suggest" || role === "edit" || role === "owner";
}

/**
 * Generates a fresh 64-bit unsigned CSPRNG PeerID per browser tab.
 * Never persisted across tabs so sibling tabs never collide in Loro's causal graph.
 */
export function generateCsprngPeerId(): `${number}` {
  const words = new Uint32Array(2);
  crypto.getRandomValues(words);
  const high = BigInt((words[0] ?? 1) & 0x7fffffff);
  const low = BigInt(words[1] ?? 1);
  const combined = (high << 32n) | low;
  const nonZero = combined === 0n ? 1n : combined;
  return nonZero.toString(10) as `${number}`;
}

function writeU64Be(view: DataView, byteOffset: number, value: number): void {
  const big = BigInt(Math.max(0, Math.trunc(value)));
  view.setBigUint64(byteOffset, big, false);
}

function readU64Be(view: DataView, byteOffset: number): number {
  return Number(view.getBigUint64(byteOffset, false));
}

function encodeSyncStep1(
  snapshotEpoch: number,
  restoreEpoch: number,
  hasUnpushedLocalOps: boolean,
  vvBytes: Uint8Array,
): Uint8Array {
  const frame = new Uint8Array(19 + vvBytes.byteLength);
  const view = new DataView(frame.buffer);
  frame[0] = MSG_SYNC;
  frame[1] = SYNC_STEP_1;
  writeU64Be(view, 2, snapshotEpoch);
  writeU64Be(view, 10, restoreEpoch);
  frame[18] = hasUnpushedLocalOps ? 1 : 0;
  frame.set(vvBytes, 19);
  return frame;
}

function encodeSyncDataFrame(
  subTag: typeof SYNC_STEP_2 | typeof SYNC_UPDATE,
  snapshotEpoch: number,
  loroBytes: Uint8Array,
): Uint8Array {
  const frame = new Uint8Array(10 + loroBytes.byteLength);
  const view = new DataView(frame.buffer);
  frame[0] = MSG_SYNC;
  frame[1] = subTag;
  writeU64Be(view, 2, snapshotEpoch);
  frame.set(loroBytes, 10);
  return frame;
}

function encodeEphemeralFrame(ephemeralBytes: Uint8Array): Uint8Array {
  const frame = new Uint8Array(2 + ephemeralBytes.byteLength);
  frame[0] = MSG_EPHEMERAL;
  frame[1] = 0x00;
  frame.set(ephemeralBytes, 2);
  return frame;
}

function openOfflineDb(): Promise<IDBDatabase | null> {
  if (typeof indexedDB === "undefined") {
    return Promise.resolve(null);
  }
  return new Promise((resolve, reject) => {
    const req = indexedDB.open(IDB_NAME, 1);
    let blocked = false;
    req.onblocked = () => {
      blocked = true;
      reject(new Error("The offline cache is blocked"));
    };
    req.onupgradeneeded = () => {
      const db = req.result;
      if (!db.objectStoreNames.contains(IDB_STORE)) {
        db.createObjectStore(IDB_STORE);
      }
    };
    req.onsuccess = () => {
      if (blocked) req.result.close();
      else resolve(req.result);
    };
    req.onerror = () => reject(req.error ?? new Error("Unable to open offline cache"));
  });
}

function writeSnapshotToIdb(
  db: IDBDatabase,
  storageKey: string,
  snapshot: Uint8Array,
): Promise<void> {
  return new Promise<void>((resolve) => {
    try {
      const tx = db.transaction(IDB_STORE, "readwrite");
      tx.objectStore(IDB_STORE).put(snapshot, storageKey);
      tx.oncomplete = () => resolve();
      tx.onerror = () => resolve();
    } catch {
      resolve();
    }
  });
}

async function clearOfflineDocState(storageKey: string): Promise<void> {
  const db = await openOfflineDb();
  if (!db) return;
  try {
    await new Promise<void>((resolve, reject) => {
      const tx = db.transaction(IDB_STORE, "readwrite");
      tx.objectStore(IDB_STORE).delete(storageKey);
      tx.oncomplete = () => resolve();
      tx.onabort = () => reject(tx.error ?? new Error("Unable to clear offline document"));
    });
  } finally {
    db.close();
  }
}

const activeCollabClients = new Set<DocCollabClient>();
let offlineWritesSuppressed = false;
let offlineWriteEpoch = 0;

export function resumeOfflineSnapshotWrites(): void {
  offlineWritesSuppressed = false;
}

export async function clearOfflineSnapshotsOnSignOut(): Promise<void> {
  offlineWritesSuppressed = true;
  offlineWriteEpoch += 1;
  for (const client of activeCollabClients) {
    client.onSignOut();
  }
  const db = await openOfflineDb();
  if (!db) {
    return;
  }
  try {
    await new Promise<void>((resolve, reject) => {
      const tx = db.transaction(IDB_STORE, "readwrite");
      tx.objectStore(IDB_STORE).clear();
      tx.oncomplete = () => resolve();
      tx.onerror = () => reject(tx.error ?? new Error("Unable to clear offline snapshots"));
      tx.onabort = () => reject(tx.error ?? new Error("Offline snapshot clear was aborted"));
    });
  } finally {
    db.close();
  }
}

export class DocCollabClient {
  readonly doc: LoroDocType;
  readonly ephemeralStore: CursorEphemeralStore;
  readonly peerId: string;

  private readonly options: ConnectSessionOptions;
  private effectiveRole: DocRole;
  private actorKey = "";
  private displayName: string;
  private ws: ReturnType<typeof openSocket> | null = null;
  private readonly offlineScope = getServerUrl();
  private destroyed = false;
  private docTrashed = false;
  private accessRevoked = false;
  private hydrated = false;
  private simulateOffline = false;
  private isImportingRemote = false;
  private hasUnpushedLocalOps = false;
  private awaitingSync = true;
  private serverSyncVersion: Uint8Array | null = null;
  private offlineRescue = false;
  private snapshotEpoch: number;
  private restoreEpoch: number;
  private reconnectAttempt = 0;
  private reconnectTimer: ReturnType<typeof setTimeout> | null = null;
  private wasmSummaryTimer: ReturnType<typeof setTimeout> | null = null;
  private readonly wasmVersion = paraphCoreVersion();
  private activeSugId: string | null = null;
  private activeSugUpdatedAtMs: number | null = null;

  private idbPromise: Promise<IDBDatabase | null> | null = null;
  private idbPersistTimer: ReturnType<typeof setTimeout> | null = null;
  private idbDirty = false;
  private offlinePersistenceSuppressed = false;
  private readonly handlePageHide = (): void => {
    this.flushOfflineState();
  };

  private readonly unsubLocalDoc: Subscription;
  private readonly unsubDocSummary: Subscription;
  private unsubEphemeral: (() => void) | null = null;

  constructor(options: ConnectSessionOptions) {
    activeCollabClients.add(this);
    this.options = options;
    this.effectiveRole = options.role;
    this.displayName = options.name;
    this.snapshotEpoch = options.initialSnapshotEpoch ?? 0;
    this.restoreEpoch = options.initialRestoreEpoch ?? 0;

    this.doc = new LoroDoc();
    this.doc.setPeerId(generateCsprngPeerId());
    this.peerId = this.doc.peerIdStr;

    if (options.initialSnapshot && options.initialSnapshot.byteLength > 0) {
      this.isImportingRemote = true;
      try {
        this.doc.import(options.initialSnapshot);
        this.hydrated = true;
      } catch (err) {
        console.error("Failed to import initial FullReset snapshot:", err);
      } finally {
        this.isImportingRemote = false;
      }
    }

    const initialUser: CursorUser = {
      id: `session:${options.name}`,
      name: options.name,
      colorIndex: options.colorIndex,
      avatarUrl: null,
    };

    this.ephemeralStore = new CursorEphemeralStore(
      `pending_${this.peerId}`,
      initialUser,
      options.role,
      clampModeForRole(options.mode, options.role),
      30_000,
    );

    this.unsubLocalDoc = this.doc.subscribeLocalUpdates((bytes: Uint8Array) => {
      if (this.isImportingRemote || this.destroyed || this.accessRevoked || this.offlineRescue) {
        return;
      }
      if (!canRoleMutate(this.effectiveRole)) {
        return;
      }
      this.sendOrQueueUpdate(bytes);
      this.schedulePersistOfflineState();
    });

    this.unsubDocSummary = this.doc.subscribe(() => {
      this.scheduleWasmInspection();
    });

    this.unsubEphemeral = this.ephemeralStore.subscribe((event) => {
      if (this.destroyed) {
        return;
      }
      this.emitPeersList();
      if (
        event.by === "local" &&
        this.ws &&
        this.ws.readyState === WebSocket.OPEN &&
        !this.simulateOffline
      ) {
        const payload = this.ephemeralStore.encodeLocal();
        if (payload.byteLength > 0) {
          this.ws.send(encodeEphemeralFrame(payload));
        }
      }
    });

    if (typeof window !== "undefined") {
      window.addEventListener("pagehide", this.handlePageHide);
    }

    if (this.hydrated) {
      this.inspectWasm();
      this.options.callbacks.onHydrationChange(true);
    }

    this.emitPeersList();
  }

  setDocumentId(id: string): void {
    this.options.documentId = id;
    if (this.idbDirty) this.schedulePersistOfflineState();
  }

  isHydrated(): boolean {
    return this.hydrated;
  }

  private markHydrated(): void {
    if (!this.hydrated) {
      this.hydrated = true;
      this.inspectWasm();
      this.options.callbacks.onHydrationChange(true);
    }
  }

  getWsUrl(): string {
    return documentSocketUrl(this.options.slug, this.options.devIdentity);
  }

  exportSnapshot(): Uint8Array {
    return this.doc.exportSnapshot();
  }

  private sendOrQueueUpdate(bytes: Uint8Array): void {
    if (bytes.byteLength === 0) {
      return;
    }
    if (
      this.ws &&
      this.ws.readyState === WebSocket.OPEN &&
      !this.awaitingSync &&
      !this.simulateOffline
    ) {
      const frame = encodeSyncDataFrame(
        SYNC_UPDATE,
        this.snapshotEpoch,
        bytes,
      );
      this.ws.send(frame);
    } else {
      this.hasUnpushedLocalOps = true;
    }
  }

  private currentVerifiedActor(): WasmVerifiedActor | null {
    if (this.offlineRescue || !canRoleMutate(this.effectiveRole) || this.actorKey.length === 0) {
      return null;
    }
    return {
      actor_key: this.actorKey,
      display_name: this.displayName,
      role: this.effectiveRole,
    };
  }

  applyWasmSuggestTextEdit(
    containerId: string,
    startUtf16: number,
    endUtf16: number,
    insertText: string,
  ): WasmSuggestOpResult | null {
    if (this.destroyed || !this.hydrated) {
      return null;
    }
    const actor = this.currentVerifiedActor();
    if (!actor) {
      return null;
    }
    const nowMs = Date.now();
    const newSugId = `sug_${crypto.randomUUID().replace(/-/g, "")}`;
    let result: WasmSuggestOpResult;
    try {
      result = this.doc.suggestTextEdit(
        containerId,
        startUtf16,
        endUtf16,
        insertText,
        JSON.stringify(actor),
        newSugId,
        JSON.stringify({
          activeSugId: this.activeSugId,
          activeSugUpdatedAtMs: this.activeSugUpdatedAtMs,
          nowMs,
          coalesceWindowMs: 5_000,
        }),
      );
    } catch (err) {
      console.warn("WASM suggestTextEdit rejected:", err);
      return null;
    }
    if (result.removedEmptySuggestion) {
      this.activeSugId = null;
      this.activeSugUpdatedAtMs = null;
    } else {
      this.activeSugId = result.sugId;
      this.activeSugUpdatedAtMs = nowMs;
    }
    return result;
  }

  applyWasmSuggestFormatEdit(
    containerId: string,
    startUtf16: number,
    endUtf16: number,
    markType: WasmSuggestFormatMarkType,
    op: WasmSuggestFormatOp,
    markAttrs: Record<string, unknown> | null = null,
  ): WasmSuggestOpResult | null {
    if (this.destroyed || !this.hydrated) {
      return null;
    }
    const actor = this.currentVerifiedActor();
    if (!actor) {
      return null;
    }
    const nowMs = Date.now();
    const newSugId = `sug_${crypto.randomUUID().replace(/-/g, "")}`;
    let result: WasmSuggestOpResult;
    try {
      result = this.doc.suggestFormatEdit(
        containerId,
        startUtf16,
        endUtf16,
        markType,
        markAttrs === null ? undefined : JSON.stringify(markAttrs),
        op,
        JSON.stringify(actor),
        newSugId,
        nowMs,
      );
    } catch (err) {
      console.warn("WASM suggestFormatEdit rejected:", err);
      return null;
    }
    this.activeSugId = null;
    this.activeSugUpdatedAtMs = null;
    return result;
  }

  withdrawOwnSuggestion(sugId: string): boolean {
    if (this.destroyed || !this.hydrated) {
      return false;
    }
    const actor = this.currentVerifiedActor();
    if (!actor) {
      return false;
    }
    try {
      this.doc.withdrawOwnSuggestion(sugId, JSON.stringify(actor));
    } catch (err) {
      console.warn("WASM withdrawOwnSuggestion rejected:", err);
      return false;
    }
    if (this.activeSugId === sugId) {
      this.activeSugId = null;
      this.activeSugUpdatedAtMs = null;
    }
    return true;
  }

  private offlineStorageKey(documentId: string, identity: string): string {
    const scope = this.offlineScope ? `${encodeURIComponent(this.offlineScope)}:` : "";
    return `paraph:doc:${scope}${documentId}:${identity}`;
  }

  connectWebSocket(pending?: ReturnType<typeof openDocumentSocket>): void {
    if (
      this.destroyed ||
      this.simulateOffline ||
      this.docTrashed ||
      this.accessRevoked ||
      this.offlineRescue
    ) {
      return;
    }
    this.clearReconnectTimer();
    this.options.callbacks.onStatusChange(
      this.reconnectAttempt > 0 ? "reconnecting" : "connecting",
    );

    const makeSyncStep1 = (): Uint8Array => {
      const version = this.doc.oplogVersion();
      try {
        return encodeSyncStep1(
          this.snapshotEpoch,
          this.restoreEpoch,
          this.hasUnpushedLocalOps,
          version.encode(),
        );
      } finally {
        version.free();
      }
    };
    const connection = pending ?? openDocumentSocket(this.options.slug, {
      devIdentity: this.options.devIdentity,
      initialSync: isNativeMobile() ? undefined : makeSyncStep1(),
    });
    const { socket } = connection;
    this.ws = socket;
    this.awaitingSync = true;
    this.serverSyncVersion = null;

    const onOpen = (): void => {
      if (this.ws !== socket || this.destroyed || this.simulateOffline) {
        socket.close(1000, "superseded");
        return;
      }
      if (socket.readyState !== WebSocket.OPEN) return;
      this.reconnectAttempt = 0;
      if (!connection.offeredInitialSync) socket.send(makeSyncStep1());
    };

    const onMessage = (ev: MessageEvent): void => {
      if (this.ws !== socket || this.destroyed) {
        return;
      }
      if (!(ev.data instanceof ArrayBuffer)) {
        return;
      }
      const bytes = new Uint8Array(ev.data);
      if (
        connection.offeredInitialSync &&
        socket.readyState === WebSocket.OPEN &&
        bytes.byteLength >= 19 &&
        bytes[0] === MSG_SYNC &&
        bytes[1] === SYNC_STEP_1 &&
        ((bytes[18] ?? 0) & SYNC_INITIAL_OFFER_ACCEPTED) === 0
      ) {
        socket.send(makeSyncStep1());
      }
      this.handleBinaryFrame(bytes);
    };

    const onClose = (ev: CloseEvent): void => {
      if (this.ws !== socket) {
        return;
      }
      this.ws = null;
      if (this.destroyed) {
        return;
      }
      if (ev.code === 4507) {
        window.dispatchEvent(new Event("paraph:demo-full"));
        this.options.callbacks.onWriteRejected?.(ev.reason);
        this.options.callbacks.onStatusChange("offline");
        return;
      }
      if (ev.code === WS_CLOSE_ACCESS_REVOKED || this.accessRevoked) {
        const wasRevoked = this.accessRevoked;
        this.accessRevoked = true;
        this.clearReconnectTimer();
        if (!wasRevoked) {
          this.options.callbacks.onAccessRevoked?.(
            ev.reason.length > 0 ? ev.reason : undefined,
          );
        }
        this.options.callbacks.onStatusChange("offline");
        return;
      }
      if (ev.code === WS_CLOSE_DOC_TRASHED || this.docTrashed) {
        const wasTrashed = this.docTrashed;
        this.docTrashed = true;
        this.clearReconnectTimer();
        if (!wasTrashed) {
          this.options.callbacks.onDocEvent?.({
            type: "doc.trashed",
            data: { id: "" },
          });
        }
        this.options.callbacks.onStatusChange("offline");
        return;
      }
      if (
        !this.offlineRescue &&
        (ev.code === WS_CLOSE_WRITE_REJECTED || ev.code === 1009)
      ) {
        this.options.callbacks.onWriteRejected?.(
          ev.reason || "The server rejected a change",
        );
      }
      if (this.simulateOffline || this.offlineRescue) {
        this.options.callbacks.onStatusChange("offline");
        return;
      }
      this.options.callbacks.onStatusChange("reconnecting");
      this.scheduleReconnect();
    };
    connection.attach({ open: onOpen, message: onMessage, close: onClose });
  }

  private handleBinaryFrame(bytes: Uint8Array): void {
    if (bytes.byteLength < 2 || this.offlineRescue) {
      return;
    }
    const outerTag = bytes[0];
    const subTag = bytes[1];
    const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);

    if (outerTag === MSG_SYNC) {
      if (subTag === SYNC_STEP_1) {
        if (bytes.byteLength < 19) {
          return;
        }
        const serverSnapshotEpoch = readU64Be(view, 2);
        const serverRestoreEpoch = readU64Be(view, 10);
        const serverVvBytes = bytes.subarray(19);

        if (this.hydrated) {
          if (
            serverSnapshotEpoch !== this.snapshotEpoch ||
            serverRestoreEpoch !== this.restoreEpoch
          ) {
            // A mismatched epoch needs the server's reset or rescue response.
            return;
          }
        } else {
          this.snapshotEpoch = serverSnapshotEpoch;
          this.restoreEpoch = serverRestoreEpoch;
        }
        this.serverSyncVersion = serverVvBytes;
      } else if (subTag === SYNC_STEP_2 || subTag === SYNC_UPDATE) {
        if (bytes.byteLength < 10) {
          return;
        }
        const incomingSnapshotEpoch = readU64Be(view, 2);
        if (this.hydrated && incomingSnapshotEpoch !== this.snapshotEpoch) {
          return;
        }
        if (!this.hydrated) {
          this.snapshotEpoch = incomingSnapshotEpoch;
        }
        if (subTag === SYNC_STEP_2) {
          this.awaitingSync = false;
          this.pushMissingUpdates();
        }
        const loroBytes = bytes.subarray(10);
        if (loroBytes.byteLength > 0) {
          this.importRemoteLoroBytes(loroBytes);
        }
        if (subTag === SYNC_STEP_2) {
          this.markHydrated();
          this.options.callbacks.onStatusChange("connected");
        }
      } else if (subTag === SYNC_FULL_RESET) {
        if (bytes.byteLength < 18) {
          return;
        }
        const nextSnapshotEpoch = readU64Be(view, 2);
        const nextRestoreEpoch = readU64Be(view, 10);
        if (this.hasUnpushedLocalOps) {
          this.enterOfflineRescue({
            errorCode: nextSnapshotEpoch !== this.snapshotEpoch ? "ERR_EPOCH_STALE" : "ERR_RESTORE_EPOCH",
            snapshotEpoch: nextSnapshotEpoch,
            restoreEpoch: nextRestoreEpoch,
            reason: null,
          });
          return;
        }
        this.snapshotEpoch = nextSnapshotEpoch;
        this.restoreEpoch = nextRestoreEpoch;
        const snapshotBytes = bytes.subarray(18);
        if (snapshotBytes.byteLength > 0) {
          if (this.hydrated && this.options.callbacks.onFullReset) {
            // Rebind onto a fresh LoroDoc so a diverged/shallow snapshot never
            // collides with an older local history.
            this.offlinePersistenceSuppressed = true;
            this.options.callbacks.onFullReset(
              snapshotBytes.slice(),
              nextSnapshotEpoch,
              nextRestoreEpoch,
            );
          } else {
            this.importRemoteLoroBytes(snapshotBytes);
            this.markHydrated();
            this.awaitingSync = false;
            this.options.callbacks.onStatusChange("connected");
          }
        }
      }
      return;
    }

    if (outerTag === MSG_EPHEMERAL && subTag === 0x00) {
      const payload = bytes.subarray(2);
      if (payload.byteLength > 0) {
        try {
          this.ephemeralStore.apply(payload);
          this.emitPeersList();
        } catch (err) {
          console.error("Failed to apply incoming EphemeralStore payload:", err);
        }
      }
      return;
    }

    if (outerTag === MSG_AUTH_STATUS && subTag === 0x00) {
      let parsed: AuthStatusMessage | null = null;
      try {
        const jsonStr = new TextDecoder().decode(bytes.subarray(2));
        parsed = parseAuthStatusMessage(JSON.parse(jsonStr));
      } catch (err) {
        console.error("Failed to parse MsgAuthStatus JSON:", err);
        return;
      }
      if (!parsed) {
        console.error("Rejected malformed MsgAuthStatus payload");
        return;
      }

      const { errorCode, snapshotEpoch, restoreEpoch, reason, baselineMarkdown } = parsed;
      if (
        errorCode === "ERR_EPOCH_STALE" ||
        errorCode === "ERR_RESTORE_EPOCH" ||
        errorCode === "ERR_WRITE_REVOKED"
      ) {
        this.enterOfflineRescue({ errorCode, snapshotEpoch, restoreEpoch, reason: reason ?? null, baselineMarkdown });
        return;
      }
      const lostWriteAccess = !canRoleMutate(parsed.role) ||
        ((this.effectiveRole === "edit" || this.effectiveRole === "owner") && !parsed.canEdit);
      if (this.hasUnpushedLocalOps && lostWriteAccess) {
        this.enterOfflineRescue({ errorCode: "ERR_WRITE_REVOKED", snapshotEpoch, restoreEpoch, reason: reason ?? null });
        return;
      }
      if (parsed.errorCode === "ERR_ACCESS_REVOKED") {
        const wasRevoked = this.accessRevoked;
        this.accessRevoked = true;
        this.clearReconnectTimer();
        if (!wasRevoked) {
          this.options.callbacks.onAccessRevoked?.(parsed.reason ?? undefined);
        }
        this.options.callbacks.onStatusChange("offline");
        return;
      }

      if (!this.hydrated) {
        this.snapshotEpoch = parsed.snapshotEpoch;
        this.restoreEpoch = parsed.restoreEpoch;
      } else if (!this.awaitingSync && !errorCode && restoreEpoch > this.restoreEpoch) {
        this.restoreEpoch = restoreEpoch;
      }
      this.effectiveRole = parsed.role;
      this.actorKey = parsed.actorKey;
      this.options.mode = clampModeForRole(this.options.mode, parsed.role);

      const resolvedName = parsed.displayName ?? this.options.name;
      this.displayName = resolvedName;
      const resolvedColor =
        typeof parsed.colorIndex === "number"
          ? parsed.colorIndex
          : this.options.colorIndex;

      this.ephemeralStore.setLocalIdentityAndKey(
        parsed.ephemeralKey,
        {
          id: parsed.actorKey,
          name: resolvedName,
          colorIndex: resolvedColor,
          avatarUrl: null,
        },
        parsed.role,
        this.options.mode,
      );
      if (this.hydrated) this.schedulePersistOfflineState();
      this.options.callbacks.onAuthStatus(parsed);
      this.emitPeersList();
      return;
    }

    if (outerTag === MSG_DOC_EVENT && subTag === 0x00) {
      let event: DocEventMessage | null = null;
      try {
        const jsonStr = new TextDecoder().decode(bytes.subarray(2));
        event = parseDocEventMessage(JSON.parse(jsonStr));
      } catch (err) {
        console.error("Failed to parse MsgDocEvent JSON:", err);
        return;
      }
      if (!event) {
        return;
      }
      if (event.type === "doc.trashed") {
        this.docTrashed = true;
        this.clearReconnectTimer();
      }
      this.options.callbacks.onDocEvent?.(event);
      return;
    }
  }

  private pushMissingUpdates(): void {
    const serverVersion = this.serverSyncVersion;
    this.serverSyncVersion = null;
    if (!serverVersion || !canRoleMutate(this.effectiveRole)) return;
    if (this.ws?.readyState !== WebSocket.OPEN) return;

    let serverVv: VersionVector;
    try {
      serverVv = VersionVector.decode(serverVersion);
    } catch (err) {
      console.error("Failed to decode server VersionVector in SyncStep1:", err);
      return;
    }
    try {
      const localVv = this.doc.oplogVersion();
      const hasLocalUpdates = !serverVv.includes(localVv);
      localVv.free();
      if (!hasLocalUpdates) {
        this.hasUnpushedLocalOps = false;
        return;
      }
      const diff = this.doc.exportUpdates(serverVv);
      if (diff.byteLength > 0) this.ws.send(encodeSyncDataFrame(SYNC_STEP_2, this.snapshotEpoch, diff));
      this.hasUnpushedLocalOps = false;
    } finally {
      serverVv.free();
    }
  }

  private enterOfflineRescue(conflict: Omit<EpochConflict, "localMarkdown">): void {
    this.offlineRescue = true;
    this.clearReconnectTimer();
    const socket = this.ws;
    this.ws = null;
    socket?.close(1000, "offline rescue");
    let localMarkdown: string | null = null;
    try {
      localMarkdown = this.doc.projectMarkdown(this.doc.extractOpenSuggestions().length > 0);
    } catch (err) {
      console.warn("Unable to export offline Markdown:", err);
    }
    this.options.callbacks.onEpochConflict?.({ ...conflict, localMarkdown });
    this.options.callbacks.onStatusChange("offline");
  }

  async discardLocalStateAndResync(rebind: () => Promise<void>): Promise<void> {
    this.offlinePersistenceSuppressed = true;
    const identity = this.actorKey || this.options.name;
    try {
      if (this.options.documentId) {
        await clearOfflineDocState(this.offlineStorageKey(this.options.documentId, identity));
      }
    } catch (err) {
      console.warn("Unable to clear offline document cache:", err);
    }
    this.idbDirty = false;
    this.hasUnpushedLocalOps = false;
    this.snapshotEpoch = 0;
    this.restoreEpoch = 0;
    if (!this.destroyed) await rebind();
  }

  markDocTrashed(): void {
    this.docTrashed = true;
    this.clearReconnectTimer();
    const active = this.ws;
    this.ws = null;
    if (active) {
      active.close(1000, "document-trashed");
    }
    this.options.callbacks.onStatusChange("offline");
  }

  private importRemoteLoroBytes(loroBytes: Uint8Array): void {
    this.isImportingRemote = true;
    try {
      this.doc.import(loroBytes);
    } catch (err) {
      console.error("Failed to import remote Loro bytes:", err);
      return;
    } finally {
      this.isImportingRemote = false;
    }
    this.schedulePersistOfflineState();
  }

  setMode(mode: EditorInteractionMode): void {
    const clamped = clampModeForRole(mode, this.effectiveRole);
    this.options.mode = clamped;
    this.activeSugId = null;
    this.activeSugUpdatedAtMs = null;
    this.ephemeralStore.setMode(clamped);
  }

  setSimulateOffline(offline: boolean): void {
    if (this.simulateOffline === offline) {
      return;
    }
    this.simulateOffline = offline;
    if (offline) {
      this.clearReconnectTimer();
      const active = this.ws;
      this.ws = null;
      if (active) {
        active.close(1000, "client-simulated-offline");
      }
      // Clear remote peers from local ephemeral view while disconnected so presence reflects offline state cleanly.
      const localKey = this.ephemeralStore.getLocalKey();
      for (const key of Object.keys(this.ephemeralStore.getAllStates())) {
        if (key !== localKey) {
          this.ephemeralStore.delete(key);
        }
      }
      this.emitPeersList();
      this.options.callbacks.onStatusChange("offline");
    } else {
      this.reconnectAttempt = 0;
      this.connectWebSocket();
    }
  }

  isSimulatingOffline(): boolean {
    return this.simulateOffline;
  }

  private emitPeersList(): void {
    const all = this.ephemeralStore.getAll();
    const localKey = this.ephemeralStore.getLocalKey();
    const items: PeerPresenceItem[] = [];

    for (const [key, state] of Object.entries(all)) {
      if (this.simulateOffline && key !== localKey) {
        continue;
      }
      items.push({
        ephemeralKey: key,
        userId: state.user.id,
        name: state.user.name,
        colorIndex: state.user.colorIndex,
        role: state.role,
        mode: state.mode,
        isSelf: key === localKey,
      });
    }

    items.sort((a, b) => {
      if (a.isSelf !== b.isSelf) {
        return a.isSelf ? -1 : 1;
      }
      return a.name.localeCompare(b.name);
    });

    this.options.callbacks.onPeersChange(items);
  }

  private getOfflineDb(): Promise<IDBDatabase | null> {
    if (!this.idbPromise) {
      this.idbPromise = openOfflineDb().catch(() => null);
    }
    return this.idbPromise;
  }

  private schedulePersistOfflineState(): void {
    if (this.destroyed || this.offlinePersistenceSuppressed || offlineWritesSuppressed) {
      return;
    }
    this.idbDirty = true;
    if (this.idbPersistTimer !== null) {
      clearTimeout(this.idbPersistTimer);
    }
    this.idbPersistTimer = setTimeout(() => {
      this.idbPersistTimer = null;
      this.flushOfflineState();
    }, IDB_DEBOUNCE_MS);
  }

  private flushOfflineState(closeDbAfter = false): void {
    if (this.idbPersistTimer !== null) {
      clearTimeout(this.idbPersistTimer);
      this.idbPersistTimer = null;
    }
    const documentId = this.options.documentId;
    if (!documentId || !this.idbDirty || this.offlinePersistenceSuppressed || offlineWritesSuppressed) {
      if (closeDbAfter) {
        const pendingDb = this.idbPromise;
        this.idbPromise = null;
        if (pendingDb) {
          void pendingDb.then((db) => {
            db?.close();
          });
        }
      }
      return;
    }
    this.idbDirty = false;
    const identitySegment = this.actorKey || this.options.name;
    const key = this.offlineStorageKey(documentId, identitySegment);
    let snap: Uint8Array;
    try {
      snap = this.doc.exportSnapshot();
    } catch {
      if (closeDbAfter) {
        const pendingDb = this.idbPromise;
        this.idbPromise = null;
        if (pendingDb) {
          void pendingDb.then((db) => {
            db?.close();
          });
        }
      }
      return;
    }
    const dbPromise = this.getOfflineDb();
    const writeEpoch = offlineWriteEpoch;
    if (closeDbAfter) {
      this.idbPromise = null;
    }
    void dbPromise.then((db) => {
      if (
        !db ||
        this.offlinePersistenceSuppressed ||
        writeEpoch !== offlineWriteEpoch ||
        (!closeDbAfter && this.destroyed)
      ) {
        if (closeDbAfter) {
          db?.close();
        }
        return;
      }
      return writeSnapshotToIdb(db, key, snap).finally(() => {
        if (closeDbAfter) {
          db.close();
        }
      });
    });
  }

  private scheduleWasmInspection(): void {
    if (this.destroyed || !this.hydrated) return;
    if (this.wasmSummaryTimer !== null) clearTimeout(this.wasmSummaryTimer);
    this.wasmSummaryTimer = setTimeout(() => {
      this.wasmSummaryTimer = null;
      this.inspectWasm();
    }, WASM_INSPECTION_DEBOUNCE_MS);
  }

  private inspectWasm(): void {
    if (this.doc.getMap("doc").size === 0) return;
    try {
      const summary = this.doc.summarize();
      this.options.callbacks.onWasmSummary(true, summary, this.wasmVersion);
    } catch {
      // Ignore transient mid-initialization snapshot states.
    }
  }

  private scheduleReconnect(): void {
    if (
      this.destroyed ||
      this.simulateOffline ||
      this.docTrashed ||
      this.accessRevoked ||
      this.reconnectTimer !== null
    ) {
      return;
    }
    const baseDelay = Math.min(8000, 500 * 2 ** this.reconnectAttempt);
    const jitter = Math.floor(Math.random() * 150);
    this.reconnectAttempt += 1;
    this.reconnectTimer = setTimeout(() => {
      this.reconnectTimer = null;
      this.connectWebSocket();
    }, baseDelay + jitter);
  }

  private clearReconnectTimer(): void {
    if (this.reconnectTimer !== null) {
      clearTimeout(this.reconnectTimer);
      this.reconnectTimer = null;
    }
  }

  onSignOut(): void {
    this.accessRevoked = true;
    this.clearReconnectTimer();
    const socket = this.ws;
    this.ws = null;
    socket?.close(1000, "signed out");
    this.options.callbacks.onAccessRevoked?.("Signed out");
    this.options.callbacks.onStatusChange("offline");

    this.offlinePersistenceSuppressed = true;
    this.idbDirty = false;
    if (this.idbPersistTimer !== null) {
      clearTimeout(this.idbPersistTimer);
      this.idbPersistTimer = null;
    }
    const pendingDb = this.idbPromise;
    this.idbPromise = null;
    if (pendingDb) {
      void pendingDb.then((db) => {
        db?.close();
      });
    }
  }

  destroy(): void {
    activeCollabClients.delete(this);
    this.flushOfflineState(true);
    this.destroyed = true;
    this.clearReconnectTimer();
    if (this.wasmSummaryTimer !== null) {
      clearTimeout(this.wasmSummaryTimer);
      this.wasmSummaryTimer = null;
    }
    if (this.idbPersistTimer !== null) {
      clearTimeout(this.idbPersistTimer);
      this.idbPersistTimer = null;
    }
    if (typeof window !== "undefined") {
      window.removeEventListener("pagehide", this.handlePageHide);
    }
    this.unsubLocalDoc.unsubscribe();
    this.unsubDocSummary.unsubscribe();
    this.unsubEphemeral?.();
    this.ephemeralStore.destroy();
    this.doc.free();
    if (this.ws) {
      this.ws.close(1000, "component-unmounted");
      this.ws = null;
    }
  }
}

export type MarkdownImportMode = "edit" | "suggest";
export type DocExportFormat = "md" | "critic" | "zip";
export type MarkdownDiffStats = ReturnType<LoroDoc["applyRawMarkdownEdit"]>;

export interface UploadedAttachment {
  id: string;
  url: string;
  sha256Hex: string;
  mimeType: string;
  byteSize: number;
  originalFilename: string;
}

function docResource(docId: string, resource: string): string {
  return `/api/v1/docs/${encodeURIComponent(docId)}/${resource}`;
}

function responseRecord(raw: unknown, context: string): Record<string, unknown> {
  if (!isRecord(raw)) {
    throw new ApiClientError(502, "INVALID_RESPONSE", `Invalid ${context}`);
  }
  return raw;
}

const imageMimeTypes = new Set(["image/png", "image/jpeg", "image/webp", "image/gif"]);

export function isUploadableImage(file: Blob): boolean {
  return imageMimeTypes.has(file.type);
}

export async function uploadAttachment(docId: string, file: File): Promise<UploadedAttachment> {
  if (!isUploadableImage(file)) {
    throw new ApiClientError(415, "UNSUPPORTED_MEDIA_TYPE", "Choose a PNG, JPEG, WebP, or GIF image");
  }
  const filename = new TextEncoder().encode(file.name || "image");
  if (filename.length > 255 || /[\x00-\x1f\x7f]/u.test(file.name)) {
    throw new ApiClientError(400, "INVALID_FILENAME", "Choose an image with a valid filename");
  }

  let response: Response;
  try {
    response = await apiFetch(docResource(docId, "attachments"), {
      method: "POST",
      headers: {
        "Accept": "application/json",
        "Content-Type": file.type,
        "X-Filename": String.fromCharCode(...filename),
      },
      body: file,
    });
  } catch (error) {
    const detail = error instanceof Error ? error.message : String(error);
    throw new ApiClientError(0, "NETWORK_ERROR", `Network error: ${detail}`);
  }

  const raw: unknown = await response.json().catch(() => null);
  if (!response.ok) throw parseApiError(raw, response.status);
  const context = "attachment response";
  const data = responseRecord(raw, context);
  return {
    id: expectString(data, "id", context),
    url: expectString(data, "url", context),
    sha256Hex: expectString(data, "sha256Hex", context),
    mimeType: expectString(data, "mimeType", context),
    byteSize: expectNumber(data, "byteSize", context),
    originalFilename: expectString(data, "originalFilename", context),
  };
}

export function exportDocUrl(docId: string, format: DocExportFormat): string {
  return `${docResource(docId, "export")}?format=${format}`;
}

export async function downloadDocExport(docId: string, format: DocExportFormat): Promise<void> {
  const url = exportDocUrl(docId, format);
  if (isNativeMobile()) {
    await shareApiDownload(url, format === "zip" ? "document.zip" : "document.md");
    return;
  }
  const link = document.createElement("a");
  link.href = url;
  link.download = "";
  link.click();
}

export function importMarkdownRevision(
  docId: string,
  markdown: string,
  mode: MarkdownImportMode,
): Promise<MarkdownDiffStats> {
  return requestEnvelope(docResource(docId, "import-markdown"), {
    method: "POST",
    body: JSON.stringify({ markdown, mode }),
  }, (raw) => {
    const context = "Markdown import response";
    const stats = responseRecord(raw, context);
    return {
      blocksUnchanged: expectNumber(stats, "blocksUnchanged", context),
      blocksModified: expectNumber(stats, "blocksModified", context),
      blocksInserted: expectNumber(stats, "blocksInserted", context),
      blocksDeleted: expectNumber(stats, "blocksDeleted", context),
      supersededSuggestionIds: expectStringArray(stats, "supersededSuggestionIds", context),
    };
  });
}

export type VersionKind = "auto" | "manual" | "approval" | "restore" | "import";
export type ReviewStatus = Exclude<DocStatusFilter, "all" | "trash">;
const REVIEW_STATUSES: readonly ReviewStatus[] = [
  "draft", "in_review", "approved", "approved_outdated", "changes_requested",
];
export type ApprovalDecision = "approved" | "changes_requested";

export interface VersionAuthor {
  blockIndex: number | null;
  blockId: string | null;
  actorKey: string;
  name: string;
  colorIndex: number;
}

export interface VersionSummary {
  id: string;
  versionNum: number;
  label: string | null;
  kind: VersionKind;
  snapshotEpoch: number;
  createdByAgentName: string | null;
  authorsSummary: VersionAuthor[];
  createdBy: string | null;
  createdAt: string;
}

export interface VersionNode {
  type: string;
  attrs?: Record<string, unknown>;
  content?: VersionNode[];
  text?: string;
  marks?: { type: string; attrs?: Record<string, unknown> }[];
}

export interface VersionDetail extends VersionSummary {
  pmJson: VersionNode;
  markdown: string;
}

export interface DiffAuthor {
  blockIndex: number;
  side: "old" | "new";
  authorId: string;
  authorName: string;
}

export interface DiffSegment {
  op: "equal" | "insert" | "delete";
  text: string;
  author: DiffAuthor | null;
}

export interface DiffBlock {
  oldIndex: number | null;
  newIndex: number | null;
  oldBlock: VersionNode | null;
  newBlock: VersionNode | null;
  segments: DiffSegment[];
  typeChanged: boolean;
  attrsChanged: boolean;
}

export interface ApprovalReviewer {
  id: string;
  reviewerId: string;
  reviewerName: string;
  decidedByTokenId: string | null;
  colorIndex: number;
  requestedBy: string;
  status: "pending" | ApprovalDecision;
  versionId: string | null;
  note: string | null;
  requestedAt: string;
  decidedAt: string | null;
}

export type ApprovalFreshness = { status: "fresh" } | { status: "outdated"; editCount: number };

export interface ApprovalReport {
  reviewers: ApprovalReviewer[];
  reviewStatus: ReviewStatus;
  freshness: ApprovalFreshness | null;
}

function parseList<T>(raw: unknown, context: string, parseItem: (raw: unknown) => T): T[] {
  if (!Array.isArray(raw)) {
    throw new ApiClientError(502, "INVALID_RESPONSE", `Invalid ${context}: expected an array`);
  }
  return raw.map(parseItem);
}

function expectChoice<const T extends string>(
  data: Record<string, unknown>,
  field: string,
  context: string,
  choices: readonly T[],
): T {
  const value = choices.find((choice) => choice === data[field]);
  if (value === undefined) {
    throw new ApiClientError(502, "INVALID_RESPONSE", `Invalid ${context}: unexpected '${field}'`);
  }
  return value;
}

function parseVersionAuthor(raw: unknown): VersionAuthor {
  const context = "version author";
  const data = responseRecord(raw, context);
  return {
    blockIndex: expectNullableNumber(data, "blockIndex", context),
    blockId: expectNullableString(data, "blockId", context),
    actorKey: expectString(data, "actorKey", context),
    name: expectString(data, "name", context),
    colorIndex: expectNumber(data, "colorIndex", context),
  };
}

function parseVersionSummary(raw: unknown): VersionSummary {
  const context = "version summary";
  const data = responseRecord(raw, context);
  return {
    id: expectString(data, "id", context),
    versionNum: expectNumber(data, "versionNum", context),
    label: expectNullableString(data, "label", context),
    kind: expectChoice(data, "kind", context, ["auto", "manual", "approval", "restore", "import"]),
    snapshotEpoch: expectNumber(data, "snapshotEpoch", context),
    createdByAgentName: data["createdByAgentName"] === undefined ? null : expectNullableString(data, "createdByAgentName", context),
    authorsSummary: parseList(data["authorsSummary"], "version authors", parseVersionAuthor),
    createdBy: expectNullableString(data, "createdBy", context),
    createdAt: expectString(data, "createdAt", context),
  };
}

function parseVersionNode(raw: unknown): VersionNode {
  const context = "ProseMirror node";
  const data = responseRecord(raw, context);
  const node: VersionNode = { type: expectString(data, "type", context) };
  if (data["attrs"] != null) node.attrs = responseRecord(data["attrs"], "node attributes");
  if (data["text"] != null) node.text = expectString(data, "text", context);
  if (data["content"] != null) node.content = parseList(data["content"], "node content", parseVersionNode);
  if (data["marks"] != null) {
    node.marks = parseList(data["marks"], "node marks", (raw) => {
      const mark = responseRecord(raw, "node mark");
      return {
        type: expectString(mark, "type", "node mark"),
        ...(mark["attrs"] == null ? {} : { attrs: responseRecord(mark["attrs"], "mark attributes") }),
      };
    });
  }
  return node;
}

function parseVersionDetail(raw: unknown): VersionDetail {
  const context = "version detail";
  const data = responseRecord(raw, context);
  return {
    ...parseVersionSummary(data),
    pmJson: parseVersionNode(data["pmJson"]),
    markdown: expectString(data, "markdown", context),
  };
}

function parseDiffAuthor(raw: unknown): DiffAuthor {
  const context = "diff author";
  const data = responseRecord(raw, context);
  return {
    blockIndex: expectNumber(data, "blockIndex", context),
    side: expectChoice(data, "side", context, ["old", "new"]),
    authorId: expectString(data, "authorId", context),
    authorName: expectString(data, "authorName", context),
  };
}

function parseDiffSegment(raw: unknown): DiffSegment {
  const context = "diff segment";
  const data = responseRecord(raw, context);
  return {
    op: expectChoice(data, "op", context, ["equal", "insert", "delete"]),
    text: expectString(data, "text", context),
    author: data["author"] === null ? null : parseDiffAuthor(data["author"]),
  };
}

function parseDiff(raw: unknown): DiffBlock[] {
  const context = "diff block";
  return parseList(raw, "version diff", (raw) => {
    const data = responseRecord(raw, context);
    return {
      oldIndex: expectNullableNumber(data, "oldIndex", context),
      newIndex: expectNullableNumber(data, "newIndex", context),
      oldBlock: data["oldBlock"] === null ? null : parseVersionNode(data["oldBlock"]),
      newBlock: data["newBlock"] === null ? null : parseVersionNode(data["newBlock"]),
      segments: parseList(data["segments"], "diff segments", parseDiffSegment),
      typeChanged: expectBoolean(data, "typeChanged", context),
      attrsChanged: expectBoolean(data, "attrsChanged", context),
    };
  });
}

function parseReviewer(raw: unknown): ApprovalReviewer {
  const context = "approval reviewer";
  const data = responseRecord(raw, context);
  return {
    id: expectString(data, "id", context),
    reviewerId: expectString(data, "reviewerId", context),
    decidedByTokenId: data["decidedByTokenId"] === undefined ? null : expectNullableString(data, "decidedByTokenId", context),
    reviewerName: expectString(data, "reviewerName", context),
    colorIndex: expectNumber(data, "colorIndex", context),
    requestedBy: expectString(data, "requestedBy", context),
    status: expectChoice(data, "status", context, ["pending", "approved", "changes_requested"]),
    versionId: expectNullableString(data, "versionId", context),
    note: expectNullableString(data, "note", context),
    requestedAt: expectString(data, "requestedAt", context),
    decidedAt: expectNullableString(data, "decidedAt", context),
  };
}

function parseApprovalFreshness(raw: unknown): ApprovalFreshness | null {
  if (raw === null) return null;
  const context = "approval freshness";
  const freshness = responseRecord(raw, context);
  const status = expectChoice(freshness, "status", context, ["fresh", "outdated"]);
  return status === "fresh" ? { status } : { status, editCount: expectNumber(freshness, "editCount", context) };
}

function parseApprovalReport(raw: unknown): ApprovalReport {
  const context = "approval report";
  const data = responseRecord(raw, context);
  return {
    reviewers: parseList(data["reviewers"], "approval reviewers", parseReviewer),
    reviewStatus: expectChoice(data, "reviewStatus", context, REVIEW_STATUSES),
    freshness: parseApprovalFreshness(data["freshness"]),
  };
}

export function listVersions(docId: string, before?: number): Promise<VersionSummary[]> {
  const query = before === undefined ? "" : `?before=${encodeURIComponent(before)}`;
  return requestEnvelope(docResource(docId, `versions${query}`), { method: "GET" },
    (raw) => parseList(raw, "version list", parseVersionSummary));
}

export function createVersion(docId: string, label: string): Promise<VersionSummary> {
  return requestEnvelope(docResource(docId, "versions"), {
    method: "POST", body: JSON.stringify({ label }),
  }, parseVersionSummary);
}

export function getVersion(docId: string, versionId: string): Promise<VersionDetail> {
  return requestEnvelope(docResource(docId, `versions/${encodeURIComponent(versionId)}`),
    { method: "GET" }, parseVersionDetail);
}

export function getVersionDiff(docId: string, versionId: string, compareTo = "current"): Promise<DiffBlock[]> {
  const path = `versions/${encodeURIComponent(versionId)}/diff?compareTo=${encodeURIComponent(compareTo)}`;
  return requestEnvelope(docResource(docId, path), { method: "GET" }, parseDiff);
}

export function restoreVersion(docId: string, versionId: string): Promise<VersionSummary> {
  return requestEnvelope(docResource(docId, `versions/${encodeURIComponent(versionId)}/restore`),
    { method: "POST" }, parseVersionSummary);
}

export interface RequestDocReviewInput {
  reviewerIds?: string[];
  teamIds?: string[];
}

export function requestDocReview(docId: string, input: RequestDocReviewInput): Promise<ApprovalReport> {
  return requestEnvelope(docResource(docId, "review-request"), {
    method: "POST", body: JSON.stringify(input),
  }, parseApprovalReport);
}

export function submitApproval(docId: string, status: ApprovalDecision, note?: string): Promise<ApprovalReport> {
  return requestEnvelope(docResource(docId, "approvals"), {
    method: "POST", body: JSON.stringify({ status, note }),
  }, parseApprovalReport);
}

export function listApprovals(docId: string): Promise<ApprovalReport> {
  return requestEnvelope(docResource(docId, "approvals"), { method: "GET" }, parseApprovalReport);
}

export function getApprovalDiff(docId: string): Promise<DiffBlock[]> {
  return requestEnvelope(docResource(docId, "approvals/diff"), { method: "GET" }, parseDiff);
}

type TeamRole = "member" | "lead";

interface TeamChip {
  id: string;
  slug: string;
  name: string;
  colorIndex: number;
}

export interface TeamSummary extends TeamChip {
  description: string;
  oidcGroupName: string | null;
  memberCount: number;
  isMember: boolean;
  teamRole: TeamRole | null;
  createdAt: string;
}

export interface TeamMemberRecord {
  teamId: string;
  userId: string;
  email: string;
  displayName: string;
  avatarUrl: string | null;
  colorIndex: number;
  role: TeamRole;
  source: "manual" | "oidc";
  createdAt: string;
}

export interface TeamDetail extends TeamSummary {
  members: TeamMemberRecord[];
}

export interface DocTeamGrantRecord {
  docId: string;
  teamId: string;
  teamSlug: string;
  teamName: string;
  colorIndex: number;
  memberCount: number;
  role: ShareLinkRole;
  createdAt: string;
}

export interface AdminOverview extends Pick<AuthMeResponse, "oidcEnabled" | "oidcDisplayName" | "localAuthEnabled" | "devOpenAccess"> {
  userCount: number;
  activeSessionCount: number;
  docCount: number;
  teamCount: number;
  oidcGroupsClaim: string | null;
  oidcAdminGroups: string[];
  oidcSyncGroupsToTeams: boolean;
  dbBackend: HealthInfo["db"];
  mcpEndpointUrl: string;
}

export type ApiTokenRoleCeiling = "view" | "comment" | "suggest" | "edit" | "owner";
export type ApiTokenScopeType = "all" | "team" | "doc";

export interface ApiTokenRecord {
  id: string;
  userId: string;
  name: string;
  tokenPrefix: string;
  roleCeiling: ApiTokenRoleCeiling;
  scopeType: ApiTokenScopeType;
  scopeTeamId: string | null;
  scopeTeamName: string | null;
  scopeDocId: string | null;
  scopeDocTitle: string | null;
  allowAdmin: boolean;
  expiresAt: string | null;
  lastUsedAt: string | null;
  createdAt: string;
  revokedAt: string | null;
}

export type AdminApiTokenRecord = ApiTokenRecord & {
  userEmail: string;
  userDisplayName: string;
};

export interface CreateApiTokenInput {
  name: string;
  roleCeiling: ApiTokenRoleCeiling;
  scopeType?: ApiTokenScopeType;
  scopeTeamId?: string | null;
  scopeDocId?: string | null;
  allowAdmin?: boolean;
  expiresInDays?: number | null;
}

export interface CreatedApiTokenResponse {
  token: ApiTokenRecord;
  rawToken: string;
  mcpEndpointUrl: string;
}

export interface ApiTokenListResponse {
  items: ApiTokenRecord[];
  mcpEndpointUrl: string;
}

export interface AdminApiTokenListResponse {
  items: AdminApiTokenRecord[];
  mcpEndpointUrl: string;
}

export interface AdminUserRecord extends UserRecord {
  authMethod: "oidc" | "local" | "both";
  activeSessionCount: number;
  createdAt: string;
  lastSeenAt: string | null;
  teams: TeamChip[];
}

interface AdminUserPage {
  items: AdminUserRecord[];
  total: number;
}

export interface AdminTeamInput {
  name: string;
  description?: string;
  colorIndex?: number;
  oidcGroupName?: string | null;
}

interface PageParams {
  limit?: number;
  offset?: number;
}

interface AdminAuditFilters {
  docId?: string;
  actorUserId?: string;
  action?: string;
}

function parseTeamChip(data: Record<string, unknown>, context: string): TeamChip {
  return {
    id: expectString(data, "id", context),
    slug: expectString(data, "slug", context),
    name: expectString(data, "name", context),
    colorIndex: expectNumber(data, "colorIndex", context),
  };
}

function parseTeamSummary(raw: unknown): TeamSummary {
  const context = "team";
  const data = responseRecord(raw, context);
  return {
    ...parseTeamChip(data, context),
    description: expectString(data, "description", context),
    oidcGroupName: expectNullableString(data, "oidcGroupName", context),
    memberCount: expectNumber(data, "memberCount", context),
    isMember: expectBoolean(data, "isMember", context),
    teamRole: data["teamRole"] === null ? null : expectChoice(data, "teamRole", context, ["member", "lead"]),
    createdAt: expectString(data, "createdAt", context),
  };
}

function parseTeamMember(raw: unknown): TeamMemberRecord {
  const context = "team member";
  const data = responseRecord(raw, context);
  return {
    teamId: expectString(data, "teamId", context),
    userId: expectString(data, "userId", context),
    email: expectString(data, "email", context),
    displayName: expectString(data, "displayName", context),
    avatarUrl: expectNullableString(data, "avatarUrl", context),
    colorIndex: expectNumber(data, "colorIndex", context),
    role: expectChoice(data, "role", context, ["member", "lead"]),
    source: expectChoice(data, "source", context, ["manual", "oidc"]),
    createdAt: expectString(data, "createdAt", context),
  };
}

function parseTeamDetail(raw: unknown): TeamDetail {
  const data = responseRecord(raw, "team detail");
  return {
    ...parseTeamSummary(data),
    members: parseList(data["members"], "team members", parseTeamMember),
  };
}

function parseDocTeamGrant(raw: unknown): DocTeamGrantRecord {
  const context = "team grant";
  const data = responseRecord(raw, context);
  return {
    docId: expectString(data, "docId", context),
    teamId: expectString(data, "teamId", context),
    teamSlug: expectString(data, "teamSlug", context),
    teamName: expectString(data, "teamName", context),
    colorIndex: expectNumber(data, "colorIndex", context),
    memberCount: expectNumber(data, "memberCount", context),
    role: parseShareLinkRoleField(data, "role", context),
    createdAt: expectString(data, "createdAt", context),
  };
}

function parseAdminOverview(raw: unknown): AdminOverview {
  const context = "admin overview";
  const data = responseRecord(raw, context);
  return {
    userCount: expectNumber(data, "userCount", context),
    activeSessionCount: expectNumber(data, "activeSessionCount", context),
    docCount: expectNumber(data, "docCount", context),
    teamCount: expectNumber(data, "teamCount", context),
    oidcEnabled: expectBoolean(data, "oidcEnabled", context),
    oidcDisplayName: expectNullableString(data, "oidcDisplayName", context),
    oidcGroupsClaim: expectNullableString(data, "oidcGroupsClaim", context),
    oidcAdminGroups: expectStringArray(data, "oidcAdminGroups", context),
    oidcSyncGroupsToTeams: expectBoolean(data, "oidcSyncGroupsToTeams", context),
    localAuthEnabled: expectBoolean(data, "localAuthEnabled", context),
    devOpenAccess: expectBoolean(data, "devOpenAccess", context),
    dbBackend: expectChoice(data, "dbBackend", context, ["sqlite", "postgres"]),
    mcpEndpointUrl: expectString(data, "mcpEndpointUrl", context),
  };
}

function parseApiToken(raw: unknown): ApiTokenRecord {
  const context = "API token";
  const data = responseRecord(raw, context);
  return {
    id: expectString(data, "id", context),
    userId: expectString(data, "userId", context),
    name: expectString(data, "name", context),
    tokenPrefix: expectString(data, "tokenPrefix", context),
    roleCeiling: expectChoice(data, "roleCeiling", context, ["view", "comment", "suggest", "edit", "owner"]),
    scopeType: expectChoice(data, "scopeType", context, ["all", "team", "doc"]),
    scopeTeamId: expectNullableString(data, "scopeTeamId", context),
    scopeTeamName: expectNullableString(data, "scopeTeamName", context),
    scopeDocId: expectNullableString(data, "scopeDocId", context),
    scopeDocTitle: expectNullableString(data, "scopeDocTitle", context),
    allowAdmin: expectBoolean(data, "allowAdmin", context),
    expiresAt: expectNullableString(data, "expiresAt", context),
    lastUsedAt: expectNullableString(data, "lastUsedAt", context),
    createdAt: expectString(data, "createdAt", context),
    revokedAt: expectNullableString(data, "revokedAt", context),
  };
}

function parseAdminApiToken(raw: unknown): AdminApiTokenRecord {
  const context = "admin API token";
  const data = responseRecord(raw, context);
  return {
    ...parseApiToken(data),
    userEmail: expectString(data, "userEmail", context),
    userDisplayName: expectString(data, "userDisplayName", context),
  };
}

function parseApiTokenList<T extends ApiTokenRecord>(raw: unknown, parseItem: (raw: unknown) => T) {
  const context = "API token list";
  const data = responseRecord(raw, context);
  return {
    items: parseList(data["items"], context, parseItem),
    mcpEndpointUrl: expectString(data, "mcpEndpointUrl", context),
  };
}

function parseApiTokenRevocation(raw: unknown): { revoked: boolean } {
  const context = "API token revocation";
  return { revoked: expectBoolean(responseRecord(raw, context), "revoked", context) };
}

function parseAdminUser(raw: unknown): AdminUserRecord {
  const context = "admin user";
  const data = responseRecord(raw, context);
  return {
    ...parseUserRecord(data),
    authMethod: expectChoice(data, "authMethod", context, ["oidc", "local", "both"]),
    activeSessionCount: expectNumber(data, "activeSessionCount", context),
    createdAt: expectString(data, "createdAt", context),
    lastSeenAt: expectNullableString(data, "lastSeenAt", context),
    teams: parseList(data["teams"], "user teams", (team) =>
      parseTeamChip(responseRecord(team, "user team"), "user team")),
  };
}

function withQuery(path: string, params: Record<string, string | number | undefined>): string {
  const query = new URLSearchParams();
  for (const [key, value] of Object.entries(params)) {
    if (typeof value === "number") query.set(key, String(value));
    else if (value?.trim()) query.set(key, value.trim());
  }
  return query.size ? `${path}?${query}` : path;
}

const teamsPath = "/api/v1/teams";
const adminPath = "/api/v1/admin";
const tokensPath = "/api/v1/tokens";
const adminTokensPath = `${adminPath}/tokens`;

export function listApiTokens(): Promise<ApiTokenListResponse> {
  return requestEnvelope(tokensPath, { method: "GET" }, (raw) => parseApiTokenList(raw, parseApiToken));
}

export function createApiToken(input: CreateApiTokenInput): Promise<CreatedApiTokenResponse> {
  return requestEnvelope(tokensPath, { method: "POST", body: JSON.stringify(input) }, (raw) => {
    const context = "created API token";
    const data = responseRecord(raw, context);
    return {
      token: parseApiToken(data["token"]),
      rawToken: expectString(data, "rawToken", context),
      mcpEndpointUrl: expectString(data, "mcpEndpointUrl", context),
    };
  });
}

export function revokeApiToken(tokenId: string): Promise<{ revoked: boolean }> {
  return requestEnvelope(`${tokensPath}/${encodeURIComponent(tokenId)}`, { method: "DELETE" }, parseApiTokenRevocation);
}

export function listAdminApiTokens(params?: { userId?: string; includeRevoked?: boolean }): Promise<AdminApiTokenListResponse> {
  const url = withQuery(adminTokensPath, {
    userId: params?.userId,
    includeRevoked: params?.includeRevoked?.toString(),
  });
  return requestEnvelope(url, { method: "GET" }, (raw) => parseApiTokenList(raw, parseAdminApiToken));
}

export function revokeAdminApiToken(tokenId: string): Promise<{ revoked: boolean }> {
  return requestEnvelope(`${adminTokensPath}/${encodeURIComponent(tokenId)}`, { method: "DELETE" }, parseApiTokenRevocation);
}

function parseTeamList(raw: unknown): TeamSummary[] {
  return parseList(responseRecord(raw, "team list")["items"], "teams", parseTeamSummary);
}

export function listTeams(params?: { q?: string; scope?: "mine" | "all" }): Promise<TeamSummary[]> {
  return requestEnvelope(withQuery(teamsPath, { ...params }), { method: "GET" }, parseTeamList);
}

export function getTeam(teamId: string): Promise<TeamDetail> {
  return requestEnvelope(`${teamsPath}/${encodeURIComponent(teamId)}`, { method: "GET" }, parseTeamDetail);
}

function docTeamsPath(docId: string, teamId?: string): string {
  return docResource(docId, teamId ? `teams/${encodeURIComponent(teamId)}` : "teams");
}

export function listDocTeams(docId: string): Promise<DocTeamGrantRecord[]> {
  return requestEnvelope(docTeamsPath(docId), { method: "GET" },
    (raw) => parseList(responseRecord(raw, "team grant list")["items"], "team grants", parseDocTeamGrant));
}

export function addDocTeam(docId: string, input: { teamId: string; role: ShareLinkRole; ifMissing?: boolean }): Promise<DocTeamGrantRecord> {
  return requestEnvelope(docTeamsPath(docId), { method: "POST", body: JSON.stringify(input) }, parseDocTeamGrant);
}

export function updateDocTeamRole(docId: string, teamId: string, role: ShareLinkRole): Promise<DocTeamGrantRecord> {
  return requestEnvelope(docTeamsPath(docId, teamId), { method: "PATCH", body: JSON.stringify({ role }) }, parseDocTeamGrant);
}

export function removeDocTeam(docId: string, teamId: string): Promise<void> {
  return requestEnvelope(docTeamsPath(docId, teamId), { method: "DELETE" }, () => undefined);
}

export function fetchAdminOverview(): Promise<AdminOverview> {
  return requestEnvelope(`${adminPath}/overview`, { method: "GET" }, parseAdminOverview);
}

export function listAdminUsers(params?: PageParams & { q?: string }): Promise<AdminUserPage> {
  return requestEnvelope(withQuery(`${adminPath}/users`, { ...params }), { method: "GET" }, (raw) => {
    const data = responseRecord(raw, "admin user page");
    return {
      items: parseList(data["items"], "admin users", parseAdminUser),
      total: expectNumber(data, "total", "admin user page"),
    };
  });
}

function adminUserPath(userId: string): string {
  return `${adminPath}/users/${encodeURIComponent(userId)}`;
}

export function updateAdminUser(userId: string, input: { isInstanceAdmin: boolean }): Promise<AdminUserRecord> {
  return requestEnvelope(adminUserPath(userId), { method: "PATCH", body: JSON.stringify(input) }, parseAdminUser);
}

export function revokeAdminUserSessions(userId: string): Promise<number> {
  return requestEnvelope(`${adminUserPath(userId)}/revoke-sessions`, { method: "POST" }, (raw) => {
    const context = "revoked sessions";
    return expectNumber(responseRecord(raw, context), "revokedSessions", context);
  });
}

function adminTeamPath(teamId: string): string {
  return `${adminPath}/teams/${encodeURIComponent(teamId)}`;
}

export function createAdminTeam(input: AdminTeamInput & { slug?: string }): Promise<TeamDetail> {
  return requestEnvelope(`${adminPath}/teams`, { method: "POST", body: JSON.stringify(input) }, parseTeamDetail);
}

export function updateAdminTeam(teamId: string, input: Partial<AdminTeamInput>): Promise<TeamDetail> {
  return requestEnvelope(adminTeamPath(teamId), { method: "PATCH", body: JSON.stringify(input) }, parseTeamDetail);
}

export function deleteAdminTeam(teamId: string): Promise<void> {
  return requestEnvelope(adminTeamPath(teamId), { method: "DELETE" }, () => undefined);
}

export function addAdminTeamMember(teamId: string, input: { userId: string; role?: TeamRole }): Promise<TeamMemberRecord> {
  return requestEnvelope(`${adminTeamPath(teamId)}/members`, { method: "POST", body: JSON.stringify(input) }, parseTeamMember);
}

export function removeAdminTeamMember(teamId: string, userId: string): Promise<void> {
  return requestEnvelope(`${adminTeamPath(teamId)}/members/${encodeURIComponent(userId)}`, { method: "DELETE" }, () => undefined);
}

function adminAuditUrl(params?: AdminAuditFilters & PageParams & { format?: "jsonl" | "csv" }): string {
  return withQuery(`${adminPath}/audit-logs`, {
    docId: params?.docId,
    actorUserId: params?.actorUserId,
    action: params?.action,
    limit: params?.limit,
    offset: params?.offset,
    format: params?.format,
  });
}

export function listAdminAuditLogs(params?: AdminAuditFilters & PageParams): Promise<AuditLogPage> {
  return requestEnvelope(adminAuditUrl(params), { method: "GET" }, parseAuditLogPage);
}

export function adminAuditExportUrl(format: "jsonl" | "csv", filters?: AdminAuditFilters): string {
  return adminAuditUrl({ ...filters, limit: 1000, format });
}

export const notificationKinds = [
  "mention", "comment_reply", "review_requested", "doc_approved", "agent_suggestion",
] as const;
export const webhookFormats = ["generic", "slack", "discord"] as const;

export type NotificationKind = (typeof notificationKinds)[number];
export type WebhookFormat = (typeof webhookFormats)[number];

export interface NotificationItem {
  id: string;
  kind: NotificationKind;
  docId: string | null;
  docSlug: string;
  docTitle: string;
  actorName: string;
  actorTokenId: string | null;
  targetType: string;
  targetId: string;
  excerpt: string;
  readAt: string | null;
  createdAt: string;
}

export interface WebhookItem {
  id: string;
  name: string;
  url: string;
  format: WebhookFormat;
  events: NotificationKind[];
  enabled: boolean;
  lastStatusCode: number | null;
  lastError: string | null;
  lastDeliveredAt: string | null;
  createdAt: string;
  updatedAt: string;
}

type AdminWebhookInput = Pick<WebhookItem, "name" | "url" | "format" | "events"> & { enabled?: boolean };

const notificationsPath = "/api/v1/notifications";
export const notificationsStreamUrl = `${notificationsPath}/stream`;
const webhooksPath = `${adminPath}/webhooks`;

function expectCount(data: Record<string, unknown>, field: string, context: string): number {
  const value = expectNumber(data, field, context);
  if (!Number.isSafeInteger(value) || value < 0) {
    throw new ApiClientError(502, "INVALID_RESPONSE", `Invalid ${context}: expected nonnegative integer for '${field}'`);
  }
  return value;
}

function parseNotificationItem(raw: unknown): NotificationItem {
  const context = "notification";
  const data = responseRecord(raw, context);
  return {
    id: expectString(data, "id", context),
    kind: expectChoice(data, "kind", context, notificationKinds),
    docId: expectNullableString(data, "docId", context),
    docSlug: expectString(data, "docSlug", context),
    docTitle: expectString(data, "docTitle", context),
    actorTokenId: data["actorTokenId"] === undefined ? null : expectNullableString(data, "actorTokenId", context),
    actorName: expectString(data, "actorName", context),
    targetType: expectString(data, "targetType", context),
    targetId: expectString(data, "targetId", context),
    excerpt: expectString(data, "excerpt", context),
    readAt: expectNullableString(data, "readAt", context),
    createdAt: expectString(data, "createdAt", context),
  };
}

function parseWebhookItem(raw: unknown): WebhookItem {
  const context = "webhook";
  const data = responseRecord(raw, context);
  return {
    id: expectString(data, "id", context),
    name: expectString(data, "name", context),
    url: expectString(data, "url", context),
    format: expectChoice(data, "format", context, webhookFormats),
    events: parseList(data["events"], "webhook events", (event) =>
      expectChoice({ event }, "event", context, notificationKinds)),
    enabled: expectBoolean(data, "enabled", context),
    lastStatusCode: expectNullableNumber(data, "lastStatusCode", context),
    lastError: expectNullableString(data, "lastError", context),
    lastDeliveredAt: expectNullableString(data, "lastDeliveredAt", context),
    createdAt: expectString(data, "createdAt", context),
    updatedAt: expectString(data, "updatedAt", context),
  };
}

export function listNotifications(params?: { unreadOnly?: boolean; limit?: number; offset?: number }) {
  const path = withQuery(notificationsPath, {
    unreadOnly: params?.unreadOnly?.toString(),
    limit: params?.limit,
    offset: params?.offset,
  });
  return requestEnvelope(path, { method: "GET" }, (raw) => {
    const context = "notification page";
    const data = responseRecord(raw, context);
    return {
      items: parseList(data["items"], "notifications", parseNotificationItem),
      unreadCount: expectCount(data, "unreadCount", context),
      total: expectCount(data, "total", context),
    };
  });
}

export function fetchUnreadNotificationCount() {
  return requestEnvelope(`${notificationsPath}/unread-count`, { method: "GET" }, (raw) => {
    const context = "notification count";
    const data = responseRecord(raw, context);
    return { unreadCount: expectCount(data, "unreadCount", context) };
  });
}

export function markNotificationRead(id: string) {
  return requestEnvelope(`${notificationsPath}/${encodeURIComponent(id)}/read`, { method: "POST" }, (raw) => {
    const context = "read notification";
    const data = responseRecord(raw, context);
    return {
      id: expectString(data, "id", context),
      readAt: expectString(data, "readAt", context),
      unreadCount: expectCount(data, "unreadCount", context),
    };
  });
}

export function markAllNotificationsRead() {
  return requestEnvelope(`${notificationsPath}/read-all`, { method: "POST" }, (raw) => {
    const context = "read notifications";
    const data = responseRecord(raw, context);
    return {
      markedCount: expectCount(data, "markedCount", context),
      unreadCount: expectCount(data, "unreadCount", context),
    };
  });
}

export function listAdminWebhooks() {
  return requestEnvelope(webhooksPath, { method: "GET" }, (raw) => {
    const context = "admin webhooks";
    const data = responseRecord(raw, context);
    return {
      items: parseList(data["items"], "webhooks", parseWebhookItem),
      smtpEnabled: expectBoolean(data, "smtpEnabled", context),
    };
  });
}

export function createAdminWebhook(input: AdminWebhookInput) {
  return requestEnvelope(webhooksPath, { method: "POST", body: JSON.stringify(input) }, (raw) => {
    const context = "created webhook";
    const data = responseRecord(raw, context);
    return {
      webhook: parseWebhookItem(data["webhook"]),
      signingSecret: expectString(data, "signingSecret", context),
    };
  });
}

export function updateAdminWebhook(id: string, input: Partial<AdminWebhookInput>) {
  const path = `${webhooksPath}/${encodeURIComponent(id)}`;
  return requestEnvelope(path, { method: "PATCH", body: JSON.stringify(input) }, (raw) => {
    const data = responseRecord(raw, "updated webhook");
    return { webhook: parseWebhookItem(data["webhook"]) };
  });
}

export function deleteAdminWebhook(id: string): Promise<{ deleted: true }> {
  const path = `${webhooksPath}/${encodeURIComponent(id)}`;
  return requestEnvelope(path, { method: "DELETE" }, (raw) => {
    const context = "deleted webhook";
    const data = responseRecord(raw, context);
    if (data["deleted"] !== true) {
      throw new ApiClientError(502, "INVALID_RESPONSE", "Invalid deleted webhook: expected 'deleted' to be true");
    }
    return { deleted: true };
  });
}

export function testAdminWebhook(id: string) {
  const path = `${webhooksPath}/${encodeURIComponent(id)}/test`;
  return requestEnvelope(path, { method: "POST" }, (raw) => {
    const context = "webhook test";
    const data = responseRecord(raw, context);
    return {
      ok: expectBoolean(data, "ok", context),
      statusCode: expectNullableNumber(data, "statusCode", context),
      error: expectNullableString(data, "error", context),
      webhook: parseWebhookItem(data["webhook"]),
    };
  });
}

export interface Folder {
  id: string;
  name: string;
  parentId: string | null;
  teamId: string | null;
  ownerId: string | null;
}

function parseFolder(raw: unknown): Folder {
  const data = responseRecord(raw, "folder");
  return {
    id: expectString(data, "id", "folder"),
    name: expectString(data, "name", "folder"),
    parentId: expectNullableString(data, "parentId", "folder"),
    teamId: expectNullableString(data, "teamId", "folder"),
    ownerId: expectNullableString(data, "ownerId", "folder"),
  };
}

function parseFolderList(raw: unknown): Folder[] {
  return parseList(responseRecord(raw, "folders").items, "folders", parseFolder);
}

export function listFolders(teamId?: string) {
  return requestEnvelope(withQuery("/api/v1/folders", { teamId }), {}, parseFolderList);
}

export function createFolder(input: Pick<Folder, "name" | "teamId" | "parentId">) {
  return requestEnvelope("/api/v1/folders", { method: "POST", body: JSON.stringify(input) }, parseFolder);
}

export function updateFolder(id: string, patch: Partial<Pick<Folder, "name" | "parentId">>) {
  return requestEnvelope(`/api/v1/folders/${encodeURIComponent(id)}`, { method: "PATCH", body: JSON.stringify(patch) }, parseFolder);
}

export function deleteFolder(id: string) {
  return requestEnvelope(`/api/v1/folders/${encodeURIComponent(id)}`, { method: "DELETE" }, raw =>
    expectBoolean(responseRecord(raw, "folder deletion"), "deleted", "folder deletion"));
}

export function listBacklinks(docId: string) {
  return requestEnvelope(docResource(docId, "backlinks"), {}, raw =>
    parseList(responseRecord(raw, "backlinks").items, "backlinks", entry => {
      const item = responseRecord(entry, "backlink");
      return {
        slug: expectString(item, "slug", "backlink"),
        title: expectString(item, "title", "backlink"),
        teamName: expectNullableString(item, "teamName", "backlink"),
      };
    }));
}
