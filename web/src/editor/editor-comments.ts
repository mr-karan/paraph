import type { Editor } from "@tiptap/core";
import {
  captureCommentAnchor, commentPluginKey, loroSyncPluginKey,
} from "loro-prosemirror";
import { computed, onBeforeUnmount, onMounted, ref, watch, type ShallowRef } from "vue";
import { useRoute } from "vue-router";
import { ApiClientError, refreshCommentAnchor, type CommentAnchorUpdate } from "../api/client";
import { DRAFT_COMMENT_ID, useCommentsStore } from "../stores/comments";
import { useDocSessionStore } from "../stores/session";
import { useSuggestionsStore } from "../stores/suggestions";

export function useEditorComments(
  editor: Readonly<ShallowRef<Editor | undefined>>,
  canvas: ShallowRef<HTMLElement | null>,
  prepareFocus: () => boolean,
) {
  const comments = useCommentsStore();
  const suggestions = useSuggestionsStore();
  const session = useDocSessionStore();
  const route = useRoute();
  const mobileQuery = matchMedia("(width < 768px)");
  const coarseQuery = matchMedia("(pointer: coarse)");
  const mobile = ref(mobileQuery.matches);
  const coarse = ref(coarseQuery.matches);
  const selection = ref<{ from: number; to: number; left: number; top: number } | null>(null);
  const locked = computed(() => session.docTrashed || session.accessRevoked || session.accessDenied);
  const canComment = computed(() => session.isHydrated && !!session.docUuid &&
    session.role !== "view" && !locked.value);
  const pendingRefresh = new Map<string, { update: CommentAnchorUpdate; key: string; rejected: boolean }>();
  const writing = new Map<string, string>();
  let docGeneration = 0;
  let syncing = false;
  let selectionFrame: number | null = null;
  let scrollFrame: number | null = null;
  let visitedHash = "";

  function canPersistAnchors() {
    return session.canEditRole && session.isHydrated && !locked.value &&
      session.connectionStatus === "connected";
  }

  async function persistAnchorUpdate(id: string) {
    const entry = pendingRefresh.get(id);
    if (!entry || entry.rejected || writing.has(id) || !canPersistAnchors()) return;
    const generation = docGeneration;
    writing.set(id, entry.key);
    try {
      await comments.mutate((docId) => refreshCommentAnchor(docId, id, entry.update));
      if (docGeneration === generation && pendingRefresh.get(id) === entry) pendingRefresh.delete(id);
    } catch (err) {
      if (docGeneration !== generation) return;
      if (err instanceof ApiClientError && err.status >= 400 && err.status < 500) {
        entry.rejected = true;
      }
      if (pendingRefresh.get(id) === entry) comments.showError(err);
    } finally {
      if (docGeneration === generation) writing.delete(id);
    }
    const next = pendingRefresh.get(id);
    if (docGeneration === generation && next && next !== entry) syncAnchorUpdates();
  }

  function syncAnchorUpdates() {
    const ed = editor.value;
    if (!ed || ed.isDestroyed || !canPersistAnchors()) return;
    if (loroSyncPluginKey.getState(ed.state)?.docSubscription === undefined) return;
    const highlights = commentPluginKey.getState(ed.state);
    if (!highlights) return;
    for (const id of pendingRefresh.keys()) {
      if (!highlights.ranges.has(id)) pendingRefresh.delete(id);
    }
    for (const [id, range] of highlights.ranges) {
      const thread = comments.threads.get(id);
      if (!thread || thread.status !== "open" || !thread.startCursor || !thread.endCursor) {
        pendingRefresh.delete(id);
        continue;
      }
      const cached = highlights.cache.get(id);
      // A newly received cursor may arrive before the text it references.
      if (range.kind === "orphaned" && !cached?.hadRange) {
        pendingRefresh.delete(id);
        continue;
      }
      const replacement = cached?.replacement;
      const startCursor = replacement?.startCursor ?? thread.startCursor;
      const endCursor = replacement?.endCursor ?? thread.endCursor;
      const update: CommentAnchorUpdate = range.kind === "orphaned"
        ? { anchorOrphaned: true }
        : { anchorOrphaned: false, startCursor, endCursor };
      const key = update.anchorOrphaned ? "orphaned" : `${startCursor}:${endCursor}`;
      const inFlight = writing.get(id);
      const alreadyStored = update.anchorOrphaned === thread.anchorOrphaned &&
        (update.anchorOrphaned || (startCursor === thread.startCursor && endCursor === thread.endCursor));
      if (alreadyStored && (inFlight === undefined || inFlight === key)) {
        pendingRefresh.delete(id);
        continue;
      }
      if (pendingRefresh.get(id)?.key !== key) {
        pendingRefresh.set(id, { update, key, rejected: false });
      }
      void persistAnchorUpdate(id);
    }
  }

  function updateDecorations() {
    const view = editor.value?.view;
    if (!view || view.isDestroyed) return;
    view.dispatch(view.state.tr.setMeta(commentPluginKey, comments.highlights));
  }

  function onTransaction(ed: Editor) {
    const state = commentPluginKey.getState(ed.state);
    const draft = state?.refreshed.get(DRAFT_COMMENT_ID);
    if (draft) comments.draftAnchor = draft;
    if (state && !syncing) {
      syncing = true;
      queueMicrotask(() => {
        syncing = false;
        if (editor.value !== ed || ed.isDestroyed) return;
        const highlights = commentPluginKey.getState(ed.state);
        if (highlights) comments.ranges = highlights.ranges;
        syncAnchorUpdates();
      });
    }
    scheduleSelection();
  }

  function measureSelection() {
    selectionFrame = null;
    const view = editor.value?.view;
    const native = window.getSelection();
    if (!canComment.value || !view || view.isDestroyed || !native || native.isCollapsed ||
        !native.anchorNode || !native.focusNode ||
        !view.dom.contains(native.anchorNode) || !view.dom.contains(native.focusNode)) {
      selection.value = null;
      return;
    }
    const start = view.posAtDOM(native.anchorNode, native.anchorOffset);
    const end = view.posAtDOM(native.focusNode, native.focusOffset);
    if (start === end) {
      selection.value = null;
      return;
    }
    const from = Math.min(start, end);
    const to = Math.max(start, end);
    const rect = native.getRangeAt(0).getBoundingClientRect();
    selection.value = {
      from, to,
      left: Math.max(46, Math.min(window.innerWidth - 46, rect.left + rect.width / 2)),
      top: Math.max(52, rect.top - 8),
    };
  }

  function scheduleSelection() {
    if (selectionFrame === null) selectionFrame = requestAnimationFrame(measureSelection);
  }

  function activate(id: string) {
    comments.activeId = id;
    if (mobile.value) comments.sheetOpen = true;
  }

  function startDraft() {
    const state = editor.value?.state;
    if (!state || !canComment.value) return false;
    if (!comments.draftAnchor) {
      const anchor = captureCommentAnchor(state, selection.value ?? state.selection);
      if (!anchor) return false;
      comments.draftAnchor = anchor;
    }
    activate(DRAFT_COMMENT_ID);
    selection.value = null;
    return true;
  }

  function targetFor(event: Event) {
    return event.target instanceof Element ? event.target : null;
  }

  function onCanvasClick(event: MouseEvent) {
    if (!window.getSelection()?.isCollapsed) return;
    const id = targetFor(event)?.closest<HTMLElement>("[data-comment-id]")?.dataset.commentId;
    if (id) activate(id);
  }

  function onOutsidePointer(event: PointerEvent) {
    const element = targetFor(event);
    if (!element) return;
    if (comments.draftAnchor && !comments.draftBody.trim() &&
        !element.closest("[data-card-id='draft'], .mob-sheet, .comment-selection-pill, .mobile-add-comment")) {
      comments.discardDraft();
    }
    if (!element.closest(".comment-card, .suggestion-card, .review-strip, .resolved-drawer, .mob-sheet, .comment-highlight, [data-suggestion-id], .comment-selection-pill, .mobile-add-comment")) {
      comments.activeId = null;
    }
  }

  function focusThread(id: string) {
    const thread = comments.threads.get(id);
    if (!thread) return false;
    const suggestionId = thread.suggestionId;
    if (suggestionId && !suggestions.byId.has(suggestionId)) return false;
    if (!prepareFocus()) return false;
    if (suggestionId && !suggestions.visible) suggestions.showInViewing = true;
    const cardId = suggestionId ?? id;
    activate(cardId);
    if (!suggestionId && thread.status === "resolved") comments.drawerOpen = true;
    if (scrollFrame !== null) cancelAnimationFrame(scrollFrame);
    scrollFrame = requestAnimationFrame(() => {
      scrollFrame = requestAnimationFrame(() => {
        scrollFrame = null;
        const anchor = suggestionId ? "data-suggestion-id" : "data-comment-id";
        const span = canvas.value?.querySelector(`[${anchor}="${CSS.escape(cardId)}"]`);
        const card = document.querySelector(`[data-card-id="${CSS.escape(cardId)}"]`);
        (span ?? card)?.scrollIntoView({ block: "center" });
        for (const element of [span, card]) {
          if (!matchMedia("(prefers-reduced-motion: reduce)").matches) {
            element?.animate([{ outline: "2px solid var(--comment-bd)" }, { outline: "2px solid transparent" }],
              { duration: 700, iterations: 2 });
          }
        }
      });
    });
    return true;
  }

  function reset() {
    docGeneration += 1;
    pendingRefresh.clear();
    writing.clear();
    comments.reset();
    selection.value = null;
    visitedHash = "";
    if (scrollFrame !== null) cancelAnimationFrame(scrollFrame);
    scrollFrame = null;
  }

  function viewportChanged() {
    mobile.value = mobileQuery.matches;
    coarse.value = coarseQuery.matches;
    if (mobile.value && comments.activeId) comments.sheetOpen = true;
    scheduleSelection();
  }

  watch(() => [session.docUuid, session.connectionStatus, locked.value] as const,
    ([id, status, isLocked]) => {
      if (isLocked) reset();
      else if (id && status === "connected") {
        void comments.load(id);
        syncAnchorUpdates();
      }
    },
  );

  watch(() => [session.isHydrated, session.canEditRole], syncAnchorUpdates);
  watch(() => [editor.value, comments.highlights], updateDecorations, { flush: "post" });
  watch(() => [route.hash, comments.threads, comments.ranges, suggestions.byId], () => {
    if (!route.hash) visitedHash = "";
    const id = route.hash.match(/^#thread-([\w-]+)$/)?.[1];
    if (!id || visitedHash === id) return;
    const thread = comments.threads.get(id);
    if (!thread) return;
    if (thread.suggestionId) {
      if (!suggestions.byId.has(thread.suggestionId)) return;
    } else if (thread.status === "open" && !comments.ranges.has(id)) return;
    if (focusThread(id)) visitedHash = id;
  }, { flush: "post" });

  onMounted(() => {
    document.addEventListener("selectionchange", scheduleSelection);
    document.addEventListener("pointerdown", onOutsidePointer);
    window.addEventListener("scroll", scheduleSelection, { capture: true, passive: true });
    window.addEventListener("resize", viewportChanged);
    coarseQuery.addEventListener("change", viewportChanged);
  });
  onBeforeUnmount(() => {
    document.removeEventListener("selectionchange", scheduleSelection);
    document.removeEventListener("pointerdown", onOutsidePointer);
    window.removeEventListener("scroll", scheduleSelection, true);
    window.removeEventListener("resize", viewportChanged);
    coarseQuery.removeEventListener("change", viewportChanged);
    if (selectionFrame !== null) cancelAnimationFrame(selectionFrame);
    reset();
  });

  return {
    comments, mobile, coarse, selection, canComment,
    activate, focusThread, onCanvasClick, onTransaction, reset, startDraft,
  };
}
