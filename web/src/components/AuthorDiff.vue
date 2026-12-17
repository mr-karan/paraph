<script setup lang="ts">
import { computed } from "vue";
import type { DiffAuthor, DiffBlock } from "../api/client";
import { useApprovalsStore } from "../stores/approvals";
import { useSuggestionsStore } from "../stores/suggestions";
import { useVersionsStore } from "../stores/versions";
import { authorAttribution, authorSlotFromId, isAgentActor, slotClass } from "../utils/presentation";

defineProps<{ blocks: DiffBlock[] }>();

const suggestions = useSuggestionsStore();
const history = useVersionsStore();
const approvals = useApprovalsStore();

function blockLabel(type: string | undefined): string {
  if (!type) return "";
  const words = type.replace(/[A-Z]/g, letter => ` ${letter.toLowerCase()}`);
  return words.charAt(0).toUpperCase() + words.slice(1);
}

const slots = computed(() => {
  const colors = new Map<string, number>();
  for (const version of [...history.versions].reverse()) {
    for (const author of version.authorsSummary) colors.set(author.actorKey, author.colorIndex);
  }
  for (const member of approvals.members) colors.set(`user:${member.userId}`, member.colorIndex);
  for (const reviewer of approvals.reviewers) {
    const owner = `user:${reviewer.reviewerId}`;
    const key = reviewer.decidedByTokenId ? `${owner}/token:${reviewer.decidedByTokenId}` : owner;
    colors.set(key, reviewer.colorIndex);
  }
  for (const [actorId, index] of suggestions.authorColors) colors.set(actorId, index);
  return colors;
});

function color(author: DiffAuthor | null) {
  if (!author) return undefined;
  const index = slots.value.get(author.authorId);
  return index === undefined ? authorSlotFromId(author.authorId) : slotClass(index);
}

function blockTag(block: DiffBlock) {
  const node = block.newBlock ?? block.oldBlock;
  const level = node?.attrs?.["level"];
  if (node?.type === "heading" && typeof level === "number" && level >= 1 && level <= 6) return `h${level}`;
  return node?.type === "codeBlock" ? "pre" : "p";
}
</script>

<template>
  <div class="history-diff" data-testid="author-diff">
    <p v-if="!blocks.some(block => block.typeChanged || block.attrsChanged || block.segments.some(segment => segment.op !== 'equal'))" class="history-muted">
      No changes between these versions.
    </p>
    <div v-for="(block, index) in blocks" :key="index" class="history-diff-block">
      <span v-if="block.typeChanged" class="badge">
        {{ blockLabel(block.oldBlock?.type) }} → {{ blockLabel(block.newBlock?.type) }}
      </span>
      <span v-else-if="block.attrsChanged" class="badge">Block formatting changed</span>
      <component :is="blockTag(block)">
        <template v-for="(segment, segmentIndex) in block.segments" :key="segmentIndex">
          <template v-if="segment.op === 'equal'">{{ segment.text }}</template>
          <component
            :is="segment.op === 'insert' ? 'ins' : 'del'"
            v-else
            :class="['history-diff-mark', color(segment.author)]"
            :data-author="segment.author?.authorName"
            :title="segment.author && authorAttribution(segment.author.authorName, isAgentActor(segment.author.authorId)).label"
          >{{ segment.text }}</component>
        </template>
      </component>
    </div>
  </div>
</template>
