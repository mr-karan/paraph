<script setup lang="ts">
import { AlertTriangle } from "lucide-vue-next";
import { computed, nextTick, ref } from "vue";
import { createDoc, importMarkdownRevision, type DocRecord, type EpochConflict } from "../api/client";
import { useAuthStore } from "../stores/auth";
import { unifiedMarkdownDiff } from "../utils/markdown-diff";

const props = defineProps<{
  conflict: EpochConflict;
  title: string;
  discard: () => Promise<void>;
  openCopy: (slug: string) => Promise<void>;
}>();
const auth = useAuthStore();

const message = computed(() => ({
  ERR_ACCOUNT_CHANGED: "Your account changed. Copy your edits before reloading.",
  ERR_WRITE_REJECTED: "The server rejected your edit. Copy it before reloading.",
  ERR_EPOCH_STALE: "The document history was compacted while you were offline.",
  ERR_RESTORE_EPOCH: "The document was restored while you were offline.",
  ERR_WRITE_REVOKED: "Your permission to edit changed while you were offline.",
})[props.conflict.errorCode]);
const busy = ref(false);
const error = ref("");
const copied = ref(false);
const showMarkdown = ref(false);
const clipboardText = ref("");
const markdownInput = ref<HTMLTextAreaElement | null>(null);
let copy: DocRecord | null = null;
let imported = false;

async function saveCopy() {
  const { localMarkdown } = props.conflict;
  if (auth.user === null || localMarkdown === null) return;
  busy.value = true;
  error.value = "";
  try {
    const title = [...props.title].slice(0, 183).join("");
    copy ??= await createDoc({ title: `${title} (offline edits)` });
    if (!imported) {
      await importMarkdownRevision(copy.id, localMarkdown, "edit");
      imported = true;
    }
    await props.openCopy(copy.slug);
  } catch (err) {
    error.value = err instanceof Error ? err.message : "Could not save a copy of your edits.";
  } finally {
    busy.value = false;
  }
}

async function copyMarkdown() {
  const { baselineMarkdown, localMarkdown } = props.conflict;
  if (localMarkdown === null) return;
  clipboardText.value = baselineMarkdown === undefined ? localMarkdown : unifiedMarkdownDiff(baselineMarkdown, localMarkdown);
  try {
    if (!navigator.clipboard) throw new Error("Clipboard unavailable");
    await navigator.clipboard.writeText(clipboardText.value);
    copied.value = true;
  } catch {
    showMarkdown.value = true;
    await nextTick();
    markdownInput.value?.focus();
    markdownInput.value?.select();
    if (document.execCommand("copy")) {
      copied.value = true;
      showMarkdown.value = false;
    }
  }
}

async function discard() {
  if (!window.confirm("Discard your offline edits and reload the document from the server?")) return;
  busy.value = true;
  error.value = "";
  try {
    await props.discard();
  } catch (err) {
    error.value = err instanceof Error ? err.message : "Could not reload the document.";
  } finally {
    busy.value = false;
  }
}
</script>

<template>
  <section class="rescue-banner" data-testid="offline-rescue-banner" aria-label="Offline edits">
    <p class="rescue-message" role="status">
      <AlertTriangle :size="17" />
      <span><strong>Offline edits need your attention.</strong> {{ message }}</span>
    </p>
    <div class="rescue-actions">
      <button v-if="auth.user !== null && conflict.errorCode !== 'ERR_ACCOUNT_CHANGED'"  type="button" class="btn btn-primary" :disabled="busy || conflict.localMarkdown === null" @click="saveCopy">Save my offline edits as a new doc</button>
      <button type="button" class="btn" :disabled="busy || conflict.localMarkdown === null" @click="copyMarkdown">{{ copied ? "Copied" : "Copy Markdown diff" }}</button>
      <button type="button" class="btn" :disabled="busy" @click="discard">Discard local edits &amp; reload</button>
    </div>
    <p v-if="error" role="alert">{{ error }}</p>
    <p v-if="conflict.localMarkdown === null" role="alert">The offline edits could not be exported.</p>
    <p v-else-if="auth.user === null">Use Copy Markdown diff to keep your edits before reloading.</p>
    <textarea
      v-if="showMarkdown"
      ref="markdownInput"
      class="text-input"
      readonly
      aria-label="Copy your offline Markdown"
      :value="clipboardText"
    />
  </section>
</template>
