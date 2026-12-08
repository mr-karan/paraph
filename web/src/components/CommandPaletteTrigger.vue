<script setup lang="ts">
import { Search } from "lucide-vue-next";
import { paletteShortcut, usePaletteStore } from "../stores/palette";

const palette = usePaletteStore();
</script>

<template>
  <button
    v-if="palette.available"
    type="button"
    class="btn btn-ghost palette-trigger"
    aria-label="Open command palette"
    aria-keyshortcuts="Control+K Meta+K"
    data-testid="open-command-palette"
    @click="palette.show($event.currentTarget)"
  >
    <Search :size="16" aria-hidden="true" />
    <kbd>{{ paletteShortcut }}</kbd>
  </button>
</template>
