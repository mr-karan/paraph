#!/usr/bin/env bun
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdtemp, readFile, rm, unlink, writeFile } from "node:fs/promises";
import { DocCollabClient } from "../web/src/api/client";
import init, { createInitializedSnapshot, LoroDoc } from "../packages/loro-prosemirror/src/wasm/paraph-core/paraph_core.js";

await init({ module_or_path: await readFile(new URL("../packages/loro-prosemirror/src/wasm/paraph-core/paraph_core_bg.wasm", import.meta.url)) });
const baseline = createInitializedSnapshot();
const server = new LoroDoc();
server.import(baseline);
const vv = doc => {
  const vector = doc.oplogVersion();
  try { return vector.encode(); } finally { vector.free(); }
};
const frame = (tag, bytes) => Uint8Array.of(0, tag, ...bytes);
const step1 = frame(0, [...new Uint8Array(17), ...vv(server)]);
const step2 = frame(1, new Uint8Array(8));
const auth = actorKey => Uint8Array.of(2, 0, ...new TextEncoder().encode(JSON.stringify({
  actorKey, ephemeralKey: "conn", role: "edit", canEdit: true, canSuggest: true, canComment: true,
  snapshotEpoch: 0, restoreEpoch: 0,
})));

function replica(Client = DocCollabClient, draft) {
  const state = { sent: [], resets: 0 };
  const noop = () => {};
  const client = new Client({
    slug: "test-doc", name: "Alice", role: "edit", colorIndex: 1, mode: "editing", initialSnapshot: baseline,
    callbacks: {
      onAccountChanged: () => state.resets++,
      onDemoFull: () => state.full = true,
      onAuthStatus: noop, onWasmSummary: noop, onPeersChange: noop, onHydrationChange: noop,
      onStatusChange: status => state.status = status,
      onEpochConflict: conflict => state.rescue = conflict,
      onFullReset: () => state.resets++,
      sourceDraft: () => draft,
    },
  });
  function connect(actor = "user:A") {
    const socket = { readyState: WebSocket.OPEN, send: data => state.sent.push(data), close: noop };
    client.connectWebSocket({ socket, offeredInitialSync: false, attach: handlers => state.handlers = handlers });
    state.handlers.open();
    deliver(auth(actor));
  }
  function deliver(bytes) { state.handlers.message({ data: bytes.buffer }); }
  function edit(text) {
    client.doc.applyRawMarkdownEdit(text, '{"type":"directEdit"}', '{"actor_key":"user:A","display_name":"Alice","role":"edit"}');
    client.doc.commit();
  }
  connect();
  deliver(step1);
  deliver(step2);
  return { client, state, connect, deliver, edit };
}

{
  const { client, state } = replica();
  state.handlers.close({ code: 4429 });
  assert.equal(state.full, true);
  assert.equal(state.status, "offline");
  assert.equal(client.reconnectTimer, null);
  client.destroy();
}

{
  const { client, edit } = replica();
  edit("cursor");
  const store = client.ephemeralStore;
  const cursor = client.doc.getMap("doc").get("children").get(0).get("children").get(0).getCursor(0).encode();
  const value = { user: { name: "Guest" }, cursor: { focus: cursor, anchor: cursor } };
  for (let i = 0; i < 300; i++) store.set("peer" + i, value);
  assert.equal(Object.keys(store.getAll()).length, 301);
  assert.equal(Object.keys(store.visibleCursors()).length, 12);
  assert(!store.visibleCursors().peer0);
  store.set("peer0", value);
  assert(store.visibleCursors().peer0);
  store.delete("peer0");
  assert(!store.visibleCursors().peer0);
  client.destroy();
}

for (const epoch of [0, 1]) {
  const { client, state, connect, deliver, edit } = replica();
  edit("unsaved");
  assert(client.hasUnsentEdits());
  state.handlers.close({ code: 1006 });
  connect();
  deliver(step1);
  deliver(step2);
  assert(client.hasUnsentEdits());
  state.handlers.close({ code: 1006 });
  connect();
  assert.equal(state.sent.findLast(bytes => bytes[0] === 0 && bytes[1] === 0)[18], 1);
  const reset = new Uint8Array(16);
  reset[epoch * 8 + 7] = 1;
  deliver(frame(3, [...reset, ...baseline]));
  assert.equal(state.resets, 0);
  assert.equal(state.rescue.localMarkdown.trim(), "unsaved");
  client.destroy();
}

{
  const { client, edit, deliver } = replica();
  edit("first");
  const older = vv(client.doc);
  edit("later");
  deliver(frame(5, older));
  assert(client.hasUnsentEdits());
  deliver(frame(5, vv(client.doc)));
  assert(!client.hasUnsentEdits());
  client.destroy();
}

{
  const { client, state, connect, edit, deliver } = replica();
  state.handlers.close({ code: 1006 });
  edit("offline by Alice");
  state.sent.length = 0;
  connect("user:B");
  deliver(step1);
  deliver(step2);
  assert.equal(state.rescue.localMarkdown.trim(), "offline by Alice");
  assert.equal(state.sent.filter(bytes => bytes[0] === 0 && bytes[1] !== 0).length, 0);
  client.destroy();
}

for (const draft of [undefined, "Unsubmitted source"]) {
  const { client, state, connect } = replica(DocCollabClient, draft);
  state.handlers.close({ code: 1006 });
  connect("user:B");
  assert.equal(state.resets, draft ? 0 : 1);
  assert.equal(state.rescue?.localMarkdown, draft);
  client.destroy();
}

for (const code of [1009, 4403]) {
  const { client, state, edit } = replica();
  edit("rejected");
  state.handlers.close({ code, reason: "policy" });
  assert.equal(state.rescue.localMarkdown.trim(), "rejected");
  assert.equal(state.status, "offline");
  assert.equal(client.reconnectTimer, null);
  client.destroy();
}

for (const reset of [true, false]) {
  const draft = "  **Unsubmitted**  \n\n";
  const { client, state, deliver } = replica(DocCollabClient, draft);
  if (reset) deliver(frame(3, [...new Uint8Array(16), ...baseline]));
  else client.rescueDraft();
  assert.equal(state.rescue.localMarkdown, draft);
  assert.equal(state.resets, 0);
  client.destroy();
}
console.log("Recovery, durable vectors, identity, rejected writes and source drafts passed");

// Load the actual legacy client with its original module-relative imports.
{
  const dir = await mkdtemp("/tmp/paraph-legacy-");
  const listener = Bun.listen({ hostname: "127.0.0.1", port: 0, socket: { data() {} } });
  const host = "127.0.0.1:" + listener.port;
  listener.stop();
  const base = "http://" + host;
  const proc = Bun.spawn(["target/debug/paraph", "serve"], {
    env: { ...process.env, PARAPH__SERVER__LISTEN: host, PARAPH__APP__PUBLIC_URL: base,
      PARAPH__DB__URL: "sqlite://" + dir + "/test.db", PARAPH__STORAGE__DATA_DIR: dir,
      PARAPH__AUTH__DEV_OPEN_ACCESS: "true" },
    stdout: "ignore", stderr: "inherit",
  });
  const file = new URL("../web/src/api/.legacy-" + process.pid + ".ts", import.meta.url);
  await writeFile(file, execFileSync("git", ["show", "v0.2.2:web/src/api/client.ts"]), { flag: "wx" });
  try {
    const legacy = await import(file.href);
    for (let i = 0; ; i++) {
      try { if ((await fetch(base + "/api/v1/health")).ok) break; } catch {}
      assert(i < 100 && proc.exitCode === null);
      await Bun.sleep(100);
    }
    const created = await fetch(base + "/api/v1/docs", {
      method: "POST", headers: { origin: base, "content-type": "application/json" },
      body: JSON.stringify({ title: "Legacy", markdown: "original" }),
    });
    assert.equal(created.status, 201);
    const id = (await created.json()).data.id;
    const { client, state, edit } = replica(legacy.DocCollabClient);
    state.handlers.close({ code: 1006 });
    edit("legacy offline copy");
    const url = new URL("ws://" + host + "/api/v1/docs/" + id + "/ws?sync=");
    const socket = new WebSocket(url, { headers: { Origin: "http://" + url.host } });
    socket.binaryType = "arraybuffer";
    // A retained tab can still write as soon as the socket opens. It must never join.
    socket.addEventListener("open", () => socket.send(frame(2, [...new Uint8Array(8), ...client.exportSnapshot()])));
    client.connectWebSocket({ socket, offeredInitialSync: true, attach(handlers) {
      for (const type of ["open", "message", "close"]) socket.addEventListener(type, handlers[type]);
    } });
    await new Promise((resolve, reject) => {
      socket.addEventListener("close", resolve);
      setTimeout(() => reject(Error("legacy close timed out")), 5000).unref();
    });
    assert.equal(state.rescue.errorCode, "ERR_EPOCH_STALE");
    assert.equal(state.rescue.localMarkdown.trim(), "legacy offline copy");
    assert.equal(client.reconnectTimer, null);
    const exported = await fetch(base + "/api/v1/docs/" + id + "/export?format=md");
    assert.equal((await exported.text()).trim(), "original");
    client.destroy();
    console.log("v0.2.2 client rescued its draft and stopped");
  } finally {
    proc.kill("SIGTERM");
    await proc.exited;
    await unlink(file);
    await rm(dir, { recursive: true, force: true });
  }
}
