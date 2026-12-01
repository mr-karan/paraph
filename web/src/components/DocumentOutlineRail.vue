<script setup lang="ts">
import { PanelLeftClose } from "lucide-vue-next";
import type { Editor } from "@tiptap/vue-3";
import { ref, watchEffect } from "vue";

export interface OutlineHeading {
  index: number;
  pos: number;
  level: number;
  title: string;
}

const props = defineProps<{
  headings: readonly OutlineHeading[];
  words: number;
  editor: Editor | undefined;
  viewport: HTMLElement | null;
}>();
const emit = defineEmits<{ jump: [pos: number]; close: [] }>();
const active = ref<number>();

watchEffect((onCleanup) => {
  const { editor, viewport, headings } = props;
  if (!editor || !viewport || !headings.length) {
    active.value = undefined;
    return;
  }

  let frame = 0;
  const update = () => {
    frame = 0;
    const bounds = viewport.getBoundingClientRect();
    const cutoff = bounds.top + 32;
    let current: OutlineHeading | undefined;
    for (const heading of headings) {
      const element = editor.view.nodeDOM(heading.pos);
      if (!(element instanceof HTMLElement)) continue;
      const top = element.getBoundingClientRect().top;
      if (top > cutoff) {
        if (!current && top < bounds.bottom) current = heading;
        break;
      }
      current = heading;
    }
    active.value = current?.index;
  };
  const schedule = () => { if (!frame) frame = requestAnimationFrame(update); };
  const resize = new ResizeObserver(schedule);
  resize.observe(viewport);
  resize.observe(editor.view.dom);
  viewport.addEventListener("scroll", schedule, { passive: true });
  schedule();
  onCleanup(() => {
    resize.disconnect();
    viewport.removeEventListener("scroll", schedule);
    cancelAnimationFrame(frame);
  });
}, { flush: "post" });
</script>

<template>
  <aside id="document-outline" class="outline-rail" data-testid="document-outline-rail" aria-labelledby="outline-title">
    <header class="outline-header">
      <h2 id="outline-title">Outline</h2>
      <button class="btn btn-ghost btn-icon" type="button" aria-label="Close outline" @click="emit('close')">
        <PanelLeftClose :size="16" />
      </button>
    </header>
    <p class="outline-stats" data-testid="outline-stats">{{ words }} {{ words === 1 ? "word" : "words" }}<template v-if="words > 0"> · {{ Math.ceil(words / 200) }} min read</template></p>
    <nav v-if="headings.length" aria-label="Document headings">
      <ol>
        <li v-for="heading in headings" :key="heading.index" :data-level="heading.level">
          <button type="button" :aria-current="active === heading.index ? 'location' : undefined"
            @click="emit('jump', heading.pos)">{{ heading.title }}</button>
        </li>
      </ol>
    </nav>
    <p v-else class="outline-empty">No headings yet.</p>
  </aside>
</template>
