<script setup lang="ts">
import { ArrowDownUp, LayoutTemplate } from "lucide-vue-next";
import { computed, onScopeDispose, ref, watch } from "vue";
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
  saveDocAsTemplate,
  exportDocUrl,
  type DocExportFormat,
  importMarkdownRevision,
  type MarkdownDiffStats,
  type MarkdownImportMode,
} from "../api/client";

import { isNativeMobile } from "../mobile/native";
import { useAuthStore } from "../stores/auth";
import { usePaletteStore } from "../stores/palette";
import { useDocSessionStore } from "../stores/session";
import { useSuggestionsStore } from "../stores/suggestions";
import { useTeamsStore } from "../stores/teams";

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

const auth = useAuthStore();
const palette = usePaletteStore();
const session = useDocSessionStore();
const suggestions = useSuggestionsStore();
const teams = useTeamsStore();
const canSaveTemplate = computed(() => (auth.authenticated || auth.devOpenAccess) &&
  session.isHydrated && session.connectionStatus === "connected");
const saveOpen = ref(false);
const templateName = ref("");
const templateDescription = ref("");
const templateCategory = ref("");
const unselectedVisibility = "__choose__";
const templateTeamId = ref(unselectedVisibility);
const visibilityHint = computed(() => {
  if (templateTeamId.value === unselectedVisibility) return "Choose who can use this template.";
  if (!templateTeamId.value) return "Visible to every signed-in member of this workspace.";
  const name = teams.mine.find((team) => team.id === templateTeamId.value)?.name ??
    session.docTeamName ?? "the current team";
  return `Visible only to members of ${name} and workspace admins.`;
});
const saveError = ref("");
const teamsError = ref("");
const saving = ref(false);
const canSubmitTemplate = computed(() => canSaveTemplate.value && !saving.value &&
  templateName.value.trim().length > 0 && templateTeamId.value !== unselectedVisibility);
let saveReturnFocus: HTMLElement | undefined;

function openSaveTemplate(focus: HTMLElement | undefined) {
  if (!canSaveTemplate.value) return;
  saveReturnFocus = focus;
  templateName.value = session.docTitle.slice(0, 120);
  templateDescription.value = "";
  templateCategory.value = "";
  templateTeamId.value = session.docTeamId || unselectedVisibility;
  saveError.value = "";
  teamsError.value = "";
  saveOpen.value = true;
  if (auth.authenticated) {
    void teams.refresh().catch(() => { teamsError.value = "Could not load team spaces."; });
  }
}

onScopeDispose(palette.registerActions(() => canSaveTemplate.value ? [{
  id: "save-template", label: "Save document as template", icon: LayoutTemplate,
  run: () => openSaveTemplate(document.activeElement instanceof HTMLElement ? document.activeElement : trigger.value),
}] : []));

async function submitTemplate() {
  if (!canSubmitTemplate.value) return;
  saveError.value = "";
  saving.value = true;
  try {
    const template = await saveDocAsTemplate(props.docId, {
      name: templateName.value.trim(),
      description: templateDescription.value.trim() || undefined,
      category: templateCategory.value || undefined,
      teamId: templateTeamId.value || undefined,
    });
    saveOpen.value = false;
    suggestions.notify(`Template saved · ${template.name}`);
  } catch (err) {
    saveError.value = err instanceof Error ? err.message : "Could not save the template.";
  } finally {
    saving.value = false;
  }
}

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
        @close-auto-focus="(event) => (isOpen || saveOpen) && event.preventDefault()"
      >
        <template v-for="option in exportOptions" :key="option.format">
          <DropdownMenuItem v-if="isNativeMobile()" :disabled="exporting" @select="exportNative(option.format)">
            {{ option.label }}
          </DropdownMenuItem>
          <DropdownMenuItem v-else as-child>
            <a :href="exportDocUrl(docId, option.format)" download>{{ option.label }}</a>
          </DropdownMenuItem>
        </template>
        <DropdownMenuSeparator v-if="canSuggest || canSaveTemplate" />
        <DropdownMenuItem v-if="canSaveTemplate" data-testid="save-as-template-menuitem" @select="openSaveTemplate(trigger)">
          Save as template
        </DropdownMenuItem>
        <DropdownMenuItem v-if="canSuggest" data-testid="import-revision-menuitem" @select="openImport">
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
  <DialogRoot v-model:open="saveOpen">
    <DialogPortal>
      <DialogOverlay class="editorial-dialog-overlay" />
      <DialogContent class="editorial-dialog save-template-dialog" data-testid="save-template-dialog"
        :aria-describedby="undefined"
        @close-auto-focus="(event) => { event.preventDefault(); saveReturnFocus?.focus(); }"
        @escape-key-down="(event) => saving && event.preventDefault()"
        @interact-outside="(event) => saving && event.preventDefault()">
        <header class="editorial-dialog-header">
          <DialogTitle><LayoutTemplate :size="18" /> Save as template</DialogTitle>
        </header>
        <form class="template-fields" @submit.prevent="submitTemplate">
          <label>Name <input v-model="templateName" class="text-input" required maxlength="120" :disabled="saving" /></label>
          <label>Description <textarea v-model="templateDescription" class="text-input" rows="2" maxlength="400" :disabled="saving" /></label>
          <label>
            Category
            <select v-model="templateCategory" class="text-input" :disabled="saving">
              <option value="">Custom</option>
              <option value="engineering">Engineering</option>
              <option value="meetings">Meetings</option>
              <option value="operations">Operations</option>
            </select>
          </label>
          <div class="template-visibility">
            <label>
              Visibility
              <select v-model="templateTeamId" class="text-input" :disabled="saving" aria-describedby="template-visibility-hint">
                <option :value="unselectedVisibility" disabled>Choose template visibility...</option>
                <option value="">Workspace (all members)</option>
                <option v-if="session.docTeamId && !teams.mine.some((team) => team.id === session.docTeamId)"
                  :value="session.docTeamId">{{ session.docTeamName ?? "Current team" }}</option>
                <option v-for="team in teams.mine" :key="team.id" :value="team.id">{{ team.name }}</option>
              </select>
            </label>
            <p id="template-visibility-hint" aria-live="polite">{{ visibilityHint }}</p>
          </div>
          <p v-if="teamsError" role="status">{{ teamsError }}</p>
          <p v-if="saveError" class="comment-error" role="alert">{{ saveError }}</p>
          <footer class="editorial-dialog-actions">
            <DialogClose as-child><button type="button" class="btn" :disabled="saving">Cancel</button></DialogClose>
            <button type="submit" class="btn btn-primary" :disabled="!canSubmitTemplate">
              {{ saving ? "Saving…" : "Save template" }}
            </button>
          </footer>
        </form>
      </DialogContent>
    </DialogPortal>
  </DialogRoot>
</template>

<!-- Unscoped: Reka portals these surfaces to <body>, outside this component's scope attribute. -->
<style>
.export-menu {
  z-index: 60;
  display: flex;
  flex-direction: column;
  gap: 2px;
  min-width: 224px;
  padding: 6px;
  background: var(--bg-surface);
  color: var(--ink-primary);
  border: 1px solid var(--border-strong);
  border-radius: var(--r-md);
  box-shadow: var(--shadow-md);
  font: 13px/1.35 var(--font-ui);
}
.export-menu [role="menuitem"] {
  display: flex;
  align-items: center;
  gap: 8px;
  width: 100%;
  padding: 8px 10px;
  border-radius: var(--r-sm);
  color: inherit;
  text-decoration: none;
  white-space: nowrap;
  outline: none;
  cursor: pointer;
}
.export-menu [role="menuitem"]:is([data-highlighted], :hover, :focus-visible) { background: var(--bg-hover); }
.export-menu [role="menuitem"][data-disabled] { opacity: 0.5; cursor: not-allowed; }
.export-menu [role="separator"] { height: 1px; margin: 4px 2px; background: var(--border-subtle); }

.import-overlay { position: fixed; inset: 0; z-index: 59; background: var(--bg-scrim); }
.import-dialog {
  position: fixed;
  inset: 50% auto auto 50%;
  z-index: 60;
  transform: translate(-50%, -50%);
  width: min(420px, calc(100vw - 32px));
  padding: 24px;
  background: var(--bg-surface);
  color: var(--ink-primary);
  border: 1px solid var(--border-strong);
  border-radius: var(--r-md);
  box-shadow: var(--shadow-md);
  font: 13px/1.35 var(--font-ui);
}
.import-dialog h2 { margin: 0 0 20px; font-size: 17px; }
.import-dialog .import-file,
.import-dialog fieldset { display: grid; gap: 8px; margin: 0 0 16px; padding: 0; border: 0; }
.import-dialog legend { margin-bottom: 8px; padding: 0; font-weight: 600; }
.import-dialog .import-file { font-weight: 600; }
.import-dialog .import-file input { min-inline-size: 0; max-inline-size: 100%; font: inherit; font-weight: 400; color: var(--ink-secondary); }
.import-dialog .import-file input::file-selector-button {
  margin-inline-end: 10px;
  padding: 6px 10px;
  border: 1px solid var(--border-strong);
  border-radius: var(--r-sm);
  background: var(--bg-subtle);
  color: var(--ink-primary);
  font: inherit;
  cursor: pointer;
}
.import-dialog fieldset label { display: flex; align-items: center; gap: 8px; cursor: pointer; }
.import-dialog input[type="radio"] { margin: 0; accent-color: var(--accent); }
.import-dialog [role="alert"] { margin: 0 0 16px; color: var(--status-danger-fg); }
.import-dialog .import-actions { display: flex; gap: 8px; justify-content: flex-end; }
</style>
