<script setup lang="ts">
import { ArrowDown, ArrowUp, Check, X } from "lucide-vue-next";
import { useSuggestionsStore } from "../stores/suggestions";

const suggestions = useSuggestionsStore();
const emit = defineEmits<{ focus: [id: string]; undo: [] }>();

function step(delta: number) {
  const id = suggestions.step(delta);
  if (id) emit("focus", id);
}
</script>

<template>
  <div v-if="suggestions.visible && suggestions.openSuggestions.length" class="review-strip" aria-label="Suggestion review">
    <span class="sug-summary-label">
      <span aria-hidden="true" class="sug-pulse" />
      {{ suggestions.openSuggestions.length }} {{ suggestions.openSuggestions.length === 1 ? "suggestion" : "suggestions" }}
    </span>
    <div class="review-actions">
      <button type="button" class="btn btn-ghost btn-sm" @click="step(-1)"><ArrowUp :size="13" /> Prev</button>
      <button type="button" class="btn btn-ghost btn-sm" @click="step(1)"><ArrowDown :size="13" /> Next</button>
      <template v-if="suggestions.canReview">
        <button type="button" class="btn btn-ghost btn-sm suggestion-accept" @click="suggestions.acceptAll()"><Check :size="13" /> Accept all</button>
        <button type="button" class="btn btn-ghost btn-sm suggestion-reject" @click="suggestions.rejectAll()"><X :size="13" /> Reject all</button>
      </template>
    </div>
  </div>
  <div v-if="suggestions.toast" class="suggestion-toast">
    <span role="status">{{ suggestions.toast.message }}</span>
    <button v-if="suggestions.canUndoDecision" type="button" class="btn btn-sm" @click="emit('undo')">Undo</button>
    <button type="button" class="btn btn-ghost btn-icon" aria-label="Dismiss suggestion notification" @click="suggestions.dismissToast()"><X :size="14" /></button>
  </div>
</template>
