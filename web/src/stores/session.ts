import { useAuthStore } from "./auth";
import type { WasmDocSummary } from "loro-prosemirror/wasm";
import type { DocRole, EditorInteractionMode } from "loro-prosemirror";
import { defineStore } from "pinia";
import { computed, ref } from "vue";
import { syncNativeTheme } from "../mobile/native";
import type { DocRecord } from "../api/client";

const THEME_STORAGE_KEY = "paraph:theme";

function loadInitialTheme(): "light" | "dark" {
  try {
    const stored = window.localStorage.getItem(THEME_STORAGE_KEY);
    if (stored === "light" || stored === "dark") {
      return stored;
    }
  } catch {
    // Ignore storage unavailability in restricted contexts.
  }
  return "light";
}

function applyThemeToDocument(next: "light" | "dark"): void {
  if (typeof document !== "undefined") {
    document.documentElement.setAttribute("data-theme", next);
  }
  try {
    window.localStorage.setItem(THEME_STORAGE_KEY, next);
  } catch {
    // Ignore storage unavailability.
  }
}

export type ConnectionStatus =
  | "connecting"
  | "connected"
  | "offline"
  | "reconnecting";

export interface PeerPresenceItem {
  ephemeralKey: string;
  userId: string;
  name: string;
  colorIndex: number;
  role: DocRole;
  mode: EditorInteractionMode;
  isSelf: boolean;
}

export interface SyncErrorInfo {
  code: string;
  reason: string;
}

export function clampModeForRole(
  requested: EditorInteractionMode,
  role: DocRole,
): EditorInteractionMode {
  if (role === "edit" || role === "owner") {
    return requested;
  }
  if (role === "suggest") {
    return requested === "editing" ? "suggesting" : requested;
  }
  return "viewing";
}

const EMPTY_SUMMARY: WasmDocSummary = {
  blockCount: 1,
  charCount: 0,
  wordCount: 0,
  headingCount: 0,
  taskCount: 0,
  checkedTaskCount: 0,
  codeBlockCount: 0,
  tableCount: 0,
  openSuggestionCount: 0,
};

export const useDocSessionStore = defineStore("docSession", () => {
  const initialTheme = loadInitialTheme();
  applyThemeToDocument(initialTheme);
  const theme = ref<"light" | "dark">(initialTheme);
  const docId = ref<string>("spike");
  const docUuid = ref<string>("");
  const docTitle = ref<string>("");
  const docFolderId = ref<string | null>(null);
  const docOwnerId = ref<string>();
  const docTeamId = ref<string | null>(null);
  const docTeamName = ref<string | null>(null);
  const docOwnerName = ref("");
  const docUpdatedAt = ref("");
  const docTags = ref<string[]>([]);
  const reviewStatus = ref<string>("draft");
  const docTrashed = ref<boolean>(false);
  const accessRevoked = ref<boolean>(false);
  const accessRevokedReason = ref<string>("");
  const accessDenied = ref<boolean>(false);
  const ephemeralKey = ref<string>("");
  const actorKey = ref<string>("");
  const displayName = ref<string>("Collaborator");
  const colorIndex = ref<number>(0);
  const role = ref<DocRole>("edit");
  const mode = ref<EditorInteractionMode>("editing");

  const connectionStatus = ref<ConnectionStatus>("connecting");
  const isHydrated = ref<boolean>(false);
  const simulateOffline = ref<boolean>(false);
  const snapshotEpoch = ref<number>(0);
  const restoreEpoch = ref<number>(0);
  const syncError = ref<SyncErrorInfo | null>(null);

  const peers = ref<PeerPresenceItem[]>([]);
  const canUndo = ref<boolean>(false);
  const canRedo = ref<boolean>(false);

  const wasmReady = ref<boolean>(false);
  const wasmVersion = ref<string>("");
  const schemaValid = ref<boolean>(true);
  const docSummary = ref<WasmDocSummary>({ ...EMPTY_SUMMARY });

  const canEditRole = computed(
    () => role.value === "edit" || role.value === "owner",
  );

  const canSuggestRole = computed(
    () =>
      role.value === "suggest" ||
      role.value === "edit" ||
      role.value === "owner",
  );

  const canManageSharing = computed(() => role.value === "owner" && !useAuthStore().demo);

  function setTheme(next: "light" | "dark"): void {
    theme.value = next;
    applyThemeToDocument(next);
    syncNativeTheme(next);
  }

  function toggleTheme(): void {
    setTheme(theme.value === "light" ? "dark" : "light");
  }

  function resetDocMetadata(slug: string): void {
    docId.value = slug;
    docUuid.value = "";
    docTitle.value = "";
    docFolderId.value = null;
    docOwnerId.value = undefined;
    docTeamId.value = null;
    docTeamName.value = null;
    docTags.value = [];
    docOwnerName.value = "";
    docUpdatedAt.value = "";
    reviewStatus.value = "draft";
    docTrashed.value = false;
    accessRevoked.value = false;
    accessRevokedReason.value = "";
    accessDenied.value = false;
  }

  function applyDocRecord(record: DocRecord): void {
    docUuid.value = record.id;
    docId.value = record.slug;
    docTitle.value = record.title;
    docFolderId.value = record.folderId;
    docOwnerId.value = record.ownerId;
    docTeamId.value = record.teamId;
    docTeamName.value = record.teamName;
    docTags.value = [...record.tags];
    docOwnerName.value = record.ownerName;
    docUpdatedAt.value = record.updatedAt;
    reviewStatus.value = record.reviewStatus;
    docTrashed.value = record.trashedAt !== null;
  }

  function resetAll(): void {
    docId.value = "";
    docUuid.value = "";
    docTitle.value = "";
    docFolderId.value = null;
    docOwnerId.value = undefined;
    docTeamId.value = null;
    docTeamName.value = null;
    docTags.value = [];
    docOwnerName.value = "";
    docUpdatedAt.value = "";
    reviewStatus.value = "draft";
    docTrashed.value = false;
    accessRevoked.value = false;
    accessRevokedReason.value = "";
    accessDenied.value = false;
    ephemeralKey.value = "";
    actorKey.value = "";
    displayName.value = "Collaborator";
    colorIndex.value = 0;
    role.value = "view";
    mode.value = "viewing";
    connectionStatus.value = "connecting";
    isHydrated.value = false;
    simulateOffline.value = false;
    snapshotEpoch.value = 0;
    restoreEpoch.value = 0;
    syncError.value = null;
    peers.value = [];
    canUndo.value = false;
    canRedo.value = false;
    schemaValid.value = true;
    docSummary.value = { ...EMPTY_SUMMARY };
  }

  return {
    theme,
    docId,
    docUuid,
    docTitle,
    docTeamId, docFolderId, docOwnerId,
    docTeamName,
    docTags,
    docOwnerName,
    docUpdatedAt,
    reviewStatus,
    docTrashed,
    accessRevoked,
    accessRevokedReason,
    accessDenied,
    ephemeralKey,
    actorKey,
    displayName,
    colorIndex,
    role,
    mode,
    connectionStatus,
    isHydrated,
    simulateOffline,
    snapshotEpoch,
    restoreEpoch,
    syncError,
    peers,
    canUndo,
    canRedo,
    wasmReady,
    wasmVersion,
    schemaValid,
    docSummary,
    canEditRole,
    canSuggestRole,
    canManageSharing,
    setTheme,
    toggleTheme,
    resetDocMetadata,
    applyDocRecord,
    resetAll,
  };
});
