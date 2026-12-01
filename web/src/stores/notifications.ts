import { defineStore } from "pinia";
import { ref } from "vue";
import {
  fetchUnreadNotificationCount,
  listNotifications,
  markAllNotificationsRead,
  markNotificationRead,
  notificationsStreamUrl,
  type NotificationItem,
} from "../api/client";
import { isNativeMobile, listenForAppActivation, resolveApiUrl } from "../mobile/native";

export const notificationsPageSize = 20;

export const useNotificationsStore = defineStore("notifications", () => {
  const open = ref(false);
  const unreadOnly = ref(false);
  const unreadCount = ref(0);
  const items = ref<NotificationItem[]>([]);
  const total = ref(0);
  const offset = ref(0);
  const loading = ref(false);
  const marking = ref(false);
  const loadError = ref("");
  let connected = false;
  let generation = 0;
  let sequence = 0;

  async function refresh() {
    if (!connected || marking.value) return;
    const request = ++sequence;
    const includeItems = open.value;
    loadError.value = "";
    try {
      if (includeItems) {
        const page = await listNotifications({
          unreadOnly: unreadOnly.value,
          limit: notificationsPageSize,
          offset: offset.value,
        });
        if (request !== sequence) return;
        unreadCount.value = page.unreadCount;
        if (offset.value > 0 && offset.value >= page.total) {
          offset.value = Math.max(0, Math.ceil(page.total / notificationsPageSize) - 1) * notificationsPageSize;
          await refresh();
          return;
        }
        items.value = page.items;
        total.value = page.total;
      } else {
        const count = await fetchUnreadNotificationCount();
        if (request === sequence) unreadCount.value = count.unreadCount;
      }
    } catch (err) {
      if (request === sequence && includeItems) {
        loadError.value = err instanceof Error ? err.message : "Could not load notifications.";
      }
    } finally {
      if (request === sequence) loading.value = false;
    }
  }

  function connect() {
    const current = ++generation;
    connected = true;
    const refreshOnEvent = () => {
      if (current === generation) void refresh();
    };
    const stream = isNativeMobile() ? undefined : new EventSource(resolveApiUrl(notificationsStreamUrl));
    const poll = stream ? undefined : window.setInterval(refreshOnEvent, 30_000);
    const activation = stream ? undefined : listenForAppActivation(refreshOnEvent).catch((err: unknown) => {
      console.warn("Could not listen for app activation", err);
    });
    stream?.addEventListener("open", refreshOnEvent);
    stream?.addEventListener("notification", refreshOnEvent);
    window.addEventListener("focus", refreshOnEvent);
    refreshOnEvent();

    return () => {
      stream?.close();
      window.clearInterval(poll);
      window.removeEventListener("focus", refreshOnEvent);
      void activation?.then((listener) => listener?.remove()).catch((err: unknown) => {
        console.warn("Could not remove the app activation listener", err);
      });
      if (generation !== current) return;
      connected = false;
      generation += 1;
      sequence += 1;
      open.value = false;
      unreadOnly.value = false;
      unreadCount.value = 0;
      items.value = [];
      total.value = 0;
      offset.value = 0;
      loading.value = false;
      marking.value = false;
      loadError.value = "";
    };
  }

  function showPage(nextOffset: number) {
    offset.value = nextOffset;
    items.value = [];
    loading.value = true;
    void refresh();
  }

  function setFilter(onlyUnread: boolean) {
    if (onlyUnread === unreadOnly.value) return;
    unreadOnly.value = onlyUnread;
    showPage(0);
  }

  function setOpen(next: boolean) {
    if (open.value === next) return;
    open.value = next;
    if (next) showPage(0);
    else void refresh();
  }

  async function markRead(id?: string): Promise<boolean> {
    if (!connected || marking.value) return false;
    const current = generation;
    marking.value = true;
    sequence += 1;
    try {
      const result = id ? await markNotificationRead(id) : await markAllNotificationsRead();
      if (current !== generation) return false;
      unreadCount.value = result.unreadCount;
      return true;
    } finally {
      if (current === generation) {
        marking.value = false;
        void refresh();
      }
    }
  }

  return {
    open, unreadOnly, unreadCount, items, offset, total, loading, marking, loadError,
    connect, refresh, showPage, setFilter, setOpen, markRead,
  };
});
