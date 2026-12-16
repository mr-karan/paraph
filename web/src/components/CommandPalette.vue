<script setup lang="ts">
import { Bell, CheckCheck, FileText, KeyRound, LayoutTemplate, Moon, Plus, Search, Shield, Sun } from "lucide-vue-next";
import { DialogContent, DialogDescription, DialogOverlay, DialogPortal, DialogRoot, DialogTitle } from "reka-ui";
import { computed, ref, watch } from "vue";
import { useRouter } from "vue-router";
import { createDoc, listDocs, type DocRecord } from "../api/client";
import { useAuthStore } from "../stores/auth";
import { useNotificationsStore } from "../stores/notifications";
import { paletteShortcut, usePaletteStore, type PaletteAction } from "../stores/palette";
import { useDocSessionStore } from "../stores/session";

const palette = usePaletteStore();
const auth = useAuthStore();
const inbox = useNotificationsStore();
const session = useDocSessionStore();
const router = useRouter();

const query = ref("");
const input = ref<HTMLInputElement>();
const docs = ref<DocRecord[]>([]);
const activeIndex = ref(0);
const searchError = ref("");
const loading = ref(false);
const actionError = ref("");
let pendingAction: PaletteAction["run"] | undefined;
let creating = false;

const resultsQuery = ref<string>();
const documentsCurrent = computed(() => resultsQuery.value === query.value.trim());

async function newDocument() {
  if (creating) return;
  creating = true;
  try {
    const doc = await createDoc({ title: "Untitled" });
    await router.push({ name: "document", params: { slug: doc.slug }, state: { focusEditor: true } });
  } finally {
    creating = false;
  }
}

const groups = computed(() => {
  const term = query.value.trim().toLocaleLowerCase();
  const matches = (action: PaletteAction) => action.label.toLocaleLowerCase().includes(term);
  const actions: PaletteAction[] = [
    ...palette.actions,
    {
      id: "theme",
      label: session.theme === "light" ? "Toggle Dark Theme" : "Toggle Light Theme",
      icon: session.theme === "light" ? Moon : Sun,
      run: session.toggleTheme,
    },
  ];
  if (palette.canSearch && !actions.some((action) => action.id === "new")) {
    actions.push({ id: "new", label: "New Document", icon: Plus, run: newDocument });
  }
  if (palette.canSearch && !actions.some((action) => action.id === "new-from-template")) {
    actions.push({
      id: "new-from-template", label: "New document from template", icon: LayoutTemplate,
      run: () => palette.showTemplates(session.docTeamId ?? undefined),
    });
  }
  if (palette.canSearch) {
    actions.push({
      id: "notifications", label: "Open Notifications", icon: Bell,
      run: () => inbox.setOpen(true),
    });
    if (inbox.unreadCount > 0) {
      actions.push({
        id: "read-notifications", label: "Mark All Notifications Read", icon: CheckCheck,
        run: async () => { await inbox.markRead(); },
      });
    }
    if (!auth.demo) actions.push({ id: "api-tokens", label: "Manage API & Agent Tokens (MCP)", icon: KeyRound, run: async () => {
      await router.push({ name: "api-tokens" });
    } });
  }
  if (auth.user?.isInstanceAdmin) {
    actions.push({ id: "admin", label: "Open Admin Console", icon: Shield, run: async () => {
      await router.push({ name: "admin" });
    } });
  }
  return [
    { name: "Jump to Heading", rows: actions.filter((action) => action.group && matches(action)) },
    {
      name: "Documents",
      rows: docs.value.filter((doc) => !doc.trashedAt).map((doc): PaletteAction => ({
        id: `doc-${doc.id}`,
        label: doc.title,
        icon: FileText,
        run: async () => { await router.push({ name: "document", params: { slug: doc.slug } }); },
      })),
    },
    { name: "Actions", rows: actions.filter((action) => !action.group && matches(action)) },
  ];
});
const rows = computed(() => groups.value.flatMap((group) =>
  group.name === "Documents" && !documentsCurrent.value ? [] : group.rows));
const activeRow = computed(() => rows.value[activeIndex.value]);
const rowId = (id: string) => `palette-option-${id}`;

watch([() => palette.open, () => query.value.trim(), () => palette.canSearch], ([open, term, search], _, onCleanup) => {
  searchError.value = "";
  loading.value = open && search;
  if (!open || !search) {
    docs.value = [];
    resultsQuery.value = undefined;
    return;
  }
  let current = true;
  const timer = setTimeout(async () => {
    try {
      const page = await listDocs({ q: term || undefined, limit: 12 });
      if (current) {
        docs.value = page.items;
        resultsQuery.value = term;
      }
    } catch (err) {
      if (current) searchError.value = err instanceof Error ? err.message : "Could not search documents";
    } finally {
      if (current) loading.value = false;
    }
  }, term ? 175 : 0);
  onCleanup(() => {
    current = false;
    clearTimeout(timer);
  });
}, { immediate: true });

watch(query, () => { activeIndex.value = 0; });
watch(rows, (next, previous) => {
  const id = previous[activeIndex.value]?.id;
  const index = next.findIndex((row) => row.id === id);
  activeIndex.value = index < 0 ? 0 : index;
});
watch(activeRow, (row) => {
  if (row) document.getElementById(rowId(row.id))?.scrollIntoView({ block: "nearest" });
}, { flush: "post" });

watch(() => palette.open, (open) => {
  if (open) {
    query.value = "";
    activeIndex.value = 0;
    actionError.value = "";
  }
});

function choose(row: PaletteAction) {
  pendingAction = row.run;
  palette.open = false;
}

function inputKeydown(event: KeyboardEvent) {
  if (event.isComposing || event.ctrlKey || event.metaKey || event.altKey || !rows.value.length) return;
  const last = rows.value.length - 1;
  switch (event.key) {
    case "ArrowDown": activeIndex.value = activeIndex.value === last ? 0 : activeIndex.value + 1; break;
    case "ArrowUp": activeIndex.value = activeIndex.value === 0 ? last : activeIndex.value - 1; break;
    case "Home": activeIndex.value = 0; break;
    case "End": activeIndex.value = last; break;
    case "Enter": if (activeRow.value) choose(activeRow.value); break;
    default: return;
  }
  event.preventDefault();
}

async function closeFocus(event: Event) {
  event.preventDefault();
  palette.restoreFocus();
  const action = pendingAction;
  pendingAction = undefined;
  try {
    await action?.();
  } catch (err) {
    actionError.value = err instanceof Error ? err.message : "Could not run the command";
  }
}

</script>

<template>
  <DialogRoot v-model:open="palette.open">
    <DialogPortal>
      <DialogOverlay class="palette-overlay" />
      <DialogContent class="palette-dialog"
        @open-auto-focus="(event) => { event.preventDefault(); input?.focus(); }"
        @close-auto-focus="closeFocus"
      >
        <DialogTitle class="sr-only">Command palette</DialogTitle>
        <DialogDescription class="sr-only">Search documents, headings, and actions</DialogDescription>
        <div class="palette-search">
          <Search :size="18" aria-hidden="true" />
          <input
            ref="input"
            v-model="query"
            aria-label="Search documents, headings, and actions"
            role="combobox"
            aria-expanded="true"
            aria-controls="palette-results"
            :aria-activedescendant="activeRow && rowId(activeRow.id)"
            autocomplete="off"
            placeholder="Search documents or commands"
            @keydown="inputKeydown"
          />
          <kbd>{{ paletteShortcut }}</kbd>
        </div>
        <div id="palette-results" class="palette-results" role="listbox" aria-label="Commands" :aria-busy="loading">
          <template v-for="group in groups" :key="group.name">
            <div v-if="group.rows.length" class="palette-group" role="group" :aria-label="group.name">
              <div class="palette-group-label" aria-hidden="true">{{ group.name }}</div>
              <button
                v-for="row in group.rows"
                :key="row.id"
                :id="rowId(row.id)"
                type="button"
                role="option"
                tabindex="-1"
                :disabled="group.name === 'Documents' && !documentsCurrent"
                :aria-selected="activeRow?.id === row.id"
                @pointerdown.prevent
                @click="choose(row)"
              >
                <component :is="row.icon" :size="16" aria-hidden="true" />
                <span>{{ row.label }}</span>
                <small v-if="row.detail">{{ row.detail }}</small>
              </button>
            </div>
          </template>
        </div>
        <p v-if="searchError || (!loading && !rows.length)" class="palette-status" role="status">
          {{ searchError || "No matches" }}
        </p>
      </DialogContent>
    </DialogPortal>
  </DialogRoot>
  <div v-if="actionError" class="suggestion-toast" role="alert">
    {{ actionError }}
    <button type="button" class="btn btn-sm" @click="actionError = ''">Dismiss</button>
  </div>
</template>
