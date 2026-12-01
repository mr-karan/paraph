<script setup lang="ts">
import { Lock, Moon, Sun } from "lucide-vue-next";
import { onMounted, ref } from "vue";
import { useRouter } from "vue-router";
import { ApiClientError, unlockShareLink } from "../api/client";
import { useDocSessionStore } from "../stores/session";
import { sanitizeSafeNextPath } from "../utils/redirect";

const router = useRouter();
const session = useDocSessionStore();

const password = ref<string>("");
const submitting = ref<boolean>(false);
const errorMessage = ref<string | null>(null);

async function handleUnlock(): Promise<void> {
  if (submitting.value) {
    return;
  }
  if (password.value.length === 0) {
    errorMessage.value = "Password is required";
    return;
  }
  submitting.value = true;
  errorMessage.value = null;
  try {
    const res = await unlockShareLink(password.value);
    password.value = "";
    const target = sanitizeSafeNextPath(res.redirectTo);
    await router.replace(target);
  } catch (err) {
    if (err instanceof ApiClientError) {
      errorMessage.value = err.message;
    } else if (err instanceof Error) {
      errorMessage.value = err.message;
    } else {
      errorMessage.value = "Unable to unlock link";
    }
  } finally {
    submitting.value = false;
  }
}

onMounted(() => {
  document.title = "Unlock link · Paraph";
  session.setTheme(session.theme);
});
</script>

<template>
  <div class="paraph-shell">
    <header class="app-header">
      <div class="header-left">
        <span class="brand-lockup" aria-label="Paraph">
          <svg width="20" height="20" aria-hidden="true"><use href="#icon-paraph" /></svg>
          <span>Paraph</span>
        </span>
      </div>
      <div class="header-right">
        <button
          type="button"
          class="btn btn-ghost btn-icon"
          data-testid="toggle-theme"
          :aria-label="session.theme === 'light' ? 'Switch to dark theme' : 'Switch to light theme'"
          :title="session.theme === 'light' ? 'Switch to dark theme' : 'Switch to light theme'"
          @click="session.toggleTheme()"
        >
          <Moon v-if="session.theme === 'light'" :size="14" />
          <Sun v-else :size="14" />
        </button>
      </div>
    </header>

    <main class="auth-stage">
      <section class="auth-card" aria-labelledby="unlock-heading">
        <div class="auth-card-head">
          <h1 id="unlock-heading" class="auth-title">Protected link</h1>
        </div>

        <div
          v-if="errorMessage"
          class="auth-error-alert"
          role="alert"
          data-testid="link-password-error"
        >
          {{ errorMessage }}
        </div>

        <form class="auth-form" @submit.prevent="handleUnlock">
          <label class="auth-field">
            <span class="auth-label">Link password</span>
            <input
              v-model="password"
              type="password"
              autocomplete="off"
              required
              class="text-input auth-input"
              data-testid="link-password-input"
            />
          </label>

          <button
            type="submit"
            class="btn btn-primary auth-btn-full"
            :disabled="submitting"
            data-testid="btn-link-unlock"
          >
            <Lock :size="14" />
            <span>{{ submitting ? "Unlocking..." : "Unlock" }}</span>
          </button>
        </form>
      </section>
    </main>
  </div>
</template>
