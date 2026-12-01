import { defineStore } from "pinia";
import { computed, ref, shallowReactive } from "vue";
import type { Component } from "vue";
import { useRoute } from "vue-router";
import { useAuthStore } from "./auth";
import { useDocSessionStore } from "./session";

export interface PaletteAction {
  id: string;
  label: string;
  icon: Component;
  group?: "Jump to Heading";
  detail?: string;
  run: () => void | Promise<void>;
}

export const paletteShortcut = /Mac|iPhone|iPad/.test(navigator.platform) ? "⌘K" : "Ctrl+K";

export const usePaletteStore = defineStore("palette", () => {
  const route = useRoute();
  const auth = useAuthStore();
  const session = useDocSessionStore();
  const canSearch = computed(() => auth.authenticated || auth.devOpenAccess);
  const available = computed(() => route.name === "home" ? canSearch.value
    : route.name === "document" && (canSearch.value || (session.isHydrated && !!session.docUuid)));
  const open = ref(false);
  const registrations = shallowReactive(new Map<symbol, () => readonly PaletteAction[]>());
  const actions = computed(() => [...registrations.values()].flatMap((read) => read()));
  let returnFocus: HTMLElement | null = null;

  function show(trigger: EventTarget | null = document.activeElement) {
    if (open.value || !available.value) return;
    returnFocus = trigger instanceof HTMLElement ? trigger : null;
    open.value = true;
  }

  function restoreFocus() {
    if (returnFocus?.isConnected) returnFocus.focus({ preventScroll: true });
    returnFocus = null;
  }

  function registerActions(read: () => readonly PaletteAction[]) {
    const registration = Symbol();
    registrations.set(registration, read);
    return () => { registrations.delete(registration); };
  }

  return { open, canSearch, available, actions, show, restoreFocus, registerActions };
});
