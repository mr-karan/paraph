<script setup lang="ts">
import { computed, ref } from "vue";
import {
  createComment, deleteCommentMessage, editCommentMessage, replyToComment, setCommentStatus,
  type CommentThread, type CommentMessage,
} from "../api/client";
import { useAuthStore } from "../stores/auth";
import { DRAFT_COMMENT_ID, useCommentsStore } from "../stores/comments";
import { useDocSessionStore } from "../stores/session";
import CommentBody from "./CommentBody.vue";
import CommentComposer from "./CommentComposer.vue";

const props = defineProps<{
  thread?: CommentThread;
  orphaned?: boolean;
  focused: boolean;
  canComment: boolean;
}>();
const emit = defineEmits<{ activate: [] }>();
const comments = useCommentsStore();
const session = useDocSessionStore();
const auth = useAuthStore();
const editingId = ref<string | null>(null);
const busy = ref(false);
const revealReplies = ref(false);
const error = ref("");
const visible = computed(() => {
  const messages = props.thread?.messages ?? [];
  return props.focused || revealReplies.value || messages.length <= 3
    ? messages
    : [...messages.slice(0, 2), ...messages.slice(-1)];
});
const hiddenCount = computed(() => (props.thread?.messages.length ?? 0) - visible.value.length);
const canModerate = computed(() => session.canManageSharing || auth.user?.isInstanceAdmin);
const dateFormat = new Intl.DateTimeFormat(undefined, { month: "short", day: "numeric" });

function owns(message: CommentMessage) {
  if (message.authorUserId) {
    return session.actorKey === `user:${message.authorUserId}`;
  }
  return message.authorAnonId && session.actorKey.startsWith("link:") &&
    session.actorKey.slice(session.actorKey.lastIndexOf(":") + 1) === message.authorAnonId;
}

function authorClass(message: CommentMessage) {
  return message.colorIndex === null ? "" : `a${((message.colorIndex % 8) + 8) % 8 + 1}`;
}

async function post(body: string) {
  const anchor = comments.draftAnchor;
  if (!anchor) return;
  const created = await comments.mutate((id) => createComment(id, anchor, body));
  if (created && comments.draftAnchor === anchor) {
    comments.draftAnchor = null;
    comments.draftBody = "";
    comments.activeId = created.id;
  }
}

async function reply(body: string) {
  const id = props.thread?.id;
  if (id) await comments.mutate((docId) => replyToComment(docId, id, body));
}

async function edit(messageId: string, body: string) {
  const id = props.thread?.id;
  if (id) await comments.mutate((docId) => editCommentMessage(docId, id, messageId, body));
  editingId.value = null;
}

async function changeThread(operation: (docId: string, id: string) => Promise<CommentThread>) {
  const id = props.thread?.id;
  if (!id || busy.value) return;
  busy.value = true;
  error.value = "";
  try {
    await comments.mutate((docId) => operation(docId, id));
  } catch (err) {
    error.value = err instanceof Error ? err.message : "Comment request failed";
  } finally {
    busy.value = false;
  }
}
function changeStatus() {
  const status = props.thread?.status === "open" ? "resolved" : "open";
  return changeThread((docId, id) => setCommentStatus(docId, id, status));
}
</script>

<template>
  <article
    class="comment-card"
    :class="{ 'comment-card-focused': focused, 'comment-card-draft': !thread }"
    :data-card-id="thread?.id ?? DRAFT_COMMENT_ID"
    data-testid="comment-card"
    @click="emit('activate')"
    tabindex="0"
    @focus.self="emit('activate')"
  >
    <slot name="header" :change-status="changeStatus" :busy="busy" />
    <template v-if="thread">
      <div v-if="orphaned" class="comment-orphan-copy">
        <blockquote v-if="thread.quotedText">“{{ thread.quotedText }}”</blockquote>
        <span>{{ thread.quotedText ? "Original text deleted" : "Document comment" }}</span>
      </div>
      <template v-for="(message, index) in visible" :key="message.id">
        <button
          v-if="index === 2 && hiddenCount > 0"
          class="btn comment-more"
          type="button"
          @click="revealReplies = true"
        >Show {{ hiddenCount }} more {{ hiddenCount === 1 ? "reply" : "replies" }}</button>
        <div class="comment-message">
          <div class="comment-byline">
            <span :class="['avatar comment-avatar', authorClass(message)]" aria-hidden="true">
              {{ message.displayName.trim().slice(0, 1).toUpperCase() }}
            </span>
            <strong>{{ message.displayName }}</strong>
            <time :datetime="message.createdAt">{{ dateFormat.format(new Date(message.createdAt)) }}</time>
          </div>
          <CommentComposer
            v-if="editingId === message.id"
            label="Edit comment"
            action="Save"
            :initial="message.bodyMd"
            :submit="(body) => edit(message.id, body)"
            autofocus
            @cancel="editingId = null"
          />
          <template v-else>
            <CommentBody :body="message.bodyMd" />
            <div v-if="focused && canComment && (owns(message) || (index > 0 && canModerate))" class="comment-message-actions">
              <button v-if="owns(message)" type="button" class="btn" @click="editingId = message.id">Edit</button>
              <button
                v-if="index > 0"
                type="button"
                class="btn"
                :disabled="busy"
                @click="changeThread((docId, id) => deleteCommentMessage(docId, id, message.id))"
              >Delete</button>
            </div>
          </template>
        </div>
      </template>
      <CommentComposer
        v-if="focused && canComment && thread.status === 'open' && !editingId"
        label="Reply"
        action="Reply"
        :submit="reply"
      />
      <p v-if="error" class="comment-error" role="alert">{{ error }}</p>
      <div v-if="canComment && !$slots.header" class="comment-actions">
        <button
          type="button"
          class="btn"
          :disabled="busy"
          :data-testid="thread.status === 'open' ? 'resolve-comment' : 'reopen-comment'"
          @click="changeStatus"
        >{{ thread.status === "open" ? "Resolve" : "Reopen" }}</button>
      </div>
    </template>
    <CommentComposer
      v-else
      label="Comment"
      action="Post"
      :submit="post"
      :initial="comments.draftBody"
      autofocus
      @cancel="comments.discardDraft()"
      @change="comments.draftBody = $event"
    />
  </article>
</template>
