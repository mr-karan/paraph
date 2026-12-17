import { test } from "bun:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { Schema } from "prosemirror-model";
import { EditorState } from "prosemirror-state";
import {
  captureCommentAnchor, commentPluginKey, CommentHighlightPlugin,
  createNodeFromLoroObj, LoroDoc, LoroSyncPlugin, loroSyncPluginKey,
} from "./src/index.ts";
import { initSync, LoroList } from "./src/wasm/paraph-core/paraph_core.js";

initSync({ module: readFileSync(new URL("./src/wasm/paraph-core/paraph_core_bg.wasm", import.meta.url)) });
const schema = new Schema({
  nodes: {
    doc: { content: "paragraph+" },
    paragraph: { content: "(text | hardBreak)*" },
    hardBreak: { inline: true },
    text: {},
  },
  marks: { bold: {} },
});

function editor(paragraphs) {
  const doc = new LoroDoc();
  const state = EditorState.create({ schema, plugins: [LoroSyncPlugin({ doc }), CommentHighlightPlugin()] });
  return state.apply(state.tr.replaceWith(0, state.doc.content.size, paragraphs));
}

const paragraph = text => schema.node("paragraph", null, schema.text(text));

test("typing reads the same number of Loro list entries regardless of sibling count", () => {
  function reads(count) {
    const state = editor(Array.from({ length: count }, (_, i) => paragraph(`Block ${i}`)));
    const get = LoroList.prototype.get;
    let calls = 0;
    try {
      LoroList.prototype.get = function (index) {
        calls++;
        return get.call(this, index);
      };
      state.apply(state.tr.insertText("!", 3));
      return calls;
    } finally {
      LoroList.prototype.get = get;
    }
  }
  assert.equal(reads(100), reads(2));
});

test("text edits keep mounted ranges ordered and comments attached across structural changes", () => {
  let state = editor([
    paragraph("first"),
    schema.node("paragraph", null, [schema.text("ab"), schema.node("hardBreak"), schema.text("cd")]),
    paragraph("last"),
  ]);
  const end = state.doc.content.size - 1;
  const anchor = captureCommentAnchor(state, { from: end - 4, to: end });
  assert(anchor);
  state = state.apply(state.tr.setMeta(commentPluginKey, { spans: [{ id: "last", anchor }], activeId: null }));

  function apply(tr) {
    state = state.apply(tr);
    const sync = loroSyncPluginKey.getState(state);
    const root = sync.doc.getMap("doc");
    assert.equal(sync.mapping.get(root.id), state.doc);
    assert(state.doc.eq(createNodeFromLoroObj(schema, root, new Map())));
    sync.doc.validateSchema();
    const ranges = [];
    state.doc.descendants((node, pos) => {
      if (node.isTextblock && !node.content.size) ranges.push([pos + 1, pos + 1, ""]);
      if (node.isText) ranges.push([pos, pos + node.nodeSize, node.text]);
    });
    assert.deepEqual(Array.from(sync.textblocks.values(), p => [p.from, p.to, p.text.toString()]), ranges);
    const to = state.doc.content.size - 1;
    assert.deepEqual(commentPluginKey.getState(state).ranges.get("last"), { kind: "range", from: to - 4, to });
  }

  apply(state.tr.insertText("🌱", 9));
  apply(state.tr.insertText("XY", 9, 11));
  apply(state.tr.delete(8, 12)); // Remove the text before the inline break.
  apply(state.tr.delete(1, 6)); // Leave an empty textblock.
  apply(state.tr.insertText("one", 1).insertText("two", 4));
  apply(state.tr.split(4));
  apply(state.tr.insertText("!", 7));
  apply(state.tr.join(5));
  apply(state.tr.addMark(1, 8, schema.mark("bold")));
  apply(state.tr.insertText("x", 2));
});

test("local typing and remote updates keep both editors' text positions in sync", async () => {
  const seed = editor([paragraph("first"), paragraph("second"), paragraph("third")]);
  const snapshot = loroSyncPluginKey.getState(seed).doc.exportSnapshot();
  function peer() {
    const doc = new LoroDoc();
    doc.import(snapshot);
    const plugin = LoroSyncPlugin({ doc });
    const view = {
      state: EditorState.create({ schema, plugins: [plugin] }),
      dispatch(tr) { this.state = this.state.apply(tr); },
    };
    const lifecycle = plugin.spec.view(view);
    return { doc, view, lifecycle };
  }
  const a = peer();
  const b = peer();
  try {
    // Sync subscriptions are mounted on the next tick.
    await new Promise(resolve => setTimeout(resolve, 0));
    for (const [writer, reader, pos] of [[a, b, 2], [b, a, 10], [a, b, 18]]) {
      const version = reader.doc.oplogVersion();
      writer.view.dispatch(writer.view.state.tr.insertText("!", pos));
      reader.doc.import(writer.doc.exportUpdates(version));
      version.free();
      assert(writer.view.state.doc.eq(reader.view.state.doc));
      const ranges = ({ view }) => Array.from(loroSyncPluginKey.getState(view.state).textblocks,
        ([id, { from, to }]) => [id, from, to]);
      assert.equal(ranges(writer).length, 3);
      assert.deepEqual(ranges(writer), ranges(reader));
    }
  } finally {
    a.lifecycle.destroy();
    b.lifecycle.destroy();
  }
});
