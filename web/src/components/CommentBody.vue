<script setup lang="ts">
import { computed } from "vue";
import { inlineCommentMarkdown } from "../editor/comment-markdown";

const props = defineProps<{ body: string }>();
const tokens = computed(() => inlineCommentMarkdown(props.body));
</script>

<template>
  <p class="comment-body"><template v-for="(token, index) in tokens" :key="index">
    <strong v-if="token.kind === 'bold'">{{ token.text }}</strong>
    <em v-else-if="token.kind === 'italic'">{{ token.text }}</em>
    <code v-else-if="token.kind === 'code'">{{ token.text }}</code>
    <span v-else-if="token.kind === 'mention'" class="mention" :class="{ 'mention-team': token.mentionKind === 'team' }">{{ token.text }}</span>
    <a v-else-if="token.kind === 'link'" :href="token.href" target="_blank" rel="noopener noreferrer">{{ token.text }}</a>
    <template v-else>{{ token.text }}</template>
  </template></p>
</template>
