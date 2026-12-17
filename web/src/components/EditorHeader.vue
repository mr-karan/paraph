<script setup lang="ts">
import AuthorAvatar from "./AuthorAvatar.vue";
import { isAgentActor } from "../utils/presentation";
import { initialsFor, slotClass } from "../utils/presentation";
import { FolderInput, FolderTree, Clock3, Ellipsis, MessageSquare, LogOut, Moon, PanelLeft, Share2, ShieldCheck, Sun, Wifi, WifiOff } from "lucide-vue-next";
import { PopoverContent, PopoverRoot, PopoverTrigger } from "reka-ui";
import { computed, ref, watch } from "vue";
import { RouterLink, useRouter } from "vue-router";
import { ApiClientError, type MarkdownDiffStats } from "../api/client";
import { useCommentsStore } from "../stores/comments";
import { useAuthStore } from "../stores/auth";
import { useApprovalsStore } from "../stores/approvals";
import { useDocSessionStore } from "../stores/session";
import { useVersionsStore } from "../stores/versions";
import CommandPaletteTrigger from "./CommandPaletteTrigger.vue";
import ExportImportMenu from "./ExportImportMenu.vue";
import DocumentTitle from "./DocumentTitle.vue";
import FolderDialog from "./FolderDialog.vue";
import { useTeamsStore } from "../stores/teams";
import NotificationsBell from "./NotificationsBell.vue";

defineProps<{ mobile: boolean; outlineOpen: boolean; canToggleOutline: boolean; docsOpen: boolean; canToggleDocs: boolean }>();

const emit = defineEmits<{
  toggleOffline: [];
  toggleOutline: [];
  toggleDocs: [];
  openShare: [];
  imported: [stats: MarkdownDiffStats];
}>();

const router = useRouter();
const auth = useAuthStore();
const session = useDocSessionStore();
const comments = useCommentsStore();
const approvals = useApprovalsStore();
const history = useVersionsStore();
const canReadHistory = computed(() =>
  session.docUuid && !session.docTrashed && !session.accessRevoked && !session.accessDenied &&
  !["ERR_EPOCH_STALE", "ERR_RESTORE_EPOCH", "ERR_WRITE_REVOKED"].includes(session.syncError?.code ?? ""),
);

const teams = useTeamsStore();
watch(() => session.docTeamId, id => {
  if (id && auth.authenticated) void teams.refresh().catch(err => { signOutError.value = err instanceof Error ? err.message : String(err); });
}, { immediate: true });
const moving = ref(false);
const canMove = computed(() => canReadHistory.value && session.canEditRole &&
  (auth.devOpenAccess || (auth.authenticated && (session.docFolderId || (session.docTeamId
    ? teams.mine.some(t => t.id === session.docTeamId) || auth.user?.isInstanceAdmin
    : session.docOwnerId === auth.user?.id)))));
const utilitiesOpen = ref(false);
const signingOut = ref<boolean>(false);
const signOutError = ref<string | null>(null);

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
    signOutError.value =
      err instanceof ApiClientError
        ? err.message
        : err instanceof Error
          ? err.message
          : "Sign out failed";
  } finally {
    signingOut.value = false;
  }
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
  if (session.syncError?.code === "DEMO_BUSY") return "Demo full";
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
      return "Offline · keep this tab open";
    case "reconnecting":
      return "Reconnecting";
    case "connecting":
      return "Connecting";
  }
});

</script>

<template>
  <header class="app-header editor-header">
    <div class="header-left">
      <RouterLink
        to="/"
        class="brand-lockup brand-link"
        data-testid="nav-docs-home"
        aria-label="Paraph"
      >
        <svg width="20" height="20" aria-hidden="true"><use href="#icon-paraph" /></svg>
        <span>Paraph</span>
      </RouterLink>
      <span class="crumb-sep">/</span>

      <DocumentTitle />

      <span class="header-connection" :class="statusBadgeClass" data-testid="connection-pill" role="status" :title="statusLabel">
        <span class="badge-dot" aria-hidden="true" />
        <span class="header-connection-label">{{ statusLabel }}</span>
      </span>

      <button
        v-if="canReadHistory && approvals.report"
        type="button"
        class="badge signoff-pill"
        :class="{
          'badge-ok': approvals.reviewStatus === 'approved',
          'badge-review': approvals.reviewStatus === 'in_review' || approvals.reviewStatus === 'approved_outdated',
          'badge-danger': approvals.reviewStatus === 'changes_requested',
        }"
        data-testid="review-status-pill"
        :aria-expanded="approvals.open"
        :aria-label="approvals.label"
        :title="approvals.label"
        @click="approvals.open = true"
      >
        <ShieldCheck :size="14" />
        <span>{{ approvals.label }}</span>
      </button>

      <span
        v-if="signOutError"
        class="title-error badge badge-danger"
        role="alert"
      >
        {{ signOutError }}
      </span>
    </div>

    <div class="header-right">
      <div class="presence-cluster" data-testid="presence-cluster">
        <AuthorAvatar
          v-for="peer in session.peers.slice(0, 3)"
          :key="peer.ephemeralKey"
          :class="['avatar-live', slotClass(peer.colorIndex)]"
          :name="peer.name"
          :agent="isAgentActor(peer.userId)"
          :self="peer.isSelf"
          :data-user-name="peer.name"
          :data-is-self="peer.isSelf ? 'true' : 'false'"
        />
        <span v-if="session.peers.length > 3" class="presence-count" :title="`${session.peers.length} people here`">
          +{{ session.peers.length - 3 }}
        </span>
      </div>

      <NotificationsBell v-if="auth.authenticated || auth.devOpenAccess" />

      <button
        v-if="canReadHistory"
        type="button"
        class="btn btn-ghost header-action"
        data-testid="open-version-history"
        :aria-expanded="history.open"
        aria-label="History"
        @click="history.open = true"
      >
        <Clock3 :size="14" />
        <span class="header-action-label">History</span>
      </button>

      <button
        v-if="session.docUuid && !session.accessDenied && !session.accessRevoked"
        type="button"
        class="btn btn-ghost header-action header-comments"
        data-testid="open-comment-history"
        :aria-expanded="comments.drawerOpen"
        :aria-label="`Comments · ${comments.open.length} open · ${comments.resolved.length} resolved`"
        @click="comments.drawerOpen = !comments.drawerOpen"
      >
        <MessageSquare :size="14" />
        <span class="header-action-label">Comments</span>
        <span class="count-pill" aria-hidden="true">{{ comments.open.length }}</span>
      </button>

      <CommandPaletteTrigger />

      <ExportImportMenu
        v-if="canReadHistory"
        :key="session.docUuid"
        :doc-id="session.docUuid"
        :role="session.role"
        @imported="emit('imported', $event)"
      />

      <PopoverRoot v-model:open="utilitiesOpen">
        <PopoverTrigger v-if="mobile" as-child>
          <button type="button" class="btn btn-ghost btn-icon header-action" aria-label="More document actions">
            <Ellipsis :size="19" />
          </button>
        </PopoverTrigger>
        <component
          :is="mobile ? PopoverContent : 'div'"
          :class="mobile ? 'header-utility-menu' : 'header-utilities'"
          v-bind="mobile ? { align: 'end', sideOffset: 6 } : {}"
        >
          <button v-if="canMove" class="btn btn-ghost btn-icon header-action" title="Move to folder" aria-label="Move to folder"
            @click="utilitiesOpen = false; moving = true"><FolderInput :size="15" /><span v-if="mobile">Move to folder</span></button>
          <button
            v-if="canToggleDocs"
            type="button"
            class="btn btn-ghost btn-icon header-action"
            data-testid="toggle-documents-btn"
            aria-label="Toggle documents"
            title="Toggle documents"
            :aria-expanded="docsOpen"
            :aria-controls="docsOpen ? 'document-sidebar' : undefined"
            @click="utilitiesOpen = false; emit('toggleDocs')"
          >
            <FolderTree :size="15" />
            <span v-if="mobile">{{ docsOpen ? "Hide documents" : "Documents" }}</span>
          </button>
          <button
            v-if="canToggleOutline"
            type="button"
            class="btn btn-ghost btn-icon header-action"
            data-testid="toggle-outline-btn"
            aria-label="Toggle document outline"
            title="Toggle document outline"
            :aria-expanded="outlineOpen"
            :aria-controls="outlineOpen ? 'document-outline' : undefined"
            @click="utilitiesOpen = false; emit('toggleOutline')"
          >
            <PanelLeft :size="15" />
            <span v-if="mobile">{{ outlineOpen ? "Hide outline" : "Document outline" }}</span>
          </button>
          <button
            type="button"
            :class="['btn', 'btn-ghost', 'btn-icon', 'header-action', session.simulateOffline ? 'btn-active-warn' : '']"
            data-testid="toggle-offline"
            :aria-pressed="session.simulateOffline"
            :aria-label="session.simulateOffline ? 'Reconnect live sync' : 'Simulate offline mode'"
            :title="session.simulateOffline ? 'Reconnect live sync' : 'Simulate offline mode'"
            :disabled="session.accessRevoked || session.accessDenied || session.docTrashed"
            @click="utilitiesOpen = false; emit('toggleOffline')"
          >
            <WifiOff v-if="session.simulateOffline" :size="14" />
            <Wifi v-else :size="14" />
            <span v-if="mobile">{{ session.simulateOffline ? "Reconnect live sync" : "Simulate offline" }}</span>
          </button>

          <button
            type="button"
            class="btn btn-ghost btn-icon header-action"
            data-testid="toggle-theme"
            :aria-label="session.theme === 'light' ? 'Switch to dark theme' : 'Switch to light theme'"
            :title="session.theme === 'light' ? 'Switch to dark theme' : 'Switch to light theme'"
            @click="utilitiesOpen = false; session.toggleTheme()"
          >
            <Moon v-if="session.theme === 'light'" :size="14" />
            <Sun v-else :size="14" />
            <span v-if="mobile">{{ session.theme === "light" ? "Dark theme" : "Light theme" }}</span>
          </button>

          <template v-if="showSignedInAccount && auth.user">
            <span
              v-if="!mobile"
              class="user-account-pill"
              :title="auth.user.email"
              data-testid="header-user-badge"
            >
              <span
                :class="['avatar', 'user-pill-avatar', slotClass(auth.user.colorIndex)]"
              >
                {{ initialsFor(auth.user.displayName) }}
              </span>
              <span class="sr-only">{{ auth.user.displayName }}</span>
            </span>
            <button
              type="button"
              class="btn btn-ghost btn-icon header-action"
              aria-label="Sign out"
              title="Sign out"
              :disabled="signingOut"
              data-testid="btn-sign-out"
              @click="utilitiesOpen = false; handleSignOut()"
            >
              <LogOut :size="14" />
              <span v-if="mobile">Sign out</span>
            </button>
          </template>
        </component>
      </PopoverRoot>

      <button
        v-if="canOpenShare"
        type="button"
        class="btn btn-primary header-action header-share"
        data-testid="btn-open-share"
        aria-label="Share"
        title="Share"
        @click="emit('openShare')"
      >
        <Share2 :size="14" />
        <span class="header-action-label">Share</span>
      </button>
    </div>
    <FolderDialog v-if="moving && canMove" :key="session.docUuid" :action="{ kind: 'Move to folder', docId: session.docUuid,
      folderId: session.docFolderId, ownerId: session.docOwnerId, teamId: session.docTeamId }" @saved="moving = false" @close="moving = false" />
  </header>
</template>

<style scoped>
@media (width < 480px) {
  .editor-header {
    height: auto;
    flex-wrap: wrap;
    gap: 0;
  }

  .header-left {
    flex-basis: 100%;
  }

  .header-right {
    max-width: 100%;
    flex-wrap: wrap;
    justify-content: flex-end;
    margin-inline-start: auto;
  }
}
</style>
