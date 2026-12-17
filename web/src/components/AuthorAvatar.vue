<script setup lang="ts">
import { computed } from "vue";
import { authorAttribution, initialsFor } from "../utils/presentation";

const props = defineProps<{ name: string; agent: boolean; self?: boolean }>();
const author = computed(() => authorAttribution(props.name, props.agent));
</script>

<template>
  <span
    class="avatar" role="img"
    :aria-label="agent ? author.label + ', agent' : author.label"
    :title="author.label + (self ? ' (you)' : '')"
  >{{ initialsFor(author.person || author.tool) }}</span>
</template>
