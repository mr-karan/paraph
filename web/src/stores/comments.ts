import { defineStore } from "pinia";
import { computed, ref, shallowRef } from "vue";
import type { CommentAnchor, CommentHighlights, CommentRange } from "loro-prosemirror";
import { listComments, type CommentThread } from "../api/client";

export const DRAFT_COMMENT_ID = "draft";

export const useCommentsStore = defineStore("comments", () => {
  const docId = ref("");
  const loadedDocId = ref("");
  const threads = shallowRef(new Map<string, CommentThread>());
  const draftAnchor = shallowRef<CommentAnchor | null>(null);
  const draftBody = ref("");
  const ranges = shallowRef<ReadonlyMap<string, CommentRange>>(new Map());
  const activeId = ref<string | null>(null);
  const drawerOpen = ref(false);
  const sheetOpen = ref(false);
  const error = ref("");
  let generation = 0;
  let latestLoad = 0;
  let revision = 0;
  const revisions = new Map<string, number>();

  const ordered = computed(() => [...threads.value.values()].filter((thread) => thread.suggestionId == null).sort(
    (a, b) => a.createdAt.localeCompare(b.createdAt) || a.id.localeCompare(b.id),
  ));
  const open = computed(() => ordered.value.filter((thread) => thread.status === "open"));
  const resolved = computed(() => ordered.value.filter((thread) => thread.status === "resolved"));
  const highlights = computed<CommentHighlights>(() => ({
    activeId: activeId.value,
    spans: [
      ...open.value.map((thread) => ({
        id: thread.id,
        anchor: thread.startCursor && thread.endCursor ? {
          startCursor: thread.startCursor,
          endCursor: thread.endCursor,
          quotedText: thread.quotedText,
        } : null,
      })),
      ...(draftAnchor.value ? [{ id: DRAFT_COMMENT_ID, anchor: draftAnchor.value, draft: true }] : []),
    ],
  }));

  function reset(id = "") {
    generation += 1;
    revisions.clear();
    docId.value = id;
    loadedDocId.value = "";
    threads.value = new Map();
    draftAnchor.value = null;
    draftBody.value = "";
    ranges.value = new Map();
    activeId.value = null;
    drawerOpen.value = false;
    sheetOpen.value = false;
    error.value = "";
  }

  function upsert(thread: CommentThread) {
    if (thread.docId !== docId.value) return;
    revisions.set(thread.id, ++revision);
    const next = new Map(threads.value);
    next.set(thread.id, thread);
    threads.value = next;
    if (thread.status === "resolved" && activeId.value === thread.id && !drawerOpen.value) {
      activeId.value = null;
      sheetOpen.value = false;
    }
  }

  async function load(id: string) {
    if (docId.value !== id) reset(id);
    loadedDocId.value = "";
    const session = generation;
    const request = ++latestLoad;
    const startedAt = revision;
    try {
      const data = await listComments(id);
      if (session !== generation || request !== latestLoad) return;
      const next = new Map(data.map((thread) => [thread.id, thread]));
      for (const [key, current] of threads.value) {
        if ((revisions.get(key) ?? 0) > startedAt) next.set(key, current);
      }
      threads.value = next;
      error.value = "";
      loadedDocId.value = id;
    } catch (err) {
      if (session === generation && request === latestLoad) {
        showError(err);
      }
    }
  }

  async function mutate(request: (id: string) => Promise<CommentThread>): Promise<CommentThread | null> {
    const session = generation;
    const startedAt = revision;
    const thread = await request(docId.value);
    if (session !== generation) return null;
    if ((revisions.get(thread.id) ?? 0) <= startedAt) upsert(thread);
    return threads.value.get(thread.id) ?? thread;
  }

  function discardDraft() {
    draftAnchor.value = null;
    draftBody.value = "";
    if (activeId.value === DRAFT_COMMENT_ID) {
      activeId.value = null;
      sheetOpen.value = false;
    }
  }

  function showError(err: unknown) {
    error.value = err instanceof Error ? err.message : "Comment request failed";
  }

  return {
    loadedDocId, threads, draftAnchor, draftBody, ranges, activeId, drawerOpen, sheetOpen, error,
    open, resolved, highlights, reset, load, upsert, mutate, discardDraft, showError,
  };
});
