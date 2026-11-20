import type { DocRole, EditorInteractionMode } from "loro-prosemirror";
import { defineStore } from "pinia";
import { computed, ref } from "vue";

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

export interface WasmDocSummary {
  blockCount: number;
  charCount: number;
  wordCount: number;
  headingCount: number;
  taskCount: number;
  checkedTaskCount: number;
  codeBlockCount: number;
  tableCount: number;
  openSuggestionCount: number;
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
  const theme = ref<"light" | "dark">("light");
  const docId = ref<string>("spike");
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

  function setTheme(next: "light" | "dark"): void {
    theme.value = next;
    document.documentElement.setAttribute("data-theme", next);
  }

  function toggleTheme(): void {
    setTheme(theme.value === "light" ? "dark" : "light");
  }

  return {
    theme,
    docId,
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
    setTheme,
    toggleTheme,
  };
});
