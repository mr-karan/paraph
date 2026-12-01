<script setup lang="ts">
import { ArrowLeft, Moon, Sun } from "lucide-vue-next";
import { TabsContent, TabsList, TabsRoot, TabsTrigger } from "reka-ui";
import { onMounted, ref, watch } from "vue";
import { useRouter } from "vue-router";
import { fetchAdminOverview, type AdminOverview } from "../api/client";
import { useAuthStore } from "../stores/auth";
import { useDocSessionStore } from "../stores/session";
import AdminAuditLogs from "./AdminAuditLogs.vue";
import AdminTeams from "./AdminTeams.vue";
import AdminTokens from "./AdminTokens.vue";
import AdminUsers from "./AdminUsers.vue";
import AdminWebhooks from "./AdminWebhooks.vue";

const auth = useAuthStore();
const session = useDocSessionStore();
const router = useRouter();
const activeTab = ref("overview");
const overview = ref<AdminOverview>();
const authError = ref("");
const overviewError = ref("");
const tabs = [
  { id: "overview", label: "Overview" },
  { id: "users", label: "Users & Sessions" },
  { id: "teams", label: "Teams & OIDC" },
  { id: "audit", label: "Audit Logs" },
  { id: "tokens", label: "Tokens & MCP" },
  { id: "webhooks", label: "Webhooks" },
];

async function loadAuth() {
  try {
    await auth.loadMe();
  } catch (err) {
    authError.value = err instanceof Error ? err.message : "Could not check your session.";
  }
}

onMounted(() => {
  document.title = "Admin Console · Paraph";
  session.setTheme(session.theme);
  void loadAuth();
});

watch(() => auth.loaded && !auth.authenticated && !auth.devOpenAccess, (shouldSignIn) => {
  if (shouldSignIn) void router.replace({ name: "login", query: { next: "/admin" } });
}, { immediate: true });

watch([() => auth.user?.isInstanceAdmin, activeTab], async ([isAdmin, tab], _, onCleanup) => {
  if (!isAdmin || tab !== "overview") return;
  let current = true;
  onCleanup(() => { current = false; });
  overviewError.value = "";
  try {
    const data = await fetchAdminOverview();
    if (current) overview.value = data;
  } catch (err) {
    if (current) overviewError.value = err instanceof Error ? err.message : "Could not load the overview.";
  }
}, { immediate: true });
</script>

<template>
  <div class="paraph-shell admin-shell">
    <header class="app-header home-header">
      <div class="header-left">
        <span class="brand-lockup">
          <svg width="20" height="20" aria-hidden="true"><use href="#icon-paraph" /></svg>
          <span>Paraph</span>
        </span>
        <span class="crumb-sep">/</span>
        <span class="home-crumb">Admin</span>
      </div>
      <div class="header-right">
        <RouterLink to="/" class="btn btn-ghost"><ArrowLeft :size="14" /> Documents</RouterLink>
        <button type="button" class="btn btn-ghost btn-icon"
          :aria-label="session.theme === 'light' ? 'Switch to dark theme' : 'Switch to light theme'"
          @click="session.toggleTheme()">
          <Moon v-if="session.theme === 'light'" :size="14" />
          <Sun v-else :size="14" />
        </button>
      </div>
    </header>
    <main class="admin-wrap">
      <h1 class="home-title">Admin console</h1>
      <p v-if="authError" class="docs-error-banner" role="alert">{{ authError }}</p>
      <p v-else-if="!auth.loaded" class="admin-muted" role="status">Checking access...</p>
      <section v-else-if="!auth.user?.isInstanceAdmin" class="admin-card">
        <h2>Access denied</h2>
        <p>Only instance admins can open the admin console.</p>
        <RouterLink to="/" class="btn">Back to documents</RouterLink>
      </section>
      <TabsRoot v-else v-model="activeTab" class="admin-tabs">
        <TabsList class="share-tabs-list admin-tabs-list" aria-label="Admin console sections">
          <TabsTrigger v-for="tab in tabs" :key="tab.id" :value="tab.id" class="share-tab-trigger">
            {{ tab.label }}
          </TabsTrigger>
        </TabsList>

        <TabsContent value="overview" class="admin-panel">
          <p v-if="overviewError" class="docs-error-banner" role="alert">{{ overviewError }}</p>
          <template v-else-if="overview">
            <dl class="admin-kpis">
              <div class="admin-card"><dt>Users</dt><dd>{{ overview.userCount.toLocaleString() }}</dd></div>
              <div class="admin-card"><dt>Active sessions</dt><dd>{{ overview.activeSessionCount.toLocaleString() }}</dd></div>
              <div class="admin-card"><dt>Documents</dt><dd>{{ overview.docCount.toLocaleString() }}</dd></div>
              <div class="admin-card"><dt>Teams</dt><dd>{{ overview.teamCount.toLocaleString() }}</dd></div>
            </dl>
            <section class="admin-card">
              <h2>Auth &amp; OIDC</h2>
              <dl class="admin-facts">
                <div><dt>OIDC provider</dt><dd>{{ overview.oidcEnabled ? overview.oidcDisplayName || "Enabled" : "Disabled" }}</dd></div>
                <div><dt>Groups claim</dt><dd>{{ overview.oidcGroupsClaim || "Unset" }}</dd></div>
                <div><dt>Admin groups</dt><dd>{{ overview.oidcAdminGroups.join(", ") || "None" }}</dd></div>
                <div><dt>Sync groups to teams</dt><dd>{{ overview.oidcSyncGroupsToTeams ? "On" : "Off" }}</dd></div>
                <div><dt>Local authentication</dt><dd>{{ overview.localAuthEnabled ? "Enabled" : "Disabled" }}</dd></div>
                <div><dt>Dev open access</dt><dd>{{ overview.devOpenAccess ? "Enabled" : "Disabled" }}</dd></div>
                <div><dt>Database</dt><dd>{{ overview.dbBackend === "postgres" ? "PostgreSQL" : "SQLite" }}</dd></div>
              </dl>
            </section>
          </template>
          <p v-else class="admin-muted" role="status">Loading overview...</p>
        </TabsContent>
        <TabsContent value="users" class="admin-panel"><AdminUsers v-if="activeTab === 'users'" /></TabsContent>
        <TabsContent value="teams" class="admin-panel"><AdminTeams v-if="activeTab === 'teams'" /></TabsContent>
        <TabsContent value="audit" class="admin-panel"><AdminAuditLogs v-if="activeTab === 'audit'" /></TabsContent>
        <TabsContent value="tokens" class="admin-panel"><AdminTokens v-if="activeTab === 'tokens'" /></TabsContent>
        <TabsContent value="webhooks" class="admin-panel"><AdminWebhooks v-if="activeTab === 'webhooks'" /></TabsContent>
      </TabsRoot>
    </main>
  </div>
</template>
