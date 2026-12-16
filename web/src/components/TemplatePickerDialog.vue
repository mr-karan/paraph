<script setup lang="ts">
import { LayoutTemplate, X } from "lucide-vue-next";
import { DialogClose, DialogContent, DialogOverlay, DialogPortal, DialogRoot, DialogTitle } from "reka-ui";
import { computed, ref, watch } from "vue";
import { useRouter } from "vue-router";
import { ApiClientError, createDoc, deleteTemplate, listTemplates, type TemplateItem } from "../api/client";
import { useAuthStore } from "../stores/auth";
import { useTeamsStore } from "../stores/teams";

const props = defineProps<{ initialTeamId?: string; returnFocus: HTMLElement | null }>();
const emit = defineEmits<{ close: [] }>();
const auth = useAuthStore();
const teams = useTeamsStore();
const router = useRouter();
const open = ref(true);
const teamId = ref(props.initialTeamId ?? "");
const categories = ["All", "Engineering", "Meetings", "Operations", "Custom"];
const category = ref("All");
const items = ref<TemplateItem[]>([]);
const selectedId = ref("");
const title = ref("");
const confirming = ref(false);
const loading = ref(false);
const busy = ref(false);
const listError = ref("");
const actionError = ref("");
const teamsError = ref("");
const reload = ref(0);
let destination: string | undefined;

const visible = computed(() => items.value.filter((item) =>
  category.value === "All" ||
  (category.value === "Custom" ? !item.builtin : item.category.toLowerCase() === category.value.toLowerCase())));
const selected = computed(() => {
  const list = visible.value;
  return list.find((item) => item.id === selectedId.value) ?? list[0];
});
const canDelete = computed(() => {
  const item = selected.value;
  const user = auth.user;
  return !!item && !item.builtin && !!user && (user.isInstanceAdmin || item.createdBy === user.id);
});

if (auth.authenticated) {
  void teams.refresh().catch(() => { teamsError.value = "Could not load team spaces."; });
}

watch([teamId, reload], async ([id], _, onCleanup) => {
  let current = true;
  onCleanup(() => { current = false; });
  loading.value = true;
  listError.value = "";
  items.value = [];
  selectedId.value = "";
  try {
    const templates = await listTemplates(id || undefined);
    if (current) items.value = templates;
  } catch (err) {
    if (current) {
      listError.value = err instanceof ApiClientError &&
        (err.status === 404 || err.status === 405 || err.code === "INVALID_RESPONSE")
        ? "Templates are unavailable on this server."
        : "Could not load templates.";
    }
  } finally {
    if (current) loading.value = false;
  }
}, { immediate: true });

watch([selected, category], () => {
  confirming.value = false;
  actionError.value = "";
});

async function removeTemplate() {
  const item = selected.value;
  if (!item || !canDelete.value || busy.value) return;
  if (!confirming.value) {
    confirming.value = true;
    return;
  }
  busy.value = true;
  actionError.value = "";
  try {
    await deleteTemplate(item.id);
    items.value = items.value.filter((entry) => entry.id !== item.id);
  } catch (err) {
    actionError.value = err instanceof Error ? err.message : "Could not delete the template.";
  } finally {
    busy.value = false;
  }
}

async function createFromTemplate() {
  const item = selected.value;
  if (!item || busy.value || confirming.value) return;
  busy.value = true;
  actionError.value = "";
  try {
    const doc = await createDoc({
      templateId: item.id,
      title: title.value.trim() || undefined,
      teamId: teamId.value || undefined,
    });
    destination = doc.slug;
    open.value = false;
  } catch (err) {
    actionError.value = err instanceof Error ? err.message : "Could not create the document.";
  } finally {
    busy.value = false;
  }
}

function closeFocus(event: Event) {
  event.preventDefault();
  emit("close");
  if (destination) void router.push({ name: "document", params: { slug: destination }, state: { focusEditor: true } });
  else if (props.returnFocus?.isConnected) props.returnFocus.focus();
}
</script>

<template>
  <DialogRoot v-model:open="open">
    <DialogPortal>
      <DialogOverlay class="editorial-dialog-overlay" />
      <DialogContent class="editorial-dialog template-picker" data-testid="template-picker-dialog"
        :aria-describedby="undefined" @close-auto-focus="closeFocus"
        @escape-key-down="(event) => busy && event.preventDefault()"
        @interact-outside="(event) => busy && event.preventDefault()">
        <header class="editorial-dialog-header">
          <DialogTitle><LayoutTemplate :size="18" /> New from template</DialogTitle>
          <DialogClose as-child>
            <button type="button" class="btn btn-ghost btn-icon" aria-label="Close template picker" :disabled="busy"><X :size="17" /></button>
          </DialogClose>
        </header>
        <form @submit.prevent="createFromTemplate">
          <div class="template-fields">
            <label>Document title <input v-model="title" class="text-input" placeholder="Optional" maxlength="200" :disabled="busy" /></label>
            <label v-if="teams.mine.length || initialTeamId">
              Space
              <select v-model="teamId" class="text-input" :disabled="busy">
                <option value="">Personal</option>
                <option v-if="initialTeamId && !teams.mine.some((team) => team.id === initialTeamId)" :value="initialTeamId">Current team</option>
                <option v-for="team in teams.mine" :key="team.id" :value="team.id">{{ team.name }}</option>
              </select>
            </label>
          </div>
          <p v-if="teamsError" role="status">{{ teamsError }}</p>
          <div class="template-filters" role="group" aria-label="Template category">
            <button v-for="filter in categories" :key="filter" type="button" class="tag-chip"
              :class="{ active: category === filter }" :aria-pressed="category === filter" :disabled="busy"
              @click="category = filter">{{ filter }}</button>
          </div>
          <p v-if="loading" role="status">Loading templates…</p>
          <p v-else-if="listError" role="alert">
            {{ listError }} <button type="button" class="btn btn-sm" @click="reload++">Retry</button>
          </p>
          <div v-else-if="selected" class="template-choices">
            <div class="template-list" role="group" aria-label="Templates">
              <button v-for="item in visible" :key="item.id" type="button" class="btn btn-ghost"
                :aria-pressed="item.id === selected.id" :disabled="busy" @click="selectedId = item.id">
                {{ item.name }}
                <small v-if="item.teamName">{{ item.teamName }}</small>
              </button>
            </div>
            <section class="template-preview" aria-label="Template preview">
              <h3>{{ selected.name }}</h3>
              <p v-if="selected.description">{{ selected.description }}</p>
              <pre v-if="selected.bodyMd">{{ selected.bodyMd.slice(0, 1200) }}{{ selected.bodyMd.length > 1200 ? "…" : "" }}</pre>
            </section>
          </div>
          <p v-else role="status">No templates in this category.</p>
          <p v-if="actionError" class="comment-error" role="alert">{{ actionError }}</p>
          <footer class="editorial-dialog-actions">
            <button v-if="canDelete" type="button" class="btn btn-ghost template-delete" :disabled="busy" @click="removeTemplate">
              {{ confirming ? "Confirm delete" : "Delete template" }}
            </button>
            <button v-if="confirming" type="button" class="btn" :disabled="busy" @click="confirming = false">Cancel</button>
            <button type="submit" class="btn btn-primary" :disabled="!selected || busy || confirming">Create document</button>
          </footer>
        </form>
      </DialogContent>
    </DialogPortal>
  </DialogRoot>
</template>
