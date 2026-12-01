<script setup lang="ts">
import { MessageSquare, LogOut, Moon, Share2, Sun, Wifi, WifiOff } from "lucide-vue-next";
import { computed, nextTick, onBeforeUnmount, ref, watch } from "vue";
import { RouterLink, useRouter } from "vue-router";
import { ApiClientError, updateDocMeta } from "../api/client";
import { useCommentsStore } from "../stores/comments";
import { useAuthStore } from "../stores/auth";
import { useDocSessionStore } from "../stores/session";

const emit = defineEmits<{
  toggleOffline: [];
  openShare: [];
}>();

const router = useRouter();
const auth = useAuthStore();
const session = useDocSessionStore();
const comments = useCommentsStore();

const signingOut = ref<boolean>(false);

const isEditingTitle = ref<boolean>(false);
const titleDraft = ref<string>("");
const titleError = ref<string | null>(null);
const titleInputRef = ref<HTMLInputElement | null>(null);
let titleCancelled = false;
let titleSaving = false;
let isMounted = true;

onBeforeUnmount(() => {
  isMounted = false;
});

watch(
  () => [session.docUuid, session.docId],
  () => {
    isEditingTitle.value = false;
    titleDraft.value = "";
    titleError.value = null;
    titleCancelled = false;
    titleSaving = false;
  },
);

const displayTitle = computed(() => session.docTitle || session.docId);

const canRenameTitle = computed(
  () =>
    session.canEditRole &&
    session.docUuid.length > 0 &&
    !session.docTrashed &&
    !session.accessRevoked &&
    !session.accessDenied,
);

const canOpenShare = computed(
  () =>
    session.canManageSharing &&
    session.docUuid.length > 0 &&
    !session.docTrashed &&
    !session.accessRevoked &&
    !session.accessDenied,
);

const showSignedInAccount = computed(
  () => !auth.devOpenAccess && auth.authenticated && auth.user !== null,
);

async function handleSignOut(): Promise<void> {
  if (signingOut.value) {
    return;
  }
  signingOut.value = true;
  try {
    await auth.signOut();
    await router.push({ name: "login" });
  } catch (err) {
    titleError.value =
      err instanceof ApiClientError
        ? err.message
        : err instanceof Error
          ? err.message
          : "Sign out failed";
  } finally {
    signingOut.value = false;
  }
}

function initialsFor(name: string): string {
  const parts = name.trim().split(/\s+/).filter(Boolean);
  if (parts.length === 0) {
    return "?";
  }
  if (parts.length === 1) {
    return (parts[0] ?? "?").slice(0, 2).toUpperCase();
  }
  const first = parts[0]?.[0] ?? "";
  const last = parts[parts.length - 1]?.[0] ?? "";
  return `${first}${last}`.toUpperCase();
}

function slotClass(colorIndex: number): string {
  const normalized = ((Math.trunc(colorIndex) % 8) + 8) % 8;
  return `a${normalized + 1}`;
}

const statusBadgeClass = computed(() => {
  if (session.accessRevoked || session.accessDenied) {
    return "badge badge-danger";
  }
  switch (session.connectionStatus) {
    case "connected":
      return "badge badge-ok";
    case "offline":
      return "badge badge-warn";
    default:
      return "badge";
  }
});

const statusLabel = computed(() => {
  if (session.accessRevoked) {
    return "Access revoked";
  }
  if (session.accessDenied) {
    return "Access denied";
  }
  switch (session.connectionStatus) {
    case "connected":
      return "Live";
    case "offline":
      return "Offline · saved in browser";
    case "reconnecting":
      return "Reconnecting";
    case "connecting":
      return "Connecting";
  }
});

async function startTitleEdit(): Promise<void> {
  if (!canRenameTitle.value) {
    return;
  }
  titleError.value = null;
  titleDraft.value = displayTitle.value;
  titleCancelled = false;
  titleSaving = false;
  isEditingTitle.value = true;
  await nextTick();
  titleInputRef.value?.focus();
  titleInputRef.value?.select();
}

function cancelTitleEdit(): void {
  titleCancelled = true;
  isEditingTitle.value = false;
  titleDraft.value = "";
}

async function commitTitleEdit(): Promise<void> {
  if (titleCancelled || titleSaving || !isEditingTitle.value) {
    return;
  }
  const trimmed = titleDraft.value.trim();
  const currentUuid = session.docUuid;
  isEditingTitle.value = false;
  if (
    trimmed.length === 0 ||
    trimmed === session.docTitle ||
    currentUuid.length === 0
  ) {
    return;
  }
  titleSaving = true;
  titleError.value = null;
  try {
    const updated = await updateDocMeta(currentUuid, { title: trimmed });
    if (!isMounted || session.docUuid !== currentUuid) {
      return;
    }
    session.applyDocRecord(updated);
    document.title = `${updated.title} · Paraph`;
  } catch (err) {
    if (!isMounted || session.docUuid !== currentUuid) {
      return;
    }
    titleError.value =
      err instanceof ApiClientError
        ? err.message
        : err instanceof Error
          ? err.message
          : "Failed to rename document";
  } finally {
    if (isMounted && session.docUuid === currentUuid) {
      titleSaving = false;
    }
  }
}
</script>

<template>
  <header class="app-header">
    <div class="header-left">
      <RouterLink
        to="/"
        class="brand-lockup brand-link"
        data-testid="nav-docs-home"
        aria-label="Paraph"
      >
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
      </RouterLink>
      <span class="crumb-sep">/</span>

      <input
        v-if="isEditingTitle"
        ref="titleInputRef"
        v-model="titleDraft"
        type="text"
        class="doc-title-input"
        data-testid="editor-doc-title-input"
        maxlength="200"
        aria-label="Document title"
        @keydown.enter.prevent="commitTitleEdit"
        @keydown.escape.prevent="cancelTitleEdit"
        @blur="commitTitleEdit"
      />
      <button
        v-else-if="canRenameTitle"
        type="button"
        class="doc-slug-title doc-title-btn"
        data-testid="editor-doc-title"
        :data-doc-slug="session.docId"
        title="Rename document"
        @click="startTitleEdit"
      >
        {{ displayTitle }}
      </button>
      <span
        v-else
        class="doc-slug-title"
        data-testid="editor-doc-title"
        :data-doc-slug="session.docId"
      >
        {{ displayTitle }}
      </span>

      <span class="header-connection" :class="statusBadgeClass" data-testid="connection-pill" role="status" :title="statusLabel">
        <span class="badge-dot" aria-hidden="true" />
        <span class="header-connection-label">{{ statusLabel }}</span>
      </span>

      <span
        v-if="titleError"
        class="badge badge-danger"
        role="alert"
        data-testid="editor-title-error"
      >
        {{ titleError }}
      </span>
    </div>

    <div class="header-right">
      <div class="presence-cluster" data-testid="presence-cluster">
        <div
          v-for="peer in session.peers"
          :key="peer.ephemeralKey"
          :class="['avatar', 'avatar-live', slotClass(peer.colorIndex)]"
          :title="peer.isSelf ? `${peer.name} (you)` : peer.name"
          :data-user-name="peer.name"
          :data-is-self="peer.isSelf ? 'true' : 'false'"
        >
          {{ initialsFor(peer.name) }}
        </div>
      </div>

      <button
        v-if="session.docUuid && !session.accessDenied && !session.accessRevoked"
        type="button"
        class="btn header-action header-comments"
        data-testid="open-comment-history"
        :aria-expanded="comments.drawerOpen"
        :aria-label="`Comments · ${comments.open.length} open · ${comments.resolved.length} resolved`"
        @click="comments.drawerOpen = !comments.drawerOpen"
      >
        <MessageSquare :size="14" />
        <span class="header-comments-count">Comments · {{ comments.open.length }} open · {{ comments.resolved.length }} resolved</span>
      </button>

      <button
        v-if="canOpenShare"
        type="button"
        class="btn btn-primary header-action"
        data-testid="btn-open-share"
        aria-label="Share"
        title="Share"
        @click="emit('openShare')"
      >
        <Share2 :size="14" />
        <span class="header-action-label">Share</span>
      </button>

      <button
        type="button"
        :class="['btn', 'header-action', session.simulateOffline ? 'btn-active-warn' : '']"
        data-testid="toggle-offline"
        :aria-label="session.simulateOffline ? 'Go online' : 'Go offline'"
        :title="session.simulateOffline ? 'Go online' : 'Go offline'"
        :disabled="session.accessRevoked || session.accessDenied || session.docTrashed"
        @click="emit('toggleOffline')"
      >
        <WifiOff v-if="session.simulateOffline" :size="14" />
        <Wifi v-else :size="14" />
        <span class="header-action-label">{{ session.simulateOffline ? "Offline" : "Online" }}</span>
      </button>

      <button
        type="button"
        class="btn header-action"
        data-testid="toggle-theme"
        :aria-label="session.theme === 'light' ? 'Switch to dark theme' : 'Switch to light theme'"
        :title="session.theme === 'light' ? 'Switch to dark theme' : 'Switch to light theme'"
        @click="session.toggleTheme()"
      >
        <Moon v-if="session.theme === 'light'" :size="14" />
        <Sun v-else :size="14" />
        <span class="header-action-label">{{ session.theme === "light" ? "Light" : "Dark" }}</span>
      </button>

      <template v-if="showSignedInAccount && auth.user">
        <span
          class="user-account-pill"
          :title="auth.user.email"
          data-testid="header-user-badge"
        >
          <span
            :class="['avatar', 'user-pill-avatar', slotClass(auth.user.colorIndex)]"
          >
            {{ initialsFor(auth.user.displayName) }}
          </span>
          <span class="user-pill-name">{{ auth.user.displayName }}</span>
        </span>
        <button
          type="button"
          class="btn header-action"
          aria-label="Sign out"
          title="Sign out"
          :disabled="signingOut"
          data-testid="btn-sign-out"
          @click="handleSignOut"
        >
          <LogOut :size="14" />
          <span class="header-action-label">Sign out</span>
        </button>
      </template>
    </div>
  </header>
</template>
