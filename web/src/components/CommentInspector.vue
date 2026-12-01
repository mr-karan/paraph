<script setup lang="ts">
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
  <aside v-if="comments.drawerOpen" class="comment-drawer" aria-label="Comment history" data-testid="comment-history">
    <header class="comment-panel-header">
      <h2>Comment history</h2>
      <button type="button" class="btn" @click="comments.drawerOpen = false">Close</button>
    </header>
    <p v-if="!comments.open.length && !comments.resolved.length">No comments yet</p>
    <section v-if="comments.open.length" class="comment-history-group">
      <h3>Open</h3>
      <article v-for="thread in comments.open" :key="thread.id" class="comment-history-link">
        <button class="btn" type="button" @click="goTo(thread.id)">{{ thread.messages[0]?.displayName }}</button>
        <CommentBody :body="thread.messages[0]?.bodyMd ?? ''" />
      </article>
    </section>
    <section v-if="comments.resolved.length" class="comment-history-group">
      <h3>Resolved</h3>
      <CommentCard
        v-for="thread in comments.resolved"
        :key="thread.id"
        :thread="thread"
        :focused="drawerThread?.id === thread.id"
        :can-comment="canComment"
        @activate="comments.activeId = thread.id"
      />
    </section>
  </aside>
  <aside
    v-if="mobile && comments.sheetOpen && (isDraft || inspecting?.status === 'open') && !comments.drawerOpen"
    class="comment-sheet"
    aria-label="Comment inspector"
    data-testid="comment-sheet"
  >
    <CommentCard
      :key="comments.activeId ?? ''"
      :thread="isDraft ? undefined : inspecting"
      :focused="true"
      :can-comment="canComment"
      :orphaned="comments.ranges.get(comments.activeId ?? '')?.kind === 'orphaned'"
    >
      <template #header="{ changeStatus, busy }">
        <header class="comment-panel-header">
          <div class="comment-stepper">
            <button type="button" class="btn" :disabled="activeIndex <= 0" @click="step(-1)">Prev</button>
            <button type="button" class="btn" :disabled="activeIndex >= comments.open.length - 1" @click="step(1)">Next</button>
          </div>
          <div class="comment-stepper">
            <button v-if="!isDraft && canComment" type="button" class="btn" data-testid="resolve-comment" :disabled="busy" @click="changeStatus">Resolve</button>
            <button type="button" class="btn" data-testid="collapse-comment-sheet" @click="comments.sheetOpen = false">Collapse</button>
          </div>
        </header>
      </template>
    </CommentCard>
  </aside>
</template>
