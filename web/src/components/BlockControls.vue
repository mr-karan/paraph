<script setup lang="ts">
import type { CursorEphemeralStore } from "loro-prosemirror";
import type { Editor } from "@tiptap/core";
import { ArrowDown, ArrowUp, GripVertical, Trash2 } from "lucide-vue-next";
import { nextTick, onBeforeUnmount, onMounted, ref } from "vue";
import { blockStart, changeBlock } from "../editor/block-commands";
import { useCommentsStore } from "../stores/comments";
import { useDocSessionStore } from "../stores/session";
import { useSuggestionsStore } from "../stores/suggestions";

const props = defineProps<{ editor: Editor; canvas: HTMLElement; presence: CursorEphemeralStore }>();
const session = useDocSessionStore();
const comments = useCommentsStore();
const suggestions = useSuggestionsStore();
const handle = ref<{ index: number; top: number }>();
const menu = ref<HTMLElement>();
const above = ref(false);
const open = ref(false);
const drop = ref<{ target: number; top: number }>();
let press: { id: number; x: number; y: number } | undefined;
let dragged = false;

function reset() {
  press = undefined;
  handle.value = drop.value = undefined;
  open.value = false;
}

function pointAt(event: PointerEvent) {
  const { view } = props.editor;
  const bounds = view.dom.getBoundingClientRect();
  const top = event.clientY;
  const left = Math.max(bounds.left + 1, Math.min(bounds.right - 1, event.clientX));
  const hit = view.posAtCoords({ left, top });
  if (!hit) return;
  const doc = view.state.doc;
  const resolved = doc.resolve(hit.pos);
  const index = Math.min(resolved.index(0), doc.childCount - 1);
  const element = view.nodeDOM(resolved.depth ? resolved.before(1) : blockStart(doc, index));
  if (!(element instanceof Element)) return;
  const rect = element.getBoundingClientRect();
  return { index, rect, origin: props.canvas.getBoundingClientRect().top };
}

function hover(event: PointerEvent) {
  if (press || open.value || event.buttons || event.target instanceof Element && event.target.closest(".block-controls")) return;
  const hit = pointAt(event);
  handle.value = hit && event.clientY <= hit.rect.bottom + 8
    ? { index: hit.index, top: hit.rect.top - hit.origin }
    : undefined;
}

function leave() {
  if (!press && !open.value) reset();
}

function outside(event: PointerEvent) {
  if (event.target instanceof Element && !event.target.closest(".block-controls")) reset();
}

function start(event: PointerEvent) {
  if (!event.isPrimary || event.button !== 0) return;
  (event.currentTarget as Element).setPointerCapture(event.pointerId);
  press = { id: event.pointerId, x: event.clientX, y: event.clientY };
  dragged = false;
}

function drag(event: PointerEvent) {
  if (press?.id !== event.pointerId || !handle.value) return;
  if (!dragged && Math.hypot(event.clientX - press.x, event.clientY - press.y) < 5) return;
  dragged = true;
  open.value = false;
  drop.value = undefined;
  const { view } = props.editor;
  const bounds = view.dom.getBoundingClientRect();
  if (event.clientX < bounds.left - 60 || event.clientX > bounds.right + 60) return;
  const hit = pointAt(event);
  if (!hit) return;
  const after = event.clientY >= (hit.rect.top + hit.rect.bottom) / 2;
  const boundary = hit.index + Number(after);
  const target = boundary - Number(boundary > handle.value.index);
  if (target === handle.value.index) return;
  drop.value = { target, top: (after ? hit.rect.bottom + 4 : hit.rect.top - 5) - hit.origin };
}

function finish(event: PointerEvent) {
  if (press?.id !== event.pointerId) return;
  press = undefined;
  if (!dragged) return;
  if (drop.value && handle.value) run(handle.value.index, drop.value.target);
  else reset();
}

async function toggle() {
  if (dragged) return;
  const top = props.canvas.getBoundingClientRect().top + (handle.value?.top ?? 0);
  above.value = top + 150 > window.innerHeight;
  open.value = !open.value;
  await nextTick();
  menu.value?.querySelector<HTMLButtonElement>("button:enabled")?.focus({ preventScroll: true });
}

function run(index: number, target: number | null) {
  reset();
  if (session.mode !== "editing" || !session.canEditRole || !props.editor.isEditable) return;
  if (!session.docUuid || comments.loadedDocId !== session.docUuid || session.connectionStatus !== "connected") {
    suggestions.notify("Wait for the document and comments to sync.");
    return;
  }
  const error = changeBlock(props.editor.view, index, target, comments, props.presence);
  if (error) suggestions.notify(error);
  else if (target !== null && target >= 0 && target < props.editor.state.doc.childCount &&
      session.peers.some(peer => !peer.isSelf && peer.role !== "view")) {
    suggestions.notify("Moved block. Unsynced edits or comments on the moved block or blocks it passed may be lost.");
  }
}

function keydown(event: KeyboardEvent) {
  if (event.isComposing || event.defaultPrevented) return;
  if (event.key === "Escape" && (open.value || press)) {
    reset();
    props.editor.view.focus();
    event.preventDefault();
    return;
  }
  if (!event.altKey || !event.shiftKey || event.ctrlKey || event.metaKey ||
      !["ArrowUp", "ArrowDown"].includes(event.key)) return;
  const { view } = props.editor;
  const index = open.value ? handle.value?.index : view.hasFocus() ? view.state.selection.$from.index(0) : undefined;
  if (index === undefined) return;
  event.preventDefault();
  run(index, index + (event.key === "ArrowUp" ? -1 : 1));
}

onMounted(() => {
  props.canvas.addEventListener("pointermove", hover);
  props.canvas.addEventListener("pointerleave", leave);
  props.canvas.addEventListener("pointerup", hover);
  window.addEventListener("blur", reset);
  props.editor.on("update", reset);
  document.addEventListener("pointerdown", outside, true);
  window.addEventListener("keydown", keydown, true);
  window.addEventListener("resize", reset);
});
onBeforeUnmount(() => {
  props.canvas.removeEventListener("pointermove", hover);
  props.canvas.removeEventListener("pointerleave", leave);
  props.canvas.removeEventListener("pointerup", hover);
  window.removeEventListener("blur", reset);
  props.editor.off("update", reset);
  document.removeEventListener("pointerdown", outside, true);
  window.removeEventListener("keydown", keydown, true);
  window.removeEventListener("resize", reset);
});
</script>

<template>
  <div v-if="handle" class="block-controls" @click.stop>
    <button type="button" class="tool-btn block-grip" :style="{ top: handle.top + 'px' }"
      title="Drag to move or click for block actions" aria-label="Block actions" :aria-expanded="open"
      @pointerdown.prevent="start" @pointermove="drag" @pointerup="finish" @pointercancel="reset" @click="toggle"
    ><GripVertical :size="16" /></button>
    <div v-if="open" ref="menu" class="block-menu" role="group" aria-label="Block actions" :style="{ top: handle.top + (above ? -4 : 28) + 'px', transform: above ? 'translateY(-100%)' : undefined }">
      <button type="button" :disabled="handle.index === 0" aria-label="Move up" aria-keyshortcuts="Alt+Shift+ArrowUp"
        @click="run(handle.index, handle.index - 1)"><ArrowUp :size="14" /> Move up <kbd>Alt ⇧ ↑</kbd></button>
      <button type="button" :disabled="handle.index === editor.state.doc.childCount - 1" aria-label="Move down" aria-keyshortcuts="Alt+Shift+ArrowDown"
        @click="run(handle.index, handle.index + 1)"><ArrowDown :size="14" /> Move down <kbd>Alt ⇧ ↓</kbd></button>
      <button type="button" @click="run(handle.index, null)"><Trash2 :size="14" /> Delete</button>
    </div>
    <div v-if="drop" class="block-drop" :style="{ top: drop.top + 'px' }" />
  </div>
</template>
