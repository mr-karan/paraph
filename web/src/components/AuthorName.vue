<script setup lang="ts">
import { Bot, Terminal } from "lucide-vue-next";
import { computed } from "vue";
import { authorAttribution } from "../utils/presentation";
import { toolIcon } from "../utils/tool-icons";

const props = defineProps<{ name: string; agent: boolean }>();
const author = computed(() => authorAttribution(props.name, props.agent));
const icon = computed(() => toolIcon(author.value.tool));
</script>

<template>
  <span class="author-name" :title="author.label">
    <strong v-if="author.person">{{ author.person }}</strong>
    <span v-if="author.tool" class="author-tool">
      <template v-if="author.person"> via </template>
      <Bot v-if="icon === 'bot'" :size="14" aria-hidden="true" />
      <Terminal v-else-if="icon === 'terminal'" :size="14" aria-hidden="true" />
      <svg v-else width="14" height="14" viewBox="0 0 24 24" fill="currentColor" aria-hidden="true"><path :d="icon" /></svg>
      <span>{{ author.tool }}</span>
    </span>
    <span v-if="agent" class="sr-only">, agent</span>
  </span>
</template>

<style scoped>
.author-name {
  min-width: 0;
  overflow-wrap: anywhere;
  white-space: normal;
}

.author-name strong {
  font-weight: 600;
}

.author-tool {
  color: var(--ink-secondary);
  font-weight: 400;
}

.author-tool svg {
  display: inline-block;
  vertical-align: -0.2em;
  margin-inline: 0.15em 0.25em;
}

.cursor-flag .author-name {
  white-space: nowrap;
}

.cursor-flag .author-tool {
  color: inherit;
}
</style>
