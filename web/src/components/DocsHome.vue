<script setup lang="ts">
import { isNativeMobile } from "../mobile/native";
import { formatRelativeTime, initialsFor, slotClass } from "../utils/presentation";
import {
  Check, ChevronRight, Folder as FolderIcon, FolderInput, FolderPlus,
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
  PopoverTrigger,
} from "reka-ui";
import { computed, nextTick, onBeforeUnmount, onMounted, ref } from "vue";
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
import CommandPaletteTrigger from "./CommandPaletteTrigger.vue";
import FolderDialog, { type FolderAction } from "./FolderDialog.vue";
import NotificationsBell from "./NotificationsBell.vue";

const router = useRouter();
const auth = useAuthStore();
const session = useDocSessionStore();
const palette = usePaletteStore();
const teams = useTeamsStore();
type Space = { kind: "all" | "personal" } | { kind: "team"; teamId: string };
const space = ref<Space>({ kind: "all" });
const activeTeamId = computed(() => space.value.kind === "team" ? space.value.teamId : undefined);

function selectSpace(next: Space) {
  if (searchDebounceTimer !== null) {
    clearTimeout(searchDebounceTimer);
    searchDebounceTimer = null;
  }
  space.value = next;
  void loadDocs();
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
const folderActions = [{ kind: "Rename folder", icon: Pencil }, { kind: "Move folder", icon: FolderInput }, { kind: "Delete folder", icon: Trash2 }] as const;
const collapsed = ref(new Set<string>());
const folderError = ref("");
const folderAction = ref<FolderAction | null>(null);
type Row = { kind: "space"; name: string; key: string } |
  { kind: "folder"; folder: Folder; depth: number; key: string } |
  { kind: "doc"; doc: DocRecord; depth: number; key: string };

const rows = computed(() => {
  const result: Row[] = [];
  const visible = folders.value.filter(f => space.value.kind === "all" || f.teamId === (activeTeamId.value ?? null));
  const visibleIds = new Set(visible.map(f => f.id));
  const children = new Map<string, Folder[]>();
  const filed = new Map<string, DocRecord[]>();
  for (const folder of visible) {
    if (!folder.parentId) continue;
    const siblings = children.get(folder.parentId) ?? [];
    siblings.push(folder);
    children.set(folder.parentId, siblings);
  }
  for (const doc of docs.value) {
    if (!doc.folderId) continue;
    const siblings = filed.get(doc.folderId) ?? [];
    siblings.push(doc);
    filed.set(doc.folderId, siblings);
  }
  function documents(list: DocRecord[], depth: number) {
    for (const doc of list) result.push({ kind: "doc", doc, depth, key: doc.id });
  }
  function branch(folder: Folder, depth: number) {
    result.push({ kind: "folder", key: folder.id, folder, depth });
    if (collapsed.value.has(folder.id)) return;
    for (const sub of children.get(folder.id) ?? []) branch(sub, depth + 1);
    documents(filed.get(folder.id) ?? [], depth + 1);
  }
  if (!visible.length || statusFilter.value !== "all" || selectedTag.value || searchInput.value.trim()) documents(docs.value, 0);
  else {
    const scopes = new Set([...visible.map(f => f.teamId), ...docs.value.map(doc => doc.teamId)]);
    for (const teamId of scopes) {
      if (space.value.kind === "all") result.push({ kind: "space", key: "space-" + teamId,
        name: teamId ? teams.mine.find(t => t.id === teamId)?.name ?? docs.value.find(d => d.teamId === teamId)?.teamName ?? "Team" : "Personal" });
      for (const folder of visible.filter(f => f.teamId === teamId && !f.parentId)) branch(folder, 0);
      documents(docs.value.filter(d => d.teamId === teamId && (!d.folderId || !visibleIds.has(d.folderId))), 0);
    }
  }
  return result;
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

const STATUS_TABS: ReadonlyArray<{
  value: DocStatusFilter;
  label: string;
  testId: string;
}> = [
  { value: "all", label: "All", testId: "filter-status-all" },
  { value: "draft", label: "Draft", testId: "filter-status-draft" },
  { value: "in_review", label: "In review", testId: "filter-status-in_review" },
  { value: "approved", label: "Approved", testId: "filter-status-approved" },
  { value: "trash", label: "Trash", testId: "filter-status-trash" },
];

const dbBackendLabel = computed(() => {
  if (!health.value) {
    return null;
  }
  return health.value.db === "postgres" ? "PostgreSQL" : "SQLite WAL";
});

const countLabel = computed(() =>
  total.value === 1 ? "1 document" : `${total.value} documents`,
);

const hasActiveFilters = computed(
  () =>
    searchInput.value.trim().length > 0 ||
    selectedTag.value.length > 0 ||
    statusFilter.value !== "all" ||
    space.value.kind !== "all",
);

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

async function loadDocs(initialPage?: DocListPage): Promise<void> {
  const seq = ++fetchSequence;
  loading.value = true;
  loadingMore.value = false;
  try {
    const page = initialPage ?? await listDocs({
      q: searchInput.value.trim() || undefined,
      status: statusFilter.value,
      teamId: activeTeamId.value,
      scope: space.value.kind === "team" ? undefined : space.value.kind,
      tag: selectedTag.value || undefined,
      limit: PAGE_SIZE,
      offset: 0,
    });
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
    const page = await listDocs({
      q: searchInput.value.trim() || undefined,
      status: statusFilter.value,
      teamId: activeTeamId.value,
      scope: space.value.kind === "team" ? undefined : space.value.kind,
      tag: selectedTag.value || undefined,
      limit: PAGE_SIZE,
      offset: docs.value.length,
    });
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

function handleSearchInput(): void {
  scheduleSearchFetch();
}

function clearSearch(): void {
  if (searchDebounceTimer !== null) {
    clearTimeout(searchDebounceTimer);
    searchDebounceTimer = null;
  }
  searchInput.value = "";
  void loadDocs();
}

function handleSearchEscape(): void {
  if (searchInput.value.length > 0) {
    clearSearch();
  }
  searchInputRef.value?.blur();
}

function selectStatus(next: DocStatusFilter): void {
  if (statusFilter.value === next) {
    return;
  }
  if (searchDebounceTimer !== null) {
    clearTimeout(searchDebounceTimer);
    searchDebounceTimer = null;
  }
  statusFilter.value = next;
  if (next === "trash") {
    selectedTag.value = "";
  }
  void loadDocs();
}

function selectTag(tag: string): void {
  if (searchDebounceTimer !== null) {
    clearTimeout(searchDebounceTimer);
    searchDebounceTimer = null;
  }
  selectedTag.value = selectedTag.value === tag ? "" : tag;
  void loadDocs();
}

function clearAllFilters(): void {
  space.value = { kind: "all" };
  if (searchDebounceTimer !== null) {
    clearTimeout(searchDebounceTimer);
    searchDebounceTimer = null;
  }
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
    try {
      await importMarkdownRevision(created.id, markdown, "edit");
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
    if (isMounted) await router.push({ name: "document", params: { slug: created.slug }, state: { focusEditor: true } });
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
  renamingDocId.value = null;
  renameDraft.value = "";
}

async function commitRename(doc: DocRecord): Promise<void> {
  if (renameCancelled || renameSaving || renamingDocId.value !== doc.id) {
    return;
  }
  const trimmed = renameDraft.value.trim();
  renamingDocId.value = null;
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

function statusBadgeMeta(doc: DocRecord): {
  label: string;
  cssClass: string;
  showDot: boolean;
  showCheck: boolean;
} {
  if (doc.trashedAt !== null) {
    return {
      label: "Trashed",
      cssClass: "badge badge-danger",
      showDot: false,
      showCheck: false,
    };
  }
  switch (doc.reviewStatus) {
    case "in_review":
      return {
        label: "In review",
        cssClass: "badge badge-warn",
        showDot: true,
        showCheck: false,
      };
    case "approved":
      return {
        label: "Approved",
        cssClass: "badge badge-ok",
        showDot: false,
        showCheck: true,
      };
    case "approved_outdated":
      return {
        label: "Outdated",
        cssClass: "badge badge-warn",
        showDot: true,
        showCheck: false,
      };
    case "changes_requested":
      return {
        label: "Changes requested",
        cssClass: "badge badge-danger",
        showDot: false,
        showCheck: false,
      };
    default:
      return {
        label: "Draft",
        cssClass: "badge",
        showDot: false,
        showCheck: false,
      };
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
            <div class="home-count tabular" data-testid="docs-count">
              {{ countLabel }}
            </div>
          </div>

          <div class="seg-group home-status-group" role="group" aria-label="Status filter">
            <button
              v-for="tab in STATUS_TABS"
              :key="tab.value"
              type="button"
              :class="['seg-btn', statusFilter === tab.value ? 'active' : '']"
              :data-testid="tab.testId"
              @click="selectStatus(tab.value)"
            >
              {{ tab.label }}
            </button>
          </div>
        </div>

        <div class="team-spaces">
          <span class="team-spaces-label" id="team-spaces-label">Team spaces</span>
          <div class="team-spaces-pills" role="group" aria-labelledby="team-spaces-label">
            <button type="button" class="tag-chip" :class="{ active: space.kind === 'all' }"
              :aria-pressed="space.kind === 'all'" @click="selectSpace({ kind: 'all' })">All</button>
            <button type="button" class="tag-chip" :class="{ active: space.kind === 'personal' }"
              :aria-pressed="space.kind === 'personal'" @click="selectSpace({ kind: 'personal' })">Personal</button>
            <button v-for="team in teams.mine" :key="team.id" type="button" class="tag-chip team-chip"
              :class="{ active: activeTeamId === team.id }" :aria-pressed="activeTeamId === team.id"
              @click="selectSpace({ kind: 'team', teamId: team.id })">
              <span :class="['team-dot', slotClass(team.colorIndex)]" aria-hidden="true" />{{ team.name }}
            </button>
          </div>
        </div>
        <p v-if="teamSpacesError" class="comment-error" role="alert">{{ teamSpacesError }}</p>

        <div class="search-filter-bar">
          <div class="search-box">
            <Search :size="15" class="search-icon" />
            <input
              ref="searchInputRef"
              v-model="searchInput"
              type="text"
              placeholder="Search titles or document prose..."
              aria-label="Search documents"
              data-testid="docs-search-input"
              @input="handleSearchInput"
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
        </div>

        <div class="tag-bar" role="group" aria-label="Filter by tag">
          <button
            type="button"
            :class="['tag-chip', selectedTag === '' ? 'active' : '']"
            data-testid="tag-chip-all"
            @click="selectTag('')"
          >
            All tags
          </button>
          <button
            v-for="tag in availableTags"
            :key="tag"
            type="button"
            :class="['tag-chip', selectedTag === tag ? 'active' : '']"
            :data-testid="`tag-chip-${tag}`"
            @click="selectTag(tag)"
          >
            #{{ tag }}
          </button>
        </div>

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
        <button v-if="(auth.authenticated || auth.devOpenAccess) && statusFilter !== 'trash'" class="btn new-folder"
          @click="folderAction = { kind: 'New folder', parentId: null, teamId: activeTeamId ?? null }"><FolderPlus :size="15" />New folder</button>
        <FolderDialog v-if="folderAction" :action="folderAction" @close="folderAction = null" @saved="folderSaved" />
        <div v-if="rows.length" class="doc-list" data-testid="docs-list">
          <div class="doc-row doc-row-head" aria-hidden="true">
            <span>Document</span>
            <span>Tags</span>
            <span>Owner</span>
            <span>Status</span>
            <span class="doc-col-right">Updated</span>
            <span class="sr-only">Actions</span>
          </div>

          <template v-for="row in rows" :key="row.key">
          <div v-if="row.kind === 'space'" class="folder-space">{{ row.name }}</div>
          <div v-else-if="row.kind === 'folder'" class="folder-row" :style="{ '--depth': row.depth }">
            <button class="folder-toggle" :aria-expanded="!collapsed.has(row.folder.id)" @click="toggleFolder(row.folder.id)">
              <ChevronRight :size="14" /><FolderIcon :size="15" />{{ row.folder.name }}
            </button>
            <button class="row-action-btn" aria-label="New subfolder" title="New subfolder" @click="folderAction = { kind: 'New folder', parentId: row.folder.id, teamId: row.folder.teamId }"><FolderPlus :size="14" /></button>
            <button v-for="item in folderActions" :key="item.kind" class="row-action-btn" :aria-label="item.kind" :title="item.kind"
              @click="folderAction = { kind: item.kind, folder: row.folder }"><component :is="item.icon" :size="14" /></button>
          </div>
          <div v-else
            :style="{ '--depth': row.depth }"
            :class="['doc-row', row.doc.trashedAt !== null ? 'doc-row-trashed' : '']"
            data-testid="doc-row"
            :data-doc-slug="row.doc.slug"
            :data-doc-id="row.doc.id"
            :tabindex="row.doc.trashedAt === null ? 0 : undefined"
            @click="handleRowClick(row.doc)"
            @keydown.enter.self="handleRowClick(row.doc)"
          >
            <div :class="['doc-col-main', { 'folder-doc': row.depth > 0 }]">
              <div class="doc-main-copy">
                <div v-if="renamingDocId === row.doc.id" @click.stop>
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
                <div v-else class="doc-row-title">{{ row.doc.title }}</div>
                <span v-if="row.doc.teamName" class="badge doc-team-badge">{{ row.doc.teamName }}</span>
                <div v-if="row.doc.excerpt" class="doc-row-sub">{{ row.doc.excerpt }}</div>
              </div>
            </div>

            <div class="doc-col-tags">
              <span
                v-for="tag in row.doc.tags"
                :key="tag"
                class="doc-meta-tag"
              >
                #{{ tag }}
              </span>
            </div>

            <div class="doc-col-people presence-cluster">
              <span
                :class="['avatar', 'doc-owner-avatar', slotClass(row.doc.ownerColorIndex)]"
                :title="row.doc.ownerName"
                :aria-label="`Owner: ${row.doc.ownerName}`"
                data-testid="doc-owner-avatar"
              >
                {{ initialsFor(row.doc.ownerName) }}
              </span>
            </div>

            <div class="doc-col-status">
              <span :class="statusBadgeMeta(row.doc).cssClass">
                <span v-if="statusBadgeMeta(row.doc).showDot" class="badge-dot" />
                <Check
                  v-else-if="statusBadgeMeta(row.doc).showCheck"
                  :size="11"
                />
                {{ statusBadgeMeta(row.doc).label }}
              </span>
              <span
                v-if="row.doc.openSuggestionsCount > 0 && row.doc.trashedAt === null"
                class="doc-sug-count tabular"
              >
                {{
                  row.doc.openSuggestionsCount === 1
                    ? "1 suggestion"
                    : `${row.doc.openSuggestionsCount} suggestions`
                }}
              </span>
            </div>

            <div class="doc-col-edited tabular">
              {{ formatRelativeTime(row.doc.updatedAt) }}
            </div>

            <div class="doc-col-actions" @click.stop>
              <template v-if="row.doc.trashedAt === null">
                <button v-if="canFile(row.doc)"
                  class="row-action-btn" title="Move to folder" aria-label="Move to folder"
                  @click="folderAction = { kind: 'Move to folder', docId: row.doc.id, folderId: row.doc.folderId, teamId: row.doc.teamId, ownerId: row.doc.ownerId }"><FolderInput :size="14" /></button>
                <button
                  v-if="canEditDoc(row.doc)"
                  type="button"
                  class="row-action-btn"
                  title="Rename"
                  aria-label="Rename document"
                  data-testid="btn-doc-rename"
                  @click.stop="startRename(row.doc)"
                >
                  <Pencil :size="14" />
                </button>

                <PopoverRoot
                  v-if="canEditDoc(row.doc)"
                  :open="openTagPopoverDocId === row.doc.id"
                  @update:open="(open) => handleTagPopoverOpen(row.doc, open)"
                >
                  <PopoverTrigger as-child>
                    <button
                      type="button"
                      class="row-action-btn"
                      title="Edit tags"
                      aria-label="Edit tags"
                      data-testid="btn-doc-tags"
                      @click.stop
                    >
                      <Tag :size="14" />
                    </button>
                  </PopoverTrigger>
                  <PopoverPortal>
                    <PopoverContent
                      class="tag-popover"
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

                <button
                  v-if="canManageDoc(row.doc)"
                  type="button"
                  class="row-action-btn row-action-danger"
                  title="Move to trash"
                  aria-label="Move to trash"
                  data-testid="btn-doc-trash"
                  @click.stop="handleTrashDoc(row.doc)"
                >
                  <Trash2 :size="14" />
                </button>
              </template>

              <template v-else-if="canManageDoc(row.doc)">
                <button
                  type="button"
                  class="btn"
                  data-testid="btn-doc-restore"
                  @click.stop="handleRestoreDoc(row.doc)"
                >
                  <RotateCcw :size="13" />
                  <span>Restore</span>
                </button>
              </template>
            </div>
          </div>
          </template>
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

        <div
          v-if="!loading && (docs.length === 0 || !hasActiveFilters)"
          class="empty-cta-card"
          :data-testid="docs.length === 0 ? 'docs-empty-state' : undefined"
        >
          <div class="docs-empty-icon" aria-hidden="true">
            <FileText :size="18" />
          </div>
          <div class="docs-empty-title">
            {{
              hasActiveFilters
                ? statusFilter === "trash" && searchInput.trim().length === 0
                  ? "Trash is empty"
                  : "No matching documents"
                : "New Markdown document"
            }}
          </div>
          <button
            v-if="hasActiveFilters"
            type="button"
            class="btn"
            data-testid="btn-clear-filters"
            @click="clearAllFilters"
          >
            Clear filters
          </button>
          <button
            v-else
            type="button"
            class="btn btn-primary"
            data-testid="btn-empty-new-doc"
            :disabled="creating"
            @click="handleCreateDoc"
          >
            <Plus :size="14" />
            <span>New doc</span>
          </button>
        </div>
      </div>
    </main>
  </div>
</template>

<style scoped>
.new-folder { margin-bottom: 12px; }
.folder-space { padding: 8px 16px; font-weight: 600; background: var(--bg-subtle); }
.folder-row { display: flex; align-items: center; padding: 6px 12px; padding-left: calc(12px + min(var(--depth) * 14px, 14vw)); border-top: 1px solid var(--border-subtle); }
.folder-toggle { display: flex; align-items: center; gap: 8px; margin-right: auto; padding: 6px; overflow-wrap: anywhere; text-align: left; }
.folder-toggle[aria-expanded="true"] svg:first-child { transform: rotate(90deg); }
.folder-doc { padding-inline-start: calc(28px + min(var(--depth) * 14px, 14vw)); }
</style>
