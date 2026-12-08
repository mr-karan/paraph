<script setup lang="ts">
import AuthorAvatar from "./AuthorAvatar.vue";
import AgentBadge from "./AgentBadge.vue";
import { hapticSuccess } from "../mobile/native";
import { Check, Pencil, Trash2 } from "lucide-vue-next";
import { computed, ref } from "vue";
import {
  createComment, deleteCommentMessage, editCommentMessage, replyToComment, setCommentStatus,
  type CommentThread, type CommentMessage,
} from "../api/client";
import { useAuthStore } from "../stores/auth";
import { DRAFT_COMMENT_ID, useCommentsStore } from "../stores/comments";
import { useDocSessionStore } from "../stores/session";
import { formatRelativeTime, ownerActorKey, slotClass } from "../utils/presentation";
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

function owns(message: CommentMessage) {
  if (message.authorUserId) {
    return ownerActorKey(session.actorKey) === `user:${message.authorUserId}`;
  }
  return message.authorAnonId && session.actorKey.startsWith("link:") &&
    session.actorKey.slice(session.actorKey.lastIndexOf(":") + 1) === message.authorAnonId;
}

function authorClass(message: CommentMessage) {
  return message.colorIndex === null ? "" : slotClass(message.colorIndex);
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
  return changeThread(async (docId, id) => {
    const thread = await setCommentStatus(docId, id, status);
    if (thread.status === "resolved") hapticSuccess();
    return thread;
  });
}
</script>

<template>
  <article
    class="m-card comment-card"
    :class="{ 'comment-card-focused': focused, 'comment-card-draft': !thread, 'resolved-card': thread?.status === 'resolved' }"
    :data-card-id="thread?.id ?? DRAFT_COMMENT_ID"
    data-testid="comment-card"
    @click="emit('activate')"
    tabindex="0"
    @focus.self="emit('activate')"
  >
    <slot name="header" :change-status="changeStatus" :busy="busy" />
    <template v-if="thread">
      <template v-for="(message, index) in visible" :key="message.id">
        <button
          v-if="index === 2 && hiddenCount > 0"
          class="btn comment-more"
          type="button"
          @click="revealReplies = true"
        >Show {{ hiddenCount }} more {{ hiddenCount === 1 ? "reply" : "replies" }}</button>
        <div class="comment-message" :class="{ 'comment-reply': index > 0 }">
          <div class="m-card-head">
            <div class="m-author">
              <AuthorAvatar aria-hidden="true" class="avatar-sm" :class="authorClass(message)" :name="message.displayName" :agent="!!message.authorTokenId" />
              <strong class="m-author-name" :title="message.displayName">{{ message.displayName }}</strong>
              <AgentBadge v-if="message.authorTokenId" />
              <time class="m-time" :datetime="message.createdAt">· {{ formatRelativeTime(message.createdAt) }}</time>
            </div>
            <button
              v-if="index === 0 && thread.status === 'open' && canComment && !$slots.header"
              type="button"
              class="btn btn-micro"
              :disabled="busy"
              data-testid="resolve-comment"
              @click.stop="changeStatus"
            ><Check :size="12" /> Resolve</button>
          </div>
          <template v-if="index === 0">
            <blockquote v-if="thread.quotedText" class="comment-quote" :title="thread.quotedText">“{{ thread.quotedText }}”</blockquote>
            <div v-if="orphaned || thread.anchorOrphaned" class="comment-orphan-note">
              {{ thread.quotedText ? "Original text deleted" : "Document comment" }}
            </div>
          </template>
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
              <button v-if="owns(message)" type="button" class="btn btn-ghost btn-micro" aria-label="Edit comment" title="Edit comment" @click="editingId = message.id">
                <Pencil :size="13" /><span>Edit</span>
              </button>
              <button
                v-if="index > 0"
                type="button"
                class="btn btn-ghost btn-micro"
                :disabled="busy"
                aria-label="Delete reply"
                title="Delete reply"
                @click="changeThread((docId, id) => deleteCommentMessage(docId, id, message.id))"
              ><Trash2 :size="13" /><span>Delete</span></button>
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
      <button
        v-if="!focused && canComment && thread.status === 'open'"
        type="button"
        class="micro-reply-trigger"
        @click.stop="emit('activate')"
      ><span>Reply or @mention...</span><span>Focus thread →</span></button>
      <div v-if="thread.status === 'resolved'" class="resolved-meta">
        <span>Resolved<time v-if="thread.resolvedAt" :datetime="thread.resolvedAt"> · {{ formatRelativeTime(thread.resolvedAt) }}</time></span>
        <button
          v-if="canComment"
          type="button"
          class="btn btn-micro"
          :disabled="busy"
          data-testid="reopen-comment"
          @click.stop="changeStatus"
        >Reopen</button>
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
