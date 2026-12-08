#!/usr/bin/env bun
// Startup latency harness: time from navigation to a usable page over an emulated
// high-latency link, against a real Paraph server in demo mode.
//
//   bun scripts/perf-startup.mjs --bin target/release/paraph [--rtt 300] [--runs 7]
//
// It starts the server with a fresh demo database, puts a TCP proxy in front of it
// that delays every chunk by half the RTT in each direction (so HTTP and the
// WebSocket both pay the link), signs in one demo guest, then measures:
//   doc:  navigation to /d/queue-rfc until the editor shows "Live" with seeded text
//   home: navigation to / until the seeded RFC appears in the document list
// for a warm cache (assets cached, the repeat-visit case) and a cold cache.
// It prints one JSON line per sample and a summary with median and range per case,
// plus request and error counts so a "faster" run that skipped work shows up.

import { spawn } from "node:child_process";
import { createHash } from "node:crypto";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import net from "node:net";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import tls from "node:tls";

const arg = (name, fallback) => {
  const i = process.argv.indexOf(`--${name}`);
  return i > 0 ? process.argv[i + 1] : fallback;
};
const BIN = resolve(arg("bin", "target/release/paraph"));
const RTT = Number(arg("rtt", "300"));
// A browser far from the origin opens connections to a nearby CDN edge, and the edge
// reaches the origin over pooled connections. So a new connection costs a short local
// handshake, while every request and WebSocket message pays the full RTT.
const CONNECT_MS = Number(arg("connect-ms", "40"));
const RUNS = Number(arg("runs", "7"));
const CASES = arg("cases", "doc-warm,home-warm,doc-cold").split(",");
const WATERFALL = process.argv.includes("--waterfall");
// By default the browser talks HTTP/2 over TLS to a local Caddy, the stand-in for a
// nearby CDN edge, and Caddy reaches the server through the latency proxy over pooled
// HTTP/1.1, the stand-in for the long haul to the origin. --http1 skips Caddy, which
// leaves the browser's six-connections-per-host limit in the path.
const HTTP1 = process.argv.includes("--http1");
const CADDY = arg("caddy", process.env.CADDY || "caddy");
const sleep = (ms) => new Promise((r) => setTimeout(r, ms));

async function freePort() {
  return new Promise((res) => {
    const s = net.createServer().listen(0, "127.0.0.1", () => {
      const { port } = s.address();
      s.close(() => res(port));
    });
  });
}

// Each chunk is released half an RTT after it arrives, in order, per direction.
// A new connection first pays CONNECT_MS, the handshake with a nearby edge.
function startLatencyProxy(listenPort, targetPort, rtt) {
  const half = rtt / 2;
  const pipeDelayed = (from, to, startAt) => {
    let releaseAt = startAt;
    from.on("data", (chunk) => {
      releaseAt = Math.max(releaseAt, Date.now() + half);
      const wait = releaseAt - Date.now();
      setTimeout(() => { if (!to.destroyed) to.write(chunk); }, wait);
    });
    from.on("end", () => setTimeout(() => to.end(), Math.max(0, releaseAt - Date.now())));
    from.on("error", () => to.destroy());
  };
  const server = net.createServer((client) => {
    const upstream = net.connect(targetPort, "127.0.0.1");
    const ready = Date.now() + CONNECT_MS;
    pipeDelayed(client, upstream, ready);
    pipeDelayed(upstream, client, ready);
    upstream.on("error", () => client.destroy());
    client.on("error", () => upstream.destroy());
  });
  return new Promise((res) => server.listen(listenPort, "127.0.0.1", () => res(server)));
}

async function startServer(port, publicUrl) {
  const dataDir = mkdtempSync(join(tmpdir(), "paraph-perf-"));
  const proc = spawn(BIN, ["serve"], {
    env: {
      ...process.env,
      PARAPH__SERVER__LISTEN: `127.0.0.1:${port}`,
      // The browser reaches the server through the proxy, so that is its public origin.
      PARAPH__APP__PUBLIC_URL: publicUrl,
      PARAPH__DB__URL: `sqlite://${dataDir}/paraph.db?mode=rwc`,
      PARAPH__DEMO__ENABLED: "true",
      RUST_LOG: "warn",
    },
    stdio: ["ignore", "ignore", "pipe"],
  });
  for (let i = 0; i < 200; i++) {
    try {
      const r = await fetch(`http://127.0.0.1:${port}/api/v1/health`);
      if (r.ok) return { proc, dataDir };
    } catch {}
    await sleep(100);
  }
  throw new Error("server did not become healthy");
}

// Records the moment each readiness condition first holds, from navigation start.
const PROBE = `
(() => {
  const mark = (k) => { if (window[k] === undefined) window[k] = performance.now(); };
  const check = () => {
    const live = [...document.querySelectorAll('.badge, [class*="status"]')].some((e) => /^\\s*Live\\s*$/.test(e.textContent || ''));
    const body = document.querySelector('.ProseMirror');
    if (live && body && body.textContent.includes('Hold the morning digest')) mark('__tDoc');
    if (location.pathname === '/' && [...document.querySelectorAll('a, td, li, div')].some((e) => e.children.length === 0 && e.textContent.trim() === 'RFC: One digest per depot')) mark('__tHome');
  };
  new MutationObserver(check).observe(document, { subtree: true, childList: true, characterData: true, attributes: true });
  document.addEventListener('DOMContentLoaded', check);
})();`;

async function measure(session, url, key, cold) {
  if (cold) await session.send("Network.clearBrowserCache");
  let requests = 0;
  let failed = 0;
  const onEvent = (msg) => {
    if (process.env.DEBUG_WS && msg.method && msg.method.startsWith("Network.webSocket")) console.error("WS", msg.method, JSON.stringify(msg.params).slice(0, 300));
    if (msg.method === "Network.requestWillBeSent" || msg.method === "Network.webSocketCreated") requests += 1;
    if (msg.method === "Network.responseReceived" && msg.params.response.status >= 400) {
      failed += 1;
      if (process.env.DEBUG_FAIL) console.error("FAIL", url, msg.params.response.status, msg.params.response.url);
    }
    if (msg.method === "Network.loadingFailed" && !msg.params.canceled) {
      failed += 1;
      if (process.env.DEBUG_FAIL) console.error("FAIL", url, msg.params.errorText, msg.params.type, msg.params.requestId);
    }
  };
  session.eventListeners.push(onEvent);
  await session.navigate(url);
  let t;
  for (let i = 0; i < 600 && t === undefined; i++) {
    await sleep(50);
    t = await session.evaluate(`window.${key}`).catch(() => undefined);
  }
  session.eventListeners.pop();
  if (WATERFALL) {
    const rows = await session.evaluate(`JSON.stringify(performance.getEntriesByType("resource").map((e) => [Math.round(e.startTime), Math.round(e.responseEnd), e.initiatorType, e.name.replace(location.origin, ""), e.transferSize]))`);
    console.error(`waterfall ${url} live=${t === undefined ? null : Math.round(t)}`);
    for (const [s0, e0, kind, name, bytes] of JSON.parse(rows)) console.error(`  ${String(s0).padStart(5)} -> ${String(e0).padStart(5)}  ${kind.padEnd(14)} ${String(bytes).padStart(8)}B ${name}`);
  }
  return { ms: t === undefined ? null : Math.round(t), requests, failed };
}

async function startEdge(edgePort, upstreamPort, dir) {
  const config = join(dir, "Caddyfile");
  writeFileSync(config, `{
  admin off
  auto_https disable_redirects
  skip_install_trust
  storage file_system ${dir}/caddy
}
https://127.0.0.1:${edgePort} {
  tls internal
  reverse_proxy 127.0.0.1:${upstreamPort}
}
`);
  const proc = spawn(CADDY, ["run", "--config", config, "--adapter", "caddyfile"], {
    env: { ...process.env, XDG_DATA_HOME: dir, XDG_CONFIG_HOME: dir, HOME: dir },
    stdio: ["ignore", "ignore", "pipe"],
  });
  let log = "";
  proc.stderr.on("data", (c) => { log += c; });
  for (let i = 0; i < 100; i++) {
    if (await new Promise((res) => { const s = net.connect(edgePort, "127.0.0.1", () => { s.end(); res(true); }); s.on("error", () => res(false)); })) return proc;
    await sleep(100);
  }
  throw new Error("caddy did not start: " + log.slice(-500));
}

// The SHA-256 of the edge certificate's public key, so Chrome can trust it with
// --ignore-certificate-errors-spki-list. Unlike ignoring errors, a trusted
// certificate keeps Chrome's HTTP cache working, which the warm cases depend on.
function edgeKeyPin(port) {
  return new Promise((res, rej) => {
    const sock = tls.connect({ host: "127.0.0.1", port, rejectUnauthorized: false }, () => {
      const spki = sock.getPeerX509Certificate().publicKey.export({ type: "spki", format: "der" });
      sock.end();
      res(createHash("sha256").update(spki).digest("base64"));
    });
    sock.on("error", rej);
  });
}

// A small CDP client for one page target, enough for navigate, evaluate and events.
async function launchBrowser(profileDir, extraArgs) {
  const proc = spawn(process.env.CHROMIUM || "chromium", [
    "--headless=new", "--disable-gpu", "--no-sandbox", "--no-first-run", "--no-default-browser-check",
    "--disable-extensions", "--disable-sync", "--disable-background-networking", "--disable-dev-shm-usage",
    "--window-size=1440,900", "--remote-debugging-port=0", `--user-data-dir=${profileDir}`, ...extraArgs, "about:blank",
  ], { stdio: ["ignore", "ignore", "pipe"] });
  let stderr = "";
  const browserWs = await new Promise((res, rej) => {
    proc.stderr.on("data", (c) => {
      stderr += c;
      const m = stderr.match(/DevTools listening on (ws:\/\/\S+)/);
      if (m) res(m[1]);
    });
    proc.on("exit", () => rej(new Error("chromium exited: " + stderr.slice(-400))));
  });
  const devtools = new URL(browserWs);
  let target;
  for (let i = 0; i < 50 && !target; i++) {
    const list = await (await fetch(`http://${devtools.host}/json/list`)).json();
    target = list.find((t) => t.type === "page" && t.webSocketDebuggerUrl);
    if (!target) await sleep(100);
  }
  const ws = new WebSocket(target.webSocketDebuggerUrl);
  await new Promise((res, rej) => { ws.onopen = res; ws.onerror = rej; });
  let nextId = 1;
  const pending = new Map();
  const session = {
    ws,
    eventListeners: [],
    send(method, params = {}) {
      const id = nextId++;
      ws.send(JSON.stringify({ id, method, params }));
      return new Promise((res, rej) => pending.set(id, { res, rej }));
    },
    navigate(url) { return session.send("Page.navigate", { url }); },
    async evaluate(expression) {
      const r = await session.send("Runtime.evaluate", { expression, awaitPromise: true, returnByValue: true });
      if (r.exceptionDetails) throw new Error(r.exceptionDetails.text);
      return r.result?.value;
    },
  };
  ws.addEventListener("message", (ev) => {
    const msg = JSON.parse(ev.data);
    if (msg.id && pending.has(msg.id)) {
      const { res, rej } = pending.get(msg.id);
      pending.delete(msg.id);
      msg.error ? rej(new Error(msg.error.message)) : res(msg.result);
    } else if (msg.method) for (const fn of session.eventListeners) fn(msg);
  });
  return { session, shutdown: async () => { ws.close(); proc.kill("SIGTERM"); } };
}

const median = (xs) => { const s = [...xs].sort((a, b) => a - b); return s[Math.floor(s.length / 2)]; };

const serverPort = await freePort();
const proxyPort = await freePort();
const edgePort = await freePort();
const base = HTTP1 ? `http://127.0.0.1:${proxyPort}` : `https://127.0.0.1:${edgePort}`;
const { proc, dataDir } = await startServer(serverPort, base);
const proxy = await startLatencyProxy(proxyPort, serverPort, RTT);
const edge = HTTP1 ? null : await startEdge(edgePort, proxyPort, dataDir);
const pin = HTTP1 ? null : await edgeKeyPin(edgePort);
const browser = await launchBrowser(join(dataDir, "chrome"), pin ? [`--ignore-certificate-errors-spki-list=${pin}`] : []);
const session = browser.session;
await session.send("Page.enable");
await session.send("Network.enable");
await session.send("Page.addScriptToEvaluateOnNewDocument", { source: PROBE });

const results = {};
let errors = 0;
try {
  await session.navigate(base + "/");
  for (let i = 0; i < 200; i++) {
    await sleep(100);
    if (await session.evaluate(`!!document.querySelector('button') && [...document.querySelectorAll('button')].some(b=>/Enter demo/.test(b.textContent))`).catch(() => false)) break;
  }
  await session.evaluate(`[...document.querySelectorAll('button')].find(b=>/Enter demo/.test(b.textContent)).click()`);
  await sleep(RTT * 4 + 500);
  // Warm the asset cache and the server once before timing.
  await measure(session, base + "/d/queue-rfc", "__tDoc", false);
  await measure(session, base + "/", "__tHome", false);

  // Warm cases first, cold cases after: a cold case clears the HTTP cache, which
  // would turn the next "warm" sample of another page into a partly cold one.
  const ordered = [...CASES.filter((c) => !c.endsWith("-cold")), ...CASES.filter((c) => c.endsWith("-cold"))];
  for (const c of ordered) for (let run = 0; run < RUNS; run++) {
    {
      const [page, cache] = c.split("-");
      const url = page === "doc" ? base + "/d/queue-rfc" : base + "/";
      const r = await measure(session, url, page === "doc" ? "__tDoc" : "__tHome", cache === "cold");
      if (r.ms === null) errors += 1;
      errors += r.failed;
      console.log(JSON.stringify({ case: c, run, rtt: RTT, ...r }));
      (results[c] ||= []).push(r);
    }
  }
} finally {
  await browser.shutdown();
  proxy.close();
  edge?.kill("SIGTERM");
  proc.kill("SIGTERM");
  rmSync(dataDir, { recursive: true, force: true });
}

const summary = {};
for (const [c, rs] of Object.entries(results)) {
  const ms = rs.map((r) => r.ms).filter((x) => x !== null);
  summary[c] = { median_ms: median(ms), min_ms: Math.min(...ms), max_ms: Math.max(...ms), samples: ms.length, requests_median: median(rs.map((r) => r.requests)), failed: rs.reduce((a, r) => a + r.failed, 0) };
}
console.log(JSON.stringify({ summary, rtt: RTT, connect_ms: CONNECT_MS, edge: HTTP1 ? "none" : "h2", runs: RUNS, errors, bin: BIN }));
process.exit(errors ? 1 : 0);
