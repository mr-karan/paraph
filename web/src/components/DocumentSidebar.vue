<script setup lang="ts">
import { ChevronRight, FileText, Folder as FolderIcon, PanelLeftClose } from "lucide-vue-next";
import { computed, nextTick, ref, shallowRef, useTemplateRef, watch } from "vue";
import { listDocs, listFolders, type DocRecord, type Folder } from "../api/client";
import { openFolders } from "../editor/document-sidebar";
import { useDocSessionStore } from "../stores/session";

// Keyed by space in the parent, so `teamId` never changes here.
const props = defineProps<{ teamId: string | null; name: string }>();
const emit = defineEmits<{ close: [] }>();
const session = useDocSessionStore();

const ROOT = "";
const PAGE_SIZE = 100;
const folders = shallowRef<Folder[]>([]);
/** Documents of each open folder. A closed folder has no entry, so opening it loads a fresh list. */
const contents = ref(new Map<string, DocRecord[]>());
const error = ref("");
const panel = useTemplateRef<HTMLElement>("panel");

async function fetchDocs(folder: string): Promise<DocRecord[]> {
  const filter = folder ? { folderId: folder }
    : { unfiled: true, ...(props.teamId ? { teamId: props.teamId } : { scope: "personal" as const }) };
  const docs = new Map<string, DocRecord>();
  for (let offset = 0; ; offset += PAGE_SIZE) {
    const page = await listDocs({ ...filter, limit: PAGE_SIZE, offset });
    for (const doc of page.items) docs.set(doc.id, doc);
    if (offset + PAGE_SIZE >= page.total) break;
  }
  return [...docs.values()].sort((a, b) => a.title.localeCompare(b.title, undefined, { numeric: true }));
}

function report(err: unknown) {
  error.value = err instanceof Error ? err.message : String(err);
}

watch(() => [session.docUuid, session.docFolderId] as const, async ([docId, folderId], _, onCleanup) => {
  if (!docId) return;
  let current = true;
  onCleanup(() => { current = false; });
  try {
    const all = await listFolders(props.teamId ?? undefined);
    if (!current) return;
    folders.value = all.filter(folder => folder.teamId === props.teamId);
    const byId = new Map(folders.value.map(folder => [folder.id, folder]));
    for (let folder = byId.get(folderId ?? ""); folder; folder = byId.get(folder.parentId ?? "")) openFolders.value.add(folder.id);
    const keys = [ROOT, ...[...openFolders.value].filter(id => byId.has(id))];
    const lists = await Promise.all(keys.map(fetchDocs));
    if (!current) return;
    keys.forEach((key, index) => { if (key === ROOT || openFolders.value.has(key)) contents.value.set(key, lists[index]!); });
    error.value = "";
    await nextTick();
    panel.value?.querySelector('[aria-current="page"]')?.scrollIntoView({ block: "nearest" });
  } catch (err) {
    if (current) report(err);
  }
}, { immediate: true });

async function toggleFolder(id: string) {
  if (openFolders.value.delete(id)) {
    contents.value.delete(id);
    return;
  }
  openFolders.value.add(id);
  try {
    const docs = await fetchDocs(id);
    if (openFolders.value.has(id)) contents.value.set(id, docs);
    error.value = "";
  } catch (err) {
    report(err);
  }
}

type Row =
  | { kind: "folder"; id: string; label: string; depth: number }
  | { kind: "doc"; id: string; label: string; depth: number; slug: string }
  | { kind: "empty"; id: string; depth: number };

const rows = computed(() => {
  const result: Row[] = [];
  const ids = new Set(folders.value.map(folder => folder.id));
  function branch(parent: string, depth: number) {
    const docs = contents.value.get(parent);
    const children = folders.value.filter(folder => (folder.parentId && ids.has(folder.parentId) ? folder.parentId : ROOT) === parent);
    for (const doc of docs ?? []) {
      result.push({ kind: "doc", id: doc.id, slug: doc.slug, depth, label: doc.id === session.docUuid ? session.docTitle : doc.title });
    }
    for (const folder of children) {
      result.push({ kind: "folder", id: folder.id, label: folder.name, depth });
      if (openFolders.value.has(folder.id)) branch(folder.id, depth + 1);
    }
    if (docs && !docs.length && !children.length) result.push({ kind: "empty", id: `${parent}-empty`, depth });
  }
  branch(ROOT, 0);
  return result;
});
</script>

<template>
  <aside id="document-sidebar" ref="panel" class="outline-rail document-sidebar" data-testid="document-sidebar" aria-labelledby="document-sidebar-title">
    <header class="outline-header">
      <h2 id="document-sidebar-title" :title="name">{{ name }}</h2>
      <button class="btn btn-ghost btn-icon" type="button" aria-label="Close documents" @click="emit('close')">
        <PanelLeftClose :size="16" />
      </button>
    </header>
    <p v-if="error" class="comment-error" role="alert">{{ error }}</p>
    <nav aria-label="Documents in this space">
      <ul>
        <li v-for="row in rows" :key="row.id" :style="{ '--depth': row.depth }">
          <button v-if="row.kind === 'folder'" type="button" :aria-expanded="openFolders.has(row.id)" :title="row.label"
            @click="toggleFolder(row.id)">
            <ChevronRight class="document-sidebar-chevron" :size="14" aria-hidden="true" />
            <FolderIcon :size="14" aria-hidden="true" /><span>{{ row.label }}</span>
          </button>
          <RouterLink v-else-if="row.kind === 'doc'" :to="{ name: 'document', params: { slug: row.slug } }" :title="row.label"
            :aria-current="row.slug === session.docId ? 'page' : undefined">
            <FileText :size="14" aria-hidden="true" /><span>{{ row.label }}</span>
          </RouterLink>
          <p v-else class="document-sidebar-empty">No documents</p>
        </li>
      </ul>
    </nav>
  </aside>
</template>
