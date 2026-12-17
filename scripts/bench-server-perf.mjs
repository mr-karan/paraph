import assert from "node:assert/strict";
import { mkdtemp, readdir, readFile, rm } from "node:fs/promises";
import { createServer } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { randomUUID } from "node:crypto";

const listen = createServer();
await new Promise(resolve => listen.listen(0, "127.0.0.1", resolve));
const port = listen.address().port;
await new Promise(resolve => listen.close(resolve));
assert.notEqual(port, 8080);
const host = "127.0.0.1:" + port;
const base = "http://" + host;
const dir = await mkdtemp(join(tmpdir(), "paraph-bench-"));
const email = "bench@paraph.test";
const password = randomUUID();
let server;
let cookie = "";
const samples = new Map();
function record(name, value) {
  if (!samples.has(name)) samples.set(name, []);
  samples.get(name).push(value);
}

async function request(path, headers = {}, body) {
  const start = performance.now();
  const res = await fetch(base + path, {
    method: body ? "POST" : "GET",
    headers: { cookie, origin: base, "content-type": "application/json", "accept-encoding": "identity", ...headers },
    body: JSON.stringify(body), decompress: false, signal: AbortSignal.timeout(10000),
  });
  const ttfb = performance.now() - start;
  const bytes = Buffer.from(await res.arrayBuffer());
  const elapsed = performance.now() - start;
  assert(res.ok || res.status === 304, path + " " + res.status + " " + bytes.toString().slice(0, 200));
  return { res, bytes, ttfb, elapsed };
}

async function sync(id) {
  const start = performance.now();
  const ws = new WebSocket("ws://" + host + "/api/v1/docs/" + id + "/ws?schema=2", { headers: { Cookie: cookie, Origin: base } });
  ws.binaryType = "arraybuffer";
  try {
    await new Promise((resolve, reject) => {
      const timer = setTimeout(() => reject(Error("sync timeout")), 10000);
      ws.onopen = () => ws.send(new Uint8Array(20)); // Step 1, zero epochs, empty version vector.
      ws.onmessage = ({ data }) => {
        const frame = new Uint8Array(data);
        if (frame[0] === 0 && frame[1] === 1 && frame.length > 10) {
          clearTimeout(timer);
          resolve();
        }
      };
      ws.onclose = ({ code }) => { clearTimeout(timer); reject(Error("sync closed " + code)); };
      ws.onerror = () => { clearTimeout(timer); reject(Error("sync failed")); };
    });
    return performance.now() - start;
  } finally {
    ws.close();
  }
}

try {
  server = Bun.spawn([process.env.BENCH_SERVER_BIN ?? "target/debug/paraph", "serve"], {
    env: { ...process.env, PARAPH__SERVER__LISTEN: host, PARAPH__APP__PUBLIC_URL: base,
      PARAPH__DB__URL: "sqlite://" + join(dir, "bench.db"), PARAPH__STORAGE__DATA_DIR: join(dir, "data"),
      PARAPH__AUTH__DEV_OPEN_ACCESS: "false", PARAPH__AUTH__LOCAL_ADMIN_EMAIL: email, PARAPH__AUTH__LOCAL_ADMIN_PASSWORD: password },
    stdout: "ignore", stderr: "inherit",
  });
  for (let i = 0; ; i++) {
    try {
      const { bytes } = await request("/api/v1/health");
      assert.equal(JSON.parse(bytes).data.status, "ok");
      break;
    } catch (error) {
      if (i >= 100 || server.exitCode !== null) throw error;
      await Bun.sleep(100);
    }
  }
  const login = await request("/api/v1/auth/local/login", {}, { email, password });
  cookie = login.res.headers.getSetCookie().map(s => s.split(";")[0]).join("; ");
  assert(cookie);
  const docs = [];
  for (let i = 0; i < 7; i++) {
    docs.push(JSON.parse((await request("/api/v1/docs", {}, { title: "Bench " + i })).bytes).data);
  }
  const paths = ["/"];
  for (const ext of ["js", "css", "wasm", "woff2"]) {
    const folder = ext === "woff2" ? "fonts" : "assets";
    const file = (await readdir("web/dist/" + folder)).sort().find(f => f.endsWith("." + ext));
    assert(file, ext);
    paths.push("/" + folder + "/" + file);
  }
  for (const path of paths) {
    const expected = await readFile("web/dist" + (path === "/" ? "/index.html" : path));
    for (const encoding of ["identity", "zstd"]) {
      const headers = { "accept-encoding": encoding };
      let length;
      for (let i = 0; i < 21; i++) {
        const { res, bytes, ttfb } = await request(path, headers);
        assert(res.headers.has("content-security-policy"));
        const compressed = res.headers.get("content-encoding") === "zstd";
        assert.deepEqual(compressed ? Buffer.from(Bun.zstdDecompressSync(bytes)) : bytes, expected);
        length = bytes.length;
        if (i) record(path + " " + encoding + " TTFB", ttfb);
        const tag = res.headers.get("etag");
        if (tag) {
          const hit = await request(path, { ...headers, "if-none-match": tag });
          assert.equal(hit.res.status, 304);
          assert.equal(hit.bytes.length, 0);
          assert.equal(hit.res.headers.get("etag"), tag);
          assert.equal(hit.res.headers.get("cache-control"), res.headers.get("cache-control"));
          assert.equal(hit.res.headers.get("content-security-policy"), res.headers.get("content-security-policy"));
          if (i) record(path + " " + encoding + " 304", hit.elapsed);
        } else assert(process.env.BENCH_BASELINE, "missing ETag");
        if (!process.env.BENCH_BASELINE && path.endsWith(".wasm") && encoding === "zstd") assert(compressed);
      }
      console.log(path, encoding, length, "bytes");
    }
  }
  if (!process.env.BENCH_BASELINE) {
    const wasm = paths.find(p => p.endsWith(".wasm"));
    const identity = await request(wasm, { "accept-encoding": "gzip, zstd;q=0" });
    assert.equal(identity.res.headers.get("content-encoding"), null);
    assert.equal(identity.res.headers.get("cache-control"), "public, max-age=31536000, immutable");
    const variant = await request(wasm, { "accept-encoding": "zstd", "if-none-match": identity.res.headers.get("etag") });
    assert.equal(variant.res.status, 200);
    assert.notEqual(variant.res.headers.get("etag"), identity.res.headers.get("etag"));
    assert.equal(variant.res.headers.get("vary"), "Accept-Encoding");
    const spa = await request("/d/bench");
    assert.equal(spa.res.headers.get("cache-control"), "no-cache");
    const weak = await request("/", { "if-none-match": "W/" + spa.res.headers.get("etag") });
    assert.equal(weak.res.status, 304);
  }
  const doc = docs[0];
  for (const suffix of ["auth/me", "docs", "docs/" + doc.slug, ...["comments", "approvals", "versions"].map(s => "docs/" + doc.id + "/" + s)]) {
    for (let i = 0; i < 21; i++) {
      const result = await request("/api/v1/" + suffix);
      const { data } = JSON.parse(result.bytes);
      assert(data != null);
      if (suffix.endsWith("/approvals")) assert.deepEqual(data.reviewers, []);
      if (suffix.endsWith("/comments")) assert.deepEqual(data.comments, []);
      if (suffix.endsWith("/versions")) assert(Array.isArray(data));
      if (suffix === "auth/me") assert.equal(data.user.email, email);
      if (suffix === "docs") assert.equal(data.total, docs.length);
      if (suffix.endsWith(doc.slug)) assert.equal(data.id, doc.id);
      if (i) record(suffix, result.elapsed);
    }
  }
  // The approvals endpoint can load the first room. Use untouched documents here.
  for (const doc of docs.slice(1)) {
    record("cold room sync", await sync(doc.id));
    record("warm room sync", await sync(doc.id));
  }
  console.log("operation | p50 | p95 | max (ms)");
  for (const [key, values] of samples) {
    values.sort((a,b) => a-b);
    console.log(key, ...[0.5, 0.95, 1].map(q => values[Math.ceil(q * values.length)-1].toFixed(3)));
  }
} finally {
  if (server) {
    server.kill();
    await server.exited;
  }
  await rm(dir, { recursive: true, force: true });
}
