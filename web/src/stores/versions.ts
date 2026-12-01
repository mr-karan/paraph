import { defineStore } from "pinia";
import { ref, shallowRef } from "vue";
import {
  createVersion, getVersion, getVersionDiff, listVersions, restoreVersion,
  type DiffBlock, type VersionDetail, type VersionSummary,
} from "../api/client";

export const useVersionsStore = defineStore("versions", () => {
  const open = ref(false);
  const versions = shallowRef<VersionSummary[]>([]);
  const selection = ref("");
  const compareTo = ref("current");
  const detail = shallowRef<VersionDetail | null>(null);
  const diff = shallowRef<DiffBlock[] | null>(null);
  const hasMore = ref(false);
  const loading = ref(false);
  const loadingOlder = ref(false);
  const selecting = ref(false);
  const saving = ref(false);
  const error = ref("");
  let generation = 0;
  let listRequest = 0;
  let selectionRequest = 0;
  let loadedFirstPage = false;

  function reset() {
    generation += 1;
    listRequest += 1;
    selectionRequest += 1;
    open.value = false;
    versions.value = [];
    selection.value = "";
    compareTo.value = "current";
    detail.value = null;
    diff.value = null;
    hasMore.value = false;
    loading.value = false;
    loadingOlder.value = false;
    loadedFirstPage = false;
    selecting.value = false;
    saving.value = false;
    error.value = "";
  }

  function merge(items: VersionSummary[]) {
    const byId = new Map(versions.value.map((version) => [version.id, version]));
    for (const version of items) byId.set(version.id, version);
    versions.value = [...byId.values()].sort((a, b) => b.versionNum - a.versionNum);
  }

  async function load(docId: string) {
    const request = ++listRequest;
    loading.value = true;
    error.value = "";
    try {
      const page = await listVersions(docId);
      if (request !== listRequest) return;
      merge(page);
      if (!loadedFirstPage) {
        hasMore.value = page.length === 100;
        loadedFirstPage = true;
      }
    } catch (err) {
      if (request === listRequest) error.value = err instanceof Error ? err.message : "Could not load versions.";
    } finally {
      if (request === listRequest) loading.value = false;
    }
  }

  async function loadOlder(docId: string) {
    const before = versions.value.at(-1)?.versionNum;
    if (!hasMore.value || loadingOlder.value || before === undefined) return;
    const token = generation;
    loadingOlder.value = true;
    error.value = "";
    try {
      const page = await listVersions(docId, before);
      if (token !== generation) return;
      merge(page);
      hasMore.value = page.length === 100;
    } catch (err) {
      if (token === generation) error.value = err instanceof Error ? err.message : "Could not load older versions.";
    } finally {
      if (token === generation) loadingOlder.value = false;
    }
  }

  async function select(docId: string, versionId: string, target = "current") {
    const request = ++selectionRequest;
    selection.value = versionId;
    compareTo.value = target;
    detail.value = null;
    diff.value = null;
    selecting.value = true;
    error.value = "";
    try {
      const [version, blocks] = await Promise.all([
        getVersion(docId, versionId),
        target === "current"
          ? getVersionDiff(docId, versionId)
          : getVersionDiff(docId, target, versionId),
      ]);
      if (request !== selectionRequest) return;
      detail.value = version;
      diff.value = blocks;
    } catch (err) {
      if (request === selectionRequest) error.value = err instanceof Error ? err.message : "Could not compare versions.";
    } finally {
      if (request === selectionRequest) selecting.value = false;
    }
  }

  async function save(docId: string, operation: { kind: "manual"; label: string } | { kind: "restore"; versionId: string }) {
    if (saving.value) return false;
    const token = generation;
    saving.value = true;
    error.value = "";
    try {
      const version = operation.kind === "manual"
        ? await createVersion(docId, operation.label)
        : await restoreVersion(docId, operation.versionId);
      if (token !== generation) return false;
      merge([version]);
      await select(docId, version.id);
      return token === generation;
    } catch (err) {
      if (token === generation) error.value = err instanceof Error ? err.message : "Could not save the version.";
      return false;
    } finally {
      if (token === generation) saving.value = false;
    }
  }

  function onVersionCreated(docId: string) {
    if (open.value) void load(docId);
  }

  return { open, versions, selection, compareTo, detail, diff, hasMore, loading, loadingOlder, selecting, saving, error,
    reset, load, loadOlder, select, save, onVersionCreated };
});
