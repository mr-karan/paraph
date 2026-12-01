<script setup lang="ts">
import { RouterView, useRoute } from "vue-router";
import { computed, onBeforeUnmount, onMounted, ref, toRef, watch } from "vue";
import { usePaletteStore } from "./stores/palette";
import { chunkLoadFailure, defineLazyTool } from "./utils/chunk-load";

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
