<script setup lang="ts">
import {
  CheckSquare, Code, Heading1, Heading2, Heading3, List, ListOrdered, Minus, Quote, Sigma, Table, Workflow,
} from "lucide-vue-next";
import type { EditorView } from "prosemirror-view";
import { nextTick, onBeforeUnmount, onMounted, ref, watch, type Component } from "vue";
import { closeSlashMenu, type SlashCommand, type SlashCommandId, type SlashMenu } from "../editor/slash-commands";

const props = defineProps<{ menu: SlashMenu; view: EditorView }>();
const emit = defineEmits<{ select: [command: SlashCommand]; highlight: [index: number] }>();

const icons: Record<SlashCommandId, Component> = {
  "heading-1": Heading1,
  "heading-2": Heading2,
  "heading-3": Heading3,
  "bullet-list": List,
  "ordered-list": ListOrdered,
  "task-list": CheckSquare,
  blockquote: Quote,
  "code-block": Code,
  mermaid: Workflow,
  math: Sigma,
  table: Table,
  divider: Minus,
};

const root = ref<HTMLElement>();
const position = ref({ left: 0, top: 0 });

function scrollableAncestor(node: HTMLElement): HTMLElement | null {
  for (let parent = node.parentElement; parent && parent !== document.body && parent !== document.documentElement; parent = parent.parentElement) {
    const overflowY = getComputedStyle(parent).overflowY;
    if ((overflowY === "auto" || overflowY === "scroll" || overflowY === "overlay") && parent.scrollHeight > parent.clientHeight) {
      return parent;
    }
  }
  return null;
}

// Below the caret when it fits, otherwise above it, always inside the visible viewport.
function place() {
  const el = root.value;
  if (!el) return;
  const margin = 8;
  const gap = 6;
  const caret = props.view.coordsAtPos(props.menu.from);
  const viewport = window.visualViewport;
  const top = viewport?.offsetTop ?? 0;
  const bottom = top + (viewport?.height ?? window.innerHeight);
  const scroller = scrollableAncestor(props.view.dom);
  const scrollerRect = scroller?.getBoundingClientRect();
  const visibleTop = Math.max(top, scrollerRect?.top ?? top);
  const visibleBottom = Math.min(bottom, scrollerRect?.bottom ?? bottom);
  if (caret.bottom < visibleTop || caret.top > visibleBottom) {
    closeSlashMenu(props.view);
    return;
  }
  const right = document.documentElement.clientWidth;
  const { width, height } = el.getBoundingClientRect();
  const below = caret.bottom + gap;
  const above = caret.top - gap - height;
  const flip = below + height > bottom - margin && caret.top - top > bottom - caret.bottom;
  const maxTop = Math.max(top + margin, bottom - height - margin);
  const rawTop = flip ? above : below;
  position.value = {
    left: Math.max(margin, Math.min(caret.left, right - width - margin)),
    top: Math.max(top + margin, Math.min(rawTop, maxTop)),
  };
}

function schedulePlace() {
  void nextTick(place);
}

watch(() => [props.menu.from, props.menu.items], schedulePlace);
watch(() => props.menu.index, () => {
  void nextTick(() => root.value?.querySelector('[aria-selected="true"]')?.scrollIntoView({ block: "nearest" }));
});

onMounted(() => {
  place();
  window.addEventListener("resize", schedulePlace);
  window.addEventListener("scroll", schedulePlace, true);
  window.visualViewport?.addEventListener("resize", schedulePlace);
  window.visualViewport?.addEventListener("scroll", schedulePlace);
});
onBeforeUnmount(() => {
  window.removeEventListener("resize", schedulePlace);
  window.removeEventListener("scroll", schedulePlace, true);
  window.visualViewport?.removeEventListener("resize", schedulePlace);
  window.visualViewport?.removeEventListener("scroll", schedulePlace);
});
</script>

<template>
  <div
    id="slash-command-menu"
    ref="root"
    class="slash-menu"
    role="listbox"
    aria-label="Insert block"
    data-testid="slash-command-menu"
    :style="{ left: `${position.left}px`, top: `${position.top}px` }"
    @mousedown.prevent
  >
    <button
      v-for="(item, index) in menu.items"
      :id="`slash-command-option-${item.id}`"
      :key="item.id"
      type="button"
      role="option"
      tabindex="-1"
      :aria-selected="index === menu.index"
      :data-testid="`slash-command-item-${item.id}`"
      @pointermove="emit('highlight', index)"
      @click="emit('select', item)"
    >
      <component :is="icons[item.id]" :size="16" aria-hidden="true" />
      <span>{{ item.label }}</span>
    </button>
    <p v-if="menu.items.length === 0" class="slash-menu-empty">No matching blocks</p>
  </div>
</template>
