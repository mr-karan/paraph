<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from "vue";
import { alignMarginCards } from "../editor/align-margin-cards";
import { DRAFT_COMMENT_ID, useCommentsStore } from "../stores/comments";
import { useSuggestionsStore } from "../stores/suggestions";
import SuggestionCard from "./SuggestionCard.vue";
import CommentCard from "./CommentCard.vue";

const props = defineProps<{
  canvas: HTMLElement | null;
  canComment: boolean;
  mobile: boolean;
  canReply: boolean;
}>();
const emit = defineEmits<{ activate: [id: string] }>();
const comments = useCommentsStore();
const suggestions = useSuggestionsStore();
const roots = computed(() => suggestions.visible ? suggestions.openSuggestions.filter(
  (item) => !item.parentId || !suggestions.byId.has(item.parentId),
) : []);
const rail = ref<HTMLElement | null>(null);
const unanchored = ref<HTMLElement | null>(null);
const layer = ref<HTMLElement | null>(null);
const orphans = computed(() => comments.open.filter((thread) => comments.ranges.get(thread.id)?.kind === "orphaned"));
const anchored = computed(() => comments.open.filter((thread) => comments.ranges.get(thread.id)?.kind === "range"));
let frame: number | null = null;
let observer: ResizeObserver | undefined;
let observed = new Set<Element>();

function layout() {
  frame = null;
  if (!rail.value || !layer.value || !props.canvas || props.mobile) return;
  if (comments.drawerOpen && matchMedia("(width >= 1100px)").matches) {
    for (const card of layer.value.querySelectorAll<HTMLElement>(":scope > [data-card-id]")) {
      card.style.removeProperty("top");
    }
    rail.value.style.removeProperty("min-height");
    return;
  }
  const railTop = rail.value.getBoundingClientRect().top;
  const minTop = unanchored.value
    ? Math.max(12, unanchored.value.getBoundingClientRect().bottom - railTop + 10)
    : 12;
  const spans = new Map<string, HTMLElement>();
  for (const span of props.canvas.querySelectorAll<HTMLElement>("[data-comment-id], [data-suggestion-id]")) {
    const id = span.dataset.commentId ?? span.dataset.suggestionId;
    if (id && !spans.has(id) && span.getClientRects().length) spans.set(id, span);
  }
  const elements = new Map<string, HTMLElement>();
  const measured = Array.from(layer.value.querySelectorAll<HTMLElement>(":scope > [data-card-id]"), (card) => {
    const id = card.dataset.cardId ?? "";
    elements.set(id, card);
    const span = spans.get(id);
    return {
      id,
      desiredTop: span ? Math.max(minTop, span.getBoundingClientRect().top - railTop - 10) : minTop,
      height: card.offsetHeight,
    };
  });
  let focusedRoot = suggestions.byId.get(suggestions.activeId ?? "");
  const focusedSpan = focusedRoot && spans.get(focusedRoot.id);
  const active = focusedRoot && layer.value.querySelector<HTMLElement>(
    `[data-card-id="${CSS.escape(focusedRoot.id)}"]`,
  );
  const ancestors = new Set<string>();
  while (focusedRoot?.parentId && !ancestors.has(focusedRoot.id)) {
    ancestors.add(focusedRoot.id);
    focusedRoot = suggestions.byId.get(focusedRoot.parentId);
  }
  const cluster = measured.find((item) => item.id === focusedRoot?.id);
  const rootCard = cluster && elements.get(cluster.id);
  if (cluster && rootCard && active && focusedSpan) {
    const childOffset = active.getBoundingClientRect().top - rootCard.getBoundingClientRect().top;
    cluster.desiredTop = Math.max(minTop, focusedSpan.getBoundingClientRect().top - railTop - childOffset - 10);
  }
  const cards = alignMarginCards(measured, focusedRoot?.id ?? comments.activeId, minTop);
  for (const card of cards) {
    const element = elements.get(card.id);
    const top = `${card.top}px`;
    if (element && element.style.top !== top) element.style.top = top;
  }
  const last = cards.at(-1);
  const height = last ? Math.ceil(last.top + last.height + 32) : 0;
  if (rail.value.style.minHeight !== `${height}px`) rail.value.style.minHeight = `${height}px`;
}

function layoutNow() {
  if (frame !== null) cancelAnimationFrame(frame);
  layout();
}

function schedule() {
  if (frame === null) frame = requestAnimationFrame(layout);
}

function observe() {
  if (!observer) return;
  const next = new Set<Element>(layer.value?.children);
  if (props.canvas) next.add(props.canvas);
  if (unanchored.value) next.add(unanchored.value);
  for (const element of observed) {
    if (!next.has(element)) observer.unobserve(element);
  }
  for (const element of next) {
    if (!observed.has(element)) observer.observe(element);
  }
  observed = next;
  schedule();
}

watch(() => comments.ranges, layoutNow, { flush: "post" });
watch(() => [comments.activeId, comments.draftAnchor, comments.drawerOpen], layoutNow, { flush: "post" });
watch(() => [props.canvas, props.mobile, comments.open, comments.draftAnchor, anchored.value, orphans.value, roots.value], observe, { flush: "post" });

onMounted(() => {
  observer = new ResizeObserver(schedule);
  observe();
  window.addEventListener("resize", schedule);
  document.fonts.addEventListener("loadingdone", schedule);
});
onBeforeUnmount(() => {
  observer?.disconnect();
  if (frame !== null) cancelAnimationFrame(frame);
  window.removeEventListener("resize", schedule);
  document.fonts.removeEventListener("loadingdone", schedule);
});
</script>

<template>
  <aside ref="rail" class="margin-rail comment-rail" aria-label="Margin review">
    <template v-if="!mobile">
      <section v-if="orphans.length" ref="unanchored" class="comment-unanchored" data-testid="unanchored-comments">
        <h2>Unanchored</h2>
        <CommentCard
          v-for="thread in orphans"
          :key="thread.id"
          :thread="thread"
          :focused="comments.activeId === thread.id"
          :can-comment="canComment"
          orphaned
          @activate="emit('activate', thread.id)"
        />
      </section>
      <div ref="layer" class="comment-anchored">
        <SuggestionCard
          v-for="suggestion in roots"
          :key="suggestion.id"
          :suggestion="suggestion"
          :can-comment="canReply"
          @activate="emit('activate', $event)"
        />
        <CommentCard
          v-for="thread in anchored"
          :key="thread.id"
          :thread="thread"
          :focused="comments.activeId === thread.id"
          :can-comment="canComment"
          @activate="emit('activate', thread.id)"
        />
        <CommentCard
          v-if="comments.draftAnchor"
          :key="DRAFT_COMMENT_ID"
          :focused="true"
          :can-comment="canComment"
          @activate="emit('activate', DRAFT_COMMENT_ID)"
        />
      </div>
    </template>
  </aside>
</template>
