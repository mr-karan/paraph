#!/usr/bin/env bun
import { join } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";
import {
  allocateFreeTcpPort, assert, cleanup, launchChromiumBrowser, OIDC_CLIENT_ID, OIDC_CLIENT_SECRET,
  scratchDir, startMockOidcProvider, startParaphServer,
} from "./verify-milestone-3.mjs";
import { api, createDocument, selectText, type, waitFor } from "./verify-milestone-5.mjs";

const iterations = Number(process.env.PARAPH_BENCH_ITERATIONS ?? 5);
assert(Number.isInteger(iterations) && iterations >= 1 && iterations <= 6, "Expected PARAPH_BENCH_ITERATIONS between 1 and 6");
const newDoc = '[data-testid="btn-new-doc"]';
const docRow = '[data-testid="doc-row"]';
const paletteInput = ".palette-dialog input";
const paragraphs = Array.from({ length: 24 }, (_, i) =>
  `Section ${i + 1} describes a stage of the release process. The team checks storage, deployment, and recovery before signing off on the next version.`);
const browsers = [];

function installMetrics() {
  performance.setResourceTimingBufferSize(5000);
  const metrics = window.benchMetrics = { wasm: [], longTasks: [] };
  new PerformanceObserver((list) => metrics.longTasks.push(...list.getEntries()))
    .observe({ type: "longtask", buffered: true });
  for (const name of ["instantiate", "instantiateStreaming"]) {
    const instantiate = WebAssembly[name];
    WebAssembly[name] = async function (...args) {
      const start = performance.now();
      const result = await instantiate.apply(this, args);
      metrics.wasm.push({ start, duration: performance.now() - start });
      return result;
    };
  }
}

async function login(server, oidc, name) {
  const browser = await launchChromiumBrowser(name, join(scratchDir, name));
  browsers.push(browser);
  const { session } = browser;
  await session.send("Page.addScriptToEvaluateOnNewDocument", { source: `(${installMetrics})()` });
  oidc.setNextIdentity({ sub: name.toLowerCase(), name, email: `${name.toLowerCase()}@paraph.test`, groups: ["paraph-users"] });
  await session.navigate(server.baseUrl);
  await session.clickSelector('[data-testid="btn-oidc-login"]');
  await session.waitForSelector(newDoc);
  return session;
}

async function press(session, char, code, modifiers = 0) {
  const args = { key: char, code, modifiers, windowsVirtualKeyCode: code.startsWith("Key") ? code.charCodeAt(3) : undefined };
  await session.send("Input.dispatchKeyEvent", { type: "keyDown", ...args });
  await session.send("Input.dispatchKeyEvent", { type: "keyUp", ...args });
}

async function seed(owner, reviewer) {
  const path = await createDocument(owner, paragraphs, [[reviewer, "suggest"]]);
  await api(owner, path, "PATCH", { title: "Release handbook" });
  await owner.evaluate(`(() => {
    const editor = window.__PARAPH_TEST_HOOK__.editor;
    for (const [index, title] of [[0, "Release handbook"], [8, "Operational checklist"], [16, "Recovery checklist"]].reverse()) {
      let position = 0;
      for (let i = 0; i < index; i++) position += editor.state.doc.child(i).nodeSize;
      const { schema, tr } = editor.state;
      editor.view.dispatch(tr.insert(position, schema.nodes.heading.create({ level: index === 0 ? 1 : 2 }, schema.text(title))));
    }
  })()`);
  await waitFor(reviewer, "seeded headings", 'document.querySelectorAll(".ProseMirror h1, .ProseMirror h2").length === 3');
  for (const paragraph of paragraphs.slice(0, 6)) {
    await selectText(reviewer, paragraph, 0, 0);
    await type(reviewer, "Proposed: ");
  }
  await waitFor(owner, "six suggestions", "window.__PARAPH_TEST_HOOK__.getOpenSuggestionCount() === 6");
  for (const paragraph of paragraphs.slice(6, 11)) {
    await selectText(owner, paragraph, 0, paragraph.indexOf(" describes"));
    await press(owner, "m", "KeyM", 3);
    await owner.setInputValue('[data-card-id="draft"] [data-testid="comment-input"]', "Confirm the release checklist with the on-call engineer.");
    await owner.clickSelector('[data-card-id="draft"] button[type="submit"]');
    await waitFor(owner, "comment submitted", '!document.querySelector(\'[data-card-id="draft"]\')');
  }
  await api(owner, `${path}/versions`, "POST", { label: "Release draft" });
  return owner.evaluate("location.href");
}

// This samples completion inside Chromium, independent of the harness's CDP round trips.
async function until(session, predicate) {
  return session.evaluate(`new Promise((resolve, reject) => {
    const deadline = performance.now() + 12000;
    function frame() {
      if (${predicate}) resolve(performance.now());
      else if (performance.now() > deadline) reject(new Error(${JSON.stringify(predicate)}));
      else requestAnimationFrame(frame);
    }
    requestAnimationFrame(frame);
  })`, 13_000);
}

async function click(session, selector) {
  return session.evaluate(`(() => {
    const el = document.querySelector(${JSON.stringify(selector)});
    if (!el || el.disabled) throw new Error("Missing clickable control: " + ${JSON.stringify(selector)});
    const start = performance.now();
    el.click();
    return start;
  })()`);
}

function resourceStats(start, end, includeNavigation) {
  const entries = performance.getEntriesByType("resource").filter(entry =>
    entry.startTime >= start && entry.startTime <= end && new URL(entry.name).origin === location.origin);
  if (includeNavigation) entries.push(...performance.getEntriesByType("navigation"));
  const stats = { requests: entries.length, bytes: 0, js: 0, css: 0, wasm: 0, fonts: 0, api: 0, html: 0 };
  for (const entry of entries) {
    const { pathname } = new URL(entry.name);
    const kind = entry.entryType === "navigation" ? "html" : pathname.startsWith("/api/") ? "api"
      : /\.m?js$/.test(pathname) ? "js" : /\.css$/.test(pathname) ? "css" : /\.wasm$/.test(pathname) ? "wasm"
      : /\.(woff2?|ttf)$/.test(pathname) ? "fonts" : null;
    stats.bytes += entry.transferSize;
    if (kind) stats[kind] += entry.transferSize;
  }
  return stats;
}

const live = `window.__PARAPH_TEST_HOOK__?.isHydrated()
  && document.querySelector('[data-testid="connection-pill"]')?.textContent.trim() === "Live"
  && document.querySelector('[data-testid="wasm-status"]')?.textContent.startsWith("v")
  && document.querySelector(".ProseMirror h1")?.textContent === "Release handbook"`;

function trackHttp(session) {
  const requests = [];
  const errors = [];
  session.ws.addEventListener("message", ({ data }) => {
    const { method, params } = JSON.parse(data);
    if (method === "Network.requestWillBeSent") {
      requests.push(params.wallTime * 1000);
    } else if (method === "Network.responseReceived" && params.response.status >= 400) {
      errors.push({ status: params.response.status, url: params.response.url });
    } else if (method === "Network.loadingFailed" && !params.canceled) {
      errors.push({ error: params.errorText });
    }
  });
  return { requests, errors };
}

async function openDocument(session, url, http) {
  const selector = await session.evaluate(`(() => {
    const row = [...document.querySelectorAll(${JSON.stringify(docRow)})]
      .find(el => el.textContent.includes("Release handbook"));
    if (!row) throw new Error("Seeded document missing from Docs Home");
    if (row.dataset.docSlug !== new URL(${JSON.stringify(url)}).pathname.split("/").at(-1)) throw new Error("Unexpected document row");
    row.dataset.benchDoc = "true";
    return '[data-bench-doc="true"]';
  })()`);
  const start = await click(session, selector);
  const end = await until(session, live);
  const stats = await session.evaluate(`({
    timeOrigin: performance.timeOrigin,
    ms: ${end - start},
    ...(${resourceStats})(${start}, ${end}, false),
    wasmMs: window.benchMetrics.wasm.filter(entry => entry.start >= ${start})
      .reduce((total, entry) => total + entry.duration, 0),
  })`);
  const { timeOrigin, requests: completedRequests, ...metrics } = stats;
  return {
    ...metrics,
    completedRequests,
    requests: http.requests.filter(at => at >= timeOrigin + start && at <= timeOrigin + end).length,
  };
}

async function cdpMetrics(session) {
  const { metrics } = await session.send("Performance.getMetrics");
  return Object.fromEntries(metrics.map(({ name, value }) => [name, value]));
}

function countWasmCalls() {
  const editor = window.__PARAPH_TEST_HOOK__.editor;
  const plugin = editor.state.plugins.find(candidate => candidate.key.startsWith("loro-sync$"));
  const proto = Object.getPrototypeOf(plugin.getState(editor.state).doc);
  const calls = {};
  const methods = ["extractOpenSuggestions", "validateSchema", "summarize", "exportSnapshot"];
  for (const name of methods) {
    const run = proto[name];
    calls[name] = 0;
    proto[name] = function (...args) {
      calls[name]++;
      return run.apply(this, args);
    };
  }
  window.benchMetrics.calls = calls;
}

async function typing(session, mode, char, paragraph) {
  await session.clickSelector(`[data-testid="mode-${mode}"]`);
  await selectText(session, paragraph, paragraph.length, paragraph.length);
  await sleep(600);
  const before = await cdpMetrics(session);
  const start = await session.evaluate(`(() => {
    const metrics = window.benchMetrics;
    for (const name of Object.keys(metrics.calls)) metrics.calls[name] = 0;
    metrics.frameDurations = [];
    return performance.now();
  })()`);
  for (let i = 0; i < 60; i++) {
    await session.evaluate("window.benchMetrics.keyStart = performance.now()");
    await type(session, char);
    await session.evaluate(`new Promise(resolve => requestAnimationFrame(() => {
      window.benchMetrics.frameDurations.push(performance.now() - window.benchMetrics.keyStart);
      resolve();
    }))`);
  }
  const end = await session.evaluate("performance.now()");
  const after = await cdpMetrics(session);
  const calls = await session.evaluate("window.benchMetrics.calls");
  assert(await session.evaluate(`window.__PARAPH_TEST_HOOK__.editor.state.doc.textContent.includes(
    ${JSON.stringify(paragraph + char.repeat(60))})`), `Sixty ${mode} keystrokes did not reach the editor`);
  await sleep(100);
  const browserStats = await session.evaluate(`(() => {
    const metrics = window.benchMetrics;
    const longTasks = metrics.longTasks.filter(entry => entry.startTime >= ${start} && entry.startTime < ${end} && entry.duration > 50);
    return {
      ...(${distribution})(metrics.frameDurations, "keyFrameMs"),
      longTasks: longTasks.length,
      longTaskMs: longTasks.reduce((total, entry) => total + entry.duration, 0),
    };
  })()`);
  return {
    ...browserStats,
    layoutMs: (after.LayoutDuration - before.LayoutDuration) * 1000,
    recalcMs: (after.RecalcStyleDuration - before.RecalcStyleDuration) * 1000,
    layouts: after.LayoutCount - before.LayoutCount,
    recalcs: after.RecalcStyleCount - before.RecalcStyleCount,
    ...calls,
    // Both Rust read helpers validate the schema before walking the document.
    observedSchemaValidationWalks: calls.validateSchema + calls.summarize + calls.extractOpenSuggestions,
    keystrokes: 60,
  };
}

function distribution(values, label) {
  const sorted = [...values].sort((a, b) => a - b);
  const percentile = (p) => sorted[Math.max(0, Math.ceil(p * sorted.length) - 1)];
  return {
    [`${label}Min`]: sorted[0],
    [`${label}P50`]: percentile(0.5),
    [`${label}P95`]: percentile(0.95),
    [`${label}Max`]: sorted.at(-1),
  };
}

async function surfaces(session) {
  let start = await click(session, '.surface-toggle button:last-child');
  const markdownMs = await until(session, 'document.querySelector(".cm-content")?.textContent.includes("Recovery checklist")') - start;
  start = await click(session, '.surface-toggle button:first-child');
  const richMs = await until(session, 'document.activeElement?.classList.contains("ProseMirror")') - start;
  await session.evaluate(`window.addEventListener("keydown", () => {
    window.benchMetrics.paletteStart = performance.now();
  }, { once: true, capture: true })`);
  await press(session, "k", "KeyK", 2);
  const open = await until(session, `document.activeElement?.matches(${JSON.stringify(paletteInput)})`);
  const paletteMs = open - await session.evaluate("window.benchMetrics.paletteStart");
  start = await session.evaluate("performance.now()");
  await type(session, "Release handbook");
  const searchMs = await until(session, `document.querySelector('.palette-results')?.getAttribute("aria-busy") === "false"
    && [...document.querySelectorAll('.palette-dialog [aria-label="Documents"] [role="option"]')]
      .some(el => el.textContent.includes("Release handbook"))`) - start;
  await press(session, "Escape", "Escape");
  await until(session, '!document.querySelector(".palette-dialog")');
  start = await click(session, '[data-testid="open-version-history"]');
  const historyMs = await until(session, `document.querySelector('[data-testid="version-history-drawer"]')`) - start;
  const historyReadyMs = await until(session, '[...document.querySelectorAll(".history-version")].some(el => el.textContent.includes("Release draft"))') - start;
  await press(session, "Escape", "Escape");
  return { markdownMs, richMs, paletteMs, searchMs, historyMs, historyReadyMs };
}

let server;
let oidc;
try {
  process.env.PARAPH__STORAGE__DATA_DIR = join(scratchDir, "storage");
  oidc = await startMockOidcProvider(OIDC_CLIENT_ID, OIDC_CLIENT_SECRET);
  const port = await allocateFreeTcpPort();
  assert(port !== 8080, "Expected an ephemeral port");
  server = await startParaphServer({ port, oidcIssuer: oidc.issuer, dbUrl: `sqlite://${join(scratchDir, "bench.db")}` });
  const owner = await login(server, oidc, "Owner");
  const reviewer = await login(server, oidc, "Reviewer");
  const url = await seed(owner, reviewer);
  await api(owner, "/api/v1/docs", "POST", { title: "Incident retrospective" });
  await api(owner, "/api/v1/docs", "POST", { title: "Design review agenda" });
  const rows = [];
  const http = trackHttp(owner);
  await owner.send("Performance.enable");
  for (let i = 0; i < iterations; i++) {
    await owner.navigate("about:blank");
    await until(owner, 'location.href === "about:blank"');
    await owner.send("Network.clearBrowserCache");
    await owner.send("Storage.clearDataForOrigin", { origin: server.baseUrl, storageTypes: "indexeddb" });
    await owner.navigate(server.baseUrl);
    const homeInteractive = await until(owner, `location.origin === ${JSON.stringify(server.baseUrl)}
      && !document.querySelector(${JSON.stringify(newDoc)})?.disabled && document.querySelector(${JSON.stringify(newDoc)})`);
    await until(owner, 'performance.getEntriesByName("first-contentful-paint").length > 0');
    await until(owner, `document.querySelector(${JSON.stringify(docRow)}) && document.fonts.status === "loaded"`);
    const home = await owner.evaluate(`({
      interactiveMs: ${homeInteractive},
      ttfbMs: performance.getEntriesByType("navigation")[0].responseStart,
      fcpMs: performance.getEntriesByName("first-contentful-paint")[0].startTime,
      ...(${resourceStats})(0, performance.now(), true),
    })`);
    const cold = await openDocument(owner, url, http);
    await click(owner, '[data-testid="nav-docs-home"]');
    await until(owner, `[...document.querySelectorAll(${JSON.stringify(docRow)})].some(el => el.textContent.includes("Release handbook"))`);
    const warm = await openDocument(owner, url, http);
    await until(owner, 'document.querySelectorAll("[data-testid=presence-cluster] .avatar").length >= 2'
      + ' && new Set([...document.querySelectorAll(".comment-highlight[data-comment-id]")].map(el => el.dataset.commentId)).size === 5'
      + ` && window.__PARAPH_TEST_HOOK__.getOpenSuggestionCount() === ${6 + i}`);
    await owner.evaluate(`(${countWasmCalls})()`);
    const editing = await typing(owner, "editing", "x", paragraphs[11 + i % 6]);
    const suggesting = await typing(owner, "suggesting", "y", paragraphs[18 + i % 6]);
    await until(owner, `window.__PARAPH_TEST_HOOK__.getOpenSuggestionCount() === ${7 + i}`);
    await waitFor(reviewer, "both typing bursts synchronized", `window.__PARAPH_TEST_HOOK__.editor.state.doc.textContent.includes(
      ${JSON.stringify(paragraphs[11 + i % 6] + "x".repeat(60))})
      && window.__PARAPH_TEST_HOOK__.editor.state.doc.textContent.includes(
        ${JSON.stringify(paragraphs[18 + i % 6] + "y".repeat(60))})`);
    await owner.clickSelector('[data-testid="mode-editing"]');
    const switches = await surfaces(owner);
    assert(http.errors.length === 0, `HTTP errors: ${JSON.stringify(http.errors)}`);
    const row = { home, cold, warm, editing, suggesting, switches };
    rows.push(row);
    console.log(JSON.stringify({ iteration: i + 1, ...row }));
  }
  for (const browser of browsers) browser.session.assertZeroErrors();
  const summary = {};
  for (const [phase, data] of Object.entries(rows[0])) {
    summary[phase] = Object.fromEntries(Object.keys(data).map((key) => [
      key, distribution(rows.map(row => row[phase][key]), ""),
    ]));
  }
  console.log(JSON.stringify({ iterations, errors: 0, summary }, null, 2));
} finally {
  oidc?.server.close();
  await Promise.allSettled([...browsers.map(browser => browser.shutdown()), server?.stopGraceful()]);
  cleanup();
}
