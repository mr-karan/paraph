<script setup lang="ts">
import { isAgentActor } from "../utils/presentation";
import AuthorName from "./AuthorName.vue";
import { ArrowLeft, RotateCcw, Star } from "lucide-vue-next";
import { DialogClose, DialogContent, DialogDescription, DialogOverlay, DialogPortal, DialogRoot, DialogTitle } from "reka-ui";
import { computed, onMounted, ref } from "vue";
import { useDocSessionStore } from "../stores/session";
import { useVersionsStore } from "../stores/versions";
import { formatRelativeTime, slotClass } from "../utils/presentation";
import type { VersionAuthor, VersionKind } from "../api/client";
import AuthorDiff from "./AuthorDiff.vue";

const props = defineProps<{ canWrite: boolean }>();
const session = useDocSessionStore();
const history = useVersionsStore();
const label = ref("");
const namedOnly = ref(false);
const preview = ref(false);
const confirming = ref(false);

const kindLabels: Record<VersionKind, string> = {
  auto: "Auto", manual: "Manual", approval: "Approval", restore: "Restore", import: "Import",
};
const visibleVersions = computed(() => namedOnly.value ? history.versions.filter(version => version.label) : history.versions);
const selected = computed(() => history.versions.find(version => version.id === history.selection));
const previous = computed(() => history.versions.find(version => version.versionNum < (selected.value?.versionNum ?? 0)));
const target = computed(() => history.versions.find(version => version.id === history.compareTo));

function authors(summary: VersionAuthor[]) {
  return [...new Map(summary.map(author => [author.actorKey, author])).values()];
}

function select(versionId: string, compareTo = "current") {
  confirming.value = false;
  void history.select(session.docUuid, versionId, compareTo);
}

async function saveVersion() {
  if (!props.canWrite || !label.value.trim()) return;
  if (await history.save(session.docUuid, { kind: "manual", label: label.value.trim() })) {
    label.value = "";
    preview.value = false;
  }
}

async function restore() {
  if (!props.canWrite || !selected.value || !confirming.value) return;
  if (await history.save(session.docUuid, { kind: "restore", versionId: selected.value.id })) {
    confirming.value = false;
    history.open = false;
  }
}

onMounted(async () => {
  await history.load(session.docUuid);
  const version = selected.value ?? history.versions[0];
  if (history.open && version) select(version.id, history.compareTo);
});
</script>

<template>
  <DialogRoot v-model:open="history.open">
    <DialogPortal>
      <DialogOverlay class="modal-overlay" />
      <DialogContent class="history-dialog" data-testid="version-history-drawer">
        <header class="app-header history-header">
          <div class="history-heading">
            <DialogClose as-child>
              <button type="button" class="btn" aria-label="Back to editor">
                <ArrowLeft :size="14" /><span class="history-back-label">Back to editor</span>
              </button>
            </DialogClose>
            <DialogTitle>Version history</DialogTitle>
            <span v-if="selected" class="badge">
              {{ target ? `v${target.versionNum} → v${selected.versionNum}` : `v${selected.versionNum} → Current` }}
            </span>
          </div>
          <DialogDescription class="sr-only">Browse, compare, and restore document versions.</DialogDescription>
          <div v-if="selected" class="history-actions">
            <label class="history-check">
              <input v-model="preview" type="checkbox" />
              Snapshot preview
            </label>
            <button v-if="canWrite" type="button" class="btn btn-primary" :disabled="history.saving" @click="confirming = true">
              <RotateCcw :size="14" />Restore this version
            </button>
          </div>
        </header>

        <div v-if="confirming && selected" class="history-notice" role="status">
          <span>Restore v{{ selected.versionNum }} as a new version? Version history is preserved and collaborators stay connected.</span>
          <button type="button" class="btn" @click="confirming = false">Cancel</button>
          <button type="button" class="btn btn-primary" :disabled="history.saving || !canWrite" @click="restore">Confirm restore</button>
        </div>
        <p v-if="history.error" class="history-notice badge-danger" role="alert">{{ history.error }}</p>

        <div class="history-layout">
          <aside class="history-timeline" aria-label="Version timeline">
            <div class="history-timeline-top">
              <div class="seg-group">
                <button class="seg-btn" :class="{ active: !namedOnly }" type="button" :aria-pressed="!namedOnly" @click="namedOnly = false">All versions</button>
                <button class="seg-btn" :class="{ active: namedOnly }" type="button" :aria-pressed="namedOnly" @click="namedOnly = true"><Star :size="12" /> Named</button>
              </div>
              <form v-if="canWrite" class="history-form" @submit.prevent="saveVersion">
                <input v-model="label" class="text-input" maxlength="200" placeholder="Name current version" aria-label="Version name" />
                <button type="submit" class="btn" :disabled="history.saving || !label.trim()">Save</button>
              </form>
            </div>
            <div class="history-timeline-list" :aria-busy="history.loading || history.loadingOlder">
              <button
                v-for="version in visibleVersions"
                :key="version.id"
                type="button"
                class="history-version"
                :class="{ selected: version.id === history.selection, signed: version.kind === 'approval' }"
                :aria-pressed="version.id === history.selection"
                @click="select(version.id)"
              >
                <span class="history-version-head">
                  <span>v{{ version.versionNum }} · <time :datetime="version.createdAt">{{ formatRelativeTime(version.createdAt) }}</time></span>
                  <span class="badge" :class="{ 'badge-ok': version.kind === 'approval' }">{{ kindLabels[version.kind] }}</span>
                </span>
                <span v-if="version.createdByAgentName">Saved by <AuthorName :name="version.createdByAgentName" :agent="!!version.createdByTokenId" /></span>
                <strong v-if="version.label">{{ version.label }}</strong>
                <span v-if="version.authorsSummary.length" class="history-authors">
                  <span v-for="author in authors(version.authorsSummary)" :key="author.actorKey" :class="['history-author', slotClass(author.colorIndex)]">
                    <span class="badge-dot" /><AuthorName :name="author.name" :agent="isAgentActor(author.actorKey)" />
                  </span>
                </span>
              </button>
              <p v-if="!history.loading && visibleVersions.length === 0" class="history-muted">{{ namedOnly ? "No named versions yet." : "No versions yet." }}</p>
              <button v-if="history.hasMore" type="button" class="btn" :disabled="history.loadingOlder" @click="history.loadOlder(session.docUuid)">Load older versions</button>
            </div>
          </aside>

          <div class="history-canvas">
            <article class="history-sheet" :aria-busy="history.selecting">
              <h1>{{ session.docTitle }}</h1>
              <div v-if="selected" class="doc-meta-row history-document-meta">
                <span class="doc-meta-tag">{{ preview ? "Snapshot" : "Author diffs" }}</span>
                <span>v{{ selected.versionNum }}<template v-if="selected.label"> · {{ selected.label }}</template></span>
                <div v-if="previous && !preview" class="seg-group">
                  <button type="button" class="seg-btn" :class="{ active: !target }" @click="select(selected.id)">Current</button>
                  <button type="button" class="seg-btn" :class="{ active: target }" @click="select(selected.id, previous.id)">Previous · v{{ previous.versionNum }}</button>
                </div>
              </div>
              <p v-if="history.selecting" class="history-muted" role="status">Loading version…</p>
              <pre v-else-if="preview && history.detail" class="history-markdown">{{ history.detail.markdown }}</pre>
              <AuthorDiff v-else-if="history.diff" :blocks="history.diff" />
              <p v-else-if="!selected" class="history-muted">Select a version to compare it with the current document.</p>
            </article>
          </div>
        </div>
      </DialogContent>
    </DialogPortal>
  </DialogRoot>
</template>
