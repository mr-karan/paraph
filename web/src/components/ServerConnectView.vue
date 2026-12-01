<script setup lang="ts">
import { ArrowRight, Moon, Sun } from "lucide-vue-next";
import { ref } from "vue";
import { useRoute, useRouter } from "vue-router";
import { checkNativeServer, type HealthInfo } from "../api/client";
import { getServerUrl, parseServerUrl, setServerUrl } from "../mobile/native";
import { useAuthStore } from "../stores/auth";
import { useDocSessionStore } from "../stores/session";
import { sanitizeSafeNextPath } from "../utils/redirect";

const router = useRouter();
const route = useRoute();
const auth = useAuthStore();
const session = useDocSessionStore();
const currentServer = getServerUrl();
const address = ref(currentServer ?? "");
const connecting = ref(false);
const error = ref("");
const health = ref<HealthInfo | null>(null);

document.title = "Connect to Paraph";

async function connect(): Promise<void> {
  if (connecting.value) return;
  connecting.value = true;
  error.value = "";
  health.value = null;
  try {
    const server = parseServerUrl(address.value);
    health.value = await checkNativeServer(server);
    await setServerUrl(server);
    if (server !== currentServer) auth.resetForServerChange();
    const next = sanitizeSafeNextPath(route.query.next);
    await router.replace(next.startsWith("/connect") ? "/" : next);
  } catch (failure) {
    error.value = failure instanceof Error ? failure.message : "Unable to connect to the Paraph server.";
  } finally {
    connecting.value = false;
  }
}
</script>

<template>
  <div class="paraph-shell">
    <header class="app-header">
      <span class="brand-lockup">
        <svg width="20" height="20" aria-hidden="true"><use href="#icon-paraph" /></svg>
        Paraph
      </span>
      <button
        type="button"
        class="btn btn-ghost btn-icon"
        :aria-label="session.theme === 'light' ? 'Switch to dark theme' : 'Switch to light theme'"
        @click="session.toggleTheme()"
      >
        <Moon v-if="session.theme === 'light'" :size="16" />
        <Sun v-else :size="16" />
      </button>
    </header>
    <main class="auth-stage native-connect">
      <section class="auth-card" aria-labelledby="connect-title">
        <div class="auth-card-head">
          <h1 id="connect-title" class="auth-title">Connect to Paraph</h1>
          <p>Enter the address of your Paraph server.</p>
        </div>
        <form class="auth-form" @submit.prevent="connect">
          <label class="auth-field">
            <span class="auth-label">Server URL</span>
            <input
              v-model="address"
              class="text-input auth-input"
              type="url"
              inputmode="url"
              autocapitalize="none"
              autocomplete="url"
              :spellcheck="false"
              placeholder="https://notes.example.com"
              required
              :disabled="connecting"
            />
          </label>
          <p v-if="error" class="auth-error-alert" role="alert">{{ error }}</p>
          <p v-if="health" role="status">Connected to Paraph {{ health.version }}</p>
          <button class="btn btn-primary auth-btn-full" type="submit" :disabled="connecting">
            {{ connecting ? "Connecting..." : "Connect" }} <ArrowRight :size="16" />
          </button>
          <RouterLink v-if="currentServer" to="/" class="btn btn-ghost auth-btn-full">Cancel</RouterLink>
        </form>
      </section>
    </main>
  </div>
</template>
