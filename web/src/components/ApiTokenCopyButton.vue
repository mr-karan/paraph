<script setup lang="ts">
import { Copy } from "lucide-vue-next";
import { ref, watch } from "vue";

const props = defineProps<{ value: string; label: string }>();
const feedback = ref<"idle" | "copied" | "failed">("idle");
let sequence = 0;

watch(() => props.value, () => {
  sequence += 1;
  feedback.value = "idle";
}, { flush: "sync" });

async function copy() {
  const request = ++sequence;
  try {
    await navigator.clipboard.writeText(props.value);
    if (request === sequence) feedback.value = "copied";
  } catch {
    if (request === sequence) feedback.value = "failed";
  }
}
</script>

<template>
  <button type="button" class="btn btn-sm token-copy-button" :aria-label="`Copy ${label}`" @click="copy">
    <Copy :size="13" aria-hidden="true" />
    <span aria-live="polite">{{ feedback === "copied" ? "Copied" : feedback === "failed" ? "Copy failed" : "Copy" }}</span>
  </button>
</template>
