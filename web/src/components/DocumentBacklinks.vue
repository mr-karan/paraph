<script setup lang="ts">
import { ref, watch } from "vue";
import { listBacklinks } from "../api/client";
const props = defineProps<{ docId: string }>();
const links = ref<Awaited<ReturnType<typeof listBacklinks>>>([]);
const error = ref("");
watch(() => props.docId, async (id, _, cleanup) => {
  let current = true;
  cleanup(() => { current = false; });
  links.value = [];
  error.value = "";
  try {
    const items = await listBacklinks(id);
    if (current) links.value = items;
  } catch (err) { if (current) error.value = err instanceof Error ? err.message : String(err); }
}, { immediate: true });
</script>
<template>
  <section v-if="links.length || error" class="backlinks reading-measure" aria-label="Backlinks">
    <h2>Backlinks</h2>
    <p v-if="error" class="comment-error" role="alert">{{ error }}</p>
    <RouterLink v-for="link in links" :key="link.slug" :to="'/d/' + link.slug">{{ link.title }}
      <small>{{ link.teamName ?? 'Personal' }}</small>
    </RouterLink>
  </section>
</template>
<style scoped>
.backlinks { margin-top: 32px; border-top: 1px solid var(--border-subtle); padding-top: 16px; }
h2 { font-size: 13px; color: var(--ink-secondary); margin-bottom: 8px; }
a { display: flex; gap: 12px; color: var(--accent); align-items: baseline; padding-block: 4px; overflow-wrap: anywhere; }
small { color: var(--ink-tertiary); }
</style>
