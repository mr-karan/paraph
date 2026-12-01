<script setup lang="ts" generic="T extends ApiTokenRecord">
import { ref } from "vue";
import type { ApiTokenRecord } from "../api/client";

const props = defineProps<{
  items: T[];
  busy: boolean;
  revoke: (id: string) => Promise<{ revoked: boolean }>;
}>();
const emit = defineEmits<{ revoked: [id: string] }>();
defineSlots<{ owner?(props: { token: T }): unknown }>();

type Revocation =
  | { id: string; phase: "confirm" | "pending" }
  | { id: string; phase: "error"; message: string };

const revocation = ref<Revocation>();
const dateFormat = new Intl.DateTimeFormat(undefined, { dateStyle: "medium" });

function formatDate(iso: string) {
  const time = Date.parse(iso);
  return Number.isNaN(time) ? iso : dateFormat.format(time);
}

function scopeLabel(token: ApiTokenRecord) {
  switch (token.scopeType) {
    case "all": return "All docs";
    case "team": return token.scopeTeamName ? `Team: ${token.scopeTeamName}` : "Team";
    case "doc": return token.scopeDocTitle ? `Doc: ${token.scopeDocTitle}` : "Document";
  }
}

async function revokeToken(id: string) {
  revocation.value = { id, phase: "pending" };
  try {
    const result = await props.revoke(id);
    if (!result.revoked) throw new Error("The token could not be revoked.");
    revocation.value = undefined;
    emit("revoked", id);
  } catch (err) {
    revocation.value = {
      id,
      phase: "error",
      message: err instanceof Error ? err.message : "Could not revoke the token.",
    };
  }
}
</script>

<template>
  <div class="admin-table-wrap token-table-wrap" :aria-busy="busy">
    <table class="admin-table token-table tabular">
      <thead>
        <tr>
          <th v-if="$slots.owner" scope="col">User</th>
          <th scope="col">Token</th>
          <th scope="col">Role ceiling</th>
          <th scope="col">Scope</th>
          <th v-if="!$slots.owner" scope="col">Created</th>
          <th scope="col">Last used</th>
          <th scope="col">Expires</th>
          <th scope="col">Status</th>
          <th scope="col"><span class="sr-only">Actions</span></th>
        </tr>
      </thead>
      <tbody>
        <tr v-for="token in items" :key="token.id">
          <td v-if="$slots.owner"><slot name="owner" :token="token" /></td>
          <td>
            <strong>{{ token.name }}</strong>
            <code class="token-detail">{{ token.tokenPrefix }}...</code>
          </td>
          <td>
            <span class="badge token-role">{{ token.roleCeiling }}</span>
            <span v-if="token.allowAdmin" class="badge badge-warn">Admin</span>
          </td>
          <td><span class="badge token-scope">{{ scopeLabel(token) }}</span></td>
          <td v-if="!$slots.owner">
            <time :datetime="token.createdAt" :title="token.createdAt">{{ formatDate(token.createdAt) }}</time>
          </td>
          <td>
            <time v-if="token.lastUsedAt" :datetime="token.lastUsedAt" :title="token.lastUsedAt">{{ formatDate(token.lastUsedAt) }}</time>
            <span v-else class="admin-muted">Never</span>
          </td>
          <td>
            <time v-if="token.expiresAt" :datetime="token.expiresAt" :title="token.expiresAt">{{ formatDate(token.expiresAt) }}</time>
            <span v-else class="admin-muted">Never</span>
          </td>
          <td>
            <span class="badge" :class="token.revokedAt ? '' : 'badge-ok'">
              {{ token.revokedAt ? "Revoked" : "Active" }}
            </span>
          </td>
          <td>
            <template v-if="!token.revokedAt">
              <div v-if="revocation?.id === token.id" class="token-revoke">
                <span v-if="revocation.phase === 'pending'" role="status">Revoking...</span>
                <template v-else>
                  <span v-if="revocation.phase === 'error'" class="admin-danger" role="alert">{{ revocation.message }}</span>
                  <span v-else>Revoke this token?</span>
                  <div class="admin-actions">
                    <button type="button" class="btn btn-sm admin-danger" :disabled="busy" @click="revokeToken(token.id)">
                      Confirm
                    </button>
                    <button type="button" class="btn btn-sm btn-ghost" @click="revocation = undefined">Cancel</button>
                  </div>
                </template>
              </div>
              <button
                v-else
                type="button"
                class="btn btn-sm btn-ghost"
                :aria-label="`Revoke ${token.name}`"
                :disabled="busy || revocation?.phase === 'pending'"
                @click="revocation = { id: token.id, phase: 'confirm' }"
              >Revoke</button>
            </template>
          </td>
        </tr>
      </tbody>
    </table>
  </div>
</template>
