#!/usr/bin/env bun
import { mkdtempSync, rmSync } from "node:fs";
import { join } from "node:path";
import { allocateFreeTcpPort, assert, cleanup, launchChromiumBrowser, startParaphServer } from "./verify-milestone-3.mjs";
import { api, key, screenshot, selectText, type, waitFor } from "./verify-milestone-5.mjs";

// Axum has no public route iterator. Walk the server's route registrations and
// send each write through the live middleware, including routes merged from modules.
async function verifyWriteRoutes(baseUrl, full = false) {
  const allowed = new Set([
    "POST folders", "PATCH folders/{id}", "DELETE folders/{id}",
    "POST auth/guest", "POST auth/logout", "POST docs", "PATCH docs/{id_or_slug}",
    "DELETE docs/{id_or_slug}", "POST docs/{id}/restore", "POST docs/{id}/import-markdown",
    "POST docs/{id}/suggestions/resolve", "POST docs/{id}/review-request", "POST docs/{id}/approvals", "POST docs/{id}/comments",
    "POST docs/{id}/comments/{comment_id}/messages", "PATCH docs/{id}/comments/{comment_id}/messages/{message_id}",
    "DELETE docs/{id}/comments/{comment_id}/messages/{message_id}", "POST docs/{id}/comments/{comment_id}/resolve",
    "POST docs/{id}/comments/{comment_id}/reopen", "PATCH docs/{id}/comments/{comment_id}/anchor",
    "POST docs/{id}/versions", "POST docs/{id}/versions/{ver_id}/restore",
    "POST notifications/{id}/read", "POST notifications/read-all",
  ]);
  let checked = 0;
  for await (const file of new Bun.Glob("crates/paraph-server/src/**/*.rs").scan(".")) {
    const source = await Bun.file(file).text();
    assert(!/\.\s*(?:nest|nest_service|route_service)\s*\(/.test(source),
      `Unsupported router registration in ${file}; extend the demo route verifier`);
    const paths = new Map([...source.matchAll(/\bconst\s+(\w+):\s*&str\s*=\s*"([^"]+)";/g)]
      .map(([, name, path]) => [name, path]));
    for (const declaration of source.split(".route(").slice(1)) {
      let depth = 1;
      let end = 0;
      for (; end < declaration.length && depth; end++) {
        if (declaration[end] === "(") depth++;
        if (declaration[end] === ")") depth--;
      }
      const route = declaration.slice(0, end - 1).match(/^\s*(?:"([^"]+)"|(\w+))\s*,([\s\S]+)/);
      const path = route?.[1] ?? paths.get(route?.[2]);
      assert(path && !depth, `Unrecognized route registration in ${file}`);
      const handlers = route[3];
      const methods = [...handlers.matchAll(/\b(get|post|patch|delete|put|head|options|trace|connect)\(/g)];
      assert(methods.length, `Unrecognized method registration for ${path}`);
      for (const [, verb] of methods) {
        if (["get", "head", "options"].includes(verb)) continue;
        const method = verb.toUpperCase();
        const key = method + " " + path.replace("/api/v1/", "");
        const url = path.replace(/\{[^}]+\}/g, "00000000-0000-0000-0000-000000000001");
        const res = await fetch(baseUrl + url, { method });
        const body = await res.text();
        const restricted = res.status === 403 && body.includes('"DEMO_RESTRICTED"');
        const writable = allowed.delete(key);
        if (full && writable) {
          assert(res.status === 507 && JSON.parse(body).error.code === "DEMO_FULL", key);
        }
        assert(restricted !== writable, `${method} ${path}: ${res.status} ${body}`);
        checked++;
      }
    }
  }
  assert(!allowed.size, `Expected routes missing: ${[...allowed]}`);
  console.log(`PASS: verified demo policy for ${checked} registered write routes.`);
}

async function captureThemes(page, name) {
  if (!process.env.PARAPH_DEMO_SCREENSHOTS) return;
  await page.send("Emulation.setDeviceMetricsOverride", { width: 1440, height: 1200, deviceScaleFactor: 1, mobile: false });
  const toggle = '[data-testid="toggle-theme"]';
  for (const theme of ["light", "dark"]) {
    if (await page.evaluate("document.documentElement.dataset.theme") !== theme) {
      await page.clickSelector(toggle);
    }
    await page.waitForSelector(`html[data-theme="${theme}"]`);
    if (name === "backlinks") await page.waitForSelector(".mermaid-preview > svg");
    await page.evaluate(`Promise.allSettled(document.getAnimations()
      .filter(a => a.effect?.getTiming().iterations !== Infinity).map(a => a.finished))`);
    await screenshot(page, "PARAPH_DEMO_SCREENSHOTS", `${name}-${theme}`);
  }
  await page.clickSelector(toggle);
  await page.send("Emulation.clearDeviceMetricsOverride");
}

async function verifyDocumentList(page) {
  const runbook = '[data-doc-slug="oncall-runbook"]';
  const search = '[data-testid="docs-search-input"]';
  const status = 'select[aria-label="Status"]';
  const tag = 'select[aria-label="Tag"]';
  const ready = '[role="tabpanel"][aria-busy="false"]';
  const noResults = `${ready} .docs-no-results`;
  const capture = async name => {
    if (!process.env.PARAPH_LIST_SCREENSHOTS) return;
    await page.evaluate("document.fonts.ready.then(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))))");
    await screenshot(page, "PARAPH_LIST_SCREENSHOTS", name);
  };
  async function resize(width) {
    await page.send("Emulation.setDeviceMetricsOverride", {
      width, height: width < 600 ? 930 : 900, deviceScaleFactor: 1, mobile: width < 600,
    });
    await waitFor(page, `document list fits ${width}px`, `innerWidth === ${width} &&
      [document.documentElement, document.querySelector(".home-wrap"), ...document.querySelectorAll(".doc-row")].every(el =>
        el.scrollWidth <= el.clientWidth)`);
  }

  await page.waitForSelector(`${ready} ${runbook}`);
  assert(await page.evaluate(`[...document.querySelectorAll('[role="tablist"] [role="tab"]')]
    .map(tab => tab.textContent.trim()).join("|") === "All|Personal|Fernway|Paraph docs|Trash"`), "Space tabs or order changed");
  await page.waitForSelector('[data-doc-slug="checkout-metrics"]');
  assert(!await page.evaluate(`Boolean(document.querySelector('[data-doc-slug="checkout-metrics"] .doc-col-status'))`),
    "A plain draft should have no status");
  for (const [slug, label] of [["jobs-rfc", "6 suggestions"], ["incident-review", "In review 2 suggestions"],
    ["oncall-runbook", "Approved"], ["spring-launch", "Approval outdated"]]) {
    await waitFor(page, `${slug} shows ${label}`,
      `[...document.querySelectorAll('[data-doc-slug="${slug}"] .doc-col-status span')].map(el => el.textContent.trim()).join(" ") === "${label}"`);
  }
  await page.evaluate('document.querySelector("#space-all").focus()');
  await key(page, "ArrowRight");
  await page.waitForSelector('#space-personal[aria-selected="true"]:focus');
  await page.waitForSelector(noResults);
  await key(page, "ArrowRight");
  await page.waitForSelector(`${ready} ${runbook}`);
  assert(await page.evaluate(`document.activeElement.getAttribute("aria-selected") === "true"
    && document.activeElement.textContent.trim() === "Fernway" && !document.querySelector(".folder-space")`),
    "Expected the team tab without a repeated heading");
  await key(page, "ArrowRight");
  await page.waitForSelector(`${ready} [data-doc-slug="self-hosting"]`);
  await page.clickSelector("#space-all");
  await page.waitForSelector(`${ready} .folder-space`);
  await page.evaluate("document.activeElement.blur()");
  await page.send("Input.dispatchMouseEvent", { type: "mouseMoved", x: 1, y: 1 });
  await resize(1440);
  await capture("desktop-light");
  await page.clickSelector('[data-testid="toggle-theme"]');
  await capture("desktop-dark");
  await page.clickSelector('[data-testid="toggle-theme"]');

  const visible = `(() => {
    const row = document.querySelector('${runbook}');
    return getComputedStyle(row.querySelector(".list-actions")).opacity === "1"
      && getComputedStyle(row.querySelector("time")).opacity === "0";
  })()`;
  assert(await page.evaluate(`getComputedStyle(document.querySelector('${runbook} .list-actions')).opacity === "0"
    && getComputedStyle(document.querySelector('${runbook} time')).opacity === "1"`), "Expected only time at rest");
  const point = await page.evaluate(`(() => {
    const rect = document.querySelector('${runbook}').getBoundingClientRect();
    return { x: rect.left + 50, y: rect.top + 20 };
  })()`);
  await page.send("Input.dispatchMouseEvent", { type: "mouseMoved", ...point });
  await waitFor(page, "hover replaces time with actions", visible);
  await capture("actions");
  await page.send("Input.dispatchMouseEvent", { type: "mouseMoved", x: 1, y: 1 });
  await page.evaluate(`document.querySelector('${runbook} .doc-row-title').focus()`);
  await waitFor(page, "keyboard focus replaces time with actions", visible);
  await key(page, "Tab");
  await page.waitForSelector(`${runbook} [aria-label="Move to folder"]:focus`);
  await key(page, "Tab");
  await page.send("Input.dispatchKeyEvent", { type: "keyDown", key: "Enter", windowsVirtualKeyCode: 13, text: "\r" });
  await page.send("Input.dispatchKeyEvent", { type: "keyUp", key: "Enter", windowsVirtualKeyCode: 13 });
  await page.waitForSelector(`${runbook} .doc-rename-input:focus`);
  await key(page, "Escape");
  await page.waitForSelector(`${runbook} button.doc-row-title`);
  await page.evaluate("document.activeElement.blur()");

  for (const width of [1024, 768, 360, 390]) {
    await resize(width);
    await capture(`list-${width}-light`);
  }
  await page.clickSelector('[data-testid="toggle-theme"]');
  await capture("list-390-dark");
  await page.clickSelector('[data-testid="toggle-theme"]');
  await page.clickSelector(`${runbook} .list-more`);
  await page.waitForSelector('[role="menu"] [data-testid="btn-doc-tags"]');
  assert(await page.evaluate(`[document.querySelector('${runbook} .list-more'), ...document.querySelectorAll('[role="menuitem"]')]
    .every(el => el.getBoundingClientRect().width >= 44 && el.getBoundingClientRect().height >= 44)
    && !document.querySelector('[data-testid="btn-doc-trash"]')`), "Phone targets or guest actions are incorrect");
  await capture("phone-menu");
  await page.clickSelector('[role="menu"] [data-testid="btn-doc-tags"]');
  await page.waitForSelector('[data-testid="doc-tags-input"]');
  await key(page, "Escape");
  await page.waitForSelector(`${runbook} .list-more:focus`);
  await page.send("Emulation.clearDeviceMetricsOverride");

  await key(page, "/");
  await page.waitForSelector(`${search}:focus`);
  await page.setInputValue(search, "receipt");
  await page.setSelectValue(status, "approved");
  await page.setSelectValue(tag, "runbook");
  await waitFor(page, "combined prose, tag and status filters", `
    document.querySelectorAll('${ready} .doc-row').length === 1 &&
    document.querySelector('${runbook} .doc-row-sub')?.textContent.includes("receipt")`);
  await capture("search");
  await page.setSelectValue(tag, "metrics");
  await page.waitForSelector(noResults);
  assert(await page.evaluate(`document.querySelector('${noResults}').textContent.includes("No documents")
    && !document.querySelector('[data-testid="btn-empty-new-doc"]')`), "A filter miss should show No documents");
  await capture("no-results");
  await page.setSelectValue(tag, "runbook");
  await page.waitForSelector(`${ready} ${runbook}`);
  await page.setSelectValue(status, "draft");
  await page.waitForSelector(noResults);
  await page.setSelectValue(status, "approved");
  await page.waitForSelector(`${ready} ${runbook}`);
  await page.setInputValue(search, "nonexistent");
  await page.waitForSelector(noResults);
  await page.clickSelector('[data-testid="btn-clear-filters"]');
  await waitFor(page, "clear all filters", `document.querySelectorAll('${ready} .doc-row').length === 11`);
}

async function verifyGuestWorkspace(page, base) {
  const seed = {
    "Engineering": ["oncall-runbook", "incident-review", "jobs-rfc"],
    "Launches": ["spring-launch", "checkout-metrics", "weekly-notes"],
  };
  for (const [name, docs] of Object.entries(seed)) {
    const toggle = `[...document.querySelectorAll(".folder-toggle")].find(el => el.querySelector(".folder-name").textContent.trim() === ${JSON.stringify(name)})`;
    await waitFor(page, name, toggle + '?.getAttribute("aria-expanded") === "true"');
    assert(await page.evaluate(toggle + '.querySelector(".folder-count").textContent.trim()') === String(docs.length),
      `Incorrect document count for ${name}`);
    await page.evaluate(toggle + ".click()");
    for (const slug of Object.values(seed).flat()) {
      const row = `document.querySelector('[data-doc-slug="${slug}"]')`;
      await waitFor(page, slug, docs.includes(slug) ? `!${row}` : `!!${row}`);
    }
    await page.evaluate(toggle + ".click()");
  }
  await verifyDocumentList(page);
  await captureThemes(page, "documents");
  const submit = "dialog[open] .btn-primary:enabled";
  for (const action of ["Rename folder", "Move folder", "Delete folder"]) {
    await page.clickSelector(`.folder-row [aria-label="${action}"]`);
    if (action === "Rename folder") await page.setInputValue("dialog input", "New name");
    await page.clickSelector(submit);
    await waitFor(page, action, `document.querySelector('dialog [role=alert]')?.textContent.includes("Demo guests can only change folders they created")`);
    await page.clickSelector("dialog button[type=button]");
  }

  const folder = await api(page, "/api/v1/folders", "POST", { name: "Guest drafts" });
  const child = await api(page, "/api/v1/folders", "POST", { name: "Notes" });
  const moved = await api(page, `/api/v1/folders/${child.id}`, "PATCH", { name: "Filed", parentId: folder.id });
  assert(moved.name === "Filed" && moved.parentId === folder.id, "Guest folder rename and move");
  const draft = await api(page, "/api/v1/docs", "POST", { title: "Guest draft" });
  await api(page, `/api/v1/docs/${draft.id}`, "PATCH", { folderId: child.id });
  assert((await api(page, `/api/v1/docs/${draft.id}`)).folderId === child.id, "Guest document move");
  await api(page, `/api/v1/folders/${folder.id}`, "DELETE");
  assert((await api(page, `/api/v1/docs/${draft.id}`)).folderId === null, "Deleted folder releases document");

  // The two folders above count toward the 16 successful creates per guest.
  for (let i = 2; i < 16; i++) {
    await api(page, "/api/v1/folders", "POST", { name: `Quota check ${i}` });
  }
  await page.clickSelector(".new-folder");
  await page.setInputValue("dialog input", "One more folder");
  await page.clickSelector(submit);
  await waitFor(page, "folder quota message", `document.querySelector('dialog [role=alert]')?.textContent.includes("Demo quota reached. Try again after the reset.")`);
  await page.clickSelector("dialog button[type=button]");

  await page.navigate(base + "/d/checkout-metrics");
  await page.waitForEditorLive();
  await page.waitForSelector(".ProseMirror .katex");
  await page.waitForSelector(".mermaid-preview > svg");
  const backlink = '.backlinks a[href="/d/spring-launch"]';
  await page.waitForSelector(backlink);
  assert(await page.evaluate(`document.querySelector('${backlink}').textContent.includes("Spring launch plan")`), "Seeded backlink title");
  await page.evaluate(`document.querySelector('${backlink}').scrollIntoView({block:"center"})`);
  await captureThemes(page, "backlinks");

  await page.navigate(base + "/d/jobs-rfc");
  await page.waitForEditorLive();
  await page.clickSelector('[data-testid="mode-suggesting"]');
  await waitFor(page, "six distinct suggestion colors", `(() => {
    const cards = [...document.querySelectorAll(".suggestion-card")];
    return cards.length === 6 && new Set(cards.map(card => getComputedStyle(card).getPropertyValue("--afg"))).size === 6;
  })()`);
  await waitFor(page, "Priya's replacement leads the margin", `[...document.querySelectorAll(".m-card")]
    .filter(card => card.getClientRects().length)
    .sort((a, b) => a.getBoundingClientRect().y - b.getBoundingClientRect().y)[0]
    ?.querySelector(".suggestion-diff-insert")?.textContent === '"Customers told us two hours later"'`);
  await waitFor(page, "agent edits and replies", `(() => {
    const cards = [...document.querySelectorAll(".suggestion-card")];
    const proposedBy = (name, owner, text) => cards.find(card => {
      const author = card.querySelector(".m-author");
      return author?.textContent.includes(name) && author.textContent.includes(owner) &&
        author.querySelector("svg") && card.querySelector(".suggestion-diff-insert")?.textContent.includes(text);
    });
    return proposedBy("Claude", "Maya Ferreira", "with a growing delay")?.querySelectorAll(".comment-reply").length === 3 &&
      Boolean(proposedBy("Cursor", "Priya Nair", "thirty"));
  })()`);
  await waitFor(page, "team mention", `[...document.querySelectorAll(".comment-card")].some(card =>
    card.textContent.includes("Fernway"))`);

  await page.navigate(base + "/d/" + draft.slug);
  await page.waitForEditorLive();
  await page.clickSelector(".ProseMirror");
  await type(page, "/");
  await page.waitForSelector("#slash-command-menu [role=option]");
  await key(page, "Backspace");
  await type(page, "[[checkout-metrics");
  await page.waitForSelector(".wiki-menu [role=option]");
  await key(page, "Enter");
  await page.waitForSelector('.ProseMirror a.wiki-link[href="/d/checkout-metrics"]');
  await waitFor(page, "draft committed before navigation", "!window.__PARAPH_TEST_HOOK__.hasUnsentEdits()");
}

const scratch = mkdtempSync("/tmp/paraph-demo-browser-");
const browsers = [];
let server;
try {
  for (const key of Object.keys(process.env)) if (key.startsWith("PARAPH__")) delete process.env[key];
  process.env.PARAPH__DEMO__ENABLED = "true";
  process.env.PARAPH__STORAGE__DATA_DIR = join(scratch, "data");
  const port = await allocateFreeTcpPort();
  assert(port !== 8080, "Expected an ephemeral port");
  server = await startParaphServer({ dbUrl: `sqlite://${join(scratch, "demo.db")}`, port });
  await verifyWriteRoutes(server.baseUrl);
  const guests = [];
  for (const name of ["first", "second"]) {
    const browser = await launchChromiumBrowser(name, join(scratch, name));
    browsers.push(browser);
    const { session } = browser;
    await session.navigate(`${server.baseUrl}/login`);
    await session.clickSelector('[data-testid="enter-demo"]');
    await waitFor(session, "seeded workspace", 'location.pathname === "/" && document.body.textContent.includes("Spring launch plan")');
    assert(!await session.evaluate('document.querySelector("[data-testid=link-api-tokens]") !== null'), "Token management hidden in demo");
    if (name === "first") await verifyGuestWorkspace(session, server.baseUrl);
    guests.push((await api(session, "/api/v1/auth/me")).user.id);
    await session.navigate(`${server.baseUrl}/d/oncall-runbook`);
    await session.waitForEditorLive();
    await waitFor(session, "demo countdown", 'document.querySelector(".demo-banner")?.textContent.includes("Hourly reset")');
  }
  assert(guests[0] !== guests[1], "Visitors must have separate sessions");
  const [writer, reader] = browsers.map(browser => browser.session);
  await writer.clickSelector('[data-testid="mode-suggesting"]');
  await selectText(writer, "Use this check", 0, 0);
  await type(writer, "On-call: ");
  await waitFor(reader, "remote suggestion", '[...document.querySelectorAll("[data-suggestion-insert]")].some(el => el.textContent.includes("On-call"))');
  for (const path of ["/api/v1/tokens", "/api/v1/admin/webhooks"]) {
    const code = await reader.evaluate(`fetch(${JSON.stringify(path)}, {method:"POST"}).then(async r => [r.status, (await r.json()).error.code])`);
    assert(code[0] === 403 && code[1] === "DEMO_RESTRICTED", path);
  }
  const beforeReload = await reader.evaluate("performance.timeOrigin");
  await reader.evaluate(`window.demoPolls = 0;
    window.demoOffline = false;
    const realFetch = window.fetch.bind(window);
    window.fetch = async (...args) => {
      if (!String(args[0]).endsWith("/api/v1/auth/me")) return realFetch(...args);
      window.demoPolls++;
      try { return await realFetch(...args); }
      catch (error) { window.demoOffline = true; throw error; }
    };
    performance.now = () => 7200000`);
  await waitFor(reader, "old process still serving", "window.demoPolls >= 2");
  await server.stopGraceful();
  await waitFor(reader, "auth probe during restart gap", "window.demoOffline");
  assert(await reader.evaluate("performance.timeOrigin") === beforeReload, "Reloaded before restart");
  process.env.PARAPH__DEMO__MAX_DATABASE_BYTES = "1";
  server = await startParaphServer({ dbUrl: `sqlite://${join(scratch, "demo.db")}`, port });
  await waitFor(reader, "new demo process", `performance.timeOrigin !== ${beforeReload} && document.querySelector(".demo-banner")`);
  await verifyWriteRoutes(server.baseUrl, true);
  await reader.navigate(`${server.baseUrl}/login`);
  await reader.clickSelector('[data-testid="enter-demo"]');
  await waitFor(reader, "full demo banner", 'document.querySelector(".demo-banner")?.textContent.includes("Editing resumes after reset")');
  await screenshot(reader, "PARAPH_DEMO_SCREENSHOTS", "storage-full");
  console.log("PASS: two demo guests shared a live suggestion and restricted actions were refused.");
} finally {
  try {
    await Promise.all(browsers.map(browser => browser.shutdown()));
    await server?.stopGraceful();
  } finally {
    cleanup();
    rmSync(scratch, { recursive: true, force: true });
  }
}
