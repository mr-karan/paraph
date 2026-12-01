<script setup lang="ts">
import { ref, watch } from "vue";
import {
  ApiClientError,
  listAdminUsers,
  revokeAdminUserSessions,
  updateAdminUser,
  type AdminUserRecord,
} from "../api/client";
import { useAuthStore } from "../stores/auth";
import { initialsFor, slotClass } from "../utils/presentation";

const auth = useAuthStore();
const users = ref<AdminUserRecord[]>([]);
const total = ref(0);
const query = ref("");
const offset = ref(0);
const revision = ref(0);
const loading = ref(true);
const busy = ref(false);
const lookupError = ref("");
const actionError = ref("");
const feedback = ref("");
const pageSize = 25;

watch([query, offset, revision], ([q, start], previous, onCleanup) => {
  if (previous?.[0] !== q && start !== 0) {
    offset.value = 0;
    return;
  }
  let current = true;
  loading.value = true;
  lookupError.value = "";
  async function loadUsers() {
    try {
      const result = await listAdminUsers({ q, limit: pageSize, offset: start });
      if (current) {
        users.value = result.items;
        total.value = result.total;
      }
    } catch (err) {
      if (current) lookupError.value = err instanceof Error ? err.message : "Could not load users.";
    } finally {
      if (current) loading.value = false;
    }
  }

  const queryChanged = previous[0] !== undefined && previous[0] !== q;
  const timer = queryChanged ? setTimeout(loadUsers, 180) : undefined;
  if (!queryChanged) void loadUsers();
  onCleanup(() => {
    current = false;
    clearTimeout(timer);
  });
}, { immediate: true });

const authLabels: Record<AdminUserRecord["authMethod"], string> = {
  oidc: "OIDC",
  local: "Local",
  both: "OIDC + Local",
};

async function save(operation: () => Promise<void>, message: string) {
  if (busy.value) return;
  busy.value = true;
  actionError.value = "";
  feedback.value = "";
  try {
    await operation();
    revision.value += 1;
    feedback.value = message;
  } catch (err) {
    actionError.value = err instanceof ApiClientError && err.code === "LAST_ADMIN"
      ? "The last instance admin must keep admin access."
      : err instanceof Error ? err.message : "Could not update the user.";
  } finally {
    busy.value = false;
  }
}

function toggleAdmin(user: AdminUserRecord) {
  return save(async () => {
    await updateAdminUser(user.id, { isInstanceAdmin: !user.isInstanceAdmin });
    if (user.id === auth.user?.id) await auth.loadMe(true);
  }, `Admin access updated for ${user.displayName}.`);
}

function revokeSessions(user: AdminUserRecord) {
  const isSelf = user.id === auth.user?.id;
  const confirmation = isSelf
    ? "Revoke all your sessions? This will sign you out here too."
    : `Sign ${user.displayName} out of every active session?`;
  if (!window.confirm(confirmation)) return;
  return save(async () => {
    await revokeAdminUserSessions(user.id);
    if (isSelf) await auth.loadMe(true);
  }, `Sessions revoked for ${user.displayName}.`);
}
</script>

<template>
  <section class="admin-card">
    <label class="admin-field admin-search">Search users
      <input v-model="query" class="text-input" type="search" placeholder="Name or email" />
    </label>
    <p v-if="lookupError || actionError" class="docs-error-banner" role="alert">{{ lookupError || actionError }}</p>
    <p v-if="feedback" class="admin-feedback" role="status">{{ feedback }}</p>
    <p v-if="loading" class="admin-muted" role="status">Loading users...</p>
    <p v-else-if="!users.length && !lookupError" class="admin-muted">No matching users.</p>
    <div v-if="users.length && !lookupError" class="admin-table-wrap" :aria-busy="loading">
      <table class="admin-table">
        <thead><tr><th>User</th><th>Auth</th><th>Teams</th><th>Active sessions</th><th>Instance admin</th><th><span class="sr-only">Actions</span></th></tr></thead>
        <tbody>
          <tr v-for="user in users" :key="user.id">
            <td>
              <div class="member-info">
                <span :class="['avatar', slotClass(user.colorIndex)]" aria-hidden="true">{{ initialsFor(user.displayName) }}</span>
                <div><strong>{{ user.displayName }}</strong><div class="member-email">{{ user.email }}</div></div>
              </div>
            </td>
            <td><span class="badge">{{ authLabels[user.authMethod] }}</span></td>
            <td><div class="admin-chips">
              <span v-for="team in user.teams" :key="team.id" class="badge team-chip">
                <span :class="['team-dot', slotClass(team.colorIndex)]" aria-hidden="true" />{{ team.name }}
              </span>
            </div></td>
            <td class="tabular">{{ user.activeSessionCount }}</td>
            <td>
              <button type="button" class="btn btn-sm" role="switch" :aria-checked="user.isInstanceAdmin"
                :aria-label="`Instance admin for ${user.displayName}`" :disabled="busy || loading"
                @click="toggleAdmin(user)">{{ user.isInstanceAdmin ? "On" : "Off" }}</button>
            </td>
            <td><button type="button" class="btn btn-sm" :disabled="busy || loading || !user.activeSessionCount"
              @click="revokeSessions(user)">Revoke sessions</button></td>
          </tr>
        </tbody>
      </table>
    </div>
    <nav v-if="total > pageSize" class="admin-pagination" aria-label="User pages">
      <button type="button" class="btn btn-sm" :disabled="loading || offset === 0" @click="offset -= pageSize">Previous</button>
      <span class="tabular">Page {{ Math.floor(offset / pageSize) + 1 }} of {{ Math.ceil(total / pageSize) }}</span>
      <button type="button" class="btn btn-sm" :disabled="loading || offset + pageSize >= total" @click="offset += pageSize">Next</button>
    </nav>
  </section>
</template>
