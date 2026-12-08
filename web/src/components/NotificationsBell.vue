<script setup lang="ts">
import AgentBadge from "./AgentBadge.vue";
import { AtSign, Bell, ChevronLeft, ChevronRight, MessageSquare, PenLine, ShieldCheck, UserRoundCheck } from "lucide-vue-next";
import { PopoverContent, PopoverPortal, PopoverRoot, PopoverTrigger } from "reka-ui";
import { ref, watch } from "vue";
import { useRouter } from "vue-router";
import type { NotificationItem, NotificationKind } from "../api/client";
import { useAuthStore } from "../stores/auth";
import { notificationsPageSize, useNotificationsStore } from "../stores/notifications";
import { notificationLabels } from "../utils/notification-labels";
import { formatRelativeTime } from "../utils/presentation";

const auth = useAuthStore();
const inbox = useNotificationsStore();
const router = useRouter();
const actionError = ref("");
const icons = {
  mention: AtSign,
  comment_reply: MessageSquare,
  review_requested: UserRoundCheck,
  doc_approved: ShieldCheck,
  agent_suggestion: PenLine,
} satisfies Record<NotificationKind, typeof Bell>;

watch(() => auth.user?.id ?? (auth.devOpenAccess ? "dev" : null), (identity, _, onCleanup) => {
  if (identity) onCleanup(inbox.connect());
}, { immediate: true });

watch(() => inbox.open, (open) => {
  if (open) actionError.value = "";
});

async function markAll() {
  actionError.value = "";
  try {
    await inbox.markRead();
  } catch (err) {
    actionError.value = err instanceof Error ? err.message : "Could not mark notifications as read.";
  }
}

async function follow(item: NotificationItem) {
  actionError.value = "";
  try {
    if (!item.readAt && !await inbox.markRead(item.id)) return;
    if (item.docId === null) return;
    const query = item.targetType === "review" ? { review: "1" }
      : item.targetType === "comment" && item.targetId ? { comment: item.targetId }
      : item.targetType === "suggestion" && item.targetId ? { suggestion: item.targetId }
      : {};
    inbox.setOpen(false);
    await router.push({ name: "document", params: { slug: item.docSlug }, query });
  } catch (err) {
    actionError.value = err instanceof Error ? err.message : "Could not open the notification.";
  }
}
</script>

<template>
  <PopoverRoot :open="inbox.open" @update:open="inbox.setOpen">
    <PopoverTrigger as-child>
      <button type="button" class="btn btn-ghost btn-icon inbox-trigger"
        :aria-label="inbox.unreadCount ? `Notifications, ${inbox.unreadCount} unread` : 'Notifications'">
        <Bell :size="17" aria-hidden="true" />
        <span v-if="inbox.unreadCount" class="inbox-count" aria-hidden="true">
          {{ inbox.unreadCount > 99 ? "99+" : inbox.unreadCount }}
        </span>
      </button>
    </PopoverTrigger>
    <PopoverPortal>
      <PopoverContent class="notification-inbox" align="end" :side-offset="8" :collision-padding="12" aria-label="Notifications">
        <header class="inbox-header">
          <h2>Notifications</h2>
          <button type="button" class="btn btn-ghost btn-sm" :disabled="!inbox.unreadCount || inbox.marking" @click="markAll">
            Mark all read
          </button>
        </header>
        <div class="inbox-filter" role="group" aria-label="Filter notifications">
          <button class="btn btn-ghost btn-sm" type="button" :aria-pressed="!inbox.unreadOnly" @click="inbox.setFilter(false)">All</button>
          <button class="btn btn-ghost btn-sm" type="button" :aria-pressed="inbox.unreadOnly" @click="inbox.setFilter(true)">Unread</button>
        </div>
        <div v-if="actionError || inbox.loadError" class="inbox-message" role="alert">
          {{ actionError || inbox.loadError }}
          <button v-if="inbox.loadError" type="button" class="btn btn-sm" @click="inbox.refresh()">Retry</button>
        </div>
        <p v-if="inbox.loading" class="inbox-message" role="status">Loading notifications…</p>
        <ul v-else-if="inbox.items.length" class="inbox-items">
          <li v-for="item in inbox.items" :key="item.id">
            <button type="button" class="inbox-item" :class="{ 'is-unread': !item.readAt }" :disabled="inbox.marking" @click="follow(item)">
              <component :is="icons[item.kind]" :size="16" class="inbox-kind" aria-hidden="true" />
              <span class="inbox-item-copy">
                <span class="inbox-meta">
                  <span>{{ notificationLabels[item.kind] }}</span>
                  <time :datetime="item.createdAt">{{ formatRelativeTime(item.createdAt) }}</time>
                </span>
                <strong class="inbox-doc">{{ item.docTitle }}</strong>
                <span v-if="item.actorName" class="inbox-actor">{{ item.actorName }} <AgentBadge v-if="item.actorTokenId" /></span>
                <span v-if="item.excerpt" class="inbox-excerpt">{{ item.excerpt }}</span>
              </span>
              <span v-if="!item.readAt" class="inbox-dot"><span class="sr-only">Unread</span></span>
            </button>
          </li>
        </ul>
        <p v-else-if="!inbox.loadError" class="inbox-message">
          {{ inbox.unreadOnly ? "No unread notifications." : "No notifications yet." }}
        </p>
        <footer v-if="inbox.total > notificationsPageSize" class="inbox-pagination">
          <button type="button" class="btn btn-ghost btn-sm" :disabled="!inbox.offset || inbox.loading || inbox.marking"
            aria-label="Previous notifications" @click="inbox.showPage(inbox.offset - notificationsPageSize)"><ChevronLeft :size="16" /></button>
          <span>{{ inbox.offset + 1 }} to {{ Math.min(inbox.offset + notificationsPageSize, inbox.total) }} of {{ inbox.total }}</span>
          <button type="button" class="btn btn-ghost btn-sm"
            :disabled="inbox.offset + notificationsPageSize >= inbox.total || inbox.loading || inbox.marking"
            aria-label="Next notifications" @click="inbox.showPage(inbox.offset + notificationsPageSize)"><ChevronRight :size="16" /></button>
        </footer>
      </PopoverContent>
    </PopoverPortal>
  </PopoverRoot>
</template>

<style scoped>
.inbox-trigger { position: relative; flex-shrink: 0; }

.inbox-count {
  position: absolute;
  top: -3px;
  right: -5px;
  min-width: 16px;
  padding-inline: 4px;
  border-radius: 999px;
  background: var(--status-danger-fg);
  color: var(--bg-app);
  font-size: 10px;
  font-weight: 700;
  font-variant-numeric: tabular-nums;
  line-height: 16px;
  pointer-events: none;
}

:global(.notification-inbox) {
  z-index: 40;
  display: flex;
  flex-direction: column;
  width: min(390px, calc(100vw - 24px));
  max-height: min(520px, var(--reka-popover-content-available-height));
  overflow: auto;
  padding: var(--sp-4);
  border: 1px solid var(--border-strong);
  border-radius: var(--r-md);
  background: var(--bg-surface);
  color: var(--ink-primary);
  box-shadow: var(--shadow-md);
}

.inbox-header, .inbox-meta, .inbox-pagination {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--sp-3);
}

.inbox-header h2 { margin: 0; font: 600 24px/1.15 var(--font-reading); }

.inbox-filter { display: flex; gap: var(--sp-2); padding-block: var(--sp-3); }
.inbox-filter [aria-pressed="true"] { background: var(--bg-subtle); color: var(--ink-primary); }

.inbox-message { margin: 0; padding: var(--sp-4); color: var(--ink-secondary); }
.inbox-message[role="alert"] { color: var(--status-danger-fg); }
.inbox-items { margin: 0; padding: 0; list-style: none; }
.inbox-items li { border-top: 1px solid var(--border-subtle); }

.inbox-item {
  display: grid;
  grid-template-columns: 16px minmax(0, 1fr) 8px;
  align-items: start;
  gap: var(--sp-3);
  width: 100%;
  padding: var(--sp-4) var(--sp-3);
  border-radius: var(--r-sm);
  text-align: left;
  cursor: pointer;
}

.inbox-item:hover, .inbox-item:focus-visible { background: var(--bg-hover); }
.inbox-kind { margin-top: 2px; color: var(--ink-secondary); }
.is-unread .inbox-kind { color: var(--status-danger-fg); }
.inbox-item-copy { display: grid; gap: var(--sp-1); overflow-wrap: anywhere; }
.inbox-meta { flex-wrap: wrap; color: var(--ink-secondary); font-size: 12px; }
.inbox-meta time { font-variant-numeric: tabular-nums; }
.inbox-doc { font: 600 18px/1.2 var(--font-reading); }
.inbox-actor { font-size: 12px; font-weight: 600; }
.inbox-excerpt { color: var(--ink-secondary); font-size: 13px; }
.inbox-dot { width: 7px; height: 7px; margin-top: 5px; border-radius: 50%; background: var(--status-danger-fg); }
.inbox-pagination { padding-top: var(--sp-3); border-top: 1px solid var(--border-subtle); color: var(--ink-secondary); font-size: 12px; }
</style>
