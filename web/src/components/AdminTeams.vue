<script setup lang="ts">
import { computed, nextTick, onMounted, ref, watch } from "vue";
import {
  addAdminTeamMember,
  createAdminTeam,
  deleteAdminTeam,
  getTeam,
  listAdminUsers,
  listTeams,
  removeAdminTeamMember,
  updateAdminTeam,
  type AdminUserRecord,
  type TeamDetail,
  type TeamMemberRecord,
  type TeamSummary,
} from "../api/client";
import { useTeamsStore } from "../stores/teams";
import { slotClass } from "../utils/presentation";

const teamCache = useTeamsStore();
const teams = ref<TeamSummary[]>([]);
const selection = ref("");
const detail = ref<TeamDetail>();
const editId = ref<string>();
const teamNameInput = ref<HTMLInputElement>();
const memberHeading = ref<HTMLHeadingElement>();
const blankDraft = () => ({ name: "", slug: "", description: "", colorIndex: 0, oidcGroupName: "" });
const draft = ref(blankDraft());
const colors = [0, 1, 2, 3, 4, 5, 6, 7];
const loading = ref(true);
const busy = ref(false);
const error = ref("");
const feedback = ref("");
const memberError = ref("");
const memberLoading = ref(false);
const query = ref("");
const selectedUserId = ref("");
const userMatches = ref<AdminUserRecord[]>([]);
const matches = computed(() => userMatches.value.filter((user) =>
  !detail.value?.members.some((member) => member.userId === user.id)));
let detailRequest = 0;

function report(err: unknown) {
  error.value = err instanceof Error ? err.message : "Could not update teams.";
}

async function refreshTeams() {
  teams.value = await listTeams({ scope: "all" });
}

onMounted(async () => {
  try {
    await refreshTeams();
  } catch (err) {
    report(err);
  } finally {
    loading.value = false;
  }
});

function edit(team: TeamSummary) {
  editId.value = team.id;
  draft.value = {
    name: team.name,
    slug: team.slug,
    description: team.description,
    colorIndex: team.colorIndex,
    oidcGroupName: team.oidcGroupName ?? "",
  };
  void nextTick(() => teamNameInput.value?.focus());
}

function resetForm() {
  editId.value = undefined;
  draft.value = blankDraft();
}

async function save(operation: () => Promise<void>, message: string) {
  if (busy.value) return;
  busy.value = true;
  error.value = "";
  feedback.value = "";
  try {
    await operation();
    await refreshTeams();
    teamCache.reset();
    feedback.value = message;
  } catch (err) {
    report(err);
  } finally {
    busy.value = false;
  }
}

function saveTeam() {
  const name = draft.value.name.trim();
  if (!name) return;
  const id = editId.value;
  const { slug, description, colorIndex, oidcGroupName } = draft.value;
  const input = { name, description: description.trim(), colorIndex, oidcGroupName: oidcGroupName.trim() || null };
  return save(async () => {
    if (id) await updateAdminTeam(id, input);
    else await createAdminTeam({ ...input, slug: slug.trim() || undefined });
    resetForm();
    if (id && selection.value === id) await loadMembers(id);
  }, id ? "Team updated." : "Team created.");
}

function deleteTeam(team: TeamSummary) {
  if (!window.confirm(`Delete ${team.name} and remove its memberships and document grants?`)) return;
  return save(async () => {
    await deleteAdminTeam(team.id);
    if (editId.value === team.id) resetForm();
    if (selection.value === team.id) closeMembers();
  }, "Team deleted.");
}

async function loadMembers(id: string) {
  const request = ++detailRequest;
  memberLoading.value = true;
  memberError.value = "";
  try {
    const result = await getTeam(id);
    if (request === detailRequest) detail.value = result;
  } catch (err) {
    if (request === detailRequest) {
      memberError.value = err instanceof Error ? err.message : "Could not load team members.";
    }
  } finally {
    if (request === detailRequest) memberLoading.value = false;
  }
}

function selectMembers(id: string) {
  selection.value = id;
  detail.value = undefined;
  query.value = "";
  selectedUserId.value = "";
  void loadMembers(id);
  void nextTick(() => memberHeading.value?.focus());
}

function closeMembers() {
  detailRequest += 1;
  selection.value = "";
  detail.value = undefined;
}

watch([selection, query], ([id, term], _, onCleanup) => {
  selectedUserId.value = "";
  userMatches.value = [];
  if (!id || !term.trim()) return;
  let current = true;
  const timer = setTimeout(async () => {
    try {
      const result = await listAdminUsers({ q: term, limit: 20 });
      if (current) userMatches.value = result.items;
    } catch (err) {
      if (current) memberError.value = err instanceof Error ? err.message : "Could not find users.";
    }
  }, 180);
  onCleanup(() => {
    current = false;
    clearTimeout(timer);
  });
});

function addMember() {
  const id = selection.value;
  const userId = selectedUserId.value;
  if (!id || !userId) return;
  return save(async () => {
    await addAdminTeamMember(id, { userId });
    selectedUserId.value = "";
    query.value = "";
    await loadMembers(id);
  }, "Member added.");
}

function removeMember(member: TeamMemberRecord) {
  const id = selection.value;
  if (!id || member.source !== "manual") return;
  return save(async () => {
    await removeAdminTeamMember(id, member.userId);
    await loadMembers(id);
  }, "Member removed.");
}
</script>

<template>
  <div class="admin-team-layout">
    <section class="admin-card">
      <h2>{{ editId ? "Edit team" : "Create team" }}</h2>
      <form class="admin-form" @submit.prevent="saveTeam">
        <label class="admin-field">Name<input ref="teamNameInput" v-model="draft.name" class="text-input" type="text" required /></label>
        <label v-if="!editId" class="admin-field">Slug <span class="admin-muted">(optional)</span>
          <input v-model="draft.slug" class="text-input" type="text" />
        </label>
        <label class="admin-field">Description<textarea v-model="draft.description" class="text-input" rows="2" /></label>
        <label class="admin-field">OIDC group <span class="admin-muted">(optional)</span>
          <input v-model="draft.oidcGroupName" class="text-input" type="text" />
        </label>
        <fieldset class="admin-colors">
          <legend>Color</legend>
          <label v-for="color in colors" :key="color" class="admin-color">
            <input v-model="draft.colorIndex" type="radio" name="team-color" :value="color" :aria-label="`Color ${color + 1}`" />
            <span :class="['team-dot', slotClass(color)]" aria-hidden="true" />
          </label>
        </fieldset>
        <div class="admin-actions">
          <button class="btn btn-primary" type="submit" :disabled="busy || !draft.name.trim()">{{ editId ? "Save team" : "Create team" }}</button>
          <button v-if="editId" class="btn" type="button" :disabled="busy" @click="resetForm">Cancel</button>
        </div>
      </form>
    </section>

    <section class="admin-card">
      <h2>Teams</h2>
      <p v-if="error" class="docs-error-banner" role="alert">{{ error }}</p>
      <p v-if="feedback" class="admin-feedback" role="status">{{ feedback }}</p>
      <p v-if="loading" class="admin-muted" role="status">Loading teams...</p>
      <p v-else-if="!teams.length && !error" class="admin-muted">No teams yet.</p>
      <ul v-if="teams.length" class="admin-team-list">
        <li v-for="team in teams" :key="team.id" class="admin-team-row">
          <div>
            <strong class="team-chip"><span :class="['team-dot', slotClass(team.colorIndex)]" aria-hidden="true" />{{ team.name }}</strong>
            <div class="admin-muted tabular">{{ team.slug }} · {{ team.memberCount }} {{ team.memberCount === 1 ? "member" : "members" }}</div>
            <p v-if="team.description">{{ team.description }}</p>
            <span v-if="team.oidcGroupName" class="badge" :title="`OIDC group ${team.oidcGroupName}`">{{ team.oidcGroupName }}</span>
          </div>
          <div class="admin-actions">
            <button class="btn btn-sm" type="button" :disabled="busy" :aria-expanded="selection === team.id"
              @click="selectMembers(team.id)">Members</button>
            <button class="btn btn-sm" type="button" :disabled="busy" @click="edit(team)">Edit</button>
            <button class="btn btn-sm admin-danger" type="button" :disabled="busy" @click="deleteTeam(team)">Delete</button>
          </div>
        </li>
      </ul>
    </section>

    <section v-if="selection" class="admin-card admin-members" aria-labelledby="team-members-title">
      <div class="admin-member-header">
        <h2 id="team-members-title" ref="memberHeading" tabindex="-1">{{ detail ? `${detail.name} members` : "Team members" }}</h2>
        <button type="button" class="btn btn-sm" :disabled="busy" @click="closeMembers">Close</button>
      </div>
      <p v-if="memberError" class="docs-error-banner" role="alert">{{ memberError }}</p>
      <p v-if="memberLoading" class="admin-muted" role="status">Loading members...</p>
      <template v-if="detail">
        <form class="admin-filter-bar" @submit.prevent="addMember">
          <label class="admin-field">Find a user<input v-model="query" class="text-input" type="search" placeholder="Name or email" :disabled="busy" /></label>
          <label class="admin-field">User to add
            <select v-model="selectedUserId" class="role-select" :disabled="busy || !matches.length">
              <option value="" disabled>Select a user</option>
              <option v-for="user in matches" :key="user.id" :value="user.id">{{ user.displayName }} ({{ user.email }})</option>
            </select>
          </label>
          <button type="submit" class="btn btn-primary" :disabled="busy || memberLoading || !selectedUserId">Add member</button>
        </form>
        <p v-if="!detail.members.length && !memberLoading" class="admin-muted">No members yet.</p>
        <ul class="admin-team-list">
          <li v-for="member in detail.members" :key="member.userId" class="admin-team-row">
            <div><strong>{{ member.displayName }}</strong><div class="member-email">{{ member.email }}</div></div>
            <div class="admin-actions">
              <span class="badge">{{ member.source === "oidc" ? "OIDC" : "Manual" }}</span>
              <button v-if="member.source === 'manual'" type="button" class="btn btn-sm admin-danger"
                :aria-label="`Remove ${member.displayName}`" :disabled="busy || memberLoading"
                @click="removeMember(member)">Remove</button>
            </div>
          </li>
        </ul>
      </template>
    </section>
  </div>
</template>
