#!/usr/bin/env bun
import { execFileSync } from "node:child_process";
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";
import {
  allocateFreeTcpPort, assert, cleanup, launchChromiumBrowser, OIDC_CLIENT_ID, OIDC_CLIENT_SECRET,
  pollUntil, scratchDir, startMockOidcProvider, startParaphServer,
} from "./verify-milestone-3.mjs";
import { api, clickButton, createDocument, key, selectText, type, waitFor } from "./verify-milestone-5.mjs";

const history = '[data-testid="version-history-drawer"]';
const review = '[data-testid="review-sign-off-panel"]';
const rescue = '[data-testid="offline-rescue-banner"]';
const status = '[data-testid="review-status-pill"]';
const openHistory = '[data-testid="open-version-history"]';
const database = join(scratchDir, "original.db");
const dataDir = join(scratchDir, "original-data");
const dbUrl = `sqlite://${database}`;
const browsers = [];
const servers = [];
const previews = process.env.PARAPH_REVIEW_PREVIEW_DIR || join(scratchDir, "previews");

Object.assign(process.env, {
  PARAPH__SERVER__IDLE_UNLOAD_SECS: "1",
  PARAPH__CRDT__COMPACT_OP_THRESHOLD: "1",
  PARAPH__CRDT__SHALLOW_THRESHOLD_BYTES: "128",
  PARAPH__STORAGE__DATA_DIR: dataDir,
});

async function start(dbUrl, oidcIssuer) {
  const port = await allocateFreeTcpPort();
  assert(port !== 8080, "Expected an ephemeral port");
  const server = await startParaphServer({ dbUrl, oidcIssuer, port });
  servers.push(server);
  return server;
}

async function login(server, oidc, sub, name) {
  const browser = await launchChromiumBrowser(name, join(scratchDir, sub));
  browsers.push(browser);
  oidc.setNextIdentity({ sub, name, email: `${sub}@paraph.test`, groups: ["paraph-users"] });
  const { session } = browser;
  await session.navigate(server.baseUrl);
  await session.clickSelector('[data-testid="btn-oidc-login"]');
  await session.waitForSelector('[data-testid="btn-new-doc"]');
  return session;
}

async function capture(session, name) {
  mkdirSync(previews, { recursive: true });
  const { data } = await session.send("Page.captureScreenshot", { format: "png" });
  writeFileSync(join(previews, name), Buffer.from(data, "base64"));
}

async function hasText(session, selector, text) {
  await waitFor(session, `${selector} contains "${text}"`,
    `document.querySelector(${JSON.stringify(selector)})?.textContent.includes(${JSON.stringify(text)})`);
}

async function hasStatus(session, text) {
  await waitFor(session, text,
    `document.querySelector(${JSON.stringify(status)})?.getAttribute("aria-label") === ${JSON.stringify(text)}`);
}

async function hasProse(session, text) {
  await waitFor(session, `editor contains "${text}"`,
    `window.__PARAPH_TEST_HOOK__?.editor.state.doc.textContent.includes(${JSON.stringify(text)})`);
}

async function replace(session, before, after) {
  await selectText(session, before);
  await type(session, after);
}

async function offline(session, value) {
  await session.evaluate(`window.__PARAPH_TEST_HOOK__.setOffline(${value})`);
}

function snapshotEpoch(path) {
  const docId = path.split("/").at(-1);
  assert(/^[0-9a-f-]{36}$/.test(docId), "Expected a document UUID");
  return Number(execFileSync("sqlite3", [
    "-cmd", ".timeout 3000", database, `SELECT snapshot_epoch FROM doc_snapshots WHERE doc_id = '${docId}'`,
  ], { encoding: "utf8" }).trim());
}

function archive(args, url, storage) {
  execFileSync("target/debug/paraph", args, {
    timeout: 20_000,
    env: { ...process.env, PARAPH__DB__URL: url, PARAPH__STORAGE__DATA_DIR: storage },
    stdio: "inherit",
  });
}

let oidc;
try {
  oidc = await startMockOidcProvider(OIDC_CLIENT_ID, OIDC_CLIENT_SECRET);
  const server = await start(dbUrl, oidc.issuer);
  const owner = await login(server, oidc, "maya", "Maya Lin");
  const alice = await login(server, oidc, "alice", "Alice Park");
  const bob = await login(server, oidc, "bob", "Bob Chen");
  const baseline = "Paraph stores events in an embedded database.";
  const alternative = "Rejected alternative: maintain an external queue.";
  const path = await createDocument(owner, [baseline, alternative], [[alice, "edit"], [bob, "comment"]]);
  await api(owner, path, "PATCH", { title: "RFC-012: Storage engine for event history" });

  console.log("[1/4] Named version, author-colored diff, and live forward restore");
  await owner.clickSelector(openHistory);
  await owner.setInputValue(`${history} [aria-label="Version name"]`, "Draft RFC v1");
  await clickButton(owner, history, "Save");
  await hasText(owner, `${history} .history-version.selected`, "Draft RFC v1");
  const named = (await api(owner, `${path}/versions`)).find(version => version.label === "Draft RFC v1");
  assert(named?.kind === "manual", "Manual version was not saved");
  await clickButton(owner, history, "Back to editor");
  await replace(owner, "an embedded database", "an embedded database (SQLite with a write-ahead log)");
  await hasProse(alice, "SQLite with a write-ahead log");
  await alice.evaluate(`(() => {
    const { view } = window.__PARAPH_TEST_HOOK__.editor;
    const last = view.state.doc.lastChild;
    view.dispatch(view.state.tr.delete(view.state.doc.content.size - last.nodeSize, view.state.doc.content.size));
  })()`);
  await waitFor(owner, "Alice's deletion", `!window.__PARAPH_TEST_HOOK__.editor.state.doc.textContent.includes(${JSON.stringify(alternative)})`);

  await owner.clickSelector(openHistory);
  await waitFor(owner, "named timeline entry", `[...document.querySelectorAll(".history-version")].some(el => el.textContent.includes("Draft RFC v1"))`);
  await owner.evaluate(`[...document.querySelectorAll(".history-version")].find(el => el.textContent.includes("Draft RFC v1")).click()`);
  await owner.waitForSelector(`${history} [data-testid="author-diff"]`);
  const renderedDiff = await owner.evaluate(`[...document.querySelectorAll(".history-diff-mark")].map(el => ({
    op: el.tagName, author: el.dataset.author, text: el.textContent,
  }))`);
  assert(renderedDiff.some(part => part.op === "INS" && part.author === "Maya Lin" && part.text.includes("SQLite")),
    `Maya's insertion was missing from the diff: ${JSON.stringify(renderedDiff)}`);
  await hasText(owner, `[data-testid="author-diff"] del[data-author="Alice Park"]`, alternative);
  const authors = await owner.evaluate(`["ins[data-author='Maya Lin']", "del[data-author='Alice Park']"].map(selector => {
    const el = document.querySelector(selector);
    return { color: getComputedStyle(el).color, line: getComputedStyle(el).textDecorationLine };
  })`);
  assert(authors[0].color !== authors[1].color && authors[0].line === "underline" && authors[1].line === "line-through",
    `Expected distinct author colors and diff styles, got ${JSON.stringify(authors)}`);
  await capture(owner, "history-drawer-light.png");

  await owner.send("Emulation.setDeviceMetricsOverride", { width: 390, height: 844, deviceScaleFactor: 1, mobile: true });
  const layout = await owner.evaluate(`(() => ({
    width: innerWidth, height: innerHeight,
    overflow: [...document.querySelectorAll(".history-dialog, .history-canvas, .history-timeline, .history-header")]
      .map(el => el.scrollWidth - el.clientWidth),
  }))()`);
  assert(layout.width === 390 && layout.height === 844 && layout.overflow.every(width => width <= 0),
    `Mobile history overflow: ${JSON.stringify(layout)}`);
  await capture(owner, "history-mobile.png");
  await owner.send("Emulation.clearDeviceMetricsOverride");

  const peer = await alice.evaluate("window.__PARAPH_TEST_HOOK__.getPeerId()");
  await clickButton(owner, history, "Restore this version");
  await clickButton(owner, history, "Confirm restore");
  await hasProse(alice, alternative);
  await hasProse(alice, baseline);
  assert(await alice.evaluate(`window.__PARAPH_TEST_HOOK__.getPeerId() === ${JSON.stringify(peer)}
    && window.__PARAPH_TEST_HOOK__.getConnectionStatus() === "connected"
    && !window.__PARAPH_TEST_HOOK__.editor.state.doc.textContent.includes("SQLite")`), "The live peer did not stay connected on the restored content");
  assert((await api(owner, `${path}/versions`)).some(version => version.kind === "restore"), "Missing restore version");

  // Restore is a server update. The second peer's own changes stay undoable after it.
  await offline(alice, true);
  await replace(alice, "an embedded", "a local");
  await hasProse(alice, "a local database");
  const unloadAllowed = 'window.dispatchEvent(new Event("beforeunload", { cancelable: true }))';
  assert(!await alice.evaluate(unloadAllowed), "Unsent edits did not block reload");
  await alice.evaluate(`window.confirm = () => { window.leavePrompted = true; return false; }`);
  await alice.clickSelector('[data-testid="nav-docs-home"]');
  assert(await alice.evaluate("window.leavePrompted && location.pathname.startsWith('/d/')"),
    "Leaving with unsent edits must ask first");
  await alice.evaluate("delete window.confirm");
  await offline(alice, false);
  await alice.waitForEditorLive();
  await hasProse(owner, "a local database");
  await waitFor(alice, "durable acknowledgement allows reload", unloadAllowed);
  await key(alice, "z", 2);
  await hasProse(owner, baseline);

  console.log("[2/4] Reviewer nominations, two approvals, and the +1 edit diff");
  await owner.clickSelector(status);
  await hasText(owner, ".signoff-candidates", "Bob Chen");
  for (const name of ["Alice Park", "Bob Chen"]) {
    assert(await owner.evaluate(`(() => {
      const label = [...document.querySelectorAll(".signoff-candidates label")].find(el => el.textContent.includes(${JSON.stringify(name)}));
      if (!label) return false;
      label.querySelector("input").click();
      return true;
    })()`), `Could not nominate ${name}`);
  }
  await clickButton(owner, review, "Request review");
  await hasStatus(owner, "In review 0/2");
  await clickButton(owner, review, "Close review");
  for (const [reviewer, expected] of [[alice, "In review 1/2"], [bob, "Approved 2/2"]]) {
    await hasText(reviewer, ".signoff-banner", "Your review is requested");
    await clickButton(reviewer, ".signoff-banner", "Review document");
    await reviewer.setInputValue("#signoff-note", "Ready for the next release.");
    if (reviewer === alice) {
      await alice.evaluate(`(() => {
        const request = window.fetch;
        window.fetch = (url, init) => {
          if (!String(url).endsWith("/approvals") || init?.method !== "POST") return request(url, init);
          window.fetch = request;
          return new Promise(resolve => { window.releaseApproval = () => resolve(request(url, init)); });
        };
      })()`);
      await clickButton(alice, review, "Approve");
      await waitFor(alice, "approval held", "!!window.releaseApproval");
      await replace(owner, "embedded database", "shared database");
      await hasProse(alice, "shared database");
      alice.expectedConflict = "/approvals";
      await alice.evaluate("window.releaseApproval()");
      await hasText(alice, review, "Review it again");
      await hasText(alice, `${review} [data-testid="author-diff"] ins`, "shared");
      const unchanged = await api(owner, `${path}/approvals`);
      assert(unchanged.reviewers.every(item => item.status === "pending"), "Stale approval was recorded");
      await replace(owner, "shared database", "embedded database");
      await hasProse(alice, "embedded database");
    }
    await clickButton(reviewer, review, "Approve");
    await hasStatus(owner, expected);
    await clickButton(reviewer, review, "Close review");
  }
  await replace(owner, "embedded database", "embedded SQLite database");
  await hasStatus(owner, "Approved (outdated · +1 edit)");
  await owner.clickSelector('[data-testid="toggle-theme"]');
  await owner.clickSelector(status);
  await clickButton(owner, review, "Diff since approval");
  await hasText(owner, `${review} [data-testid="author-diff"] ins`, "SQLite");
  await capture(owner, "review-panel-dark.png");
  await hasProse(alice, "SQLite");
  await replace(alice, "SQLite", "PostgreSQL");
  await hasText(owner, `${review} [data-testid="author-diff"] ins`, "PostgreSQL");
  await replace(alice, "PostgreSQL", "SQLite");
  await hasText(owner, `${review} [data-testid="author-diff"] ins`, "SQLite");
  await clickButton(owner, review, "Close review");

  await owner.evaluate(`(() => {
    const fetchBefore = window.fetch;
    window.approvalReads = 0;
    window.fetch = (url, options) => {
      if (String(url).endsWith("/approvals") && (!options?.method || options.method === "GET")) window.approvalReads++;
      return fetchBefore(url, options);
    };
  })()`);
  for (const [before, after] of [["external", "durable"], ["durable", "local"], ["local", "internal"]]) {
    await replace(owner, before, after);
    await sleep(120);
  }
  assert(await owner.evaluate("window.approvalReads") === 0, "Typing triggered approval requests before the debounce expired");
  await hasStatus(owner, "Approved (outdated · +2 edits)");
  assert(await owner.evaluate("window.approvalReads") === 1, "One typing burst should trigger one approval refresh");
  for (const width of [1440, 1000, 800]) {
    await owner.send("Emulation.setDeviceMetricsOverride", { width, height: 900, deviceScaleFactor: 1, mobile: false });
    await pollUntil(`review status clear of the header actions at ${width}px`, () => owner.evaluate(`(() => {
      const pill = document.querySelector(${JSON.stringify(status)}).getBoundingClientRect();
      return pill.right <= document.querySelector(".editor-header .header-right").getBoundingClientRect().left;
    })()`));
  }
  await owner.send("Emulation.clearDeviceMetricsOverride");

  console.log("[3/4] Idle shallow compaction, clean FullReset, and dirty rescue");
  const recoveryPath = await createDocument(owner, ["Compaction baseline."], [[alice, "edit"]]);
  const cleanPeer = await alice.evaluate("window.__PARAPH_TEST_HOOK__.getPeerId()");
  await offline(alice, true);
  const epoch = snapshotEpoch(recoveryPath);
  await replace(owner, "Compaction baseline.", "Server text written before shallow compaction.");
  await offline(owner, true);
  await replace(owner, "Server text written before shallow compaction.", "My offline draft survived compaction.");
  await owner.clickSelector('[data-testid="mode-suggesting"]');
  await replace(owner, "draft", "proposal");
  await waitFor(owner, "one pending offline suggestion", "window.__PARAPH_TEST_HOOK__.getOpenSuggestionCount() === 1");
  await pollUntil("shallow snapshot epoch advances after both tabs disconnect", () => snapshotEpoch(recoveryPath) > epoch);
  await offline(alice, false);
  await alice.waitForEditorLive();
  await hasProse(alice, "Server text written before shallow compaction.");
  assert(await alice.evaluate(`window.__PARAPH_TEST_HOOK__.getPeerId() !== ${JSON.stringify(cleanPeer)}
    && window.__PARAPH_TEST_HOOK__.isEditable() && !window.__PARAPH_TEST_HOOK__.getSyncError()`), "Clean peer did not rebind to the FullReset snapshot");
  await offline(owner, false);
  await hasText(owner, rescue, "history was compacted");
  assert(await owner.evaluate(`!window.__PARAPH_TEST_HOOK__.isEditable()
    && window.__PARAPH_TEST_HOOK__.getSyncError().code === "ERR_EPOCH_STALE"`), "Dirty peer was not frozen on ERR_EPOCH_STALE");
  await owner.send("Browser.grantPermissions", { origin: server.baseUrl, permissions: ["clipboardReadWrite", "clipboardSanitizedWrite"] });
  await clickButton(owner, rescue, "Copy Markdown diff");
  await hasText(owner, rescue, "Copied");
  const rescuedLine = "My offline {~~draft~>proposal~~} survived compaction.";
  const clipboard = await owner.evaluate("navigator.clipboard.readText()");
  assert(clipboard.startsWith("--- server\n+++ local\n@@ -1,1 +1,1 @@\n")
    && clipboard.includes("-Server text written before shallow compaction.")
    && clipboard.includes(`+${rescuedLine}`), `Clipboard did not contain the offline suggestion in a unified diff: ${clipboard}`);
  await clickButton(owner, rescue, "Save my offline edits as a new doc");
  await waitFor(owner, "the rescue copy opens", `!document.querySelector(${JSON.stringify(rescue)})
    && window.__PARAPH_TEST_HOOK__?.editor.state.doc.textContent.includes(${JSON.stringify(rescuedLine)})`);
  await owner.waitForEditorLive();
  await hasProse(alice, "Server text written before shallow compaction.");

  await offline(alice, true);
  await replace(alice, "Server text written before shallow compaction.", "Discard this offline change.");
  const { user: aliceUser } = await api(alice, "/api/v1/auth/me");
  await api(owner, `${recoveryPath}/members/${aliceUser.id}`, "PATCH", { role: "view" });
  await offline(alice, false);
  await hasText(alice, rescue, "permission to edit changed");
  await alice.evaluate(`setTimeout(() => {
    [...document.querySelectorAll(${JSON.stringify(`${rescue} button`)})]
      .find(el => el.textContent.trim() === "Discard local edits & reload").click();
  }, 0)`);
  await pollUntil("discard confirmation opens", async () => {
    try {
      await alice.send("Page.handleJavaScriptDialog", { accept: true });
      return true;
    } catch (error) {
      if (!error.message.includes("No dialog is showing")) throw error;
      return false;
    }
  });
  await alice.waitForEditorLive();
  await hasProse(alice, "Server text written before shallow compaction.");
  assert(await alice.evaluate(`!document.querySelector(${JSON.stringify(rescue)})
    && !window.__PARAPH_TEST_HOOK__.isEditable()`), "Discard did not return the reviewer to the read-only server head");

  console.log("[4/4] Backup and restore into a new SQLite database");
  const versions = await api(owner, `${path}/versions`);
  const approvals = await api(owner, `${path}/approvals`);
  const document = await api(owner, path);
  const detail = await api(owner, `${path}/versions/${named.id}`);
  const backup = join(scratchDir, "backup.tar.zst");
  archive(["backup", "--out", backup], dbUrl, dataDir);
  const restoredUrl = `sqlite://${join(scratchDir, "restored.db")}`;
  const restoredDataDir = join(scratchDir, "restored-data");
  archive(["restore", "--in", backup, "--confirm-empty-target"], restoredUrl, restoredDataDir);
  process.env.PARAPH__STORAGE__DATA_DIR = restoredDataDir;
  const restored = await start(restoredUrl, oidc.issuer);
  await owner.navigate(`${restored.baseUrl}/d/${document.slug}`);
  await owner.waitForEditorLive();
  await hasProse(owner, "embedded SQLite database");
  for (const [suffix, expected] of [["/versions", versions], ["/approvals", approvals], [`/versions/${named.id}`, detail]]) {
    assert(JSON.stringify(await api(owner, path + suffix)) === JSON.stringify(expected), `Restored ${suffix} differs from original`);
  }

  for (const { session } of browsers) session.assertZeroErrors();
  console.log("PASS: Milestone 8 verified with zero console and page errors.");
} catch (error) {
  console.error("FAIL:", error instanceof Error ? error.stack : error);
  process.exitCode = 1;
} finally {
  oidc?.server.close();
  await Promise.allSettled([
    ...browsers.map(browser => browser.shutdown()),
    ...servers.map(server => server.stopGraceful()),
  ]);
  cleanup();
}
