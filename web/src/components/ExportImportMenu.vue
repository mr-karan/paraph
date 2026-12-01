<script setup lang="ts">
import { ArrowDownUp } from "lucide-vue-next";
import { computed, ref, watch } from "vue";
import type { DocRole } from "loro-prosemirror";
import {
  DialogClose,
  DialogContent,
  DialogOverlay,
  DialogPortal,
  DialogRoot,
  DialogTitle,
  DropdownMenuContent,
  DropdownMenuItem,
  DropdownMenuPortal,
  DropdownMenuRoot,
  DropdownMenuSeparator,
  DropdownMenuTrigger,
} from "reka-ui";
import {
  downloadDocExport,
  exportDocUrl,
  type DocExportFormat,
  importMarkdownRevision,
  type MarkdownDiffStats,
  type MarkdownImportMode,
} from "../api/client";

import { isNativeMobile } from "../mobile/native";

const props = defineProps<{ docId: string; role: DocRole }>();
const emit = defineEmits<{ imported: [stats: MarkdownDiffStats] }>();

const canEdit = computed(() => props.role === "edit" || props.role === "owner");
const canSuggest = computed(() => canEdit.value || props.role === "suggest");
const trigger = ref<HTMLButtonElement>();
const isOpen = ref(false);
const file = ref<File>();
const mode = ref<MarkdownImportMode>("edit");
const error = ref("");
const running = ref(false);

const exportError = ref("");
const exporting = ref(false);
const exportOptions = [
  { format: "md", label: "Export clean .md" },
  { format: "critic", label: "Export CriticMarkup .md" },
  { format: "zip", label: "Export review bundle (.zip)" },
] satisfies { format: DocExportFormat; label: string }[];

async function exportNative(format: DocExportFormat) {
  if (exporting.value) return;
  exportError.value = "";
  exporting.value = true;
  try {
    await downloadDocExport(props.docId, format);
  } catch (err) {
    exportError.value = err instanceof Error ? err.message : "Could not export the document.";
  } finally {
    exporting.value = false;
  }
}

watch(canEdit, (ok) => {
  if (!ok) mode.value = "suggest";
});

function openImport() {
  file.value = undefined;
  error.value = "";
  mode.value = canEdit.value ? "edit" : "suggest";
  isOpen.value = true;
}

function selectFile(event: Event) {
  if (event.target instanceof HTMLInputElement) {
    file.value = event.target.files?.[0];
    error.value = "";
  }
}

async function submit() {
  const selected = file.value;
  if (!selected || running.value || !canSuggest.value) return;
  if (mode.value === "edit" && !canEdit.value) return;
  if (!/\.(md|markdown)$/i.test(selected.name)) {
    error.value = "Choose a Markdown file";
    return;
  }
  if (selected.size > 2 * 1024 * 1024) {
    error.value = "Choose a Markdown file of at most 2 MiB";
    return;
  }
  running.value = true;
  error.value = "";
  try {
    const markdown = new TextDecoder("utf-8", { fatal: true }).decode(await selected.arrayBuffer());
    const stats = await importMarkdownRevision(props.docId, markdown, mode.value);
    emit("imported", stats);
    isOpen.value = false;
  } catch (err) {
    error.value = err instanceof Error ? err.message : "Could not import the revision";
  } finally {
    running.value = false;
  }
}

function focusTrigger(event: Event) {
  event.preventDefault();
  trigger.value?.focus();
}
</script>

<template>
  <DropdownMenuRoot>
    <DropdownMenuTrigger as-child>
      <button ref="trigger" type="button" class="btn btn-ghost btn-sm export-trigger" aria-label="Export or import document">
        <ArrowDownUp :size="14" />
        <span>Export / Import</span>
      </button>
    </DropdownMenuTrigger>
    <DropdownMenuPortal>
      <DropdownMenuContent
        class="export-menu"
        align="end"
        :side-offset="6"
        @close-auto-focus="(event) => isOpen && event.preventDefault()"
      >
        <template v-for="option in exportOptions" :key="option.format">
          <DropdownMenuItem v-if="isNativeMobile()" :disabled="exporting" @select="exportNative(option.format)">
            {{ option.label }}
          </DropdownMenuItem>
          <DropdownMenuItem v-else as-child>
            <a :href="exportDocUrl(docId, option.format)" download>{{ option.label }}</a>
          </DropdownMenuItem>
        </template>
        <DropdownMenuSeparator v-if="canSuggest" />
        <DropdownMenuItem v-if="canSuggest" @select="openImport">
          Import .md revision
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenuPortal>
  </DropdownMenuRoot>

  <span v-if="exportError" class="title-error badge badge-danger" role="alert">{{ exportError }}</span>

  <DialogRoot v-model:open="isOpen">
    <DialogPortal>
      <DialogOverlay class="import-overlay" />
      <DialogContent
        class="import-dialog"
        :aria-describedby="undefined"
        @close-auto-focus="focusTrigger"
        @escape-key-down="(event) => running && event.preventDefault()"
        @interact-outside="(event) => running && event.preventDefault()"
      >
        <DialogTitle>Import .md revision</DialogTitle>
        <form @submit.prevent="submit">
          <label class="import-file">
            Markdown file
            <input type="file" accept=".md,.markdown,text/markdown" :disabled="running" @change="selectFile" />
          </label>
          <fieldset :disabled="running">
            <legend>Import mode</legend>
            <label v-if="canEdit">
              <input v-model="mode" type="radio" value="edit" />
              Direct edit
            </label>
            <label>
              <input v-model="mode" type="radio" value="suggest" />
              Import as suggestion
            </label>
          </fieldset>
          <p v-if="error" role="alert">{{ error }}</p>
          <div class="import-actions">
            <DialogClose as-child>
              <button type="button" class="btn" :disabled="running">Cancel</button>
            </DialogClose>
            <button type="submit" class="btn btn-primary" :disabled="!file || running || !canSuggest">
              {{ running ? "Importing…" : "Import revision" }}
            </button>
          </div>
        </form>
      </DialogContent>
    </DialogPortal>
  </DialogRoot>
</template>

<style scoped>
.export-menu,
.import-dialog {
  z-index: 60;
  background: var(--bg-surface);
  color: var(--ink-primary);
  border: 1px solid var(--border-subtle);
  border-radius: var(--r-md);
  box-shadow: var(--shadow-md);
  font: 13px var(--font-ui);
}
.export-menu { min-width: 220px; padding: 4px; }
.export-menu :deep([role="menuitem"]) {
  display: block;
  padding: 8px 12px;
  border-radius: var(--r-sm);
  color: inherit;
  text-decoration: none;
  outline: none;
  cursor: pointer;
}
.export-menu :deep([data-highlighted]) { background: var(--bg-hover); }
.export-menu :deep([role="separator"]) { border-top: 1px solid var(--border-subtle); }
.import-overlay { position: fixed; inset: 0; z-index: 59; background: var(--bg-scrim); }
.import-dialog {
  position: fixed;
  inset: 50% auto auto 50%;
  transform: translate(-50%, -50%);
  width: min(420px, calc(100vw - 32px));
  padding: 24px;
}
.import-dialog h2 { margin: 0 0 20px; font-size: 17px; }
.import-file,
.import-dialog fieldset { display: grid; gap: 8px; margin: 0 0 16px; }
.import-dialog legend { margin-bottom: 8px; }
.import-actions { display: flex; gap: 8px; justify-content: flex-end; }
</style>
