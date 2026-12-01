<script setup lang="ts">
import { Trash2 } from "lucide-vue-next";
import { computed, ref, watch } from "vue";
import {
  addDocTeam,
  listDocTeams,
  listTeams,
  removeDocTeam,
  updateDocTeamRole,
  type DocTeamGrantRecord,
  type ShareLinkRole,
  type TeamSummary,
} from "../api/client";
import { slotClass } from "../utils/presentation";

const props = defineProps<{ docId: string; canManage: boolean }>();
const roles: { value: ShareLinkRole; label: string }[] = [
  { value: "view", label: "View" },
  { value: "comment", label: "Comment" },
  { value: "suggest", label: "Suggest" },
  { value: "edit", label: "Edit" },
];
const grants = ref<DocTeamGrantRecord[]>([]);
const teams = ref<TeamSummary[]>([]);
const teamId = ref("");
const role = ref<ShareLinkRole>("comment");
const loading = ref(true);
const saving = ref(false);
const error = ref("");
const choices = computed(() => teams.value.filter((team) =>
  !grants.value.some((grant) => grant.teamId === team.id)));

function report(err: unknown) {
  error.value = err instanceof Error ? err.message : "Could not update team access.";
}

watch([() => props.docId, () => props.canManage], async ([id, canManage], _, onCleanup) => {
  let current = true;
  onCleanup(() => { current = false; });
  error.value = "";
  loading.value = true;
  try {
    const [docGrants, directory] = await Promise.allSettled([
      listDocTeams(id),
      canManage ? listTeams({ scope: "all" }) : Promise.resolve([]),
    ]);
    if (!current) return;
    if (docGrants.status === "fulfilled") grants.value = docGrants.value;
    else report(docGrants.reason);
    if (directory.status === "fulfilled") teams.value = directory.value;
    else report(directory.reason);
  } finally {
    if (current) loading.value = false;
  }
}, { immediate: true });

async function save(operation: () => Promise<void>) {
  if (saving.value || !props.canManage) return;
  saving.value = true;
  error.value = "";
  try {
    await operation();
  } catch (err) {
    report(err);
  } finally {
    saving.value = false;
  }
}

function add() {
  const id = teamId.value;
  if (!id) return;
  return save(async () => {
    const grant = await addDocTeam(props.docId, { teamId: id, role: role.value });
    grants.value = [...grants.value, grant];
    teamId.value = "";
  });
}

function changeRole(grant: DocTeamGrantRecord, event: Event) {
  if (!(event.target instanceof HTMLSelectElement)) return;
  const value = event.target.value;
  const next = roles.find((option) => option.value === value);
  event.target.value = grant.role;
  if (!next || grant.role === next.value) return;
  return save(async () => {
    const updated = await updateDocTeamRole(props.docId, grant.teamId, next.value);
    grants.value = grants.value.map((item) => item.teamId === updated.teamId ? updated : item);
  });
}

function remove(grant: DocTeamGrantRecord) {
  return save(async () => {
    await removeDocTeam(props.docId, grant.teamId);
    grants.value = grants.value.filter((item) => item.teamId !== grant.teamId);
  });
}
</script>

<template>
  <section class="dialog-section">
    <h3 class="sec-heading">Teams</h3>
    <p v-if="error" class="comment-error" role="alert">{{ error }}</p>
    <p v-if="loading" class="share-empty">Loading teams...</p>
    <p v-else-if="!grants.length && !error" class="share-empty">No team grants.</p>
    <div v-if="grants.length" class="member-list">
      <div v-for="grant in grants" :key="grant.teamId" class="member-row" data-testid="team-grant-row">
        <div class="member-info">
          <span :class="['team-dot', slotClass(grant.colorIndex)]" aria-hidden="true" />
          <div class="member-copy">
            <div class="member-name">{{ grant.teamName }}</div>
            <div class="member-email">{{ grant.memberCount }} {{ grant.memberCount === 1 ? "member" : "members" }}</div>
          </div>
        </div>
        <div v-if="canManage" class="member-controls">
          <select :value="grant.role" class="role-select role-select-sm" :aria-label="`${grant.teamName} role`"
            :disabled="saving" @change="changeRole(grant, $event)">
            <option v-for="option in roles" :key="option.value" :value="option.value">{{ option.label }}</option>
          </select>
          <button type="button" class="row-action-btn row-action-danger" :aria-label="`Remove ${grant.teamName}`"
            :disabled="saving" @click="remove(grant)"><Trash2 :size="14" /></button>
        </div>
        <span v-else class="badge">{{ roles.find(option => option.value === grant.role)?.label }}</span>
      </div>
    </div>
    <form v-if="canManage && choices.length" class="invite-bar share-team-form" @submit.prevent="add">
      <select v-model="teamId" class="role-select" aria-label="Team to share with" :disabled="saving">
        <option value="" disabled>Select a team</option>
        <option v-for="team in choices" :key="team.id" :value="team.id">{{ team.name }}</option>
      </select>
      <select v-model="role" class="role-select" aria-label="Team access role" :disabled="saving">
        <option v-for="option in roles" :key="option.value" :value="option.value">{{ option.label }}</option>
      </select>
      <button type="submit" class="btn btn-primary" :disabled="saving || loading || !teamId">Add team</button>
    </form>
  </section>
</template>
