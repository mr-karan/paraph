#!/usr/bin/env bun
// just web-build && mbx build --release --bin paraph
// bun scripts/load-demo.mjs --users 1000 --cpus 2,3 [--ramp 60 --hold 180 --typing 5]
// --url http://127.0.0.1:PORT targets an existing disposable demo. Only specify
// --forwarded if this client is a configured trusted proxy for that server.
// Use --room SLUG for one room, --hotspot to type in one paragraph per room.
// Open/edit/lag arrays are p50/p95/p99. Traffic counts WebSocket payloads
// during the hold. Only self-started Linux servers report CPU and peak RSS.
import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdtemp, readFile, rm } from "node:fs/promises";
import { createServer } from "node:net";
import { loadavg, tmpdir } from "node:os";
import { join } from "node:path";
import { parseArgs } from "node:util";
import init, { EphemeralStoreWasm, LoroDoc, LoroText } from "../packages/loro-prosemirror/src/wasm/paraph-core/paraph_core.js";

const string = { type: "string" };
const { values } = parseArgs({ options: {
  users: string, ramp: string, hold: string, typing: string, cpus: string,
  url: string, forwarded: { type: "boolean" }, room: string, hotspot: { type: "boolean" },
} });
const users = Number(values.users ?? 1000);
const ramp = Number(values.ramp ?? 60);
const hold = Number(values.hold ?? 180);
const typing = Number(values.typing ?? 5);
assert(Number.isFinite(ramp) && Number.isFinite(hold));
assert(Number.isSafeInteger(users) && users > 0 && ramp >= 0 && hold > 0 && typing >= 0 && typing <= 100);
await init({ module_or_path: await readFile(new URL("../packages/loro-prosemirror/src/wasm/paraph-core/paraph_core_bg.wasm", import.meta.url)) });
const now = () => performance.now();
// Deterministic spread independent of the repeating ten-visitor room pattern.
const rank = i => (i * 0.61803398875) % 1;
const typingIds = new Set(Array.from({ length: users }, (_, i) => i)
  .sort((a, b) => rank(a) - rank(b)).slice(0, Math.round(users * typing / 100)));
const rooms = new Map();
const peers = [];
const opened = [], latencies = [], lag = [];
let base, server, dir, docs, stopping = false;
let signInFailures = 0, socketFailures = 0, bytes = 0, presenceBytes = 0;

async function startServer() {
  const listener = createServer();
  await new Promise(resolve => listener.listen(0, "127.0.0.1", resolve));
  const { port } = listener.address();
  await new Promise(resolve => listener.close(resolve));
  assert.notEqual(port, 8080);
  const host = "127.0.0.1:" + port;
  base = "http://" + host;
  dir = await mkdtemp(join(tmpdir(), "paraph-load-"));
  const command = [process.env.BENCH_SERVER_BIN ?? "target/release/paraph", "serve"];
  if (values.cpus) command.unshift("taskset", "-c", values.cpus);
  server = Bun.spawn(command, {
    env: { PATH: process.env.PATH, RUST_LOG: "warn", PARAPH__SERVER__LISTEN: host,
      PARAPH__APP__PUBLIC_URL: base, PARAPH__DB__URL: "sqlite://" + join(dir, "demo.db"),
      PARAPH__STORAGE__DATA_DIR: join(dir, "data"), PARAPH__DEMO__ENABLED: "true",
      PARAPH__SERVER__TRUSTED_PROXIES: "127.0.0.1/32" },
    stdout: "ignore", stderr: "inherit",
  });
  for (let i = 0; i < 150 && server.exitCode === null; i++) {
    if (await fetch(base + "/api/v1/health").then(r => r.ok).catch(() => false)) return;
    await Bun.sleep(100);
  }
  throw Error("Server failed to start");
}

async function stats() {
  if (!server) return {};
  const stat = (await readFile("/proc/" + server.pid + "/stat", "utf8")).split(" ");
  const status = await readFile("/proc/" + server.pid + "/status", "utf8");
  return { ticks: +stat[13] + +stat[14], peakMiB: Math.round(+status.match(/VmHWM:\s+(\d+)/)[1] / 1024) };
}

function* textNodes(node) {
  if (node instanceof LoroText) {
    if (node.length > 1) yield node;
    return;
  }
  const children = node.get("children");
  for (let i = 0; i < children?.length; i++) yield* textNodes(children.get(i));
}

function move(peer) {
  const { auth, ws, presence, room } = peer;
  const cursor = room.cursors[peer.pos++ % room.cursors.length];
  presence.set(auth.ephemeralKey, {
    user: { id: auth.actorKey, name: auth.displayName, colorIndex: auth.colorIndex, avatarUrl: null },
    role: auth.role, mode: "editing", cursor: { anchor: cursor, focus: cursor }, activeThreadId: null,
  });
  ws.send(Buffer.concat([Buffer.from([1, 0]), presence.encode(auth.ephemeralKey)]));
}

function receive(peer, update, local = false) {
  const edit = peer.room.edits.get(Bun.hash(update));
  assert(edit && !peer.seen[edit.index], "unexpected or duplicate edit");
  peer.seen[edit.index] = 1;
  peer.received++;
  if (!local) {
    latencies.push(now() - edit.sent);
  }
}

function type(peer) {
  const { doc, text, auth, room } = peer;
  const before = doc.oplogVersion();
  text.insert(text.length, "x");
  doc.commit();
  const update = doc.exportUpdates(before);
  before.free();
  const frame = Buffer.alloc(18 + update.length);
  frame[1] = 4;
  frame.writeBigUInt64BE(BigInt(auth.snapshotEpoch), 2);
  frame.writeBigUInt64BE(BigInt(auth.restoreEpoch), 10);
  frame.set(update, 18);
  room.edits.set(Bun.hash(update), { sent: now(), index: room.edits.size });
  receive(peer, update, true);
  peer.ws.send(frame);
  move(peer);
}

async function visit(i) {
  const headers = { Origin: base };
  if (server || values.forwarded) headers["X-Forwarded-For"] = `198.18.${i >> 8}.${i & 255}`;
  try {
    const login = await fetch(base + "/api/v1/auth/guest", { method: "POST", headers, signal: AbortSignal.timeout(15000) });
    await login.arrayBuffer();
    assert(login.ok, "sign-in " + login.status);
    headers.Cookie = login.headers.getSetCookie().map(s => s.split(";")[0]).join("; ");
    assert(headers.Cookie);
  } catch (err) {
    if (!signInFailures++) console.error(err.message);
    return;
  }
  try {
    const list = await fetch(base + "/api/v1/docs", { headers, signal: AbortSignal.timeout(15000) });
    const { data } = await list.json();
    assert(list.ok && data.items.length, "list " + list.status);
    docs ??= data.items.filter(d => d.effectiveRole === "edit" || d.effectiveRole === "owner");
    assert(docs.length, "no editable documents");
    // Treat the first two editable documents as hot. Round-robin the rest,
    // even when their count shares a factor with the ten-visitor pattern.
    const index = i % 10 < 7 || docs.length <= 2
      ? i % Math.min(2, docs.length)
      : 2 + (3 * Math.floor(i / 10) + i % 10) % (docs.length - 2);
    const doc = values.room ? docs.find(d => d.slug === values.room) : docs[index];
    assert(doc, "unknown room");
    const room = rooms.get(doc.id) ?? { slug: doc.slug, edits: new Map(), peers: [] };
    rooms.set(doc.id, room);
    const start = now();
    const ws = new WebSocket(base.replace(/^http/, "ws") + "/api/v1/docs/" + doc.id + "/ws?schema=2&sync=", { headers });
    const peer = { ws, room, pos: i, received: 0, presence: new EphemeralStoreWasm(30000) };
    peers.push(peer);
    ws.binaryType = "arraybuffer";
    await new Promise((resolve, reject) => {
      const timeout = setTimeout(() => { reject(Error("open timeout")); ws.close(); }, 15000);
      ws.onclose = e => {
        clearTimeout(timeout);
        if (stopping) return;
        const error = Error("socket closed " + e.code + " " + e.reason);
        if (!peer.ready) reject(error);
        else if (!socketFailures++) console.error(error.message, room.slug, peer.doc ? "writer" : "reader");
      };
      ws.onmessage = ({ data }) => {
        const frame = new Uint8Array(data);
        bytes += frame.length;
        if (frame[0] === 1) presenceBytes += frame.length;
        if (frame[0] === 2) peer.auth = JSON.parse(new TextDecoder().decode(frame.subarray(2)));
        if (frame[0] !== 0) return;
        if (frame[1] === 2) return receive(peer, frame.subarray(10));
        if (frame[1] !== 1 && frame[1] !== 3) return;
        const replica = new LoroDoc();
        replica.import(frame.subarray(frame[1] === 1 ? 10 : 18));
        if (peer.ready) {
          peer.finalHash = replica.frontiersHash();
          replica.free();
          return;
        }
        opened.push(now() - start);
        room.initial ??= replica.frontiersHash();
        assert.equal(replica.frontiersHash(), room.initial);
        if (!room.cursors) {
          room.expected = new LoroDoc();
          room.expected.import(frame.subarray(frame[1] === 1 ? 10 : 18));
          room.initialVersion = room.expected.oplogVersion();
          const text = textNodes(replica.getMap("doc")).next().value;
          room.cursors = Array.from({ length: Math.min(16, text.length) }, (_, n) => text.getCursor(n).encode());
        }
        if (typingIds.has(i)) {
          peer.doc = replica;
          // Spread writers through the document. --hotspot makes them
          // contend for the same insertion point in the first paragraph.
          const texts = [...textNodes(replica.getMap("doc"))];
          peer.text = texts[values.hotspot ? 0 : i % texts.length];
        } else replica.free();
        room.peers.push(peer);
        peer.ready = true;
        move(peer);
        clearTimeout(timeout);
        resolve();
      };
    });
  } catch (err) {
    if (!socketFailures++) console.error(err.message);
  }
}

function percentiles(samples) {
  samples = new Float64Array(samples).sort();
  return [0.5, 0.95, 0.99].map(q => +samples[Math.ceil(q * samples.length) - 1]?.toFixed(2));
}

try {
  if (values.url) base = new URL(values.url).origin;
  else await startServer();
  const load = loadavg();
  console.log({ base, users, ramp, hold, typing, hotspot: !!values.hotspot, load });
  const start = now();
  const visits = [];
  for (let i = 0; i < users; i++) {
    await Bun.sleep(Math.max(0, start + ramp * 1000 * i / users - now()));
    visits.push(visit(i));
  }
  await Promise.all(visits);
  const ready = peers.filter(p => p.ready);
  const writers = ready.filter(p => p.doc);
  console.log("holding", ready.length, "writers", writers.length, [...rooms.values()].map(r => [r.slug, r.peers.length]));
  const before = await stats();
  const cpu = process.cpuUsage();
  bytes = presenceBytes = 0;
  const begin = now();
  for (const [i, peer] of ready.entries()) {
    peer.seen = new Uint8Array(Math.ceil(hold * 2 + 1) * writers.length);
    peer.next = begin + (peer.doc ? 500 : 10000) * i / ready.length;
    peer.moves = 0;
  }
  // Two keystrokes/s per writer. Readers move their selection in short bursts
  // every ten seconds at the editor's 50 ms throttle. Stagger both across peers.
  let previous = begin;
  while (now() - begin < hold * 1000) {
    const t = now();
    lag.push(Math.max(0, t - previous - 10));
    previous = t;
    for (const p of ready) {
      if (p.next > t || p.ws.readyState !== WebSocket.OPEN) continue;
      if (p.doc) {
        type(p);
        p.next += 500;
      } else {
        move(p);
        p.next += ++p.moves % 4 ? 50 : 9850;
      }
    }
    await Bun.sleep(10);
  }
  const elapsed = (now() - begin) / 1000;
  const usage = process.cpuUsage(cpu);
  const after = await stats();
  // Drain in-flight edits before requesting the final snapshot on a different socket.
  const deadline = now() + 15000;
  while (now() < deadline && ready.some(p => p.received !== p.room.edits.size)) await Bun.sleep(50);
  const sent = [...rooms.values()].reduce((sum, r) => sum + r.edits.size, 0);
  console.log(JSON.stringify({ users, load, signInFailures, socketFailures, opened: opened.length, writers: writers.length,
    edits: sent, plannedEdits: Math.round(writers.length * hold * 2),
    openMs: percentiles(opened), editMs: percentiles(latencies), clientLagMs: percentiles(lag),
    bytesPerSec: Math.round(bytes / elapsed), presencePerSec: Math.round(presenceBytes / elapsed),
    peakMiB: after.peakMiB, serverCPU: server ? Math.round((after.ticks - before.ticks) * 100 / elapsed / Number(execFileSync("getconf", ["CLK_TCK"]))) : null,
    clientCPU: Math.round((usage.user + usage.system) / elapsed / 10000) }));
  // Every socket verifies every update exactly once. Writers append concurrently
  // from their initial snapshot. Merge each writer's complete delta once outside
  // the timed loop so duplicate WASM imports cannot throttle the load generator.
  for (const room of rooms.values()) room.peers[0]?.ws.send(new Uint8Array(20));
  const syncDeadline = now() + 10000;
  while (now() < syncDeadline && ready.some(p => !p.room.peers[0].finalHash)) await Bun.sleep(50);
  for (const peer of ready) assert.equal(peer.received, peer.room.edits.size);
  for (const room of rooms.values()) {
    if (!room.peers.length) continue;
    for (const peer of room.peers) {
      if (peer.doc) room.expected.import(peer.doc.exportUpdates(room.initialVersion));
    }
    assert.equal(room.expected.frontiersHash(), room.peers[0].finalHash);
  }
  console.log("Converged", ready.length);
  assert.equal(signInFailures + socketFailures, 0, "not all sessions connected and stayed online");
} finally {
  stopping = true;
  for (const peer of peers) peer.ws.close();
  if (server) { server.kill(); await server.exited; }
  if (dir) await rm(dir, { recursive: true, force: true });
}
