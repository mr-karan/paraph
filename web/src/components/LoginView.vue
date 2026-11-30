<script setup lang="ts">
import { KeyRound, Lock, Moon, Sun } from "lucide-vue-next";
import { computed, onMounted, ref } from "vue";
import { useRoute, useRouter } from "vue-router";
import { ApiClientError, loginLocal } from "../api/client";
import { useAuthStore } from "../stores/auth";
import { useDocSessionStore } from "../stores/session";
import { sanitizeSafeNextPath } from "../utils/redirect";

const LOGIN_ERROR_MESSAGES: Readonly<Record<string, string>> = {
  oidc_failed: "Single sign-on failed. Please try again.",
  oidc_provider_error: "Your identity provider rejected the sign-in request.",
  group_denied: "Your account does not belong to an allowed group.",
  email_conflict:
    "An account with this email already exists with a different sign-in method.",
  email_unverified:
    "Your identity provider account email must be verified before signing in.",
  invalid_state:
    "Your sign-in session expired or was invalid. Please try again.",
  auth_required: "Please sign in to continue.",
};

const route = useRoute();
const router = useRouter();
const auth = useAuthStore();
const session = useDocSessionStore();

const email = ref<string>("");
const password = ref<string>("");
const submitting = ref<boolean>(false);
const submitError = ref<string | null>(null);

const nextPath = computed(() => sanitizeSafeNextPath(route.query["next"]));

const oidcRequired = computed(() => route.query.oidc === "required");
const queryError = computed(() => {
  const raw = route.query["error"];
  if (typeof raw !== "string") {
    return null;
  }
  const code = raw.trim().toLowerCase();
  return LOGIN_ERROR_MESSAGES[code] ?? null;
});

const displayedError = computed(() => submitError.value ?? queryError.value);

function navigateToTarget(target: string): void {
  const safe = sanitizeSafeNextPath(target);
  if (safe === "/s/resume") {
    window.location.assign("/s/resume");
    return;
  }
  if (safe.startsWith("/s/") || safe.startsWith("/api/")) {
    void router.replace("/");
    return;
  }
  void router.replace(safe);
}

function startOidcLogin(): void {
  const dest = `/api/v1/auth/oidc/login?next=${encodeURIComponent(nextPath.value)}`;
  window.location.assign(dest);
}

async function handleLocalLogin(): Promise<void> {
  if (submitting.value) {
    return;
  }
  const trimmedEmail = email.value.trim();
  if (trimmedEmail.length === 0 || password.value.length === 0) {
    submitError.value = "Email and password are required";
    return;
  }
  submitting.value = true;
  submitError.value = null;
  try {
    const user = await loginLocal(trimmedEmail, password.value);
    auth.setAuthenticatedUser(user);
    password.value = "";
    navigateToTarget(nextPath.value);
  } catch (err) {
    if (err instanceof ApiClientError) {
      submitError.value = err.message;
    } else if (err instanceof Error) {
      submitError.value = err.message;
    } else {
      submitError.value = "Sign in failed";
    }
  } finally {
    submitting.value = false;
  }
}

onMounted(async () => {
  document.title = "Sign in · Paraph";
  session.setTheme(session.theme);
  try {
    await auth.loadMe();
  } catch (err) {
    submitError.value =
      err instanceof Error ? err.message : "Unable to load authentication state";
    return;
  }
  if ((auth.authenticated || auth.devOpenAccess) && !queryError.value && !oidcRequired.value) {
    navigateToTarget(nextPath.value);
  }
});
</script>

<template>
  <div class="paraph-shell">
    <header class="app-header">
      <div class="header-left">
        <span class="brand-lockup" aria-label="Paraph">
          <svg width="20" height="20" viewBox="0 0 20 20" fill="none" aria-hidden="true">
            <path
              d="M9.5 3.5H14.5M11.5 3.5V13.5M14.5 3.5V13.5"
              stroke="currentColor"
              stroke-width="1.65"
              stroke-linecap="round"
              stroke-linejoin="round"
            />
            <path
              d="M9.5 3.5C7.1 3.5 5.4 5.0 5.4 7.1C5.4 9.2 7.1 10.6 9.5 10.6H11.5"
              stroke="currentColor"
              stroke-width="1.65"
              stroke-linecap="round"
              stroke-linejoin="round"
            />
            <path
              d="M3.5 16.4C6.8 14.9 11.4 14.8 16.5 16.1"
              stroke="var(--accent)"
              stroke-width="1.75"
              stroke-linecap="round"
            />
          </svg>
          <span>Paraph</span>
        </span>
      </div>
      <div class="header-right">
        <button
          type="button"
          class="btn"
          data-testid="toggle-theme"
          :aria-label="session.theme === 'light' ? 'Switch to dark theme' : 'Switch to light theme'"
          @click="session.toggleTheme()"
        >
          <Moon v-if="session.theme === 'light'" :size="14" />
          <Sun v-else :size="14" />
          <span>{{ session.theme === "light" ? "Light" : "Dark" }}</span>
        </button>
      </div>
    </header>

    <main class="auth-stage">
      <section class="auth-card" aria-labelledby="login-heading">
        <div class="auth-card-head">
          <span class="brand-lockup auth-brand">
            <svg width="22" height="22" viewBox="0 0 20 20" fill="none" aria-hidden="true">
              <path
                d="M9.5 3.5H14.5M11.5 3.5V13.5M14.5 3.5V13.5"
                stroke="currentColor"
                stroke-width="1.65"
                stroke-linecap="round"
                stroke-linejoin="round"
              />
              <path
                d="M9.5 3.5C7.1 3.5 5.4 5.0 5.4 7.1C5.4 9.2 7.1 10.6 9.5 10.6H11.5"
                stroke="currentColor"
                stroke-width="1.65"
                stroke-linecap="round"
                stroke-linejoin="round"
              />
              <path
                d="M3.5 16.4C6.8 14.9 11.4 14.8 16.5 16.1"
                stroke="var(--accent)"
                stroke-width="1.75"
                stroke-linecap="round"
              />
            </svg>
            <span>Paraph</span>
          </span>
          <h1 id="login-heading" class="auth-title">Sign in</h1>
        </div>

        <div
          v-if="displayedError"
          class="auth-error-alert"
          role="alert"
          data-testid="login-error"
        >
          {{ displayedError }}
        </div>

        <p v-if="oidcRequired && auth.loaded && !auth.oidcEnabled" role="alert">
          OIDC sign-in is unavailable.
        </p>

        <div v-if="auth.oidcEnabled" class="auth-section">
          <button
            type="button"
            class="btn btn-primary auth-btn-full"
            data-testid="btn-oidc-login"
            @click="startOidcLogin"
          >
            <KeyRound :size="14" />
            <span>Sign in with SSO</span>
          </button>
        </div>

        <div
          v-if="auth.oidcEnabled && auth.localAuthEnabled && !oidcRequired"
          class="auth-divider"
          role="separator"
        >
          <span>Local account</span>
        </div>

        <form
          v-if="auth.localAuthEnabled && !oidcRequired"
          class="auth-form"
          @submit.prevent="handleLocalLogin"
        >
          <label class="auth-field">
            <span class="auth-label">Email</span>
            <input
              v-model="email"
              type="email"
              autocomplete="username"
              required
              class="text-input auth-input"
              placeholder="admin@example.com"
              data-testid="local-login-email"
            />
          </label>

          <label class="auth-field">
            <span class="auth-label">Password</span>
            <input
              v-model="password"
              type="password"
              autocomplete="current-password"
              required
              class="text-input auth-input"
              data-testid="local-login-password"
            />
          </label>

          <button
            type="submit"
            :class="[
              'btn',
              'auth-btn-full',
              auth.oidcEnabled ? '' : 'btn-primary',
            ]"
            :disabled="submitting"
            data-testid="btn-local-login"
          >
            <Lock :size="14" />
            <span>{{ submitting ? "Signing in..." : "Sign in" }}</span>
          </button>
        </form>
      </section>
    </main>
  </div>
</template>
