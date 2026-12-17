<script setup lang="ts">
import { isSafeLinkHref } from "loro-prosemirror/wasm";
import type { EditorSelection } from "../editor/editor-comments";
import type { Editor } from "@tiptap/vue-3";
import {
  Bold,
  CheckSquare,
  ChevronLeft,
  ChevronRight,
  Code,
  Eye,
  FileCode,
  Heading1,
  Heading2,
  Italic,
  ImagePlus,
  Link2,
  List,
  ListOrdered,
  MessageSquare,
  Pencil,
  PenLine,
  Redo2,
  Strikethrough,
  Table as TableIcon,
  Undo2,
} from "lucide-vue-next";
import { PopoverContent, PopoverPortal, PopoverRoot, PopoverTrigger } from "reka-ui";
import { type EditorInteractionMode, redo, undo } from "loro-prosemirror";
import { computed, nextTick, ref, watch } from "vue";
import type { WasmBlockConversion, WasmNodeAttrs } from "loro-prosemirror";
import { useSuggestionsStore } from "../stores/suggestions";
import { useDocSessionStore } from "../stores/session";

const props = defineProps<{
  editor: Editor | undefined;
  canAddComment: boolean;
  hasCommentSelection: boolean;
  selection: EditorSelection | null;
  mobile: boolean;
  suggestLink: (href: string | null) => boolean;
  markdown: boolean;
  canUploadImage: boolean;
}>();

const emit = defineEmits<{
  addComment: [];
  selectSurface: [markdown: boolean];
  addImage: [];
  selectMode: [mode: EditorInteractionMode];
  suggestBlock: [type: WasmBlockConversion, attrs: WasmNodeAttrs];
  suggestFormat: [markType: "bold" | "italic" | "strike" | "code"];
}>();

const session = useDocSessionStore();
const suggestions = useSuggestionsStore();
const marks = [
  { name: "bold", title: "Bold", icon: Bold },
  { name: "italic", title: "Italic", icon: Italic },
  { name: "strike", title: "Strikethrough", icon: Strikethrough },
  { name: "code", title: "Inline Code", icon: Code },
] as const;
const linkOpen = ref(false);
const selectionLink = ref(false);
const linkField = ref<HTMLInputElement>();
const linkAddress = ref("");
const linkError = ref(false);
const editorTick = ref(0);
const tools = ref<HTMLElement>();
const atEnd = ref(false);

function updateOverflow() {
  const row = tools.value;
  atEnd.value = !!row && row.scrollLeft + row.clientWidth >= row.scrollWidth - 1;
}

function scrollTools() {
  const row = tools.value;
  if (!row) return;
  row.scrollLeft = atEnd.value ? 0 : row.scrollLeft + row.clientWidth - 44;
}

watch(
  () => props.editor,
  (ed, _prev, onCleanup) => {
    if (!ed) {
      return;
    }
    const bump = (): void => {
      editorTick.value += 1;
    };
    ed.on("transaction", bump);
    onCleanup(() => {
      ed.off("transaction", bump);
    });
  },
  { immediate: true },
);

const isDocLocked = computed(
  () => session.docTrashed || session.accessRevoked || session.accessDenied,
);

const isMutationDisabled = computed(
  () => !session.isHydrated || session.mode === "viewing" || isDocLocked.value,
);

const isBlockMutationDisabled = computed(
  () => isMutationDisabled.value || session.mode === "suggesting",
);

const isInlineFormatDisabled = computed(() => {
  void editorTick.value;
  return (
    isMutationDisabled.value ||
    (session.mode === "suggesting" &&
      Boolean(props.editor?.isActive("codeBlock")))
  );
});

function handleInlineFormat(
  markType: "bold" | "italic" | "strike" | "code",
): void {
  if (isInlineFormatDisabled.value) {
    return;
  }
  if (session.mode === "suggesting") {
    emit("suggestFormat", markType);
    return;
  }
  if (markType === "bold") {
    props.editor?.chain().focus().toggleBold().run();
  } else if (markType === "italic") {
    props.editor?.chain().focus().toggleItalic().run();
  } else if (markType === "strike") {
    props.editor?.chain().focus().toggleStrike().run();
  } else {
    props.editor?.chain().focus().toggleCode().run();
  }
}

function runUndo(): void {
  if (isBlockMutationDisabled.value) {
    return;
  }
  const view = props.editor?.view;
  if (!view) {
    return;
  }
  if (!suggestions.toggleDecision()) undo(view.state, view.dispatch, view);
}

function runRedo(): void {
  if (isBlockMutationDisabled.value) {
    return;
  }
  const view = props.editor?.view;
  if (!view) {
    return;
  }
  if (!suggestions.toggleDecision(true)) redo(view.state, view.dispatch, view);
}

function insertDefaultTable(): void {
  if (isBlockMutationDisabled.value) {
    return;
  }
  props.editor
    ?.chain()
    .focus()
    .insertTable({ rows: 3, cols: 3, withHeaderRow: true })
    .run();
}

const showFormats = computed(() => !props.mobile && !isInlineFormatDisabled.value && !props.selection?.code);
const selectionLeft = computed(() => {
  const margin = selectionLink.value ? 184 : showFormats.value ? 128 : 54;
  return Math.max(margin, Math.min(window.innerWidth - margin, props.selection?.left ?? 0));
});
watch(showFormats, enabled => { if (!enabled) selectionLink.value = false; });
watch(() => props.selection, selection => { if (!selection) selectionLink.value = false; });

function openLinkEditor(open: boolean, floating = false): void {
  linkOpen.value = open && !floating;
  selectionLink.value = open && floating;
  if (!open) return;
  const href: unknown = props.editor?.getAttributes("link")["href"];
  linkAddress.value = typeof href === "string" ? href : "";
  linkError.value = false;
  if (floating) void nextTick(() => {
    linkField.value?.focus({ preventScroll: true });
    linkField.value?.select();
  });
}

function closeLink() {
  linkOpen.value = selectionLink.value = false;
  props.editor?.view.focus();
}

function applyLink(remove = false): void {
  const editor = props.editor;
  if (!editor?.isEditable || isInlineFormatDisabled.value) return;
  const href = linkAddress.value.trim();
  if (!remove && (!href || !isSafeLinkHref(href) || !editor.can().setLink({ href }))) {
    linkError.value = true;
    return;
  }
  editor.commands.extendMarkRange("link");
  const applied = session.mode === "suggesting"
    ? props.suggestLink(remove ? null : href)
    : remove ? editor.commands.unsetLink() : editor.commands.setLink({ href });
  if (applied) closeLink();
  else linkError.value = true;
}

function applyBlockStyle(type: WasmBlockConversion, level?: 1 | 2, toggle = false) {
  const editor = props.editor;
  if (!editor || isMutationDisabled.value) return;
  const attrs: WasmNodeAttrs = level ? { level } : {};
  if (session.mode === "suggesting") {
    emit("suggestBlock", type, attrs);
    return;
  }
  const chain = editor.chain().focus();
  switch (type) {
    case "heading":
      if (level) {
        if (toggle) chain.toggleHeading({ level }).run();
        else chain.setHeading({ level }).run();
      }
      break;
    case "blockquote": chain.toggleBlockquote().run(); break;
    case "bulletList": chain.toggleBulletList().run(); break;
    case "orderedList": chain.toggleOrderedList().run(); break;
    case "taskList": chain.toggleTaskList().run(); break;
    case "paragraph": chain.setParagraph().run(); break;
  }
}

function setBlockStyle(event: Event): void {
  const control = event.currentTarget;
  if (!(control instanceof HTMLSelectElement) || !props.editor || isMutationDisabled.value) return;
  switch (control.value) {
    case "h1": applyBlockStyle("heading", 1); break;
    case "h2": applyBlockStyle("heading", 2); break;
    case "blockquote": applyBlockStyle("blockquote"); break;
    case "code":
      if (!isBlockMutationDisabled.value) props.editor.chain().focus().setCodeBlock().run();
      break;
    default: applyBlockStyle("paragraph");
  }
}
</script>

<template>
  <div class="editor-toolbar" :class="{ 'source-toolbar': markdown }" role="toolbar" aria-label="Formatting">
    <div v-if="!markdown" ref="tools" class="tool-group formatting-tools" @scroll="updateOverflow">
      <button
        v-if="canAddComment"
        type="button"
        class="tool-btn mobile-add-comment"
        aria-label="Add comment"
        :disabled="!hasCommentSelection"
        @pointerdown.prevent
        @click="emit('addComment')"
      ><MessageSquare :size="17" /></button>
      <button
        type="button"
        class="tool-btn"
        title="Undo (Mod-Z)"
        data-testid="btn-undo"
        :disabled="isBlockMutationDisabled || (!session.canUndo && suggestions.checkpoint?.redo !== false)"
        @mousedown.prevent
        @click="runUndo"
      >
        <Undo2 :size="13" />
      </button>
      <button
        type="button"
        class="tool-btn"
        title="Redo (Mod-Shift-Z)"
        data-testid="btn-redo"
        :disabled="isBlockMutationDisabled || (!session.canRedo && !suggestions.checkpoint?.redo)"
        @mousedown.prevent
        @click="runRedo"
      >
        <Redo2 :size="13" />
      </button>

      <div class="tool-divider" />

      <select
        class="tool-btn block-style"
        aria-label="Block style"
        :value="editor?.isActive('heading', { level: 1 }) ? 'h1' : editor?.isActive('heading', { level: 2 }) ? 'h2' : editor?.isActive('codeBlock') ? 'code' : editor?.isActive('blockquote') ? 'blockquote' : 'paragraph'"
        :disabled="isMutationDisabled"
        @change="setBlockStyle"
      >
        <option value="paragraph">Paragraph</option>
        <option value="h1">Heading 1</option>
        <option value="h2">Heading 2</option>
        <option value="blockquote">Blockquote</option>
        <option :disabled="isBlockMutationDisabled" value="code">Code block</option>
      </select>

      <div class="tool-divider" />

      <button
        v-for="mark in marks" :key="mark.name"
        type="button" class="tool-btn"
        :class="{ 'is-active': editor?.isActive(mark.name) }"
        :title="mark.title" :aria-label="mark.title"
        :data-testid="'btn-' + mark.name"
        :disabled="isInlineFormatDisabled"
        @mousedown.prevent
        @click="handleInlineFormat(mark.name)"
      ><component :is="mark.icon" :size="13" /></button>
      <button
        type="button"
        class="tool-btn"
        aria-label="Insert image"
        title="Insert image"
        :disabled="!canUploadImage"
        @mousedown.prevent
        @click="emit('addImage')"
      ><ImagePlus :size="15" /></button>
      <PopoverRoot :open="linkOpen" @update:open="openLinkEditor">
        <PopoverTrigger as-child>
          <button
            type="button"
            class="tool-btn"
            :class="{ 'is-active': editor?.isActive('link') }"
            title="Link"
            aria-label="Link"
            :disabled="isInlineFormatDisabled || (!editor?.isActive('link') && (editor?.state.selection.empty ?? true))"
            @mousedown.prevent
          ><Link2 :size="15" /></button>
        </PopoverTrigger>
        <PopoverPortal>
          <PopoverContent class="toolbar-link-popover" :side-offset="6" align="start">
            <form class="toolbar-link-form" @submit.prevent="applyLink()">
              <input v-model="linkAddress" class="text-input" aria-label="Link address" placeholder="Link address" required />
              <button type="submit" class="btn btn-primary">Apply</button>
              <button v-if="editor?.isActive('link')" type="button" class="btn btn-ghost" @click="applyLink(true)">Remove</button>
            </form>
            <p v-if="linkError" class="comment-error" role="alert">Invalid link address</p>
          </PopoverContent>
        </PopoverPortal>
      </PopoverRoot>
      <button
        type="button"
        :class="['tool-btn', editor?.isActive('codeBlock') ? 'is-active' : '']"
        title="Code Block"
        data-testid="btn-code-block"
        :disabled="isBlockMutationDisabled"
        @mousedown.prevent
        @click="editor?.chain().focus().toggleCodeBlock().run()"
      >
        <FileCode :size="13" />
      </button>

      <div class="tool-divider" />

      <button
        type="button"
        :class="['tool-btn', editor?.isActive('heading', { level: 1 }) ? 'is-active' : '']"
        title="Heading 1"
        data-testid="btn-h1"
        :disabled="isMutationDisabled"
        @mousedown.prevent
        @click="applyBlockStyle('heading', 1, true)"
      >
        <Heading1 :size="13" />
      </button>
      <button
        type="button"
        :class="['tool-btn', editor?.isActive('heading', { level: 2 }) ? 'is-active' : '']"
        title="Heading 2"
        data-testid="btn-h2"
        :disabled="isMutationDisabled"
        @mousedown.prevent
        @click="applyBlockStyle('heading', 2, true)"
      >
        <Heading2 :size="13" />
      </button>

      <button
        type="button"
        :class="['tool-btn', editor?.isActive('bulletList') ? 'is-active' : '']"
        title="Bullet List"
        data-testid="btn-bullet-list"
        :disabled="isMutationDisabled"
        @mousedown.prevent
        @click="applyBlockStyle('bulletList')"
      >
        <List :size="13" />
      </button>
      <button
        type="button"
        :class="['tool-btn', editor?.isActive('orderedList') ? 'is-active' : '']"
        title="Ordered List"
        data-testid="btn-ordered-list"
        :disabled="isMutationDisabled"
        @mousedown.prevent
        @click="applyBlockStyle('orderedList')"
      >
        <ListOrdered :size="13" />
      </button>
      <button
        type="button"
        :class="['tool-btn', editor?.isActive('taskList') ? 'is-active' : '']"
        title="Task List"
        data-testid="btn-task-list"
        :disabled="isMutationDisabled"
        @mousedown.prevent
        @click="applyBlockStyle('taskList')"
      >
        <CheckSquare :size="13" />
      </button>
      <button
        type="button"
        :class="['tool-btn', editor?.isActive('table') ? 'is-active' : '']"
        title="Insert 3x3 Table"
        data-testid="btn-table"
        :disabled="isBlockMutationDisabled"
        @mousedown.prevent
        @click="insertDefaultTable"
      >
        <TableIcon :size="13" />
      </button>
      <button
        class="tool-btn scroll-tools"
        type="button"
        :aria-label="atEnd ? 'First formatting tools' : 'More formatting tools'"
        @pointerdown.prevent
        @click="scrollTools"
      >
        <ChevronLeft v-if="atEnd" :size="18" />
        <ChevronRight v-else :size="18" />
      </button>
    </div>

    <div class="tool-group surface-tools">
      <div class="seg-group surface-toggle" role="group" aria-label="Editor surface">
        <button
          v-for="surface in ['Rich', 'Markdown']"
          :key="surface"
          type="button"
          class="seg-btn"
          :class="{ active: markdown === (surface === 'Markdown') }"
          :aria-pressed="markdown === (surface === 'Markdown')"
          :disabled="!session.isHydrated || isDocLocked"
          @click="emit('selectSurface', surface === 'Markdown')"
        >{{ surface }}</button>
      </div>
      <button
        v-if="session.mode === 'viewing' && suggestions.openSuggestions.length"
        type="button" class="btn btn-ghost btn-sm show-suggestions"
        :aria-pressed="suggestions.showInViewing"
        @click="suggestions.showInViewing = !suggestions.showInViewing"
      >{{ suggestions.showInViewing ? "Hide suggestions" : `Show suggestions (${suggestions.openSuggestions.length})` }}</button>
      <div class="seg-group" role="group" aria-label="Interaction mode">
        <button
          type="button"
          :class="['seg-btn', session.mode === 'editing' ? 'active' : '']"
          :disabled="!session.canEditRole || isDocLocked"
          data-testid="mode-editing"
          @click="emit('selectMode', 'editing')"
        >
          <Pencil :size="13" />
          <span>Editing</span>
        </button>
        <button
          type="button"
          :class="['seg-btn', session.mode === 'suggesting' ? 'active' : '']"
          :disabled="!session.canSuggestRole || isDocLocked"
          data-testid="mode-suggesting"
          @click="emit('selectMode', 'suggesting')"
        >
          <PenLine :size="13" />
          <span>Suggesting</span>
        </button>
        <button
          type="button"
          :class="['seg-btn', session.mode === 'viewing' ? 'active' : '']"
          :disabled="isDocLocked"
          data-testid="mode-viewing"
          @click="emit('selectMode', 'viewing')"
        >
          <Eye :size="13" />
          <span>Viewing</span>
        </button>
      </div>
    </div>
  </div>
  <div
    v-if="selection && !linkOpen"
    class="selection-toolbar" :class="{ 'comment-only': !showFormats }"
    role="toolbar" aria-label="Text selection"
    :style="{ left: selectionLeft + 'px', top: selection.top + 'px' }"
  >
    <template v-if="showFormats">
      <form v-if="selectionLink" class="toolbar-link-form" @submit.prevent="applyLink()" @keydown.esc.stop.prevent="closeLink">
        <input ref="linkField" v-model="linkAddress" class="text-input" aria-label="Link address"
          placeholder="Link address" required :aria-invalid="linkError" @input="linkError = false" @keydown.enter.prevent="applyLink()" />
        <button type="submit" class="btn btn-primary btn-sm">Apply</button>
        <button v-if="editor?.isActive('link')" type="button" class="btn btn-ghost btn-sm" @click="applyLink(true)">Remove</button>
        <span v-if="linkError" class="comment-error" role="alert">Cannot apply link</span>
      </form>
      <template v-else>
        <button v-for="mark in marks" :key="mark.name" type="button" class="tool-btn"
          :class="{ 'is-active': editor?.isActive(mark.name) }" :aria-pressed="editor?.isActive(mark.name)"
          :title="mark.title" :aria-label="mark.title" @mousedown.prevent @click="handleInlineFormat(mark.name)"
        ><component :is="mark.icon" :size="14" /></button>
        <button type="button" class="tool-btn" title="Link" aria-label="Link"
          :class="{ 'is-active': editor?.isActive('link') }" @mousedown.prevent @click="openLinkEditor(true, true)"
        ><Link2 :size="15" /></button>
        <div class="tool-divider" />
      </template>
    </template>
    <button v-if="!selectionLink" type="button" class="tool-btn comment-selection-pill" data-testid="add-comment-selection"
      @pointerdown.prevent @click="emit('addComment')"
    ><MessageSquare :size="13" /> Comment</button>
  </div>
</template>
