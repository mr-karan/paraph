import { hapticSuccess, hapticWarning } from "../mobile/native";
import { defineStore } from "pinia";
import { computed, ref, shallowRef, watch } from "vue";
import { type LoroDoc, type Subscription, type WasmSuggestionSummary } from "loro-prosemirror/wasm";
import { type CommentAnchor, type LoroUndoPluginState } from "loro-prosemirror";
import { ApiClientError, listDocMembers, resolveSuggestions } from "../api/client";
import { authorSlotFromId, ownerActorKey, slotClass } from "../utils/presentation";
import { useCommentsStore } from "./comments";
import { useDocSessionStore } from "./session";

const SUGGESTION_REFRESH_INTERVAL_MS = 64;

export const useSuggestionsStore = defineStore("suggestions", () => {
  const session = useDocSessionStore();
  const comments = useCommentsStore();
  const openSuggestions = shallowRef<WasmSuggestionSummary[]>([]);
  const showInViewing = ref(false);
  const hoveredId = ref<string | null>(null);
  const toast = ref<{ message: string; undo: "review" | "withdraw" | null } | null>(null);
  const memberColors = shallowRef(new Map<string, number>());
  const presenceColors = shallowRef(new Map<string, number>());
  const authorColors = computed(() => new Map([...memberColors.value, ...presenceColors.value]));
  const canUndoDecision = computed(() => toast.value?.undo === "review"
    ? canReview.value
    : toast.value?.undo === "withdraw" && !locked.value && session.mode === "suggesting" && session.role === "suggest");

  const byId = computed(() => new Map(openSuggestions.value.map((suggestion) => [suggestion.id, suggestion])));
  const visible = computed(() => session.mode !== "viewing" || showInViewing.value);
  const activeId = computed(() => visible.value && byId.value.has(comments.activeId ?? "") ? comments.activeId : null);
  const deciding = ref(false);
  const checkpoint = shallowRef<{ decisionId: string; redo: boolean; depth: number } | null>(null);
  let nextShortcut: boolean | null = null;
  let queuedShortcut: boolean | null = null;
  const canReview = computed(() => !deciding.value && session.connectionStatus === "connected" && session.isHydrated && session.canEditRole && session.mode !== "viewing" &&
    !session.docTrashed && !session.accessDenied && !session.accessRevoked);
  const locked = computed(() => !session.isHydrated || session.docTrashed || session.accessDenied || session.accessRevoked);

  let doc: LoroDoc | undefined;
  let subscription: Subscription | undefined;
  let history: LoroUndoPluginState | undefined;
  let refreshTimer: ReturnType<typeof setTimeout> | undefined;
  let toastTimer: ReturnType<typeof setTimeout> | undefined;
  let anchorFor: ((id: string) => CommentAnchor | null) | undefined;

  // The member endpoint is restricted to explicit members. Owners can always read it.
  watch(() => [session.docUuid, session.canManageSharing] as const, ([id, isOwner], _, onCleanup) => {
    memberColors.value = new Map();
    if (!id || !isOwner) return;
    let active = true;
    onCleanup(() => { active = false; });
    void listDocMembers(id).then((members) => {
      if (active) memberColors.value = new Map(members.map((member) => [`user:${member.userId}`, member.colorIndex]));
    }).catch(() => {
      // Presence supplies colors when the member list is unavailable.
    });
  });

  function rememberPeers() {
    let colors: Map<string, number> | undefined;
    for (const peer of session.peers) {
      if (presenceColors.value.get(peer.userId) === peer.colorIndex) continue;
      colors ??= new Map(presenceColors.value);
      colors.set(peer.userId, peer.colorIndex);
    }
    if (colors) presenceColors.value = colors;
  }

  function authorSlot(id: string) {
    const color = authorColors.value.get(id);
    return color === undefined ? authorSlotFromId(id) : slotClass(color);
  }

  function refresh() {
    clearTimeout(refreshTimer);
    refreshTimer = undefined;
    if (!doc || !session.isHydrated) return;
    const previous = activeId.value;
    const next = doc.extractOpenSuggestions();
    if (JSON.stringify(next) !== JSON.stringify(openSuggestions.value)) openSuggestions.value = next;
    if (previous && !byId.value.has(previous)) {
      comments.activeId = null;
      comments.sheetOpen = false;
    }
    if (hoveredId.value && !byId.value.has(hoveredId.value)) hoveredId.value = null;
  }

  function attach(next: LoroDoc, undo: LoroUndoPluginState | undefined, getAnchor: (id: string) => CommentAnchor | null) {
    history = undo;
    doc = next;
    anchorFor = getAnchor;
    subscription = doc.subscribe((event) => {
      if (event.by === "local" && toast.value?.undo === "withdraw") dismissToast();
      if (event.by === "local" && (event.origin === "loroSyncPlugin" || event.origin === "sys:suggest")) {
        refreshTimer ??= setTimeout(refresh, SUGGESTION_REFRESH_INTERVAL_MS);
      } else {
        refresh();
      }
    });
    refresh();
  }

  function getOpenCount() {
    if (refreshTimer !== undefined) refresh();
    return openSuggestions.value.length;
  }

  function reset() {
    clearTimeout(refreshTimer);
    refreshTimer = undefined;
    subscription?.unsubscribe();
    subscription = undefined;
    doc = undefined;
    checkpoint.value = null;
    deciding.value = false;
    nextShortcut = queuedShortcut = null;
    anchorFor = undefined;
    openSuggestions.value = [];
    showInViewing.value = false;
    hoveredId.value = null;
    history = undefined;
    presenceColors.value = new Map();
    dismissToast();
  }

  function canWithdraw(suggestion: WasmSuggestionSummary) {
    return !locked.value && session.mode === "suggesting" && session.role === "suggest" &&
      ownerActorKey(suggestion.authorId) === ownerActorKey(session.actorKey);
  }

  function dismissToast() {
    clearTimeout(toastTimer);
    toast.value = null;
  }

  function notify(message: string, undo: NonNullable<typeof toast.value>["undo"] = null) {
    dismissToast();
    if (!message) return;
    toast.value = { message, undo };
    toastTimer = setTimeout(dismissToast, 5_000);
  }

  function showError(error: unknown) {
    const detail = error instanceof Error ? error.message : String(error);
    notify(detail.includes("conflicts with changes to its source block")
      ? "This suggestion conflicts with recent edits to that block and could not be applied."
      : detail);
  }

  function withCheckpoint<T>(run: () => T): T {
    history?.recordNewCheckpoint();
    try {
      return run();
    } finally {
      history?.recordNewCheckpoint();
    }
  }

  function finishDecision(current: LoroDoc) {
    if (current !== doc) return;
    deciding.value = false;
    const queued = queuedShortcut;
    nextShortcut = queuedShortcut = null;
    if (queued !== null) toggleDecision(queued);
  }

  function toggleDecision(redo = false, explicit = false): boolean {
    // The live update can arrive before the HTTP response with its undo checkpoint.
    if (deciding.value && nextShortcut === redo) {
      queuedShortcut = redo;
      return true;
    }
    // The opposite shortcut cancels one still waiting for that response.
    if (deciding.value && queuedShortcut !== null) {
      queuedShortcut = null;
      return true;
    }
    const current = doc;
    const last = checkpoint.value;
    if (!current || !last || !canReview.value || redo !== last.redo) return false;
    if (!explicit && history && history.undoManager.undoCount() > last.depth) return false;
    deciding.value = true;
    nextShortcut = !redo;
    dismissToast();
    void resolveSuggestions(session.docUuid, { action: "undo", decisionId: last.decisionId }).then(({ decisionId }) => {
      if (current === doc && decisionId) checkpoint.value = { decisionId, redo: !redo, depth: last.depth };
    }).catch((error) => {
      if (current !== doc) return;
      if (error instanceof ApiClientError && error.status === 409) checkpoint.value = null;
      showError(error);
    }).finally(() => {
      finishDecision(current);
    });
    return true;
  }

  function undoDecision() {
    if (toast.value?.undo === "review") return toggleDecision(false, true);
    if (!canUndoDecision.value || !history) return false;
    const undone = history.undoManager.undo();
    dismissToast();
    return undone;
  }

  async function decision(action: "accept" | "reject", id?: string) {
    if (!doc || !canReview.value) return;
    const current = doc;
    const item = id ? byId.value.get(id) : undefined;
    if (id && !item) return notify("Suggestion changed. Review it again.");
    deciding.value = true;
    nextShortcut = false;
    history?.recordNewCheckpoint();
    const depth = history?.undoManager.undoCount() ?? 0;
    try {
      const result = await resolveSuggestions(session.docUuid, item
        ? { action, suggestionId: item.id, revision: item.revision }
        : { action: action === "accept" ? "accept_all" : "reject_all",
            suggestions: openSuggestions.value.map(({ id, revision }) => ({ id, revision })) });
      if (current !== doc || !result.outcome) return;
      const { resolutions, skipped } = result.outcome;
      if (result.decisionId) checkpoint.value = { decisionId: result.decisionId, redo: false, depth };
      const cascaded = resolutions.reduce((count, item) => count + item.cascadedChildIds.length, 0);
      const verb = action === "accept" ? "Accepted" : "Rejected";
      const count = resolutions.length;
      if (count > 0) {
        if (action === "accept") hapticSuccess();
        else hapticWarning();
      }
      const applied = count ? `${verb} ${id ? "suggestion" : count === 1 ? "1 suggestion" : `${count} suggestions`}` : "";
      const nested = cascaded ? ` and ${cascaded} nested ${cascaded === 1 ? "edit" : "edits"}` : "";
      const conflicts = skipped.length
        ? `Skipped ${skipped.length} conflicting ${skipped.length === 1 ? "suggestion" : "suggestions"}.`
        : "";
      notify([applied + nested, conflicts].filter(Boolean).join(". "), count > 0 ? "review" : null);
    } catch (error) {
      if (current === doc) showError(error);
    } finally {
      finishDecision(current);
    }
  }

  function withdraw(id: string) {
    const suggestion = byId.value.get(id);
    if (!doc || !suggestion || !canWithdraw(suggestion)) return;
    try {
      const current = doc;
      withCheckpoint(() => current.withdrawOwnSuggestion(id, JSON.stringify({
        actor_key: session.actorKey, display_name: session.displayName, role: session.role,
      })));
      hapticWarning();
      notify("Withdrew suggestion", "withdraw");
    } catch (error) {
      showError(error);
    }
  }

  function step(delta: number) {
    const ids = openSuggestions.value.map((suggestion) => suggestion.id);
    if (!ids.length) return null;
    const current = ids.indexOf(activeId.value ?? "");
    const index = current < 0 ? (delta < 0 ? ids.length - 1 : 0) : (current + delta + ids.length) % ids.length;
    return ids[index] ?? null;
  }

  return {
    openSuggestions, byId, visible, activeId, hoveredId, showInViewing, toast, canReview, canWithdraw,
    checkpoint, toggleDecision, authorColors, authorSlot, rememberPeers, canUndoDecision, undoDecision, dismissToast,
    attach, refresh, getOpenCount, reset, notify, showError, step, anchor: (id: string) => anchorFor?.(id) ?? null,
    accept: (id: string) => decision("accept", id), reject: (id: string) => decision("reject", id),
    withdraw, acceptAll: () => decision("accept"), rejectAll: () => decision("reject"),
  };
});
