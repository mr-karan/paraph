<script setup lang="ts">
import { Check, ChevronLeft, ChevronRight, X } from "lucide-vue-next";
import { computed } from "vue";
import { DRAFT_COMMENT_ID, useCommentsStore } from "../stores/comments";
import CommentCard from "./CommentCard.vue";
import CommentBody from "./CommentBody.vue";

defineProps<{ mobile: boolean; canComment: boolean }>();
const emit = defineEmits<{ focus: [id: string] }>();
const comments = useCommentsStore();
const inspecting = computed(() => comments.activeId ? comments.threads.get(comments.activeId) : undefined);
const activeIndex = computed(() => comments.open.findIndex((thread) => thread.id === comments.activeId));
const isDraft = computed(() => comments.activeId === DRAFT_COMMENT_ID && comments.draftAnchor !== null);
const drawerThread = computed(() => inspecting.value?.status === "resolved" ? inspecting.value : undefined);

function goTo(id: string) {
  comments.drawerOpen = false;
  emit("focus", id);
}

function step(delta: number) {
  const target = comments.open[activeIndex.value + delta];
  if (target) emit("focus", target.id);
}
</script>

<template>
  <aside v-if="comments.drawerOpen" class="resolved-drawer" aria-label="Comment history" data-testid="comment-history">
    <header class="drawer-head">
      <h2><Check :size="15" /> Resolved <span class="count-pill">{{ comments.resolved.length }}</span></h2>
      <button type="button" class="btn btn-ghost btn-icon" aria-label="Close comment history" @click="comments.drawerOpen = false"><X :size="15" /></button>
    </header>
    <div class="drawer-list">
      <p v-if="!comments.resolved.length" class="drawer-empty">No resolved comments</p>
      <CommentCard
        v-for="thread in comments.resolved"
        :key="thread.id"
        :thread="thread"
        :focused="drawerThread?.id === thread.id"
        :can-comment="canComment"
        @activate="comments.activeId = thread.id"
      />
      <section v-if="comments.open.length" class="comment-history-group">
        <h3>Open <span class="count-pill">{{ comments.open.length }}</span></h3>
        <article v-for="thread in comments.open" :key="thread.id" class="comment-history-link">
          <button class="btn btn-ghost" type="button" @click="goTo(thread.id)">{{ thread.messages[0]?.displayName }}</button>
          <CommentBody :body="thread.messages[0]?.bodyMd ?? ''" />
        </article>
      </section>
    </div>
  </aside>
  <aside
    v-if="mobile && comments.sheetOpen && (isDraft || inspecting?.status === 'open') && !comments.drawerOpen"
    class="mob-sheet"
    aria-label="Comment inspector"
    data-testid="comment-sheet"
  >
    <div class="sheet-handle" aria-hidden="true" />
    <CommentCard
      :key="comments.activeId ?? ''"
      :thread="isDraft ? undefined : inspecting"
      :focused="true"
      :can-comment="canComment"
      :orphaned="comments.ranges.get(comments.activeId ?? '')?.kind === 'orphaned'"
    >
      <template #header="{ changeStatus, busy }">
        <header class="comment-panel-header">
          <span v-if="!isDraft">Comment · {{ activeIndex + 1 }} of {{ comments.open.length }}</span>
          <span v-else>New comment</span>
          <div class="comment-inspector-actions">
            <div class="comment-stepper">
              <button type="button" class="btn btn-icon" aria-label="Previous comment" :disabled="isDraft || activeIndex <= 0" @click="step(-1)"><ChevronLeft :size="15" /></button>
              <button type="button" class="btn btn-icon" aria-label="Next comment" :disabled="isDraft || activeIndex >= comments.open.length - 1" @click="step(1)"><ChevronRight :size="15" /></button>
            </div>
            <button v-if="!isDraft && canComment" type="button" class="btn" data-testid="resolve-comment" :disabled="busy" @click="changeStatus">Resolve</button>
            <button type="button" class="btn btn-icon" aria-label="Collapse comments" data-testid="collapse-comment-sheet" @click="comments.sheetOpen = false"><X :size="15" /></button>
          </div>
        </header>
      </template>
    </CommentCard>
  </aside>
</template>
