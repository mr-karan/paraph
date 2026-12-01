<script setup lang="ts">
import { initialsFor, slotClass } from "../utils/presentation";
import { computed, nextTick, onBeforeUnmount, onMounted, ref } from "vue";
import { addDocMember, searchMentionTargets, type MentionTarget } from "../api/client";
import { commentMentions, type MentionToken } from "../editor/comment-markdown";
import { useDocSessionStore } from "../stores/session";

const props = defineProps<{
  label: string;
  action: string;
  initial?: string;
  autofocus?: boolean;
  submit: (body: string) => Promise<void>;
}>();
const emit = defineEmits<{ cancel: []; change: [body: string] }>();
const session = useDocSessionStore();
const body = ref(props.initial ?? "");
const input = ref<HTMLTextAreaElement | null>(null);
const targets = ref<MentionTarget[]>([]);
const choice = ref(0);
const error = ref("");
const busy = ref(false);
const pending = ref<(MentionToken & { canGrant: boolean })[]>([]);
const canMention = computed(() => !["revoked", "view"].includes(session.role));
const canGrant = computed(() => session.canManageSharing);
let lookup: ReturnType<typeof setTimeout> | undefined;
let sequence = 0;
let fragment: { start: number; end: number } | null = null;

function closeTargets() {
  clearTimeout(lookup);
  sequence += 1;
  targets.value = [];
  fragment = null;
}

function updateTargets() {
  closeTargets();
  if (!input.value || !canMention.value) return;
  const end = input.value.selectionStart;
  const match = /(?:^|[\s(])@([^\s@[\]()]{0,80})$/.exec(body.value.slice(0, end));
  const query = match?.[1];
  if (query === undefined) return;
  fragment = { start: end - query.length - 1, end };
  const request = sequence;
  error.value = "";
  lookup = setTimeout(async () => {
    try {
      const result = await searchMentionTargets(session.docUuid, query);
      if (request === sequence) {
        targets.value = result;
        choice.value = 0;
      }
    } catch (err) {
      if (request === sequence) report(err);
    }
  }, 160);
}

function onInput() {
  pending.value = [];
  emit("change", body.value);
  updateTargets();
}

function select(target: MentionTarget) {
  if (!fragment) return;
  const name = target.displayName.replace(/[\[\]\r\n]/g, " ").trim() || "User";
  const token = `@[${name}](user:${target.userId}) `;
  const caret = fragment.start + token.length;
  body.value = body.value.slice(0, fragment.start) + token + body.value.slice(fragment.end);
  pending.value = [];
  emit("change", body.value);
  closeTargets();
  void nextTick(() => {
    input.value?.focus();
    input.value?.setSelectionRange(caret, caret);
  });
}

function report(err: unknown) {
  error.value = err instanceof Error ? err.message : "Comment request failed";
}

async function send(skipPrompt = false) {
  if (busy.value || !body.value.trim()) return;
  closeTargets();
  busy.value = true;
  error.value = "";
  try {
    if (!skipPrompt && canMention.value) {
      const warnings = [];
      for (const mention of commentMentions(body.value)) {
        const matches = await searchMentionTargets(session.docUuid, mention.id);
        const user = matches.find((target) => target.userId === mention.id);
        if (!user?.isCollaborator) warnings.push({ ...mention, canGrant: !!user });
      }
      pending.value = warnings;
      if (warnings.length > 0) return;
    }
    await props.submit(body.value);
    body.value = "";
    pending.value = [];
    emit("change", "");
  } catch (err) {
    report(err);
  } finally {
    busy.value = false;
  }
}

async function grant(mention: MentionToken) {
  busy.value = true;
  error.value = "";
  try {
    await addDocMember(session.docUuid, { userId: mention.id, role: "comment", ifMissing: true });
    pending.value = pending.value.filter((item) => item.id !== mention.id);
  } catch (err) {
    report(err);
  } finally {
    busy.value = false;
  }
}

function onKey(event: KeyboardEvent) {
  if (event.isComposing) return;
  if (event.key === "Escape" && fragment) {
    event.preventDefault();
    closeTargets();
  } else if (event.key === "Enter" && (event.metaKey || event.ctrlKey)) {
    event.preventDefault();
    void send();
  } else if (targets.value.length > 0) {
    if (event.key === "ArrowDown" || event.key === "ArrowUp") {
      event.preventDefault();
      choice.value = (choice.value + (event.key === "ArrowDown" ? 1 : -1) + targets.value.length) % targets.value.length;
    } else if (event.key === "Enter") {
      event.preventDefault();
      const target = targets.value[choice.value];
      if (target) select(target);
    }
  }
}

onMounted(() => {
  if (props.autofocus) input.value?.focus();
});
onBeforeUnmount(closeTargets);
</script>

<template>
  <form class="comment-composer" @submit.prevent="send()">
    <div class="composer-box">
      <textarea
        ref="input"
        v-model="body"
        :aria-label="label"
        :placeholder="action === 'Reply' ? 'Reply or @mention...' : label"
        :disabled="busy"
        rows="2"
        data-testid="comment-input"
        @input="onInput"
        @keydown="onKey"
        @blur="closeTargets"
      />
      <div class="composer-foot">
        <span>Markdown<span v-if="canMention"> · @mention</span></span>
        <div class="comment-actions">
          <button v-if="initial !== undefined || autofocus" type="button" class="btn btn-ghost btn-sm" :disabled="busy" @click="emit('cancel')">Cancel</button>
          <button type="submit" class="btn btn-primary btn-sm" :disabled="busy || !body.trim() || pending.length > 0">{{ action }}</button>
        </div>
      </div>
    </div>
    <div v-if="targets.length" class="mention-popover" data-testid="mention-options">
      <div class="mention-pop-head"><span>Members</span><span aria-hidden="true">↑↓ · ↵</span></div>
      <ul class="comment-mention-menu" aria-label="Mention suggestions">
        <li v-for="(target, index) in targets" :key="target.userId">
          <button
            type="button"
            class="mention-item"
            :class="{ 'mention-selected': choice === index }"
            @pointerdown.prevent
            @click="select(target)"
          >
            <span class="mention-item-left">
              <span class="avatar avatar-sm" :class="slotClass(target.colorIndex)" aria-hidden="true">{{ initialsFor(target.displayName) }}</span>
              <span class="member-name">{{ target.displayName }}</span>
            </span>
            <span class="badge" :class="{ 'badge-warn': !target.isCollaborator }">{{ target.isCollaborator ? "Member" : "No access" }}</span>
          </button>
        </li>
      </ul>
    </div>
    <div v-if="pending.length" class="comment-acl-prompt" data-testid="mention-acl-prompt">
      <div v-for="mention in pending" :key="mention.id">
        <span>@{{ mention.name }} cannot view this doc</span>
        <button
          v-if="canGrant && mention.canGrant"
          type="button"
          class="btn"
          :disabled="busy"
          @click="grant(mention)"
        >Grant Comment access</button>
      </div>
      <button type="button" class="btn" :disabled="busy" @click="send(true)">Send anyway</button>
    </div>
    <p v-if="error" class="comment-error" role="alert">{{ error }}</p>
  </form>
</template>
