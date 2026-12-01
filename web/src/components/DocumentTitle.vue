<script setup lang="ts">
import { computed, nextTick, onBeforeUnmount, ref, watch } from "vue";
import { ApiClientError, updateDocMeta } from "../api/client";
import { useDocSessionStore } from "../stores/session";

defineProps<{ inPage?: boolean }>();
const session = useDocSessionStore();

const isEditingTitle = ref<boolean>(false);
const titleDraft = ref<string>("");
const titleError = ref<string | null>(null);
const titleInputRef = ref<HTMLInputElement | null>(null);
let titleCancelled = false;
let titleSaving = false;
let isMounted = true;

onBeforeUnmount(() => {
  isMounted = false;
});

watch(
  () => [session.docUuid, session.docId],
  () => {
    isEditingTitle.value = false;
    titleDraft.value = "";
    titleError.value = null;
    titleCancelled = false;
    titleSaving = false;
  },
);

const displayTitle = computed(() => session.docTitle || session.docId);

const canRenameTitle = computed(
  () =>
    session.canEditRole &&
    session.docUuid.length > 0 &&
    !session.docTrashed &&
    !session.accessRevoked &&
    !session.accessDenied,
);

async function startTitleEdit(): Promise<void> {
  if (!canRenameTitle.value || titleSaving) {
    return;
  }
  titleError.value = null;
  titleDraft.value = displayTitle.value;
  titleCancelled = false;
  titleSaving = false;
  isEditingTitle.value = true;
  await nextTick();
  titleInputRef.value?.focus();
  titleInputRef.value?.select();
}

function cancelTitleEdit(): void {
  titleCancelled = true;
  isEditingTitle.value = false;
  titleDraft.value = "";
}

async function commitTitleEdit(): Promise<void> {
  if (titleCancelled || titleSaving || !isEditingTitle.value) {
    return;
  }
  const trimmed = titleDraft.value.trim();
  const currentUuid = session.docUuid;
  isEditingTitle.value = false;
  if (
    trimmed.length === 0 ||
    trimmed === session.docTitle ||
    currentUuid.length === 0
  ) {
    return;
  }
  titleSaving = true;
  titleError.value = null;
  try {
    const updated = await updateDocMeta(currentUuid, { title: trimmed });
    if (!isMounted || session.docUuid !== currentUuid) {
      return;
    }
    session.applyDocRecord(updated);
    document.title = `${updated.title} · Paraph`;
  } catch (err) {
    if (!isMounted || session.docUuid !== currentUuid) {
      return;
    }
    titleError.value =
      err instanceof ApiClientError
        ? err.message
        : err instanceof Error
          ? err.message
          : "Failed to rename document";
  } finally {
    if (isMounted && session.docUuid === currentUuid) {
      titleSaving = false;
    }
  }
}
</script>

<template>
  <component :is="inPage ? 'h1' : 'div'" :class="inPage ? 'sheet-title' : 'header-title'">
    <input
      v-if="isEditingTitle"
      ref="titleInputRef"
      v-model="titleDraft"
      type="text"
      class="doc-title-input"
      :data-testid="inPage ? undefined : 'editor-doc-title-input'"
      maxlength="200"
      aria-label="Document title"
      @keydown.enter.prevent="commitTitleEdit"
      @keydown.escape.prevent="cancelTitleEdit"
      @blur="commitTitleEdit"
    />
    <button
      v-else-if="canRenameTitle"
      type="button"
      class="doc-slug-title doc-title-btn"
      :data-testid="inPage ? undefined : 'editor-doc-title'"
      :data-doc-slug="session.docId"
      title="Rename document"
      @click="startTitleEdit"
    >
      {{ displayTitle }}
    </button>
    <span
      v-else
      class="doc-slug-title"
      :data-testid="inPage ? undefined : 'editor-doc-title'"
      :data-doc-slug="session.docId"
    >
      {{ displayTitle }}
    </span>

    <span v-if="titleError" class="title-error badge badge-danger" role="alert" :data-testid="inPage ? undefined : 'editor-title-error'">
      {{ titleError }}
    </span>
  </component>
</template>
