<script setup lang="ts">
import { RouterView, useRoute } from "vue-router";
import { computed, onBeforeUnmount, onMounted, ref, toRef, watch } from "vue";
import { usePaletteStore } from "./stores/palette";
import { chunkLoadFailure, defineLazyTool } from "./utils/chunk-load";
import { useAuthStore } from "./stores/auth";

import { fetchAuthMe } from "./api/client";

const auth = useAuthStore();
const minutes = ref(0);
const demoFull = ref(false);
function showDemoFull() { demoFull.value = true; }
onMounted(() => window.addEventListener("paraph:demo-full", showDemoFull));
onBeforeUnmount(() => window.removeEventListener("paraph:demo-full", showDemoFull));
watch(() => auth.demo, (demo, _, onCleanup) => {
  if (!demo) return;
  const deadline = performance.now() + demo.remainingSeconds * 1000;
  let active = true;
  let timer: number;
  let retryMs = 500;
  const tick = async () => {
    const remaining = deadline - performance.now();
    minutes.value = Math.max(0, Math.ceil(remaining / 60000));
    if (remaining > 0) {
      timer = window.setTimeout(tick, Math.min(1000, remaining));
      return;
    }
    try {
      const next = (await fetchAuthMe(AbortSignal.timeout(5000))).demo;
      if (active && next && next.resetAt !== demo.resetAt && next.remainingSeconds > 0) {
        window.location.reload();
        return;
      }
    } catch {
      // The supervisor may still be restarting the server.
    }
    if (active) {
      timer = window.setTimeout(tick, retryMs);
      retryMs = Math.min(5000, retryMs * 2);
    }
  };
  void tick();
  onCleanup(() => {
    active = false;
    window.clearTimeout(timer);
  });
}, { immediate: true });

const palette = usePaletteStore();
const route = useRoute();
const paletteRequested = ref(false);
const templatePickerOpen = computed({
  get: () => palette.templatePicker !== undefined,
  set(open: boolean) {
    if (open) return;
    const trigger = palette.templatePicker?.trigger;
    palette.templatePicker = undefined;
    if (trigger?.isConnected) trigger.focus({ preventScroll: true });
  },
});
const TemplatePickerDialog = defineLazyTool(() => import("./components/TemplatePickerDialog.vue"), {
  name: "the template picker",
  open: templatePickerOpen,
});
const CommandPalette = defineLazyTool(() => import("./components/CommandPalette.vue"), {
  name: "the command palette",
  open: toRef(palette, "open"),
  onFailure: (wasOpen) => {
    paletteRequested.value = false;
    if (wasOpen) palette.restoreFocus();
  },
});
watch(() => palette.open, (open) => { if (open) paletteRequested.value = true; });
watch(() => route.fullPath, () => { chunkLoadFailure.value = null; });
watch([() => route.fullPath, () => palette.available], () => { palette.open = false; });

function shortcut(event: KeyboardEvent) {
  if (!palette.available || event.defaultPrevented || event.repeat || event.isComposing ||
      !(event.metaKey || event.ctrlKey) || event.altKey || event.shiftKey || event.key.toLowerCase() !== "k") return;
  if (!palette.open && event.target instanceof Element && event.target.closest('dialog, [role="dialog"]')) return;
  event.preventDefault();
  if (palette.open) palette.open = false;
  else palette.show();
}

onMounted(() => window.addEventListener("keydown", shortcut));
onBeforeUnmount(() => window.removeEventListener("keydown", shortcut));
</script>

<template>
  <aside v-if="auth.demo" class="demo-banner">
    <strong v-if="demoFull" role="status">Storage full. Editing resumes after reset. </strong>
    Public demo · {{ auth.demo.interval === 3600 ? "Hourly reset" : "Next reset" }} in {{ minutes }} min ·
    <a href="https://paraph.page">Paraph</a>
  </aside>
  <RouterView />
  <CommandPalette v-if="paletteRequested" />
  <TemplatePickerDialog v-if="palette.templatePicker"
    :initial-team-id="palette.templatePicker.teamId"
    :return-focus="palette.templatePicker.trigger"
    @close="palette.templatePicker = undefined"
  />
  <div v-if="chunkLoadFailure" class="suggestion-toast" role="alert" data-testid="chunk-load-failure">
    {{ chunkLoadFailure.message }}
    <a :href="chunkLoadFailure.href" target="_blank" rel="noopener" class="btn btn-sm">Open in new tab</a>
    <button type="button" class="btn btn-sm" @click="chunkLoadFailure = null">Dismiss</button>
  </div>
</template>

<style>
#app:has(.demo-banner) { display: flex; flex-direction: column; }
#app:has(.demo-banner) > .paraph-shell { flex: 1; min-height: 0; }
.demo-banner { padding: 3px 12px; text-align: center; background: var(--bg-page); color: var(--ink-secondary); border-bottom: 1px solid var(--border-subtle); font-size: 12px; }
.demo-banner a { color: inherit; }
@media print { .demo-banner { display: none; } }
</style>
