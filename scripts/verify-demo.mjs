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
    "POST docs/{id}/review-request", "POST docs/{id}/approvals", "POST docs/{id}/comments",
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
    const paths = new Map([...source.matchAll(/const (\w+): &str = ("[^"]+");/g)].map(([, key, path]) => [key, path]));
    const routes = source.replace(/\.route\((\w+),/g, (match, name) => paths.has(name) ? ".route(" + paths.get(name) + "," : match);
    for (const declaration of routes.split(".route(").slice(1)) {
      let depth = 1;
      let end = 0;
      for (; end < declaration.length && depth; end++) {
        if (declaration[end] === "(") depth++;
        if (declaration[end] === ")") depth--;
      }
      const route = declaration.slice(0, end - 1).match(/^\s*"([^"]+)"\s*,([\s\S]+)/);
      assert(route && !depth, `Unrecognized route registration in ${file}`);
      const [, path, handlers] = route;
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

async function verifyGuestWorkspace(page, base) {
  const seed = {
    "Depot operations": ["dispatch-runbook", "field-notes"],
    "Service planning": ["launch-plan", "queue-model", "queue-rfc"],
  };
  for (const [name, docs] of Object.entries(seed)) {
    const toggle = `[...document.querySelectorAll(".folder-toggle")].find(el => el.textContent.trim() === ${JSON.stringify(name)})`;
    await waitFor(page, name, toggle + '?.getAttribute("aria-expanded") === "true"');
    await page.evaluate(toggle + ".click()");
    for (const slug of Object.values(seed).flat()) {
      const row = `document.querySelector('[data-doc-slug="${slug}"]')`;
      await waitFor(page, slug, docs.includes(slug) ? `!${row}` : `!!${row}`);
    }
    await page.evaluate(toggle + ".click()");
  }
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

  await page.navigate(base + "/d/queue-model");
  await page.waitForEditorLive();
  await page.waitForSelector(".ProseMirror .katex");
  const backlink = '.backlinks a[href="/d/queue-rfc"]';
  await page.waitForSelector(backlink);
  assert(await page.evaluate(`document.querySelector('${backlink}').textContent.includes("One digest per depot")`), "Seeded backlink title");
  await page.evaluate(`document.querySelector('${backlink}').scrollIntoView({block:"center"})`);
  await captureThemes(page, "backlinks");

  await page.navigate(base + "/d/queue-rfc");
  await page.waitForEditorLive();
  await page.clickSelector('[data-testid="mode-suggesting"]');
  for (const [name, agent] of [["Priya Nair", false], ["Claude · via Maya Ferreira", true], ["Cursor · via Priya Nair", true]]) {
    await waitFor(page, name, `[...document.querySelectorAll(".suggestion-card .m-author")].some(head =>
      head.querySelector(".m-author-name")?.title === ${JSON.stringify(name)} &&
      Boolean(head.querySelector(".agent-badge")) === ${agent} &&
      head.querySelector(".avatar")?.getAttribute("aria-hidden") === "true" &&
      Boolean(head.querySelector(".avatar svg")) === ${agent} &&
      Math.abs(head.querySelector(".m-author-name").getBoundingClientRect().y -
        head.querySelector(".m-time").getBoundingClientRect().y) < 8)`);
  }
  await waitFor(page, "Claude's suggestion leads the margin", `[...document.querySelectorAll(".m-card")]
    .filter(card => card.getClientRects().length)
    .sort((a, b) => a.getBoundingClientRect().y - b.getBoundingClientRect().y)[0]
    ?.querySelector(".m-author-name")?.title === "Claude · via Maya Ferreira"`);
  await waitFor(page, "Claude's whole-phrase replacement", `[...document.querySelectorAll(".suggestion-card")]
    .some(card => card.querySelector(".m-author-name")?.title === "Claude · via Maya Ferreira" &&
      card.querySelector(".suggestion-diff-delete")?.textContent === '"every route has reported its overnight"' &&
      card.querySelector(".suggestion-diff-insert")?.textContent === '"the night supervisor confirms the final route"')`);
  await waitFor(page, "Cursor's team reply", `[...document.querySelectorAll(".comment-reply")].some(reply =>
    reply.textContent.includes("Cursor · via Priya Nair") && reply.querySelector(".agent-badge") &&
    reply.textContent.includes("River Street dispatch"))`);

  await page.navigate(base + "/d/" + draft.slug);
  await page.waitForEditorLive();
  await page.clickSelector(".ProseMirror");
  await type(page, "/");
  await page.waitForSelector("#slash-command-menu [role=option]");
  await key(page, "Backspace");
  await type(page, "[[queue-model");
  await page.waitForSelector(".wiki-menu [role=option]");
  await key(page, "Enter");
  await page.waitForSelector('.ProseMirror a.wiki-link[href="/d/queue-model"]');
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
    await waitFor(session, "seeded workspace", 'location.pathname === "/" && document.body.textContent.includes("River Street launch plan")');
    assert(!await session.evaluate('document.querySelector("[data-testid=link-api-tokens]") !== null'), "Token management hidden in demo");
    if (name === "first") await verifyGuestWorkspace(session, server.baseUrl);
    guests.push((await api(session, "/api/v1/auth/me")).user.id);
    await session.navigate(`${server.baseUrl}/d/dispatch-runbook`);
    await session.waitForEditorLive();
    await waitFor(session, "demo countdown", 'document.querySelector(".demo-banner")?.textContent.includes("Hourly reset")');
  }
  assert(guests[0] !== guests[1], "Visitors must have separate sessions");
  const [writer, reader] = browsers.map(browser => browser.session);
  await writer.clickSelector('[data-testid="mode-suggesting"]');
  await selectText(writer, "Use this check", 0, 0);
  await type(writer, "Night crew: ");
  await waitFor(reader, "remote suggestion", '[...document.querySelectorAll("[data-suggestion-insert]")].some(el => el.textContent.includes("Night crew"))');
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
