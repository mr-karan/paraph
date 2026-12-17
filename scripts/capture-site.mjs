#!/usr/bin/env bun
// From the repository root: bun scripts/capture-site.mjs
import { Database } from "bun:sqlite";
import { execFileSync } from "node:child_process";
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";

if (!process.argv.includes("--skip-build")) {
  for (const recipe of ["web-install", "build"]) execFileSync("just", [recipe], { stdio: "inherit" });
}
const { allocateFreeTcpPort, assert, cleanup, launchChromiumBrowser, scratchDir, startParaphServer } = await import("./verify-milestone-3.mjs");
const { api, clickButton, selectText, waitFor } = await import("./verify-milestone-5.mjs");

const browsers = [];
const servers = [];
const renders = "site/assets/renders";
const demo = join(scratchDir, "demo.db");
const test = id => `[data-testid="${id}"]`;
let studio;

async function server(file) {
  const port = await allocateFreeTcpPort();
  assert(port !== 8080, "Expected an ephemeral port");
  const instance = await startParaphServer({ dbUrl: "sqlite://" + file, port });
  servers.push(instance);
  return instance.baseUrl;
}

async function browser(name) {
  const instance = await launchChromiumBrowser(name, join(scratchDir, name), ["--hide-scrollbars"]);
  browsers.push(instance);
  return instance.session;
}

async function size(page, width, height, scale = 2, mobile = false) {
  await page.send("Emulation.setDeviceMetricsOverride", { width, height, mobile, deviceScaleFactor: scale });
}

async function guest(base, name, color) {
  const page = await browser(name);
  await page.navigate(base + "/login");
  await page.clickSelector(test("enter-demo"));
  await page.waitForSelector('[data-doc-slug="jobs-rfc"]');
  // Give the real guest sessions stable, distinct bird names and colors across takes.
  const { user } = await api(page, "/api/v1/auth/me");
  const db = new Database(demo);
  db.run("UPDATE users SET display_name=?, color_index=? WHERE id=?", ["Guest " + name, color, user.id]);
  db.close();
  return page;
}

async function open(page, url, theme) {
  await page.evaluate(`localStorage.setItem("paraph:theme", "${theme}")`);
  await page.navigate("about:blank");
  await waitFor(page, "navigation", 'location.href === "about:blank"');
  await page.navigate(url);
  await page.waitForSelector(`html[data-theme="${theme}"]`);
  if (url.includes("/d/")) await page.waitForEditorLive();
  await page.evaluate(`{
    const style = document.createElement("style");
    style.textContent = ".demo-banner{display:none!important} *{caret-color:transparent!important;animation:none!important;transition:none!important}";
    document.head.append(style);
    true
  }`);
}

async function settle(page) {
  await page.send("Input.dispatchMouseEvent", { type: "mouseMoved", x: 0, y: 0 });
  await page.evaluate("document.activeElement?.blur();document.fonts.ready.then(()=>true)");
  await sleep(350);
}

async function box(page, selector) {
  await page.waitForSelector(selector);
  return page.evaluate(`document.querySelector(${JSON.stringify(selector)}).getBoundingClientRect().toJSON()`);
}

async function capture(page, clip, format = "png") {
  const { data } = await page.send("Page.captureScreenshot", {
    format, ...(format === "webp" && { quality: 91 }), ...(clip && { clip: { scale: 1, ...clip } }),
  });
  return Buffer.from(data, "base64");
}

function save(file, bytes) {
  writeFileSync(file, bytes);
  console.log(file);
}

async function compose(file, width, height, html, scale = 2) {
  await size(studio, width, height, scale);
  await studio.evaluate(`document.open();document.write(${JSON.stringify(html)});document.close();true`);
  await studio.evaluate("Promise.all([...document.images].map(i=>i.decode())).then(()=>document.fonts.ready).then(()=>true)");
  save(file, await capture(studio, null, file.endsWith("webp") ? "webp" : "png"));
}

const src = bytes => "data:image/png;base64," + bytes.toString("base64");

async function render(page, name, theme, clip) {
  const rect = { x: Math.round(clip.x), y: Math.round(clip.y),
    width: Math.round(clip.width), height: Math.round(clip.height) };
  console.log(name, rect.width, rect.height);
  save(`${renders}/${name}-${theme}.webp`, await capture(page, rect, "webp"));
}

async function phoneFrame(theme, bytes) {
  await compose(`${renders}/phone-comment-${theme}.webp`, 336, 674, `<!doctype html>
    <style>
      body{margin:0}
      div{position:absolute;top:14px;left:10px;padding:9px;border-radius:39px;
        background:linear-gradient(120deg,#595d62 0%,#202225 26%,#17191c 65%,#52565b 100%);
        box-shadow:inset 0 0 0 1px #707378,0 3px 6px #10131735,0 9px 13px -5px #11172250}
      img{display:block;width:297px;border-radius:30px}
    </style>
    <div><img src="${src(bytes)}"></div>`);
}

async function socialCard() {
  const asset = path => readFileSync("site/assets/" + path, "base64");
  await compose("site/assets/og-card.png", 1200, 630, `<!doctype html><meta charset="utf-8">
    <style>
      @font-face{font-family:Jakarta;src:url(data:font/woff2;base64,${asset("fonts/plus-jakarta-sans-normal.woff2")})}
      @font-face{font-family:Newsreader;src:url(data:font/woff2;base64,${asset("fonts/newsreader-normal.woff2")})}
      body{background:#faf9f6;color:#1e211f;margin:32px 74px;text-align:center;font:700 24px Jakarta;overflow:hidden}
      header{display:flex;align-items:center;justify-content:center;gap:6px;letter-spacing:-1px}
      svg{width:36px;height:36px}
      h1{font:460 72px/1 Newsreader;letter-spacing:-2.6px;margin:32px 0}
      span{display:block;color:#205b50}
      img{display:block;width:100%;border-radius:10px;outline:20px solid #e4ece8}
    </style>
    <header>${readFileSync("site/assets/paraph-mark.svg", "utf8")}Paraph</header>
    <h1>Collaborative Markdown.<span>On your own server.</span></h1>
    <img src="data:image/webp;base64,${asset("renders/editor-suggesting-light.webp")}">`, 1);
}

async function hero(main, first, second, base, theme) {
  const url = base + "/d/jobs-rfc";
  await size(main, 1680, 1020);
  await Promise.all([main, first, second].map(page => open(page, url, theme)));
  await main.clickSelector(test("mode-suggesting"));
  await main.clickSelector(test("toggle-outline-btn"));
  await selectText(first, "Redis cluster", 0, 0);
  await selectText(second, "Workers claim", 0, 0);
  await waitFor(main, "both live cursors", 'document.querySelectorAll(".remote-cursor").length >= 2');
  await main.waitForSelector(".suggestion-discussion .comment-reply");
  // Focusing a later edit brings the preceding cards together in the margin.
  await main.evaluate(`[...document.querySelectorAll('.suggestion-card')].find(card =>
    card.querySelector('.suggestion-diff-insert')?.textContent === '"6"').click()`);
  await main.waitForSelector(".suggestion-focused");
  await settle(main);
  await main.evaluate('document.querySelector(".workspace-split").scrollTop=0');
  await settle(main);
  // Fit the whole discussion, allowing for line wrapping in the card headers.
  const height = await main.evaluate(`Math.ceil(Math.max(
    document.querySelector(".ProseMirror > :last-child").getBoundingClientRect().bottom,
    ...[...document.querySelectorAll(".suggestion-card")].map(c => c.getBoundingClientRect().bottom + 6)
  ))`);
  await size(main, Math.round(height * 1440 / 875), height);
  await settle(main);
  await waitFor(main, "six full suggestion cards", `[...document.querySelectorAll(".suggestion-card")].filter(c => {
    const r = c.getBoundingClientRect();
    return r.top >= 0 && r.bottom <= innerHeight;
  }).length === 6`);
  // Keep the compact margin layout without the selection ring on the fifth card.
  await main.evaluate('document.querySelector(".suggestion-focused")?.classList.remove("suggestion-focused")');
  await waitFor(main, "agent attribution", 'document.querySelector(".suggestion-discussion .author-name")?.title === "Maya Ferreira via Claude"');
  const sheet = await box(main, ".document-sheet");
  const discussion = await box(main, ".suggestion-card:has(.suggestion-discussion)");
  await render(main, "editor-suggesting", theme, { ...sheet, height: discussion.bottom - sheet.y + 3 });
  const editor = await capture(main);
  await compose(`docs/screenshots/editor-${theme}.png`, 1440, 875,
    `<style>body{margin:0}img{width:100%;height:100%}</style><img src="${src(editor)}">`);

  await main.clickSelector(test("toggle-outline-btn"));
  await size(main, 1440, 1350);
  await main.evaluate('document.querySelector(".workspace-split").scrollTop=0');
  await settle(main);
  const rail = await box(main, ".suggestion-card:has(.suggestion-discussion)");
  const last = await main.evaluate(`Math.max(...[...document.querySelectorAll(".suggestion-card")].map(c=>c.getBoundingClientRect().bottom))`);
  const cards = await capture(main, { x: rail.x - 14, y: rail.top - 5, width: rail.width + 28, height: last - rail.top + 10 });
  const background = await main.evaluate('getComputedStyle(document.querySelector(".margin-rail")).backgroundColor');
  await compose(`docs/screenshots/agent-cards-${theme}.png`, 335, 579,
    `<style>body{margin:0;background:${background}}img{width:100%;height:100%;object-fit:contain}</style><img src="${src(cards)}">`);
  await size(main, 1440, 875);
  await clickButton(main, ".surface-toggle", "Markdown");
  await main.clickSelector(".raw-markdown input[type=checkbox]");
  await waitFor(main, "CriticMarkup", 'document.querySelector(".cm-content").textContent.includes("Customers told us")');
  await settle(main);
  save(`docs/screenshots/markdown-${theme}.png`, await capture(main));
  await Promise.all([first, second].map(page => page.navigate(base + "/")));
}

async function launch(page, base, theme) {
  await size(page, 802, 1040);
  await open(page, base + "/d/spring-launch", theme);
  await page.clickSelector(test("review-status-pill"));
  await page.clickSelector(".signoff-status button");
  await page.waitForSelector(".signoff-body .history-diff-mark");
  await settle(page);
  const panel = await box(page, ".signoff-panel");
  const approval = await capture(page, { x: panel.x + 5, y: panel.y + 6, width: 352, height: 191 });
  save(`site/assets/screens/approvals-${theme}.png`, approval);

  await page.clickSelector('[aria-label="Close review"]');
  await size(page, 512, 1030);
  await page.waitForSelector(test("open-version-history"));
  await page.evaluate(`document.querySelector('${test("open-version-history")}').click()`);
  await page.clickSelector(".history-version.signed");
  await page.waitForSelector(".history-sheet .history-diff-mark");
  await settle(page);
  await render(page, "versions", theme, await box(page, ".history-timeline-list"));
}

async function documents(page, base, theme) {
  await size(page, 1024, 1120);
  await open(page, base + "/", theme);
  await page.waitForSelector('[data-doc-slug="spring-launch"]');
  await page.evaluate(`[...document.querySelectorAll('[role="tab"]')].find(t=>t.textContent.trim()==="Fernway").click()`);
  await waitFor(page, "Fernway list", 'document.querySelectorAll(".doc-row").length===6');
  for (const width of [1024, 390]) {
    await size(page, width, 1120);
    await settle(page);
    const tabs = await box(page, ".space-tabs");
    const list = await box(page, ".doc-list");
    const pad = width === 390 ? 12 : 24;
    await render(page, width === 390 ? "documents-mobile" : "documents", theme, {
      x: tabs.x - pad, y: tabs.y - 8, width: tabs.width + pad * 2, height: list.bottom - tabs.y + 8 + pad,
    });
  }
}

async function phone(page, base, theme) {
  await size(page, 410, 815, 2, true);
  await page.send("Emulation.setTouchEmulationEnabled", { enabled: true, maxTouchPoints: 5 });
  await open(page, base + "/d/jobs-rfc", theme);
  await page.clickSelector(test("mode-suggesting"));
  await page.waitForSelector("[data-suggestion-insert]");
  await settle(page);
  const bar = await box(page, ".review-strip");
  const sql = await box(page, ".doc-codeblock");
  await render(page, "hero-crop", theme, { x: 0, y: bar.y, width: 410, height: sql.top - bar.y - 6 });
  await size(page, 390, 815, 2, true);
  await open(page, base + "/d/incident-review", theme);
  await page.waitForSelector(".comment-highlight");
  await page.evaluate('document.querySelector(".comment-highlight").click()');
  await page.waitForSelector(".mob-sheet .comment-card");
  await settle(page);
  await phoneFrame(theme, await capture(page));
  await page.send("Emulation.setTouchEmulationEnabled", { enabled: false });
}

try {
  for (const key of Object.keys(process.env)) if (key.startsWith("PARAPH__")) delete process.env[key];
  process.env.PARAPH__DEMO__ENABLED = "true";
  process.env.PARAPH__STORAGE__DATA_DIR = join(scratchDir, "data");
  const base = await server(demo);
  studio = await browser("frame");
  await studio.send("Emulation.setDefaultBackgroundColorOverride", { color: { r: 0, g: 0, b: 0, a: 0 } });
  const main = await guest(base, "Wren", 4);
  const first = await guest(base, "Finch", 0);
  const second = await guest(base, "Heron", 2);
  for (const theme of ["light", "dark"]) {
    await hero(main, first, second, base, theme);
    await launch(main, base, theme);
    await documents(main, base, theme);
    await phone(main, base, theme);
  }
  await socialCard();
} finally {
  await Promise.allSettled(browsers.map(b => b.shutdown()));
  await Promise.allSettled(servers.map(s => s.stopGraceful()));
  cleanup();
}
