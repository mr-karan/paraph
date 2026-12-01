<script setup lang="ts">
import type { Editor } from "@tiptap/vue-3";
import {
  Bold,
  CheckSquare,
  Code,
  FileCode,
  Heading1,
  Heading2,
  Italic,
  List,
  ListOrdered,
  MessageSquare,
  Redo2,
  Strikethrough,
  Table as TableIcon,
  Undo2,
} from "lucide-vue-next";
import { type EditorInteractionMode, redo, undo } from "loro-prosemirror";
import { computed, ref, watch } from "vue";
import { useDocSessionStore } from "../stores/session";

const props = defineProps<{
  editor: Editor | undefined;
  canAddComment: boolean;
  hasCommentSelection: boolean;
}>();

const emit = defineEmits<{
  addComment: [];
  selectMode: [mode: EditorInteractionMode];
  suggestFormat: [markType: "bold" | "italic" | "strike" | "code"];
}>();

const session = useDocSessionStore();
const editorTick = ref(0);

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
  undo(view.state, view.dispatch, view);
}

function runRedo(): void {
  if (isBlockMutationDisabled.value) {
    return;
  }
  const view = props.editor?.view;
  if (!view) {
    return;
  }
  redo(view.state, view.dispatch, view);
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
</script>

<template>
  <div class="editor-toolbar" role="toolbar" aria-label="Formatting">
    <div class="tool-group">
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
        :disabled="isBlockMutationDisabled || !session.canUndo"
        @mousedown.prevent
        @click="runUndo"
      >
        <Undo2 :size="15" />
      </button>
      <button
        type="button"
        class="tool-btn"
        title="Redo (Mod-Shift-Z)"
        data-testid="btn-redo"
        :disabled="isBlockMutationDisabled || !session.canRedo"
        @mousedown.prevent
        @click="runRedo"
      >
        <Redo2 :size="15" />
      </button>

      <div class="tool-divider" />

      <button
        type="button"
        :class="['tool-btn', editor?.isActive('heading', { level: 1 }) ? 'is-active' : '']"
        title="Heading 1"
        data-testid="btn-h1"
        :disabled="isBlockMutationDisabled"
        @mousedown.prevent
        @click="editor?.chain().focus().toggleHeading({ level: 1 }).run()"
      >
        <Heading1 :size="15" />
      </button>
      <button
        type="button"
        :class="['tool-btn', editor?.isActive('heading', { level: 2 }) ? 'is-active' : '']"
        title="Heading 2"
        data-testid="btn-h2"
        :disabled="isBlockMutationDisabled"
        @mousedown.prevent
        @click="editor?.chain().focus().toggleHeading({ level: 2 }).run()"
      >
        <Heading2 :size="15" />
      </button>

      <div class="tool-divider" />

      <button
        type="button"
        :class="['tool-btn', editor?.isActive('bold') ? 'is-active' : '']"
        title="Bold"
        data-testid="btn-bold"
        :disabled="isInlineFormatDisabled"
        @mousedown.prevent
        @click="handleInlineFormat('bold')"
      >
        <Bold :size="15" />
      </button>
      <button
        type="button"
        :class="['tool-btn', editor?.isActive('italic') ? 'is-active' : '']"
        title="Italic"
        data-testid="btn-italic"
        :disabled="isInlineFormatDisabled"
        @mousedown.prevent
        @click="handleInlineFormat('italic')"
      >
        <Italic :size="15" />
      </button>
      <button
        type="button"
        :class="['tool-btn', editor?.isActive('strike') ? 'is-active' : '']"
        title="Strikethrough"
        data-testid="btn-strike"
        :disabled="isInlineFormatDisabled"
        @mousedown.prevent
        @click="handleInlineFormat('strike')"
      >
        <Strikethrough :size="15" />
      </button>
      <button
        type="button"
        :class="['tool-btn', editor?.isActive('code') ? 'is-active' : '']"
        title="Inline Code"
        data-testid="btn-code"
        :disabled="isInlineFormatDisabled"
        @mousedown.prevent
        @click="handleInlineFormat('code')"
      >
        <Code :size="15" />
      </button>
      <button
        type="button"
        :class="['tool-btn', editor?.isActive('codeBlock') ? 'is-active' : '']"
        title="Code Block"
        data-testid="btn-code-block"
        :disabled="isBlockMutationDisabled"
        @mousedown.prevent
        @click="editor?.chain().focus().toggleCodeBlock().run()"
      >
        <FileCode :size="15" />
      </button>

      <div class="tool-divider" />

      <button
        type="button"
        :class="['tool-btn', editor?.isActive('bulletList') ? 'is-active' : '']"
        title="Bullet List"
        data-testid="btn-bullet-list"
        :disabled="isBlockMutationDisabled"
        @mousedown.prevent
        @click="editor?.chain().focus().toggleBulletList().run()"
      >
        <List :size="15" />
      </button>
      <button
        type="button"
        :class="['tool-btn', editor?.isActive('orderedList') ? 'is-active' : '']"
        title="Ordered List"
        data-testid="btn-ordered-list"
        :disabled="isBlockMutationDisabled"
        @mousedown.prevent
        @click="editor?.chain().focus().toggleOrderedList().run()"
      >
        <ListOrdered :size="15" />
      </button>
      <button
        type="button"
        :class="['tool-btn', editor?.isActive('taskList') ? 'is-active' : '']"
        title="Task List"
        data-testid="btn-task-list"
        :disabled="isBlockMutationDisabled"
        @mousedown.prevent
        @click="editor?.chain().focus().toggleTaskList().run()"
      >
        <CheckSquare :size="15" />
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
        <TableIcon :size="15" />
      </button>
    </div>

    <div class="tool-group">
      <div class="seg-group" role="group" aria-label="Interaction mode">
        <button
          type="button"
          :class="['seg-btn', session.mode === 'editing' ? 'active' : '']"
          :disabled="!session.canEditRole || isDocLocked"
          data-testid="mode-editing"
          @click="emit('selectMode', 'editing')"
        >
          Editing
        </button>
        <button
          type="button"
          :class="['seg-btn', session.mode === 'suggesting' ? 'active' : '']"
          :disabled="!session.canSuggestRole || isDocLocked"
          data-testid="mode-suggesting"
          @click="emit('selectMode', 'suggesting')"
        >
          Suggesting
        </button>
        <button
          type="button"
          :class="['seg-btn', session.mode === 'viewing' ? 'active' : '']"
          :disabled="isDocLocked"
          data-testid="mode-viewing"
          @click="emit('selectMode', 'viewing')"
        >
          Viewing
        </button>
      </div>
    </div>
  </div>
</template>
