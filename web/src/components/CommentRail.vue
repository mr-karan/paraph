<script setup lang="ts">
import { computed, onBeforeUnmount, onMounted, ref, watch } from "vue";
import { alignMarginCards } from "../editor/align-margin-cards";
import { DRAFT_COMMENT_ID, useCommentsStore } from "../stores/comments";
import CommentCard from "./CommentCard.vue";

const props = defineProps<{
  canvas: HTMLElement | null;
  canComment: boolean;
  mobile: boolean;
}>();
const emit = defineEmits<{ activate: [id: string] }>();
const comments = useCommentsStore();
const rail = ref<HTMLElement | null>(null);
const unanchored = ref<HTMLElement | null>(null);
const layer = ref<HTMLElement | null>(null);
const orphans = computed(() => comments.open.filter((thread) => comments.ranges.get(thread.id)?.kind === "orphaned"));
const anchored = computed(() => comments.open.filter((thread) => comments.ranges.get(thread.id)?.kind === "range"));
let frame: number | null = null;
let observer: ResizeObserver | undefined;

function layout() {
  frame = null;
  if (!rail.value || !layer.value || !props.canvas || props.mobile) return;
  if (comments.drawerOpen && matchMedia("(width >= 1100px)").matches) {
    for (const card of layer.value.querySelectorAll<HTMLElement>("[data-card-id]")) {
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
  for (const span of props.canvas.querySelectorAll<HTMLElement>("[data-comment-id]")) {
    const id = span.dataset.commentId;
    if (id && !spans.has(id) && span.getClientRects().length) spans.set(id, span);
  }
  const elements = new Map<string, HTMLElement>();
  const measured = Array.from(layer.value.querySelectorAll<HTMLElement>("[data-card-id]"), (card) => {
    const id = card.dataset.cardId ?? "";
    elements.set(id, card);
    const span = spans.get(id);
    return {
      id,
      desiredTop: span ? Math.max(minTop, span.getBoundingClientRect().top - railTop - 10) : minTop,
      height: card.offsetHeight,
    };
  });
  const cards = alignMarginCards(measured, comments.activeId, minTop);
  for (const card of cards) elements.get(card.id)?.style.setProperty("top", `${card.top}px`);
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
  observer?.disconnect();
  if (props.canvas) observer?.observe(props.canvas);
  if (unanchored.value) observer?.observe(unanchored.value);
  for (const card of layer.value?.children ?? []) observer?.observe(card);
  schedule();
}

watch(() => [comments.ranges, comments.activeId, comments.drawerOpen], layoutNow, { flush: "post" });
watch(() => [props.canvas, props.mobile, comments.open, comments.draftAnchor, anchored.value, orphans.value], observe, { flush: "post" });

onMounted(() => {
  observer = new ResizeObserver(layoutNow);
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
  <aside ref="rail" class="margin-rail comment-rail" aria-label="Margin comments">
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
