<script setup lang="ts">
import { Ellipsis } from "lucide-vue-next";
import {
  DropdownMenuContent, DropdownMenuItem, DropdownMenuPortal,
  DropdownMenuRoot, DropdownMenuTrigger,
} from "reka-ui";
import { ref, type Component } from "vue";

export interface ListAction {
  label: string;
  icon: Component;
  testId?: string;
  danger?: boolean;
  run: () => void;
}

defineProps<{ actions: ListAction[]; compact: boolean; label: string }>();

// Let the menu return focus before opening an input, dialog or popover.
const trigger = ref<HTMLButtonElement>();
let pending: ListAction | undefined;
function afterClose(event: Event) {
  if (!pending) return;
  event.preventDefault();
  trigger.value?.focus();
  pending.run();
  pending = undefined;
}
</script>

<template>
  <DropdownMenuRoot v-if="compact">
    <DropdownMenuTrigger as-child>
      <button ref="trigger" type="button" class="row-action-btn list-more" :aria-label="label">
        <Ellipsis :size="18" />
      </button>
    </DropdownMenuTrigger>
    <DropdownMenuPortal>
      <DropdownMenuContent class="list-menu" align="end" :side-offset="4" :collision-padding="8"
        @close-auto-focus="afterClose">
        <DropdownMenuItem v-for="action in actions" :key="action.label"
          :data-testid="action.testId" :class="{ 'row-action-danger': action.danger }"
          @select="pending = action">
          <component :is="action.icon" :size="16" />{{ action.label }}
        </DropdownMenuItem>
      </DropdownMenuContent>
    </DropdownMenuPortal>
  </DropdownMenuRoot>
  <div v-else class="list-actions">
    <button v-for="action in actions" :key="action.label" type="button"
      class="row-action-btn" :class="{ 'row-action-danger': action.danger }"
      :aria-label="action.label" :title="action.label" :data-testid="action.testId"
      @click="action.run()">
      <component :is="action.icon" :size="15" />
    </button>
  </div>
</template>
