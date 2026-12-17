<script setup lang="ts">
import { ArrowLeft, Moon, Sun } from "lucide-vue-next";
import { computed, nextTick, onMounted, ref, watch } from "vue";
import { useRouter } from "vue-router";
import {
  createApiToken,
  listApiTokens,
  listDocs,
  listTeams,
  revokeApiToken,
  type ApiTokenRoleCeiling,
  type ApiTokenScopeType,
  type CreatedApiTokenResponse,
} from "../api/client";
import { useApiTokenList } from "../composables/useApiTokenList";
import { useAuthStore } from "../stores/auth";
import { useDocSessionStore } from "../stores/session";
import ApiTokenCopyButton from "./ApiTokenCopyButton.vue";
import ApiTokenTable from "./ApiTokenTable.vue";

const auth = useAuthStore();
const session = useDocSessionStore();
const router = useRouter();
const { list, loading, error, refresh } = useApiTokenList(listApiTokens);

const roleOptions = [
  { value: "view", label: "View" },
  { value: "comment", label: "Comment" },
  { value: "suggest", label: "Suggest" },
  { value: "edit", label: "Edit" },
  { value: "owner", label: "Owner" },
] satisfies { value: ApiTokenRoleCeiling; label: string }[];
const name = ref("");
const roleCeiling = ref<ApiTokenRoleCeiling>("suggest");
const scopeType = ref<ApiTokenScopeType>("all");
const scopeId = ref("");
const docQuery = ref("");
const expiresInDays = ref<number | null>(null);
const allowAdmin = ref(false);
const mayAllowAdmin = computed(() => auth.user?.isInstanceAdmin && roleCeiling.value === "owner" && scopeType.value === "all");
const scopeLabel = computed(() => scopeType.value === "team" ? "Team" : "Document");
const nameLength = computed(() => Array.from(name.value.trim()).length);

const scopeOptions = ref<{ id: string; label: string }[]>([]);
const scopeLoading = ref(false);
const scopeError = ref("");
const scopeRetry = ref(0);
const canCreate = computed(() => nameLength.value >= 1 && nameLength.value <= 80 &&
  (scopeType.value === "all" || (Boolean(scopeId.value) && !scopeLoading.value && !scopeError.value)));
const authError = ref("");
const creating = ref(false);
const createError = ref("");
const revealed = ref<CreatedApiTokenResponse>();
const revealHeading = ref<HTMLHeadingElement>();
const createName = ref<HTMLInputElement>();
const endpoint = computed(() => revealed.value?.mcpEndpointUrl || list.value?.mcpEndpointUrl || "");

watch(mayAllowAdmin, (allowed) => {
  if (!allowed) allowAdmin.value = false;
}, { flush: "sync" });

watch([
  scopeType,
  () => scopeType.value === "doc" ? docQuery.value.trim() : "",
  () => scopeType.value === "team" && Boolean(auth.user?.isInstanceAdmin),
  scopeRetry,
], ([type, query, isAdmin], [previousType, previousQuery, wasAdmin], onCleanup) => {
  if (type !== "doc") docQuery.value = "";
  if (type !== previousType || isAdmin !== wasAdmin) {
    scopeId.value = "";
    scopeOptions.value = [];
  }
  scopeError.value = "";
  scopeLoading.value = type !== "all";
  if (type === "all") return;

  let current = true;
  const delay = type === "doc" && type === previousType && query !== previousQuery ? 200 : 0;
  const timer = window.setTimeout(async () => {
    try {
      const options = type === "team"
        ? (await listTeams({ scope: isAdmin ? "all" : "mine" })).map((team) => ({ id: team.id, label: team.name }))
        : (await listDocs({ q: query || undefined, limit: 100 })).items.map((doc) => ({ id: doc.id, label: doc.title }));
      if (!current) return;
      scopeOptions.value = options;
      if (!options.some((option) => option.id === scopeId.value)) scopeId.value = "";
    } catch (err) {
      if (current) scopeError.value = err instanceof Error ? err.message : "Could not load scope options.";
    } finally {
      if (current) scopeLoading.value = false;
    }
  }, delay);
  onCleanup(() => {
    current = false;
    window.clearTimeout(timer);
  });
});

watch(() => auth.loaded && !auth.authenticated && !auth.devOpenAccess, (shouldSignIn) => {
  if (!shouldSignIn) return;
  revealed.value = undefined;
  void router.replace({ name: "login", query: { next: "/settings/tokens" } });
}, { immediate: true });

onMounted(() => {
  document.title = "API & MCP · Paraph";
  session.setTheme(session.theme);
  void loadSettings();
});

async function loadSettings() {
  authError.value = "";
  try {
    await auth.loadMe();
  } catch (err) {
    authError.value = err instanceof Error ? err.message : "Could not check your session.";
    return;
  }
  if (auth.authenticated || auth.devOpenAccess) void refresh();
}

async function createToken() {
  if (!canCreate.value || creating.value) return;
  creating.value = true;
  createError.value = "";
  const userId = auth.user?.id;
  try {
    const response = await createApiToken({
      name: name.value.trim(),
      roleCeiling: roleCeiling.value,
      scopeType: scopeType.value,
      scopeTeamId: scopeType.value === "team" ? scopeId.value : null,
      scopeDocId: scopeType.value === "doc" ? scopeId.value : null,
      allowAdmin: Boolean(mayAllowAdmin.value && allowAdmin.value),
      expiresInDays: expiresInDays.value,
    });
    if (auth.user?.id !== userId || (!auth.authenticated && !auth.devOpenAccess)) return;
    revealed.value = response;
    name.value = "";
    allowAdmin.value = false;
    void refresh();
    await nextTick();
    revealHeading.value?.focus();
  } catch (err) {
    createError.value = err instanceof Error ? err.message : "Could not create the token.";
  } finally {
    creating.value = false;
  }
}

function dismissReveal() {
  revealed.value = undefined;
  createName.value?.focus();
}

function onRevoke(tokenId: string) {
  if (revealed.value?.token.id === tokenId) revealed.value = undefined;
  void refresh();
}

function shellQuote(value: string) {
  return "'" + value.replaceAll("'", "'\"'\"'") + "'";
}

const setupSnippets = computed(() => {
  const url = endpoint.value;
  const token = revealed.value?.rawToken ?? "<YOUR_PARAPH_TOKEN>";
  const authorization = `Bearer ${token}`;
  const protocolVersion = "2025-03-26";
  const curlHeaders = [
    `  -H ${shellQuote(`Authorization: ${authorization}`)}`,
    "  -H 'Accept: application/json, text/event-stream'",
    "  -H 'Content-Type: application/json'",
  ];
  const curl = (message: Record<string, unknown>) => [
    `curl -fsS ${shellQuote(url)}`,
    ...curlHeaders,
    `  -H 'MCP-Protocol-Version: ${protocolVersion}'`,
    `  --data ${shellQuote(JSON.stringify({ jsonrpc: "2.0", ...message }))}`,
  ].join(" \\\n");

  return [
    {
      label: "Streamable HTTP",
      text: JSON.stringify({
        mcpServers: { paraph: { type: "http", url, headers: { Authorization: authorization } } },
      }, null, 2),
    },
    {
      label: "CLI stdio",
      text: `paraph mcp --url ${shellQuote(url.replace(/\/mcp\/?$/, ""))} --token ${shellQuote(token)}`,
    },
    {
      label: "curl",
      text: [
        curl({ id: 1, method: "initialize", params: { protocolVersion, capabilities: {}, clientInfo: { name: "curl", version: "1.0" } } }),
        curl({ method: "notifications/initialized" }),
        curl({ id: 2, method: "tools/list" }),
      ].join("\n\n"),
    },
  ];
});
</script>

<template>
  <div class="paraph-shell">
    <header class="app-header home-header">
      <div class="header-left">
        <span class="brand-lockup">
          <svg width="20" height="20" aria-hidden="true"><use href="#icon-paraph" /></svg>
          <span>Paraph</span>
        </span>
        <span class="crumb-sep">/</span>
        <span class="home-crumb">API &amp; MCP</span>
      </div>
      <div class="header-right">
        <RouterLink to="/" class="btn btn-ghost"><ArrowLeft :size="14" /> Documents</RouterLink>
        <button
          type="button"
          class="btn btn-ghost btn-icon"
          :aria-label="session.theme === 'light' ? 'Switch to dark theme' : 'Switch to light theme'"
          @click="session.toggleTheme()"
        >
          <Moon v-if="session.theme === 'light'" :size="14" />
          <Sun v-else :size="14" />
        </button>
      </div>
    </header>

    <div class="token-page-scroll">
      <main class="admin-wrap token-page">
        <h1 class="home-title">API &amp; agent tokens</h1>
        <div v-if="authError" class="token-error-row">
          <p class="docs-error-banner" role="alert">{{ authError }}</p>
          <button type="button" class="btn btn-sm" @click="loadSettings">Retry</button>
        </div>
        <p v-else-if="!auth.loaded" class="admin-muted" role="status">Checking your session...</p>
        <div v-else-if="auth.authenticated || auth.devOpenAccess" class="token-stack">
          <section v-if="revealed" class="admin-card token-reveal" aria-labelledby="token-reveal-heading">
            <div class="token-section-heading">
              <h2 id="token-reveal-heading" ref="revealHeading" tabindex="-1">Token created</h2>
              <button type="button" class="btn btn-sm btn-ghost" @click="dismissReveal">Hide token</button>
            </div>
            <p>Copy your token now. This is your only chance to see it.</p>
            <div class="token-code-line">
              <code>{{ revealed.rawToken }}</code>
              <ApiTokenCopyButton :value="revealed.rawToken" label="token" />
            </div>
          </section>

          <div class="token-setup-grid">
            <section class="admin-card" aria-labelledby="create-token-heading">
              <h2 id="create-token-heading">Create token</h2>
              <form class="admin-form" @submit.prevent="createToken">
                <fieldset class="token-fields" :disabled="creating">
                  <label class="admin-field">
                    Tool name
                    <input ref="createName" v-model="name" class="text-input" required autocomplete="off"
                      placeholder="e.g. Claude Code" :aria-invalid="nameLength > 80"
                      :aria-describedby="nameLength > 80 ? 'token-name-error' : undefined" />
                    <span v-if="nameLength > 80" id="token-name-error" class="admin-filter-error">Use at most 80 characters.</span>
                  </label>
                  <label class="admin-field">
                    Role ceiling
                    <select v-model="roleCeiling" class="role-select" aria-describedby="token-role-hint">
                      <option v-for="role in roleOptions" :key="role.value" :value="role.value">{{ role.label }}</option>
                    </select>
                  </label>
                  <p id="token-role-hint" class="token-field-hint">With Suggest, an agent's changes arrive as suggestions. It cannot edit the text directly.</p>
                  <label class="admin-field">
                    Scope
                    <select v-model="scopeType" class="role-select">
                      <option value="all">All docs</option>
                      <option value="team">One team</option>
                      <option value="doc">One document</option>
                    </select>
                  </label>
                  <template v-if="scopeType !== 'all'">
                    <label v-if="scopeType === 'doc'" class="admin-field">
                      Filter documents
                      <input v-model="docQuery" type="search" class="text-input" autocomplete="off" />
                    </label>
                    <label class="admin-field">
                      {{ scopeLabel }}
                      <select v-model="scopeId" class="role-select" required :disabled="scopeLoading || !!scopeError || !scopeOptions.length">
                        <option value="" disabled>Choose a {{ scopeLabel.toLowerCase() }}</option>
                        <option v-for="option in scopeOptions" :key="option.id" :value="option.id">{{ option.label }}</option>
                      </select>
                    </label>
                    <p v-if="scopeLoading" class="token-field-hint" role="status">Loading choices...</p>
                    <div v-else-if="scopeError" class="token-error-row">
                      <p class="docs-error-banner" role="alert">{{ scopeError }}</p>
                      <button type="button" class="btn btn-sm" @click="scopeRetry += 1">Retry</button>
                    </div>
                    <p v-else-if="!scopeOptions.length" class="token-field-hint">
                      {{ scopeType === "team" ? "No teams available." : docQuery.trim() ? "No matching documents." : "No active documents available." }}
                    </p>
                  </template>
                  <label class="admin-field">
                    Expiry
                    <select v-model="expiresInDays" class="role-select">
                      <option :value="null">Never</option>
                      <option v-for="days in [7, 30, 90, 365]" :key="days" :value="days">{{ days }} days</option>
                    </select>
                  </label>
                  <label v-if="mayAllowAdmin" class="token-checkbox">
                    <input v-model="allowAdmin" type="checkbox" /> Allow admin access
                  </label>
                </fieldset>
                <p v-if="createError" class="docs-error-banner" role="alert">{{ createError }}</p>
                <div>
                  <button type="submit" class="btn btn-primary" :disabled="creating || !canCreate">
                    {{ creating ? "Creating..." : "Create token" }}
                  </button>
                </div>
              </form>
            </section>

            <section class="admin-card" aria-labelledby="mcp-quick-setup-heading">
              <h2 id="mcp-quick-setup-heading">MCP Quick Setup</h2>
              <div v-if="endpoint" class="token-snippets">
                <section v-for="snippet in setupSnippets" :key="snippet.label" class="token-snippet">
                  <div class="token-section-heading">
                    <h3>{{ snippet.label }}</h3>
                    <ApiTokenCopyButton :value="snippet.text" :label="snippet.label + ' snippet'" />
                  </div>
                  <pre><code>{{ snippet.text }}</code></pre>
                </section>
              </div>
              <p v-else-if="loading" class="admin-muted" role="status">Loading setup...</p>
              <p v-else-if="error" class="admin-muted">Reload your tokens to get the MCP endpoint.</p>
            </section>
          </div>

          <section class="admin-card" aria-labelledby="api-token-list-heading">
            <h2 id="api-token-list-heading">Your tokens</h2>
            <div v-if="error" class="token-error-row">
              <p class="docs-error-banner" role="alert">{{ error }}</p>
              <button type="button" class="btn btn-sm" @click="refresh">Retry</button>
            </div>
            <ApiTokenTable v-if="list?.items.length" :items="list.items" :busy="loading || !!error" :revoke="revokeApiToken" @revoked="onRevoke" />
            <p v-else-if="loading" class="admin-muted" role="status">Loading your tokens...</p>
            <p v-else-if="!error" class="admin-muted">No tokens yet.</p>
          </section>
        </div>
      </main>
    </div>
  </div>
</template>
