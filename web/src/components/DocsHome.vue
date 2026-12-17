<script setup lang="ts">
import { isNativeMobile } from "../mobile/native";
import { formatRelativeTime, initialsFor, slotClass } from "../utils/presentation";
import {
  ChevronRight, Folder as FolderIcon, FolderInput, FolderPlus,
  FileText,
  LogOut,
  Moon,
  Pencil,
  LayoutTemplate,
  Plus,
  RotateCcw,
  Search,
  Sun,
  Tag,
  Trash2,
  Upload,
  X,
} from "lucide-vue-next";
import {
  PopoverContent,
  PopoverPortal,
  PopoverRoot,
  PopoverAnchor,
} from "reka-ui";
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from "vue";
import { useRouter } from "vue-router";
import {
  ApiClientError,
  createDoc,
  type DocRecord,
  type DocStatusFilter,
  fetchHealth,
  type HealthInfo,
  importMarkdownRevision,
  listDocs, listFolders, takeEmbeddedHomeData, type DocListPage, type Folder,
  restoreDoc,
  trashDoc,
  updateDocMeta,
} from "../api/client";
import { useAuthStore } from "../stores/auth";
import { usePaletteStore } from "../stores/palette";
import { useDocSessionStore } from "../stores/session";
import { useTeamsStore } from "../stores/teams";
import { useSuggestionsStore } from "../stores/suggestions";
import CommandPaletteTrigger from "./CommandPaletteTrigger.vue";
import FolderDialog, { type FolderAction } from "./FolderDialog.vue";
import ListActions, { type ListAction } from "./ListActions.vue";
import NotificationsBell from "./NotificationsBell.vue";

const router = useRouter();
const auth = useAuthStore();
const session = useDocSessionStore();
const palette = usePaletteStore();
const teams = useTeamsStore();
const space = ref("all");
const inTrash = computed(() => space.value === "trash");
const activeTeamId = computed(() => teams.mine.find(team => team.id === space.value)?.id);
const tabs = computed(() => [
  { id: "all", name: "All" },
  { id: "personal", name: "Personal" },
  ...teams.mine,
  { id: "trash", name: "Trash" },
]);

function selectSpace(id: string) {
  if (space.value === id) return;
  space.value = id;
  if (inTrash.value) {
    statusFilter.value = "all";
    selectedTag.value = "";
  }
  void loadDocs();
}

function navigateTabs(event: KeyboardEvent) {
  const buttons = (event.currentTarget as HTMLElement).querySelectorAll<HTMLButtonElement>('[role="tab"]');
  const index = [...buttons].indexOf(event.target as HTMLButtonElement);
  const last = buttons.length - 1;
  const next = { ArrowLeft: index ? index - 1 : last, ArrowRight: index === last ? 0 : index + 1,
    Home: 0, End: last }[event.key];
  if (next === undefined) return;
  event.preventDefault();
  buttons[next]?.focus();
  buttons[next]?.click();
}

const menuQuery = matchMedia("(max-width: 600px), (pointer: coarse)");
const compactActions = ref(menuQuery.matches);
function updateActions() {
  compactActions.value = menuQuery.matches;
}

const signingOut = ref<boolean>(false);

const PAGE_SIZE = 50;

const health = ref<HealthInfo | null>(null);
const docs = ref<DocRecord[]>([]);
const total = ref<number>(0);
const availableTags = ref<string[]>([]);
const loading = ref<boolean>(true);
const loadingMore = ref<boolean>(false);
const creating = ref<boolean>(false);
const importInput = ref<HTMLInputElement>();
const errorMessage = ref<string | null>(null);
const teamSpacesError = ref("");

const statusFilter = ref<DocStatusFilter>("all");
const selectedTag = ref<string>("");
const searchInput = ref<string>("");
const searchInputRef = ref<HTMLInputElement | null>(null);

const renamingDocId = ref<string | null>(null);
const renameDraft = ref<string>("");
const renameInputRef = ref<HTMLInputElement | null>(null);
let renameCancelled = false;
let renameSaving = false;

let actionTrigger: HTMLElement | null = null;
const openTagPopoverDocId = ref<string | null>(null);
const newTagDraft = ref<string>("");
const tagSaving = ref<boolean>(false);

let searchDebounceTimer: ReturnType<typeof setTimeout> | null = null;
let fetchSequence = 0;
let isMounted = true;

function canEditDoc(doc: DocRecord): boolean {
  if (auth.devOpenAccess) {
    return true;
  }
  return doc.effectiveRole === "edit" || doc.effectiveRole === "owner";
}

function canFile(doc: DocRecord) {
  if (!canEditDoc(doc)) return false;
  if (auth.devOpenAccess) return true;
  if (!auth.authenticated) return false;
  if (doc.folderId) return true;
  return doc.teamId ? auth.user?.isInstanceAdmin || teams.mine.some(t => t.id === doc.teamId)
    : doc.ownerId === auth.user?.id;
}

function canManageDoc(doc: DocRecord): boolean {
  if (auth.devOpenAccess) {
    return true;
  }
  return doc.effectiveRole === "owner";
}

const folders = ref<Folder[]>([]);
const collapsedFolders = ref(new Set<string>());
const collapsedResults = ref(new Set<string>());
watch([searchInput, statusFilter, selectedTag], () => collapsedResults.value.clear());
const folderError = ref("");
const folderAction = ref<FolderAction | null>(null);

function folderActions(folder: Folder): ListAction[] {
  return [
    { label: "New subfolder", icon: FolderPlus, run: () => {
      folderAction.value = { kind: "New folder", parentId: folder.id, teamId: folder.teamId };
    } },
    { label: "Rename folder", icon: Pencil, run: () => { folderAction.value = { kind: "Rename folder", folder }; } },
    { label: "Move folder", icon: FolderInput, run: () => { folderAction.value = { kind: "Move folder", folder }; } },
    { label: "Delete folder", icon: Trash2, danger: true, run: () => { folderAction.value = { kind: "Delete folder", folder }; } },
  ];
}

function documentActions(doc: DocRecord): ListAction[] {
  const actions: ListAction[] = [];
  if (canFile(doc)) actions.push({
    label: "Move to folder", icon: FolderInput, run: () => {
      folderAction.value = { kind: "Move to folder", docId: doc.id, folderId: doc.folderId, teamId: doc.teamId, ownerId: doc.ownerId };
    },
  });
  actions.push(
    { label: "Rename document", icon: Pencil, testId: "btn-doc-rename", run: () => startRename(doc) },
    { label: "Edit tags", icon: Tag, testId: "btn-doc-tags", run: () => handleTagPopoverOpen(doc, true) },
  );
  if (canManageDoc(doc)) actions.push({
    label: "Move to trash", icon: Trash2, testId: "btn-doc-trash", danger: true, run: () => handleTrashDoc(doc),
  });
  return actions;
}

type Row =
  | { kind: "folder"; folder: Folder; depth: number; count: number }
  | { kind: "doc"; doc: DocRecord; depth: number };

const filtering = computed(() => Boolean(searchInput.value.trim() || selectedTag.value || statusFilter.value !== "all"));
// Reveal matches without disturbing the user's collapsed folders when filters clear.
const collapsed = computed(() => filtering.value ? collapsedResults.value : collapsedFolders.value);
const groups = computed(() => {
  const visible = folders.value.filter(f => !inTrash.value &&
    (space.value === "all" || f.teamId === (activeTeamId.value ?? null)));
  const byId = new Map(visible.map(folder => [folder.id, folder]));
  const children = new Map<string, Folder[]>();
  const filed = new Map<string, DocRecord[]>();
  const counts = new Map<string, number>();
  for (const folder of visible) {
    if (!folder.parentId || !byId.has(folder.parentId)) continue;
    const siblings = children.get(folder.parentId) ?? [];
    siblings.push(folder);
    children.set(folder.parentId, siblings);
  }
  for (const doc of docs.value) {
    let folder = doc.folderId && byId.get(doc.folderId);
    if (!folder) continue;
    const siblings = filed.get(folder.id) ?? [];
    siblings.push(doc);
    filed.set(folder.id, siblings);
    while (folder) {
      counts.set(folder.id, (counts.get(folder.id) ?? 0) + 1);
      folder = folder.parentId && byId.get(folder.parentId);
    }
  }

  const scopes = new Set([...visible.map(f => f.teamId), ...docs.value.map(d => d.teamId)]);
  return [...scopes].map(teamId => {
    const rows: Row[] = [];
    const name = teamId ? teams.mine.find(t => t.id === teamId)?.name ??
      docs.value.find(d => d.teamId === teamId)?.teamName ?? "Team" : "Personal";
    function branch(folder: Folder, depth: number) {
      const count = counts.get(folder.id) ?? 0;
      if (filtering.value && !count) return;
      rows.push({ kind: "folder", folder, depth, count });
      if (collapsed.value.has(folder.id)) return;
      for (const doc of filed.get(folder.id) ?? []) rows.push({ kind: "doc", doc, depth: depth + 1 });
      for (const child of children.get(folder.id) ?? []) branch(child, depth + 1);
    }
    for (const doc of docs.value) {
      if (doc.teamId === teamId && (!doc.folderId || !byId.has(doc.folderId))) rows.push({ kind: "doc", doc, depth: 0 });
    }
    for (const folder of visible) {
      if (folder.teamId === teamId && (!folder.parentId || !byId.has(folder.parentId))) branch(folder, 0);
    }
    return { teamId, name, rows };
  }).filter(group => group.rows.length);
});

function toggleFolder(id: string) {
  if (!collapsed.value.delete(id)) collapsed.value.add(id);
}
async function refreshFolders() {
  folderError.value = "";
  try { folders.value = await listFolders(); }
  catch (err) { folderError.value = formatError(err); }
}
async function folderSaved() {
  folderAction.value = null;
  await Promise.all([refreshFolders(), loadDocs()]);
}

const statuses = {
  all: "Any status",
  draft: "Draft",
  in_review: "In review",
  approved: "Approved",
  approved_outdated: "Approval outdated",
  changes_requested: "Changes requested",
} satisfies Record<Exclude<DocStatusFilter, "trash">, string>;

function reviewLabel(status: string) {
  if (status === "all" || status === "draft" || !Object.hasOwn(statuses, status)) return "";
  return statuses[status as keyof typeof statuses];
}

const dbBackendLabel = computed(() => {
  if (!health.value) {
    return null;
  }
  return health.value.db === "postgres" ? "PostgreSQL" : "SQLite WAL";
});

const countLabel = computed(() =>
  total.value === 1 ? "1 document" : `${total.value} documents`,
);

const hasActiveFilters = computed(() => filtering.value || space.value !== "all");

const showSignedInAccount = computed(
  () => !auth.devOpenAccess && auth.authenticated && auth.user !== null,
);

async function handleSignOut(): Promise<void> {
  if (signingOut.value) {
    return;
  }
  signingOut.value = true;
  errorMessage.value = null;
  try {
    await auth.signOut();
    await router.push({ name: "login" });
  } catch (err) {
    errorMessage.value = formatError(err);
  } finally {
    signingOut.value = false;
  }
}

function formatError(err: unknown): string {
  if (err instanceof ApiClientError) {
    return err.message;
  }
  if (err instanceof Error) {
    return err.message;
  }
  return "Unexpected request error";
}

async function loadHealth(): Promise<void> {
  try {
    health.value = await fetchHealth();
  } catch (err) {
    errorMessage.value = formatError(err);
  }
}

function fetchPage(offset: number) {
  return listDocs({
    q: searchInput.value.trim() || undefined,
    status: inTrash.value ? "trash" : statusFilter.value,
    teamId: activeTeamId.value,
    scope: activeTeamId.value ? undefined : space.value === "personal" ? "personal" : "all",
    tag: selectedTag.value || undefined,
    limit: PAGE_SIZE,
    offset,
  });
}

async function loadDocs(initialPage?: DocListPage): Promise<void> {
  if (searchDebounceTimer !== null) {
    clearTimeout(searchDebounceTimer);
    searchDebounceTimer = null;
  }
  const seq = ++fetchSequence;
  loading.value = true;
  loadingMore.value = false;
  try {
    const page = initialPage ?? await fetchPage(0);
    if (seq !== fetchSequence) {
      return;
    }
    docs.value = page.items;
    total.value = page.total;
    availableTags.value = page.availableTags;
    errorMessage.value = null;
  } catch (err) {
    if (seq !== fetchSequence) {
      return;
    }
    if (err instanceof ApiClientError && err.status === 401) {
      auth.invalidate();
      await router.replace({ name: "login", query: { next: "/" } });
      return;
    }
    errorMessage.value = formatError(err);
  } finally {
    if (seq === fetchSequence) {
      loading.value = false;
    }
  }
}

async function loadMoreDocs(): Promise<void> {
  if (loading.value || loadingMore.value || docs.value.length >= total.value) {
    return;
  }
  const seq = fetchSequence;
  loadingMore.value = true;
  try {
    const page = await fetchPage(docs.value.length);
    if (seq !== fetchSequence) {
      return;
    }
    const existingIds = new Set(docs.value.map((item) => item.id));
    const appended = page.items.filter((item) => !existingIds.has(item.id));
    docs.value = [...docs.value, ...appended];
    total.value = page.total;
    availableTags.value = page.availableTags;
    errorMessage.value = null;
  } catch (err) {
    if (seq !== fetchSequence) {
      return;
    }
    if (err instanceof ApiClientError && err.status === 401) {
      auth.invalidate();
      await router.replace({ name: "login", query: { next: "/" } });
      return;
    }
    errorMessage.value = formatError(err);
  } finally {
    if (seq === fetchSequence) {
      loadingMore.value = false;
    }
  }
}

function scheduleSearchFetch(): void {
  if (searchDebounceTimer !== null) {
    clearTimeout(searchDebounceTimer);
  }
  searchDebounceTimer = setTimeout(() => {
    searchDebounceTimer = null;
    void loadDocs();
  }, 180);
}

function clearSearch(): void {
  searchInput.value = "";
  void loadDocs();
}

function handleSearchEscape(): void {
  if (searchInput.value.length > 0) {
    clearSearch();
  }
  searchInputRef.value?.blur();
}

function clearAllFilters(): void {
  space.value = "all";
  searchInput.value = "";
  selectedTag.value = "";
  statusFilter.value = "all";
  void loadDocs();
}

async function handleCreateDoc(): Promise<void> {
  if (creating.value) {
    return;
  }
  creating.value = true;
  errorMessage.value = null;
  try {
    const created = await createDoc({ title: "Untitled", teamId: activeTeamId.value });
    if (isMounted) {
      await router.push({ name: "document", params: { slug: created.slug }, state: { focusEditor: true } });
    }
  } catch (err) {
    errorMessage.value = formatError(err);
  } finally {
    creating.value = false;
  }
}

const unregisterPalette = palette.registerActions(() => [
  { id: "new", label: "New Document", icon: Plus, run: handleCreateDoc },
  { id: "new-from-template", label: "New document from template", icon: LayoutTemplate,
    run: () => palette.showTemplates(activeTeamId.value) },
]);

async function handleImportDoc(event: Event): Promise<void> {
  if (!(event.target instanceof HTMLInputElement)) return;
  const file = event.target.files?.[0];
  event.target.value = "";
  if (!file || creating.value) return;
  const teamId = activeTeamId.value;
  creating.value = true;
  errorMessage.value = null;
  try {
    if (!/\.(md|markdown)$/i.test(file.name)) throw new Error("Choose a Markdown file");
    if (file.size > 2 * 1024 * 1024) throw new Error("Choose a Markdown file of at most 2 MiB");
    const markdown = new TextDecoder("utf-8", { fatal: true }).decode(await file.arrayBuffer());
    const heading = markdown.match(/^#[ \t]+(.+)$/m)?.[1]?.replace(/[ \t]+#+[ \t]*$/, "").trim();
    const filename = file.name.replace(/\.(md|markdown)$/i, "").trim();
    const title = Array.from(heading || filename || "Untitled").slice(0, 200).join("");
    if (!isMounted) return;
    const created = await createDoc({ title, teamId });
    let warnings: string[];
    try {
      ({ warnings } = await importMarkdownRevision(created.id, markdown, "edit"));
    } catch (error) {
      let message = `Could not import "${file.name}". ${formatError(error)}`;
      try {
        await trashDoc(created.id);
      } catch (cleanupError) {
        if (isMounted) await loadDocs();
        message += ` Could not move "${created.title}" to Trash. ${formatError(cleanupError)}`;
      }
      throw new Error(message);
    }
    if (isMounted) {
      await router.push({ name: "document", params: { slug: created.slug }, state: { focusEditor: true } });
      if (warnings.length) useSuggestionsStore().notify(warnings.join(" "));
    }
  } catch (error) {
    if (isMounted) errorMessage.value = formatError(error);
  } finally {
    creating.value = false;
  }
}

function handleRowClick(doc: DocRecord): void {
  if (doc.trashedAt !== null) {
    return;
  }
  if (renamingDocId.value === doc.id || openTagPopoverDocId.value === doc.id) {
    return;
  }
  void router.push({ name: "document", params: { slug: doc.slug } });
}

function setRenameInputEl(el: unknown): void {
  if (el instanceof HTMLInputElement) {
    renameInputRef.value = el;
  }
}

async function startRename(doc: DocRecord): Promise<void> {
  if (!canEditDoc(doc)) {
    return;
  }
  openTagPopoverDocId.value = null;
  actionTrigger = document.activeElement as HTMLElement;
  renamingDocId.value = doc.id;
  renameDraft.value = doc.title;
  renameCancelled = false;
  renameSaving = false;
  await nextTick();
  if (!isMounted) {
    return;
  }
  renameInputRef.value?.focus();
  renameInputRef.value?.select();
}

function cancelRename(): void {
  renameCancelled = true;
  actionTrigger?.focus();
  renamingDocId.value = null;
  renameDraft.value = "";
}

async function commitRename(doc: DocRecord): Promise<void> {
  if (renameCancelled || renameSaving || renamingDocId.value !== doc.id) {
    return;
  }
  const trimmed = renameDraft.value.trim();
  renamingDocId.value = null;
  if (document.activeElement === renameInputRef.value) actionTrigger?.focus();
  if (trimmed.length === 0 || trimmed === doc.title) {
    return;
  }
  renameSaving = true;
  errorMessage.value = null;
  try {
    const updated = await updateDocMeta(doc.id, { title: trimmed });
    if (!isMounted) {
      return;
    }
    docs.value = docs.value.map((item) =>
      item.id === updated.id ? updated : item,
    );
  } catch (err) {
    if (isMounted) {
      errorMessage.value = formatError(err);
    }
  } finally {
    if (isMounted) {
      renameSaving = false;
    }
  }
}

function handleTagPopoverOpen(doc: DocRecord, open: boolean): void {
  if (open) {
    if (!canEditDoc(doc)) {
      return;
    }
    renamingDocId.value = null;
    actionTrigger = document.activeElement as HTMLElement;
    openTagPopoverDocId.value = doc.id;
    newTagDraft.value = "";
  } else if (openTagPopoverDocId.value === doc.id) {
    openTagPopoverDocId.value = null;
    newTagDraft.value = "";
  }
}

function normalizeTagDraft(raw: string): string {
  return raw.trim().replace(/^#+/, "").trim();
}

async function addTagToDoc(doc: DocRecord): Promise<void> {
  if (tagSaving.value || !canEditDoc(doc)) {
    return;
  }
  const cleaned = normalizeTagDraft(newTagDraft.value);
  if (cleaned.length === 0) {
    return;
  }
  if (doc.tags.includes(cleaned)) {
    newTagDraft.value = "";
    return;
  }
  const nextTags = [...doc.tags, cleaned];
  tagSaving.value = true;
  errorMessage.value = null;
  try {
    const updated = await updateDocMeta(doc.id, { tags: nextTags });
    if (!isMounted) {
      return;
    }
    docs.value = docs.value.map((item) =>
      item.id === updated.id ? updated : item,
    );
    newTagDraft.value = "";
    await loadDocs();
  } catch (err) {
    if (isMounted) {
      errorMessage.value = formatError(err);
    }
  } finally {
    if (isMounted) {
      tagSaving.value = false;
    }
  }
}

async function removeTagFromDoc(doc: DocRecord, tagToRemove: string): Promise<void> {
  if (tagSaving.value || !canEditDoc(doc)) {
    return;
  }
  const nextTags = doc.tags.filter((tag) => tag !== tagToRemove);
  tagSaving.value = true;
  errorMessage.value = null;
  try {
    const updated = await updateDocMeta(doc.id, { tags: nextTags });
    if (!isMounted) {
      return;
    }
    docs.value = docs.value.map((item) =>
      item.id === updated.id ? updated : item,
    );
    await loadDocs();
  } catch (err) {
    if (isMounted) {
      errorMessage.value = formatError(err);
    }
  } finally {
    if (isMounted) {
      tagSaving.value = false;
    }
  }
}

async function handleTrashDoc(doc: DocRecord): Promise<void> {
  if (!canManageDoc(doc)) {
    return;
  }
  errorMessage.value = null;
  try {
    await trashDoc(doc.id);
    if (!isMounted) {
      return;
    }
    await loadDocs();
  } catch (err) {
    if (isMounted) {
      errorMessage.value = formatError(err);
    }
  }
}

async function handleRestoreDoc(doc: DocRecord): Promise<void> {
  if (!canManageDoc(doc)) {
    return;
  }
  errorMessage.value = null;
  try {
    await restoreDoc(doc.id);
    if (!isMounted) {
      return;
    }
    await loadDocs();
  } catch (err) {
    if (isMounted) {
      errorMessage.value = formatError(err);
    }
  }
}

function handleGlobalKeydown(event: KeyboardEvent): void {
  if (
    event.key !== "/" ||
    event.metaKey ||
    event.ctrlKey ||
    event.altKey
  ) {
    return;
  }
  const target = event.target;
  if (
    target instanceof HTMLInputElement ||
    target instanceof HTMLTextAreaElement ||
    target instanceof HTMLSelectElement ||
    (target instanceof HTMLElement && target.isContentEditable)
  ) {
    return;
  }
  event.preventDefault();
  searchInputRef.value?.focus();
}

onMounted(() => {
  document.title = "Documents · Paraph";
  session.setTheme(session.theme);
  menuQuery.addEventListener("change", updateActions);
  window.addEventListener("keydown", handleGlobalKeydown);
  const canList = auth.authenticated || auth.devOpenAccess;
  const initial = takeEmbeddedHomeData(auth.user?.id);
  if (canList) {
    if (initial.folders) folders.value = initial.folders;
    else void refreshFolders();
  }
  void Promise.all([loadHealth(), loadDocs(canList ? initial.docs : undefined)]);
  if (auth.authenticated) {
    if (initial.teams) teams.mine = initial.teams;
    else void teams.refresh().catch((err: unknown) => {
      if (isMounted) teamSpacesError.value = formatError(err);
    });
  }
});

onBeforeUnmount(() => {
  isMounted = false;
  unregisterPalette();
  menuQuery.removeEventListener("change", updateActions);
  window.removeEventListener("keydown", handleGlobalKeydown);
  if (searchDebounceTimer !== null) {
    clearTimeout(searchDebounceTimer);
    searchDebounceTimer = null;
  }
});
</script>

<template>
  <div class="paraph-shell">
    <header class="app-header home-header docs-home-header">
      <div class="header-left">
        <span class="brand-lockup" aria-label="Paraph">
          <svg width="20" height="20" aria-hidden="true"><use href="#icon-paraph" /></svg>
          <span>Paraph</span>
        </span>
        <span class="crumb-sep">/</span>
        <span class="home-crumb">Documents</span>
        <span
          v-if="dbBackendLabel"
          class="badge"
          data-testid="db-backend-badge"
        >
          <span class="badge-dot db-dot-ok" />
          {{ dbBackendLabel }}
        </span>
      </div>

      <div class="header-right">
        <RouterLink v-if="auth.user?.isInstanceAdmin" to="/admin" class="btn btn-ghost" data-testid="link-admin-console">Admin</RouterLink>
        <RouterLink v-if="!auth.demo && (auth.authenticated || auth.devOpenAccess)" :to="{ name: 'api-tokens' }" class="btn btn-ghost" data-testid="link-api-tokens">API &amp; MCP</RouterLink>
        <CommandPaletteTrigger />

        <button
          type="button"
          class="btn btn-ghost home-import-doc"
          aria-label="Import .md"
          :disabled="creating"
          @click="importInput?.click()"
        ><Upload :size="14" /><span>Import .md</span></button>
        <input ref="importInput" type="file" accept=".md,.markdown,text/markdown" hidden @change="handleImportDoc" />

        <div class="home-create-actions">
          <button
            type="button"
            class="btn btn-primary home-new-doc"
            data-testid="btn-new-doc"
            :disabled="creating"
            @click="handleCreateDoc"
          >
            <Plus :size="14" />
            <span>New doc</span>
          </button>

          <button
            type="button"
            class="btn btn-ghost home-template-trigger"
            data-testid="new-from-template-btn"
            aria-label="New from template"
            title="New from template"
            :disabled="creating"
            @click="palette.showTemplates(activeTeamId, $event.currentTarget)"
          ><LayoutTemplate :size="15" /><span>New from template</span></button>
        </div>

        <NotificationsBell v-if="auth.authenticated || auth.devOpenAccess" />

        <button
          type="button"
          class="btn btn-ghost btn-icon"
          data-testid="toggle-theme"
          :aria-label="session.theme === 'light' ? 'Switch to dark theme' : 'Switch to light theme'"
          :title="session.theme === 'light' ? 'Switch to dark theme' : 'Switch to light theme'"
          @click="session.toggleTheme()"
        >
          <Moon v-if="session.theme === 'light'" :size="14" />
          <Sun v-else :size="14" />
        </button>

        <template v-if="showSignedInAccount && auth.user">
          <span
            class="user-account-pill"
            :title="auth.user.email"
            data-testid="header-user-badge"
          >
            <span
              :class="['avatar', 'user-pill-avatar', slotClass(auth.user.colorIndex)]"
            >
              {{ initialsFor(auth.user.displayName) }}
            </span>
            <span class="sr-only">{{ auth.user.displayName }}</span>
          </span>
          <button
            type="button"
            class="btn btn-ghost btn-icon"
            aria-label="Sign out"
            title="Sign out"
            :disabled="signingOut"
            data-testid="btn-sign-out"
            @click="handleSignOut"
          >
            <LogOut :size="14" />
          </button>
        </template>
      </div>
    </header>

    <main class="home-wrap">
      <div class="home-container">
        <div class="home-hero">
          <div>
            <h1 class="home-title">Documents</h1>
            <RouterLink v-if="isNativeMobile()" to="/connect" class="btn btn-ghost native-switch">
              Switch server
            </RouterLink>
          </div>
          <button v-if="(auth.authenticated || auth.devOpenAccess) && !inTrash" class="btn new-folder"
            @click="folderAction = { kind: 'New folder', parentId: null, teamId: activeTeamId ?? null }">
            <FolderPlus :size="15" />New folder
          </button>
        </div>

        <div class="space-tabs" role="tablist" aria-label="Spaces" @keydown="navigateTabs">
          <button v-for="tab in tabs" :id="`space-${tab.id}`" :key="tab.id"
            type="button" role="tab" aria-controls="documents-panel"
            :aria-selected="space === tab.id" :tabindex="space === tab.id ? 0 : -1"
            :data-testid="tab.id === 'trash' ? 'filter-status-trash' : undefined"
            :title="tab.name" @click="selectSpace(tab.id)">
            {{ tab.name }}
          </button>
        </div>
        <p v-if="teamSpacesError" class="comment-error" role="alert">{{ teamSpacesError }}</p>

        <div id="documents-panel" role="tabpanel" :aria-labelledby="`space-${space}`" :aria-busy="loading">
          <div class="search-filter-bar">
            <div class="search-box">
              <Search :size="15" class="search-icon" />
              <input
                ref="searchInputRef"
                v-model="searchInput"
                type="text"
                placeholder="Search documents"
                aria-label="Search documents"
                data-testid="docs-search-input"
                @input="scheduleSearchFetch"
                @keydown.escape.prevent="handleSearchEscape"
              />
              <button
                v-if="searchInput.length > 0"
                type="button"
                class="search-clear-btn"
                aria-label="Clear search"
                data-testid="btn-clear-search"
                @click="clearSearch"
              >
                <X :size="13" />
              </button>
              <span v-else class="kbd">/</span>
            </div>
            <select v-if="!inTrash" v-model="statusFilter" aria-label="Status" @change="loadDocs()">
              <option v-for="(label, value) in statuses" :key="value" :value="value"
                :data-testid="`filter-status-${value}`">{{ label }}</option>
            </select>
            <select v-model="selectedTag" aria-label="Tag" @change="loadDocs()">
              <option value="" data-testid="tag-chip-all">Any tag</option>
              <option v-for="tag in availableTags" :key="tag" :value="tag" :data-testid="`tag-chip-${tag}`">#{{ tag }}</option>
            </select>
          </div>
          <span class="sr-only" role="status" data-testid="docs-count">{{ loading ? "Loading…" : countLabel }}</span>

          <div
            v-if="errorMessage"
            class="docs-error-banner"
            role="alert"
            data-testid="docs-error-banner"
          >
            <span>{{ errorMessage }}</span>
            <button
              type="button"
              class="row-action-btn"
              aria-label="Dismiss error"
              @click="errorMessage = null"
            >
              <X :size="14" />
            </button>
          </div>

          <p v-if="folderError" role="alert" class="comment-error">{{ folderError }}</p>
          <FolderDialog v-if="folderAction" :action="folderAction" @close="folderAction = null" @saved="folderSaved" />
          <div v-if="groups.length" class="doc-list" data-testid="docs-list">
            <section v-for="group in groups" :key="group.teamId ?? 'personal'">
              <h2 v-if="space === 'all'" class="folder-space">{{ group.name }}</h2>
              <template v-for="row in group.rows" :key="row.kind === 'folder' ? row.folder.id : row.doc.id">
                <div v-if="row.kind === 'folder'" class="folder-row" :style="{ '--depth': row.depth }">
                  <button class="folder-toggle" :aria-expanded="!collapsed.has(row.folder.id)" @click="toggleFolder(row.folder.id)">
                    <ChevronRight :size="15" /><FolderIcon :size="15" />
                    <span class="folder-name" :title="row.folder.name">{{ row.folder.name }}</span>
                    <span class="folder-count tabular" :title="docs.length < total ? 'Documents loaded so far' : undefined">
                      {{ row.count }}{{ docs.length < total ? '+' : '' }}
                    </span>
                  </button>
                  <ListActions :actions="folderActions(row.folder)" :compact="compactActions" :label="`Actions for ${row.folder.name}`" />
                </div>
                <div v-else
                  :style="{ '--depth': row.depth }"
                  class="doc-row"
                  :class="{ 'doc-row-trashed': row.doc.trashedAt !== null }"
                  data-testid="doc-row"
                  :data-doc-slug="row.doc.slug"
                  :data-doc-id="row.doc.id"
                  @click="handleRowClick(row.doc)"
                >
                  <div class="doc-title-line">
                    <div v-if="renamingDocId === row.doc.id" class="doc-row-title" @click.stop>
                      <input
                        :ref="setRenameInputEl"
                        v-model="renameDraft"
                        type="text"
                        class="doc-rename-input"
                        data-testid="doc-rename-input"
                        maxlength="200"
                        aria-label="Rename document"
                        @keydown.enter.prevent="commitRename(row.doc)"
                        @keydown.escape.prevent="cancelRename"
                        @blur="commitRename(row.doc)"
                      />
                    </div>
                    <span v-else-if="row.doc.trashedAt" class="doc-row-title" :title="row.doc.title">{{ row.doc.title }}</span>
                    <button v-else type="button" class="doc-row-title" :title="row.doc.title">{{ row.doc.title }}</button>
                    <span v-if="row.doc.tags.length" class="doc-meta-tag" :title="`#${row.doc.tags.join(' #')}`">
                      #{{ row.doc.tags.join(" #") }}
                    </span>
                  </div>
                  <div class="doc-row-sub">{{ row.doc.excerpt }}</div>
                  <div v-if="!row.doc.trashedAt && (reviewLabel(row.doc.reviewStatus) || row.doc.openSuggestionsCount)"
                    class="doc-col-status">
                    <span v-if="reviewLabel(row.doc.reviewStatus)" :class="row.doc.reviewStatus">
                      {{ reviewLabel(row.doc.reviewStatus) }}
                    </span>
                    <span v-if="row.doc.openSuggestionsCount > 0" class="doc-sug-count tabular">
                      {{ row.doc.openSuggestionsCount }} {{ row.doc.openSuggestionsCount === 1 ? "suggestion" : "suggestions" }}
                    </span>
                  </div>
                  <span :class="['avatar', 'doc-owner-avatar', slotClass(row.doc.ownerColorIndex)]"
                    :title="row.doc.ownerName" :aria-label="`Owner: ${row.doc.ownerName}`" data-testid="doc-owner-avatar">
                    {{ initialsFor(row.doc.ownerName) }}
                  </span>
                  <time class="doc-col-edited tabular" :datetime="row.doc.updatedAt">
                    {{ formatRelativeTime(row.doc.updatedAt) }}
                  </time>
                  <button v-if="row.doc.trashedAt && canManageDoc(row.doc)" type="button"
                    class="btn doc-restore" data-testid="btn-doc-restore" @click.stop="handleRestoreDoc(row.doc)">
                    <RotateCcw :size="13" />Restore
                  </button>
                  <PopoverRoot v-else-if="!row.doc.trashedAt && canEditDoc(row.doc)"
                    :open="openTagPopoverDocId === row.doc.id"
                    @update:open="(open) => handleTagPopoverOpen(row.doc, open)">
                    <PopoverAnchor class="doc-col-actions" @click.stop>
                      <ListActions :actions="documentActions(row.doc)" :compact="compactActions"
                        :label="`Actions for ${row.doc.title}`" />
                    </PopoverAnchor>
                    <PopoverPortal>
                      <PopoverContent
                        class="tag-popover"
                        aria-label="Edit tags"
                        @escape-key-down="actionTrigger?.focus()"
                        side="bottom"
                        align="end"
                        :side-offset="6"
                        @click.stop
                      >
                        <div class="tag-popover-head">Tags</div>
                        <div v-if="row.doc.tags.length > 0" class="tag-popover-list">
                          <span
                            v-for="tag in row.doc.tags"
                            :key="tag"
                            class="tag-popover-pill"
                          >
                            #{{ tag }}
                            <button
                              type="button"
                              class="tag-pill-remove"
                              :aria-label="`Remove tag ${tag}`"
                              :disabled="tagSaving"
                              @click.stop="removeTagFromDoc(row.doc, tag)"
                            >
                              <X :size="11" />
                            </button>
                          </span>
                        </div>
                        <form
                          class="tag-popover-form"
                          @submit.prevent="addTagToDoc(row.doc)"
                        >
                          <input
                            v-model="newTagDraft"
                            type="text"
                            class="tag-popover-input"
                            placeholder="Add tag..."
                            maxlength="32"
                            aria-label="Add tag"
                            data-testid="doc-tags-input"
                          />
                          <button
                            type="submit"
                            class="btn btn-primary"
                            data-testid="btn-doc-tag-add"
                            :disabled="tagSaving || normalizeTagDraft(newTagDraft).length === 0"
                          >
                            Add
                          </button>
                        </form>
                      </PopoverContent>
                    </PopoverPortal>
                  </PopoverRoot>
                </div>
              </template>
            </section>
          </div>

          <div
            v-if="docs.length > 0 && docs.length < total"
            class="docs-load-more"
          >
            <button
              type="button"
              class="btn"
              data-testid="btn-load-more"
              :disabled="loadingMore || loading"
              @click="loadMoreDocs"
            >
              {{
                loadingMore
                  ? "Loading..."
                  : `Load more (${docs.length} of ${total})`
              }}
            </button>
          </div>

          <div v-if="!loading && !errorMessage && !docs.length" data-testid="docs-empty-state"
            :class="hasActiveFilters ? 'docs-no-results' : 'empty-cta-card'">
            <template v-if="hasActiveFilters">
              No documents
              <button v-if="filtering" type="button" data-testid="btn-clear-filters" @click="clearAllFilters">
                Clear filters
              </button>
            </template>
            <template v-else>
              <div class="docs-empty-icon" aria-hidden="true"><FileText :size="18" /></div>
              <div class="docs-empty-title">No documents yet</div>
              <button
                type="button"
                class="btn btn-primary"
                data-testid="btn-empty-new-doc"
                :disabled="creating"
                @click="handleCreateDoc"
              >
                <Plus :size="14" />
                <span>New doc</span>
              </button>
            </template>
          </div>
        </div>
      </div>
    </main>
  </div>
</template>
