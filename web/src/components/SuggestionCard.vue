<script setup lang="ts">
import AuthorAvatar from "./AuthorAvatar.vue";
import AuthorName from "./AuthorName.vue";
import { Check, X } from "lucide-vue-next";
import { computed, ref } from "vue";
import type { WasmSuggestionSummary } from "loro-prosemirror";
import { createComment, replyToComment } from "../api/client";
import { useSuggestionsStore } from "../stores/suggestions";
import { useCommentsStore } from "../stores/comments";
import { formatRelativeTime, isAgentActor } from "../utils/presentation";
import CommentBody from "./CommentBody.vue";
import CommentComposer from "./CommentComposer.vue";

const props = defineProps<{ suggestion: WasmSuggestionSummary; canComment: boolean; mobile?: boolean }>();
const emit = defineEmits<{ activate: [id: string] }>();
const suggestions = useSuggestionsStore();
const comments = useCommentsStore();
const replying = ref(false);
const id = computed(() => props.suggestion.id);
const children = computed(() => props.suggestion.childIds.flatMap((childId) => {
  const child = suggestions.byId.get(childId);
  return child?.parentId === id.value ? [child] : [];
}));
const parent = computed(() => suggestions.byId.get(props.suggestion.parentId ?? ""));
const threads = computed(() => [...comments.threads.values()].filter((thread) => thread.suggestionId === id.value));
const summary = computed(() => {
  const text = props.suggestion.summaryText;
  const replacement = /^Replace: ("(?:[^"\\]|\\.)*") -> ("(?:[^"\\]|\\.)*")$/.exec(text);
  if (replacement) return { label: "Replace:", deleted: replacement[1], inserted: replacement[2] };
  if (props.suggestion.kind === "insert" || props.suggestion.kind === "delete") {
    const detail = text.slice(text.indexOf(": ") + 2);
    return props.suggestion.kind === "insert"
      ? { label: "Add:", inserted: detail }
      : { label: "Delete:", deleted: detail };
  }
  const [label, ...rest] = text.split(": ");
  if (!rest.length) return { label: text, detail: "" };
  return { label: `${label}:`, detail: rest.join(": ") };
});

async function reply(body: string) {
  const thread = threads.value.find((item) => item.status === "open");
  await comments.mutate((docId) => thread
    ? replyToComment(docId, thread.id, body)
    : createComment(docId, suggestions.anchor(id.value), body, id.value));
  replying.value = false;
}
</script>

<template>
  <article
    class="m-card suggestion-card"
    :class="[suggestions.authorSlot(suggestion.authorId), { 'suggestion-focused': suggestions.activeId === id }]"
    :data-suggestion-card="id"
    :data-card-id="id"
    :data-parent-suggestion="parent?.id"
    @click.stop="emit('activate', id)"
    @pointerenter="suggestions.hoveredId = id"
    @pointerleave="suggestions.hoveredId = null"
  >
    <div v-if="parent" class="nested-suggestion-label">↳ Edit on <AuthorName :name="parent.authorName" :agent="isAgentActor(parent.authorId)" />'s suggestion</div>
    <header class="m-card-head">
      <div class="m-author">
        <AuthorAvatar aria-hidden="true" class="avatar-sm" :class="suggestions.authorSlot(suggestion.authorId)" :name="suggestion.authorName" :agent="isAgentActor(suggestion.authorId)" />
        <AuthorName class="m-author-name" :name="suggestion.authorName" :agent="isAgentActor(suggestion.authorId)" />
        <time class="m-time">· {{ formatRelativeTime(new Date(suggestion.createdAt).toString(), true) }}</time>
      </div>
      <div v-if="!mobile" class="suggestion-card-actions">
        <template v-if="suggestions.canReview">
          <button type="button" class="btn btn-icon btn-sm suggestion-accept" aria-label="Accept suggestion" title="Accept" @click.stop="suggestions.accept(id)"><Check :size="14" /></button>
          <button type="button" class="btn btn-icon btn-sm suggestion-reject" aria-label="Reject suggestion" title="Reject" @click.stop="suggestions.reject(id)"><X :size="14" /></button>
        </template>
        <button v-else-if="suggestions.canWithdraw(suggestion)" type="button" class="btn btn-sm suggestion-reject" @click.stop="suggestions.withdraw(id)"><X :size="14" /> Withdraw</button>
      </div>
    </header>
    <div class="suggestion-summary" :class="{ 'format-values': suggestion.summaryText.includes('Format:') }" :title="suggestion.summaryText">
      <strong>{{ summary.label }}</strong>
      <span v-if="summary.deleted" class="suggestion-diff-delete">{{ summary.deleted }}</span>
      <span v-if="summary.deleted && summary.inserted" aria-label="to">→</span>
      <span v-if="summary.inserted" class="suggestion-diff-insert">{{ summary.inserted }}</span>
      {{ summary.detail ? ` ${summary.detail}` : "" }}
    </div>
    <p v-if="suggestion.conflict" role="status">{{ suggestion.conflict }}</p>
    <div v-if="mobile" class="suggestion-card-actions">
      <template v-if="suggestions.canReview">
        <button type="button" class="btn suggestion-reject" aria-label="Reject suggestion" @click.stop="suggestions.reject(id)"><X :size="15" /> Reject</button>
        <button type="button" class="btn btn-primary" aria-label="Accept suggestion" @click.stop="suggestions.accept(id)"><Check :size="15" /> Accept</button>
      </template>
      <button v-else-if="suggestions.canWithdraw(suggestion)" type="button" class="btn suggestion-reject" @click.stop="suggestions.withdraw(id)"><X :size="15" /> Withdraw</button>
    </div>
    <div v-for="thread in threads" :key="thread.id" class="suggestion-discussion">
      <div v-for="message in thread.messages" :key="message.id" class="comment-reply">
        <AuthorName :name="message.displayName" :agent="!!message.authorTokenId" />
        <CommentBody :body="message.bodyMd" />
      </div>
    </div>
    <template v-if="canComment">
      <CommentComposer v-if="replying" label="Reply to suggestion" action="Reply" autofocus :submit="reply" @cancel="replying = false" />
      <button v-else class="btn btn-ghost btn-sm suggestion-reply" type="button" @click="replying = true">Reply</button>
    </template>
    <div v-if="!mobile && children.length" class="nested-suggestions">
      <SuggestionCard v-for="child in children" :key="child.id" :suggestion="child" :can-comment="canComment" @activate="emit('activate', $event)" />
    </div>
  </article>
</template>
