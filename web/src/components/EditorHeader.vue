<script setup lang="ts">
import { Moon, Sun, Wifi, WifiOff } from "lucide-vue-next";
import { computed } from "vue";
import { useDocSessionStore } from "../stores/session";

const emit = defineEmits<{
  toggleOffline: [];
}>();

const session = useDocSessionStore();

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
</script>

<template>
  <header class="app-header">
    <div class="header-left">
      <div class="brand-lockup" aria-label="Paraph">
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
      </div>
      <span class="crumb-sep">/</span>
      <span class="doc-slug-title" data-testid="doc-slug">{{ session.docId }}</span>
      <span :class="statusBadgeClass" data-testid="connection-pill">
        <span class="badge-dot" />
        {{ statusLabel }}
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
        type="button"
        :class="['btn', session.simulateOffline ? 'btn-active-warn' : '']"
        data-testid="toggle-offline"
        @click="emit('toggleOffline')"
      >
        <WifiOff v-if="session.simulateOffline" :size="14" />
        <Wifi v-else :size="14" />
        <span>{{ session.simulateOffline ? "Offline" : "Online" }}</span>
      </button>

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
</template>
