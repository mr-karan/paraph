<script setup lang="ts">
import { onBeforeUnmount, onMounted, ref, watch } from "vue";
import { defaultKeymap, history, historyKeymap } from "@codemirror/commands";
import { markdown, markdownLanguage } from "@codemirror/lang-markdown";
import {
  Annotation,
  ChangeSet,
  Compartment,
  EditorState,
  RangeSet,
  StateEffect,
  StateField,
  Transaction,
  type ChangeSpec,
  type Range,
  type Text,
} from "@codemirror/state";
import {
  EditorView,
  Decoration, MatchDecorator, ViewPlugin,
  GutterMarker,
  drawSelection,
  gutter,
  highlightActiveLine,
  highlightActiveLineGutter,
  keymap,
  lineNumbers,
} from "@codemirror/view";
import type { LoroDoc, MarkdownWriteMode, ResolvedCommentSpan, Subscription, UndoManager } from "loro-prosemirror/wasm";
import { suggestionId } from "../editor/editor-suggestions";
import type { WasmVerifiedActor } from "../wasm/bridge";

type Projection = ReturnType<LoroDoc["projectMarkdownWithBadges"]>;
type LineBadge = Projection["lineBadges"][number];
const props = defineProps<{
  loroDoc: LoroDoc;
  focusOnMount: boolean;
  actor: WasmVerifiedActor;
  mode: "edit" | "suggest" | "readOnly";
  comments: readonly ResolvedCommentSpan[];
  anchoredTexts: string[];
  undoManager?: UndoManager;
}>();
const warnings = ref<string[]>([]);
const emit = defineEmits<{ error: [error: unknown] }>();

const wikiMatcher = new MatchDecorator({
  regexp: /\[\[[a-zA-Z0-9_-]{1,128}\]\]/g,
  decoration: Decoration.mark({ class: "wiki-link" }),
});
const wikiHighlight = ViewPlugin.define(view => ({
  decorations: wikiMatcher.createDeco(view),
  update(update) { this.decorations = wikiMatcher.updateDeco(update, this.decorations); },
}), { decorations: plugin => plugin.decorations });

const host = ref<HTMLElement>();
const critic = ref(false);
const dirty = ref(false);
const saveError = ref("");
const access = new Compartment();
const remoteChange = Annotation.define<boolean>();
const setBadges = StateEffect.define<RangeSet<GutterMarker>>();
const badgeMarkers = StateField.define<RangeSet<GutterMarker>>({
  create: () => RangeSet.empty,
  update(markers, transaction) {
    for (const effect of transaction.effects) {
      if (effect.is(setBadges)) return effect.value;
    }
    return markers.map(transaction.changes);
  },
});

let view: EditorView | undefined;
let activeDoc: LoroDoc | undefined;
let subscription: Subscription | undefined;
let projected: Text;
let overlay: ChangeSet;
let undoGroup: UndoManager | undefined;
let timer: ReturnType<typeof setTimeout> | undefined;
let refreshQueued = false;

function canEdit() {
  return props.mode !== "readOnly" && !critic.value;
}

class ReviewBadge extends GutterMarker {
  constructor(private readonly entries: readonly LineBadge[]) {
    super();
  }

  eq(other: GutterMarker): boolean {
    return other instanceof ReviewBadge &&
      this.entries.length === other.entries.length &&
      this.entries.every((entry, i) => {
        const next = other.entries[i];
        return next?.kind === entry.kind && next.count === entry.count;
      });
  }

  toDOM(): HTMLElement {
    const markers = document.createElement("span");
    markers.className = "source-badges";
    for (const { kind, count } of this.entries) {
      const badge = document.createElement("span");
      badge.className = `source-badge source-badge-${kind}`;
      badge.textContent = `${kind === "comment" ? "💬" : "✎"} ${count}`;
      badge.setAttribute("aria-label", `${count} ${kind}${count === 1 ? "" : "s"}`);
      markers.append(badge);
    }
    return markers;
  }
}

function createBadgeMarkers(lineBadges: readonly LineBadge[]) {
  const byLine = new Map<number, LineBadge[]>();
  for (const badge of lineBadges) {
    if (badge.line < 1 || badge.line > projected.lines) continue;
    const pos = overlay.mapPos(projected.line(badge.line).from, 1);
    const lineStart = view?.state.doc.lineAt(pos).from ?? pos;
    const entries = byLine.get(lineStart) ?? [];
    entries.push(badge);
    byLine.set(lineStart, entries);
  }
  const markers: Range<GutterMarker>[] = Array.from(byLine, ([pos, entries]) =>
    new ReviewBadge(entries).range(pos)
  );
  return RangeSet.of(markers, true);
}

function appendChange(changes: ChangeSpec[], from: number, old: string, replacement: string) {
  if (old === replacement) return;
  const common = Math.min(old.length, replacement.length);
  let prefix = 0;
  while (prefix < common && old.charCodeAt(prefix) === replacement.charCodeAt(prefix)) prefix++;
  let suffix = 0;
  while (prefix + suffix < common &&
    old.charCodeAt(old.length - suffix - 1) === replacement.charCodeAt(replacement.length - suffix - 1)) suffix++;
  const before = old.slice(prefix, old.length - suffix);
  const after = replacement.slice(prefix, replacement.length - suffix);
  from += prefix;
  if (!before || !after || before.length * after.length > 40_000) {
    changes.push({ from, to: from + before.length, insert: after });
    return;
  }

  // Keep unchanged runs inside short regions so remote edits on either side of a cursor leave it in place.
  const columns = after.length + 1;
  const shared = new Uint16Array((before.length + 1) * columns);
  const count = (i: number, j: number) => shared[i * columns + j] ?? 0;
  for (let i = before.length - 1; i >= 0; i--) {
    for (let j = after.length - 1; j >= 0; j--) {
      shared[i * columns + j] = before[i] === after[j]
        ? 1 + count(i + 1, j + 1)
        : Math.max(count(i + 1, j), count(i, j + 1));
    }
  }

  let i = 0;
  let j = 0;
  while (i < before.length || j < after.length) {
    if (i < before.length && j < after.length && before[i] === after[j]) {
      i++;
      j++;
      continue;
    }
    const start = i;
    const insertFrom = j;
    while (i < before.length || j < after.length) {
      if (i < before.length && j < after.length && before[i] === after[j]) break;
      if (j < after.length && (i === before.length || count(i, j + 1) > count(i + 1, j))) {
        j++;
      } else {
        i++;
      }
    }
    changes.push({ from: from + start, to: from + i, insert: after.slice(insertFrom, j) });
  }
}

function projectionChanges(old: Text, replacement: Text): ChangeSet {
  if (old.eq(replacement)) return ChangeSet.empty(old.length);

  // Pair unchanged lines in order, then trim each changed region to its character boundaries.
  const positions = new Map<string, number>();
  for (let i = 1; i <= replacement.lines; i++) {
    const { text } = replacement.line(i);
    if (text) positions.set(text, positions.has(text) ? 0 : i);
  }
  const changes: ChangeSpec[] = [];
  let from = 0;
  let nextFrom = 0;
  let nextLine = 1;
  for (let i = 1; i <= old.lines; i++) {
    const line = old.line(i);
    const match = positions.get(line.text) ?? 0;
    if (match < nextLine) continue;
    const next = replacement.line(match);
    appendChange(changes, from, old.sliceString(from, line.from), replacement.sliceString(nextFrom, next.from));
    from = line.to;
    nextFrom = next.to;
    nextLine = match + 1;
  }
  appendChange(changes, from, old.sliceString(from), replacement.sliceString(nextFrom));
  return ChangeSet.of(changes, old.length);
}

function project(doc: LoroDoc): Projection {
  return doc.projectMarkdownWithBadges(critic.value, JSON.stringify(props.comments));
}

function showError(cause: unknown) {
  emit("error", cause);
}

function refresh() {
  if (!view || !activeDoc) return;
  try {
    const result = project(activeDoc);
    const next = view.state.toText(result.markdown);
    const changes = projectionChanges(projected, next);
    if (!changes.empty) {
      const mapped = changes.map(overlay);
      overlay = overlay.map(changes, true);
      projected = next;
      view.dispatch({
        changes: mapped,
        annotations: [remoteChange.of(true), Transaction.addToHistory.of(false)],
      });
    }
    view.dispatch({ effects: setBadges.of(createBadgeMarkers(result.lineBadges)) });
  } catch (cause) {
    showError(cause);
  }
}

function queueRefresh() {
  if (refreshQueued) return;
  refreshQueued = true;
  queueMicrotask(() => {
    refreshQueued = false;
    refresh();
  });
}

function flush(): boolean {
  clearTimeout(timer);
  if (!dirty.value) return true;
  if (!view || !activeDoc || !canEdit()) return false;
  refresh();
  const source = view.state.doc;
  try {
    const mode: MarkdownWriteMode = props.mode === "suggest"
      ? { type: "asSuggestion", sugId: suggestionId(), nowMs: Date.now() }
      : { type: "directEdit" };
    if (!undoGroup && props.undoManager) {
      props.undoManager.startGroup();
      undoGroup = props.undoManager;
    }
    const anchors = mode.type === "asSuggestion" ? props.anchoredTexts : undefined;
    warnings.value = activeDoc.applyRawMarkdownEdit(source.toString(), JSON.stringify(mode), JSON.stringify(props.actor), anchors).warnings;
    dirty.value = false;
    saveError.value = "";
    if (mode.type === "asSuggestion") {
      resetDraft();
      return true;
    }
    const result = project(activeDoc);
    projected = view.state.toText(result.markdown);
    // Keep syntax the user is still typing even when the parsed GFM canonicalizes it.
    overlay = projectionChanges(projected, source);
    view.dispatch({ effects: setBadges.of(createBadgeMarkers(result.lineBadges)) });
    return true;
  } catch (cause) {
    if (dirty.value) saveError.value = cause instanceof Error ? cause.message : String(cause);
    else showError(cause);
    return false;
  }
}

function finishEditing(): boolean {
  const saved = flush();
  endUndoGroup();
  return saved;
}

function endUndoGroup() {
  undoGroup?.endGroup();
  undoGroup = undefined;
}

function resetDraft() {
  clearTimeout(timer);
  saveError.value = "";
  if (!view) return;
  const changes = overlay.invert(projected);
  overlay = ChangeSet.empty(projected.length);
  dirty.value = false;
  view.dispatch({
    changes,
    annotations: [remoteChange.of(true), Transaction.addToHistory.of(false)],
  });
  queueRefresh();
}

function discardDraft() {
  resetDraft();
  endUndoGroup();
  view?.focus();
}

function editAccess() {
  const editable = canEdit();
  return [EditorState.readOnly.of(!editable), EditorView.editable.of(editable)];
}

defineExpose({ draft: () => dirty.value ? view?.state.doc.toString() : undefined, dirty, warnings, finishEditing, dispose: destroy });

function mount() {
  if (!host.value) return;
  try {
    activeDoc = props.loroDoc;
    const result = project(activeDoc);
    const initial = EditorState.create({ doc: result.markdown });
    projected = initial.doc;
    overlay = ChangeSet.empty(projected.length);
    view = new EditorView({
      parent: host.value,
      state: EditorState.create({
        doc: projected,
        extensions: [
          wikiHighlight,
          lineNumbers(),
          badgeMarkers.init(() => createBadgeMarkers(result.lineBadges)),
          gutter({
            class: "source-review-gutter",
            markers: (view) => view.state.field(badgeMarkers),
            initialSpacer: () => new ReviewBadge([
              { line: 0, kind: "comment", count: 0 },
              { line: 0, kind: "suggestion", count: 0 },
            ]),
          }),
          markdown({ base: markdownLanguage, completeHTMLTags: false }),
          history(),
          drawSelection(),
          highlightActiveLine(),
          highlightActiveLineGutter(),
          EditorView.lineWrapping,
          EditorView.contentAttributes.of({ "aria-label": "Markdown source", spellcheck: "false" }),
          keymap.of([...defaultKeymap, ...historyKeymap]),
          access.of(editAccess()),
          EditorView.domEventHandlers({
            blur: () => {
              if (props.mode === "edit") queueMicrotask(finishEditing);
            },
          }),
          EditorView.updateListener.of((update) => {
            if (!update.docChanged ||
              update.transactions.every((transaction) => transaction.annotation(remoteChange) === true)) return;
            overlay = overlay.compose(update.changes);
            dirty.value = true;
            clearTimeout(timer);
            if (props.mode === "edit") timer = setTimeout(flush, 300);
          }),
        ],
      }),
    });
    subscription = activeDoc.subscribe(queueRefresh);
  } catch (cause) {
    showError(cause);
  }
}

function destroy() {
  clearTimeout(timer);
  endUndoGroup();
  saveError.value = "";
  warnings.value = [];
  subscription?.unsubscribe();
  subscription = undefined;
  view?.destroy();
  view = undefined;
  activeDoc = undefined;
  dirty.value = false;
}

onMounted(() => {
  mount();
  if (props.focusOnMount) view?.focus();
});
onBeforeUnmount(destroy);
watch(() => props.loroDoc, () => {
  destroy();
  mount();
});
watch(() => props.comments, queueRefresh);
watch(() => props.mode, () => {
  if (dirty.value) showError(new Error("Editing access changed before the pending Markdown could be saved"));
  endUndoGroup();
  resetDraft();
  view?.dispatch({ effects: access.reconfigure(editAccess()) });
});
watch(critic, () => {
  resetDraft();
  view?.dispatch({ effects: access.reconfigure(editAccess()) });
  refresh();
});
</script>

<template>
  <section class="raw-markdown" aria-label="Raw Markdown">
    <header>
      <strong>Raw Markdown</strong>
      <label>
        <input v-model="critic" type="checkbox" :disabled="dirty" />
        CriticMarkup preview
      </label>
      <button v-if="mode === 'suggest' && !critic" class="btn btn-sm" type="button" :disabled="!dirty" @mousedown.prevent @click="finishEditing">Suggest changes</button>
      <div v-if="dirty" class="source-draft" :class="{ 'source-draft-error': saveError }">
        <span v-if="saveError" role="alert">Could not save Markdown. {{ saveError }}</span>
        <button type="button" class="btn btn-sm" data-testid="discard-markdown"
          @mousedown.prevent @click="discardDraft">Discard changes</button>
      </div>
      <span class="source-format">UTF-8 · GFM</span>
    </header>
    <div v-if="warnings.length" role="alert">{{ warnings.join(" ") }}</div>
    <div ref="host" class="source-editor" />
  </section>
</template>

<style scoped>
.raw-markdown {
  display: flex;
  flex-direction: column;
  min-height: 0;
  height: 100%;
  color: var(--ink-primary);
  background: var(--bg-page);
}
.raw-markdown > header {
  display: flex;
  align-items: center;
  gap: 16px;
  padding: 8px 16px;
  background: var(--bg-review-bar);
  border-bottom: 1px solid var(--border-subtle);
  font: 12px var(--font-ui);
}
.source-format {
  margin-left: auto;
  font: 11px var(--font-mono);
  color: var(--ink-secondary);
}
.source-editor { flex: 1; min-height: 0; }
.source-editor :deep(.cm-editor) { height: 100%; }
.source-editor :deep(.cm-scroller) {
  font: 13px/1.65 var(--font-mono);
  font-variant-ligatures: none;
}
.source-editor :deep(.cm-gutters) {
  color: var(--ink-tertiary);
  background: var(--bg-page);
  border-color: var(--border-subtle);
}
.source-editor :deep(.cm-line) { padding-inline: 12px; }
.source-editor :deep(.cm-activeLine),
.source-editor :deep(.cm-activeLineGutter) { background: var(--accent-tint); }
.source-editor :deep(.cm-cursor) { border-left-color: var(--ink-primary); }
.source-editor :deep(.cm-content) { caret-color: var(--ink-primary); }
.source-editor :deep(.cm-lineNumbers .cm-gutterElement) { padding-inline: 12px 8px; }
.source-editor :deep(.source-badges) { display: inline-flex; gap: 3px; padding-inline: 4px; }
.source-editor :deep(.source-badge) {
  padding-inline: 4px;
  border-radius: var(--r-xs);
  font-size: 11px;
}
.source-editor :deep(.source-badge-comment) { color: var(--comment-fg); background: var(--comment-bg); }
.source-editor :deep(.source-badge-suggestion) { color: var(--accent); background: var(--accent-tint); }
</style>
