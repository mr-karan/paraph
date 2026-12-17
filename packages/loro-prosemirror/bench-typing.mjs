// Run with bun packages/loro-prosemirror/bench-typing.mjs after just wasm.
// Measure local EditorState transactions, including Loro sync, without DOM or network time.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { Schema } from "prosemirror-model";
import { EditorState } from "prosemirror-state";
import {
  captureCommentAnchor, commentPluginKey, CommentHighlightPlugin,
  createNodeFromLoroObj, LoroDoc, LoroSyncPlugin, loroSyncPluginKey,
} from "./src/index.ts";
import { initSync } from "./src/wasm/paraph-core/paraph_core.js";

initSync({ module: readFileSync(new URL("./src/wasm/paraph-core/paraph_core_bg.wasm", import.meta.url)) });
const schema = new Schema({
  nodes: {
    doc: { content: "paragraph+" },
    paragraph: { content: "text*" },
    text: {},
  },
});

for (const count of [24, 200, 1000]) {
  const doc = new LoroDoc();
  let state = EditorState.create({ schema, plugins: [LoroSyncPlugin({ doc }), CommentHighlightPlugin()] });
  const paragraphs = Array.from({ length: count }, (_, i) =>
    schema.node("paragraph", null, schema.text(`Section ${i + 1}. ${"Review the release checklist. ".repeat(4)}`)));
  state = state.apply(state.tr.replaceWith(0, state.doc.content.size, paragraphs));
  const last = state.doc.content.size - 1;
  const anchor = captureCommentAnchor(state, { from: last - 10, to: last });
  assert(anchor);
  state = state.apply(state.tr.setMeta(commentPluginKey, { spans: [{ id: "last", anchor }], activeId: null }));
  const times = [];
  let pos = 5;
  for (let i = 0; i < count / 2; i++) pos += state.doc.child(i).nodeSize;
  for (let i = 0; i < 120; i++) {
    const start = performance.now();
    state = state.apply(state.tr.insertText("x", pos++));
    if (i >= 20) times.push(performance.now() - start);
  }
  assert.equal(loroSyncPluginKey.getState(state).textblocks.size, count);
  assert.deepEqual(commentPluginKey.getState(state).ranges.get("last"),
    { kind: "range", from: last + 110, to: last + 120 });
  assert(state.doc.eq(createNodeFromLoroObj(schema, doc.getMap("doc"), new Map())));
  doc.validateSchema();
  times.sort((a, b) => a - b);
  console.log(`${count} paragraphs: p50=${times[49].toFixed(3)} p95=${times[94].toFixed(3)} ms/edit`);
}
