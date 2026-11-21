<script setup lang="ts">
import type { JSONContent } from "@tiptap/core";
import { Editor, EditorContent } from "@tiptap/vue-3";
import {
  canRedo,
  canUndo,
  type DocRole,
  type EditorInteractionMode,
  loroSyncPluginKey,
  redo,
  resolvePmRangeToLoroText,
  undo,
} from "loro-prosemirror";
import type { EditorState } from "prosemirror-state";
import { onBeforeUnmount, onMounted, shallowRef, watch } from "vue";
import { RouterLink, useRoute } from "vue-router";
import {
  DocCollabClient,
  type DocEventMessage,
  getDoc,
} from "../api/client";
import {
  applySuggestFormatOnSelection,
  createParaphEditorExtensions,
  type SuggestModeController,
} from "../editor/extensions";
import {
  clampModeForRole,
  type SyncErrorInfo,
  useDocSessionStore,
} from "../stores/session";
import type {
  WasmSuggestFormatMarkType,
  WasmSuggestFormatOp,
} from "../wasm/bridge";
import EditorHeader from "./EditorHeader.vue";
import EditorToolbar from "./EditorToolbar.vue";

export interface ParaphTestHook {
  readonly editor: Editor;
  getHtml: () => string;
  getJson: () => JSONContent;
  getPeerId: () => string;
  getWsUrl: () => string;
  getActorKey: () => string;
  getOpenSuggestionCount: () => number;
  exportSnapshot: () => number[];
  getConnectionStatus: () => string;
  isHydrated: () => boolean;
  isEditable: () => boolean;
  getRole: () => DocRole;
  getMode: () => EditorInteractionMode;
  getSyncError: () => SyncErrorInfo | null;
  setOffline: (offline: boolean) => void;
  triggerUndo: () => boolean;
  triggerRedo: () => boolean;
  suggestTextEdit: (
    from: number,
    to: number,
    insertText: string,
  ) => { sugId: string; removedEmptySuggestion: boolean } | null;
  suggestFormatEdit: (
    from: number,
    to: number,
    markType: WasmSuggestFormatMarkType,
    op: WasmSuggestFormatOp,
  ) => { sugId: string } | null;
  withdrawOwnSuggestion: (sugId: string) => boolean;
}

declare global {
  interface Window {
    __PARAPH_TEST_HOOK__?: ParaphTestHook;
  }
}

const route = useRoute();
const session = useDocSessionStore();

const editorRef = shallowRef<Editor | undefined>(undefined);
let collabClient: DocCollabClient | null = null;
let activeSuggestController: SuggestModeController | null = null;
let metadataRequestToken = 0;

function parseRole(raw: unknown): DocRole {
  if (
    raw === "view" ||
    raw === "comment" ||
    raw === "suggest" ||
    raw === "edit" ||
    raw === "owner"
  ) {
    return raw;
  }
  return "edit";
}

function parseColorIndex(raw: unknown, fallbackName: string): number {
  if (typeof raw === "string" && raw.trim() !== "") {
    const parsed = Number.parseInt(raw, 10);
    if (!Number.isNaN(parsed)) {
      return ((parsed % 8) + 8) % 8;
    }
  }
  let hash = 0;
  for (let i = 0; i < fallbackName.length; i += 1) {
    hash = (hash * 31 + fallbackName.charCodeAt(i)) >>> 0;
  }
  return hash % 8;
}

function refreshUndoRedoFlags(ed: { state: EditorState }): void {
  session.canUndo = canUndo(ed.state);
  session.canRedo = canRedo(ed.state);
}

function syncEditorEditable(): void {
  const nextEditable =
    session.isHydrated && session.mode !== "viewing" && !session.docTrashed;
  editorRef.value?.setEditable(nextEditable);
}

async function loadDocMetadata(slug: string, token: number): Promise<void> {
  try {
    const record = await getDoc(slug);
    if (token !== metadataRequestToken) {
      return;
    }
    session.applyDocRecord(record);
    document.title = `${record.title} · Paraph`;
    if (record.trashedAt !== null) {
      collabClient?.markDocTrashed();
      syncEditorEditable();
    }
  } catch (err) {
    if (token !== metadataRequestToken) {
      return;
    }
    console.warn(`Unable to load document metadata for '${slug}':`, err);
  }
}

function mountDocumentSession(resetSeed?: {
  snapshotBytes: Uint8Array;
  snapshotEpoch: number;
  restoreEpoch: number;
}): void {
  teardownSession();

  const slug =
    typeof route.params["slug"] === "string" && route.params["slug"].length > 0
      ? route.params["slug"]
      : "spike";
  const rawName = route.query["name"];
  const userName =
    typeof rawName === "string" && rawName.trim().length > 0
      ? rawName.trim()
      : "Alice";
  const userRole = parseRole(route.query["role"]);
  const userColor = parseColorIndex(route.query["color"], userName);
  const initialMode: EditorInteractionMode =
    userRole === "edit" || userRole === "owner"
      ? "editing"
      : userRole === "suggest"
        ? "suggesting"
        : "viewing";

  const token = ++metadataRequestToken;
  session.resetDocMetadata(slug);
  document.title = `${slug} · Paraph`;
  session.displayName = userName;
  session.role = userRole;
  session.colorIndex = userColor;
  session.mode = initialMode;
  session.isHydrated = false;
  session.simulateOffline = false;
  session.syncError = null;

  const client = new DocCollabClient({
    docId: slug,
    name: userName,
    role: userRole,
    colorIndex: userColor,
    mode: initialMode,
    initialSnapshot: resetSeed?.snapshotBytes,
    initialSnapshotEpoch: resetSeed?.snapshotEpoch,
    initialRestoreEpoch: resetSeed?.restoreEpoch,
    callbacks: {
      onStatusChange: (status) => {
        session.connectionStatus = status;
        if (
          status === "reconnecting" &&
          !session.isHydrated &&
          session.docUuid.length === 0
        ) {
          void loadDocMetadata(slug, token);
        }
      },
      onHydrationChange: (hydrated) => {
        session.isHydrated = hydrated;
        syncEditorEditable();
      },
      onAuthStatus: (auth) => {
        session.ephemeralKey = auth.ephemeralKey;
        session.actorKey = auth.actorKey;
        session.role = auth.role;
        session.snapshotEpoch = auth.snapshotEpoch;
        session.restoreEpoch = auth.restoreEpoch;

        const clampedMode = clampModeForRole(session.mode, auth.role);
        if (clampedMode !== session.mode) {
          session.mode = clampedMode;
          collabClient?.setMode(clampedMode);
        }
        syncEditorEditable();

        if (session.docUuid.length === 0) {
          void loadDocMetadata(slug, token);
        }

        if (auth.errorCode) {
          session.syncError = {
            code: auth.errorCode,
            reason: auth.reason ?? "",
          };
          console.error(
            `Sync auth status error (${auth.errorCode}): ${auth.reason ?? ""}`,
          );
        }
      },
      onPeersChange: (peers) => {
        session.peers = peers;
      },
      onWasmSummary: (valid, summary, version) => {
        session.wasmReady = true;
        session.wasmVersion = version;
        session.schemaValid = valid;
        session.docSummary = summary;
      },
      onFullReset: (snapshotBytes, snapshotEpoch, restoreEpoch) => {
        mountDocumentSession({ snapshotBytes, snapshotEpoch, restoreEpoch });
      },
      onDocEvent: (event: DocEventMessage) => {
        if (event.type === "doc.updated") {
          session.applyDocRecord(event.data);
          document.title = `${event.data.title} · Paraph`;
          syncEditorEditable();
        } else if (event.type === "doc.trashed") {
          if (
            event.data.id.length === 0 ||
            session.docUuid.length === 0 ||
            event.data.id === session.docUuid
          ) {
            session.docTrashed = true;
            collabClient?.markDocTrashed();
            syncEditorEditable();
          }
        }
      },
    },
  });
  collabClient = client;
  session.isHydrated = client.isHydrated();

  const suggestController: SuggestModeController = {
    getMode: () => session.mode,
    applyTextEdit: (containerId, startUtf16, endUtf16, insertText) => {
      if (session.docTrashed) {
        return null;
      }
      const res = client.applyWasmSuggestTextEdit(
        containerId,
        startUtf16,
        endUtf16,
        insertText,
      );
      if (!res) {
        return null;
      }
      return {
        sugId: res.sugId,
        removedEmptySuggestion: res.removedEmptySuggestion,
      };
    },
    applyFormatEdit: (
      containerId,
      startUtf16,
      endUtf16,
      markType,
      op,
      markAttrs,
    ) => {
      if (session.docTrashed) {
        return null;
      }
      const res = client.applyWasmSuggestFormatEdit(
        containerId,
        startUtf16,
        endUtf16,
        markType,
        op,
        markAttrs ?? null,
      );
      if (!res) {
        return null;
      }
      return { sugId: res.sugId };
    },
  };
  activeSuggestController = suggestController;

  // Always start non-editable until initial server SyncStep2/FullReset hydration completes.
  const editor = new Editor({
    editable:
      session.isHydrated && initialMode !== "viewing" && !session.docTrashed,
    extensions: createParaphEditorExtensions(
      client.doc,
      client.ephemeralStore,
      suggestController,
    ),
    onTransaction: ({ editor: ed }) => {
      refreshUndoRedoFlags(ed);
    },
  });

  editorRef.value = editor;
  refreshUndoRedoFlags(editor);
  syncEditorEditable();

  window.__PARAPH_TEST_HOOK__ = {
    editor,
    getHtml: () => editor.getHTML(),
    getJson: () => editor.getJSON(),
    getPeerId: () => client.peerId,
    getWsUrl: () => client.getWsUrl(),
    getActorKey: () => session.actorKey,
    getOpenSuggestionCount: () => session.docSummary.openSuggestionCount,
    exportSnapshot: () => Array.from(client.exportSnapshot()),
    getConnectionStatus: () => session.connectionStatus,
    isHydrated: () => session.isHydrated,
    isEditable: () => editor.isEditable,
    getRole: () => session.role,
    getMode: () => session.mode,
    getSyncError: () => session.syncError,
    setOffline: (offline: boolean) => {
      session.simulateOffline = offline;
      client.setSimulateOffline(offline);
    },
    triggerUndo: () =>
      session.docTrashed
        ? false
        : undo(editor.view.state, editor.view.dispatch, editor.view),
    triggerRedo: () =>
      session.docTrashed
        ? false
        : redo(editor.view.state, editor.view.dispatch, editor.view),
    suggestTextEdit: (from: number, to: number, insertText: string) => {
      const loroState = loroSyncPluginKey.getState(editor.view.state);
      if (!loroState) {
        return null;
      }
      const resolved = resolvePmRangeToLoroText(
        loroState.doc,
        loroState.mapping,
        editor.view.state.doc,
        from,
        to,
      );
      if (!resolved) {
        return null;
      }
      return suggestController.applyTextEdit(
        resolved.containerId,
        resolved.startUtf16,
        resolved.endUtf16,
        insertText,
      );
    },
    suggestFormatEdit: (
      from: number,
      to: number,
      markType: WasmSuggestFormatMarkType,
      op: WasmSuggestFormatOp,
    ) => {
      const loroState = loroSyncPluginKey.getState(editor.view.state);
      if (!loroState) {
        return null;
      }
      const resolved = resolvePmRangeToLoroText(
        loroState.doc,
        loroState.mapping,
        editor.view.state.doc,
        from,
        to,
      );
      if (!resolved) {
        return null;
      }
      return suggestController.applyFormatEdit(
        resolved.containerId,
        resolved.startUtf16,
        resolved.endUtf16,
        markType,
        op,
        null,
      );
    },
    withdrawOwnSuggestion: (sugId: string) =>
      session.docTrashed ? false : client.withdrawOwnSuggestion(sugId),
  };
}

function teardownSession(): void {
  metadataRequestToken += 1;
  if (window.__PARAPH_TEST_HOOK__) {
    delete window.__PARAPH_TEST_HOOK__;
  }
  activeSuggestController = null;
  editorRef.value?.destroy();
  editorRef.value = undefined;
  collabClient?.destroy();
  collabClient = null;
}

function handleSuggestFormat(
  markType: "bold" | "italic" | "strike" | "code",
): void {
  const ed = editorRef.value;
  if (
    session.docTrashed ||
    !ed ||
    !activeSuggestController ||
    session.mode !== "suggesting"
  ) {
    return;
  }
  applySuggestFormatOnSelection(ed.view, activeSuggestController, markType);
  ed.commands.focus();
}

function handleToggleOffline(): void {
  if (!collabClient) {
    return;
  }
  const next = !session.simulateOffline;
  session.simulateOffline = next;
  collabClient.setSimulateOffline(next);
}

function handleSelectMode(nextMode: EditorInteractionMode): void {
  if (session.docTrashed) {
    return;
  }
  if (nextMode === "editing" && !session.canEditRole) {
    return;
  }
  if (nextMode === "suggesting" && !session.canSuggestRole) {
    return;
  }
  const clamped = clampModeForRole(nextMode, session.role);
  session.mode = clamped;
  collabClient?.setMode(clamped);
  syncEditorEditable();
}

onMounted(() => {
  session.setTheme(session.theme);
  mountDocumentSession();
});

watch(
  () => [route.params["slug"], route.query["name"], route.query["role"], route.query["color"]],
  () => {
    mountDocumentSession();
  },
);

onBeforeUnmount(() => {
  teardownSession();
});
</script>

<template>
  <div class="paraph-shell">
    <EditorHeader @toggle-offline="handleToggleOffline" />
    <div
      v-if="session.docTrashed"
      class="doc-trashed-banner"
      role="status"
      data-testid="doc-trashed-banner"
    >
      <span>Document moved to Trash</span>
      <RouterLink to="/" class="btn" data-testid="btn-trashed-back-home">
        Back to Documents
      </RouterLink>
    </div>
    <EditorToolbar
      :editor="editorRef"
      @select-mode="handleSelectMode"
      @suggest-format="handleSuggestFormat"
    />

    <main class="workspace-split">
      <div class="document-sheet">
        <section class="reading-col">
          <div
            :class="[
              'reading-measure',
              'prose',
              session.mode === 'viewing' ? 'viewing-clean' : '',
            ]"
            data-testid="editor-canvas"
          >
            <EditorContent :editor="editorRef" />
          </div>
        </section>

        <aside class="margin-rail" aria-label="Document metadata">
          <div class="rail-meta-card" data-testid="rail-summary">
            <div class="rail-meta-row">
              <span>Blocks</span>
              <strong>{{ session.docSummary.blockCount }}</strong>
            </div>
            <div class="rail-meta-row">
              <span>Words</span>
              <strong>{{ session.docSummary.wordCount }}</strong>
            </div>
            <div class="rail-meta-row">
              <span>Tasks</span>
              <strong>
                {{ session.docSummary.checkedTaskCount }}/{{ session.docSummary.taskCount }}
              </strong>
            </div>
            <div class="rail-meta-row">
              <span>Suggestions</span>
              <strong data-testid="open-suggestion-count">
                {{ session.docSummary.openSuggestionCount }}
              </strong>
            </div>
            <div class="rail-meta-row">
              <span>Core WASM</span>
              <strong data-testid="wasm-status">
                {{ session.wasmReady ? `v${session.wasmVersion}` : "loading" }}
              </strong>
            </div>
          </div>
        </aside>
      </div>
    </main>
  </div>
</template>
