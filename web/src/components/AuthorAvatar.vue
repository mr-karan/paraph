<script setup lang="ts">
import { Bot } from "lucide-vue-next";
import { initialsFor } from "../utils/presentation";

defineProps<{ name: string; agent: boolean }>();
</script>

<template>
  <span class="avatar" role="img" :aria-label="agent ? 'agent' : name">
    <Bot v-if="agent" :size="14" aria-hidden="true" />
    <template v-else>{{ initialsFor(name) }}</template>
  </span>
</template>
