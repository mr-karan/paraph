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
const { allocateFreeTcpPort, assert, cleanup, launchChromiumBrowser, scratchDir, startParaphServer,
  startMockOidcProvider, OIDC_CLIENT_ID, OIDC_CLIENT_SECRET } = await import("./verify-milestone-3.mjs");
const { api, clickButton, selectText, waitFor } = await import("./verify-milestone-5.mjs");

const browsers = [];
const servers = [];
const renders = "site/assets/renders";
const demo = join(scratchDir, "demo.db");
const test = id => `[data-testid="${id}"]`;
let studio;

async function server(file, oidcIssuer) {
  const port = await allocateFreeTcpPort();
  assert(port !== 8080, "Expected an ephemeral port");
  const instance = await startParaphServer({ dbUrl: "sqlite://" + file, port, oidcIssuer });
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
    format, ...(format === "webp" && { quality: 94 }), ...(clip && { clip: { scale: 1, ...clip } }),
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

async function frame(name, theme, bytes) {
  const phone = name.startsWith("phone-");
  const dark = theme === "dark";
  const [w, h, marginX, marginY, screen, border] = phone ? [224, 449, 7, 9, 198, 6] : [1200, 777, 21, 14, 1156, 1];
  const host = "demo.paraph.page";
  const source = src(bytes);
  const html = `<!doctype html><meta charset="utf-8"><meta name="color-scheme" content="only light"><style>
*{box-sizing:border-box}html,body{margin:0;background:transparent;overflow:hidden}body{width:${w}px;height:${h}px;font:11px system-ui,sans-serif}
.frame{position:absolute;top:${marginY}px;left:${marginX}px;width:${screen+2*border}px;border-radius:${phone?26:12}px;padding:${border}px;background:${phone?'linear-gradient(120deg,#595d62 0%,#202225 26%,#17191c 65%,#52565b 100%)':dark?'#414447':'#cdd0cd'};box-shadow:${phone?'inset 0 0 0 1px #707378,0 2px 4px #10131735,0 6px 9px -3px #11172250':'0 1px 2px #111b211a,0 6px 16px -4px #0e1b2238,0 14px 20px -13px #15202b42'}}
.inside{overflow:hidden;border-radius:${phone?20:11}px}.bar{height:33px;display:grid;align-items:center;position:relative;justify-items:center;background:${dark?'#242628':'#f4f5f3'};border-bottom:1px solid ${dark?'#3a3c3d':'#dadcd9'};}
.dots{position:absolute;left:14px;display:flex;gap:5px}.dots i{width:7px;height:7px;border-radius:50%;background:${dark?'#686b6a':'#bdc1bd'}}.dots i:nth-child(2){opacity:.8}.dots i:nth-child(3){opacity:.65}
.address{width:34%;height:20px;border-radius:5px;background:${dark?'#313436':'#e9ebe8'};color:${dark?'#c8cbca':'#5a625e'};display:flex;align-items:center;justify-content:center;gap:6px;letter-spacing:.12px;font-size:10px}.lock{border:1px solid currentColor;width:6px;height:5px;position:relative;border-radius:1px;opacity:.8;margin-top:3px}.lock:before{content:'';position:absolute;border:1px solid currentColor;border-bottom:0;border-radius:4px 4px 0 0;width:2px;height:3px;left:0;bottom:3px}
img{display:block;width:${screen}px;height:auto}
</style><body><div class="frame"><div class="inside">${phone?'':'<div class="bar"><div class="dots"><i></i><i></i><i></i></div><div class="address"><span class="lock"></span>'+host+'</div></div>'}<img src="${source}"></div></div>`;
  await compose(`${renders}/${name}-${theme}.webp`, w, h, html, phone ? 3 : 2);
}

// The smaller plates use the same frame in both themes, with the original crop ratio.
async function detail(name, theme, height, bytes) {
  await compose(`${renders}/detail-${name}-${theme}.webp`, 530, height / 2, `<!doctype html>
    <style>body{margin:0}img{position:absolute;top:7px;left:50%;transform:translateX(-50%);
      max-width:512px;max-height:${height / 2 - 20}px;border-radius:8px;
      border:1px solid ${theme === "dark" ? "#484b4a" : "#d3d0c9"};box-shadow:0 3px 7px #16181124}</style>
    <img src="${src(bytes)}">`);
}

async function socialCard() {
  const asset = path => readFileSync("site/assets/" + path, "base64");
  await compose("site/assets/og-card.png", 1200, 630, `<!doctype html><meta charset="utf-8">
    <style>
      @font-face{font-family:Jakarta;src:url(data:font/woff2;base64,${asset("fonts/plus-jakarta-sans-normal.woff2")})}
      @font-face{font-family:Newsreader;src:url(data:font/woff2;base64,${asset("fonts/newsreader-normal.woff2")})}
      body{background:#f2efe7;color:#181715;margin:52px 56px;font:19px/1.5 Jakarta;overflow:hidden}
      header{display:flex;align-items:center;gap:10px;font-weight:700}
      svg{width:26px;height:26px}
      h1{font:54px/1 Newsreader;letter-spacing:-1.5px;margin:14px 0}
      aside{position:absolute;top:100px;left:754px;width:390px;color:#484641}
      small{display:block;margin-top:12px;color:#0e665a}
      img{position:absolute;top:242px;left:36px;width:1128px}
    </style>
    <header>${readFileSync("site/assets/paraph-mark.svg", "utf8")}Paraph</header>
    <h1>Collaborative Markdown docs<br>on your server.</h1>
    <aside>Edit together in real time with suggesting mode, margin comments, approvals and version history.<small>paraph.page</small></aside>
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
  const editor = await capture(main);
  await compose(`docs/screenshots/editor-${theme}.png`, 1440, 875,
    `<style>body{margin:0}img{width:100%;height:100%}</style><img src="${src(editor)}">`);
  await frame("editor-suggesting", theme, editor);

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
  if (theme === "dark") {
    const scroll = rail.top - 141;
    const reply = await box(main, ".comment-card .comment-reply");
    const cutoff = Math.floor(reply.top - scroll) - 1;
    await size(main, Math.round(cutoff * 1440 / 875), cutoff);
    await selectText(second, "failed job", 0, 0);
    await main.evaluate(`document.querySelector(".workspace-split").scrollTop=${scroll}`);
    await settle(main);
    await frame("agent-cards", theme, await capture(main));
  }
  await size(main, 1440, 875);
  await clickButton(main, ".surface-toggle", "Markdown");
  await main.clickSelector(".raw-markdown input[type=checkbox]");
  await waitFor(main, "CriticMarkup", 'document.querySelector(".cm-content").textContent.includes("Customers told us")');
  await settle(main);
  save(`docs/screenshots/markdown-${theme}.png`, await capture(main));
  await size(main, 540, 840);
  await settle(main);
  const code = await box(main, ".cm-content");
  const proposal = await main.evaluate(`[...document.querySelectorAll(".cm-line")].find(line =>
    line.textContent === "## Proposal").getBoundingClientRect().bottom`);
  await second.navigate(base + "/");
  await detail("markdown", theme, 430, await capture(main, { x: 0, y: code.y, width: 540, height: proposal - code.y + 2 }));
}

async function launch(page, peer, base, theme) {
  await size(page, 802, 1040);
  const url = base + "/d/spring-launch";
  await Promise.all([page, peer].map(p => open(p, url, theme)));
  await selectText(peer, "19 March", 0, 0);
  await page.waitForSelector(".remote-cursor");
  await settle(page);
  const title = await box(page, ".sheet-title");
  await detail("live-cursors", theme, 406, await capture(page, {
    x: title.x - 15, y: title.y - 7, width: title.width + 30, height: 169,
  }));
  await page.clickSelector(test("review-status-pill"));
  await page.clickSelector(".signoff-status button");
  await page.waitForSelector(".signoff-body .history-diff-mark");
  await settle(page);
  const panel = await box(page, ".signoff-panel");
  const approval = await capture(page, { x: panel.x + 5, y: panel.y + 6, width: 352, height: 191 });
  save(`site/assets/screens/approvals-${theme}.png`, approval);
  await detail("approvals", theme, 450, approval);
  await page.clickSelector('[aria-label="Close review"]');
  await size(page, 512, 1030);
  await page.waitForSelector(test("open-version-history"));
  await page.evaluate(`document.querySelector('${test("open-version-history")}').click()`);
  await page.clickSelector(".history-version.signed");
  await page.waitForSelector(".history-sheet .history-diff-mark");
  await settle(page);
  const versions = await box(page, ".history-timeline-list");
  await detail("version-history", theme, 926, await capture(page, {
    x: 0, y: versions.y, width: 512, height: 429,
  }));
}

async function otherDocs(page, base, theme) {
  await size(page, 760, 1000);
  await open(page, base + "/", theme);
  await page.waitForSelector('[data-doc-slug="spring-launch"]');
  await page.evaluate(`[...document.querySelectorAll('[role="tab"]')].find(t=>t.textContent.trim()==="Fernway").click()`);
  await waitFor(page, "Fernway list", 'document.querySelectorAll(".doc-row").length===6');
  await settle(page);
  await detail("doc-list", theme, 700, await capture(page, await box(page, ".doc-list")));

  await size(page, 1110, 960);
  await open(page, base + "/d/incident-review", theme);
  await page.clickSelector(".comment-highlight");
  await page.waitForSelector(".comment-card-focused");
  await settle(page);
  const card = await box(page, ".comment-card");
  const title = await box(page, ".sheet-title");
  await detail("comment-thread", theme, 348, await capture(page, {
    x: title.x - 8, y: card.y - 9, width: card.right - title.x + 16, height: 288,
  }));

  await size(page, 610, 990);
  await open(page, base + "/d/checkout-metrics", theme);
  await page.waitForSelector(".mermaid-preview > svg");
  await page.waitForSelector(".katex");
  await settle(page);
  const diagram = await box(page, ".mermaid-preview");
  const math = await box(page, ".katex");
  await detail("mermaid-math", theme, 778, await capture(page, {
    x: 8, y: diagram.y - 43, width: 594, height: math.bottom - diagram.y + 64,
  }));
}

async function phone(page, base, theme) {
  await size(page, 390, 815, 3, true);
  await page.send("Emulation.setTouchEmulationEnabled", { enabled: true, maxTouchPoints: 5 });
  await open(page, base + "/", theme);
  await page.waitForSelector('[data-doc-slug="spring-launch"]');
  await page.setSelectValue('select[aria-label="Tag"]', "launch");
  await waitFor(page, "launch tag filter", 'document.querySelectorAll(".doc-row").length===1');
  await settle(page);
  await frame("phone-list", theme, await capture(page));

  await open(page, base + "/d/jobs-rfc", theme);
  await page.clickSelector(test("mode-suggesting"));
  await page.waitForSelector("[data-suggestion-insert]");
  await settle(page);
  await size(page, 410, 815, 3, true);
  await settle(page);
  const bar = await box(page, ".review-strip");
  const sql = await box(page, ".doc-codeblock");
  const crop = await capture(page, {
    x: 0, y: bar.y, width: 410, height: sql.top - bar.y - 6,
  });
  const paper = await page.evaluate('getComputedStyle(document.querySelector(".document-sheet")).backgroundColor');
  await compose(`${renders}/hero-crop-${theme}.webp`, 390, 406,
    `<style>body{margin:0;background:${paper}}img{display:block;width:100%}</style><img src="${src(crop)}">`, 3);
  await size(page, 390, 815, 3, true);
  await page.evaluate('document.querySelector("[data-suggestion-insert]").click()');
  await page.waitForSelector(".mob-sheet .suggestion-card");
  await settle(page);
  await frame("phone-editor", theme, await capture(page));

  await open(page, base + "/d/incident-review", theme);
  await page.waitForSelector(".comment-highlight");
  await page.evaluate('document.querySelector(".comment-highlight").click()');
  await page.waitForSelector(".mob-sheet .comment-card");
  await settle(page);
  await frame("phone-comment", theme, await capture(page));
  await page.send("Emulation.setTouchEmulationEnabled", { enabled: false });
}

// Only an owner outside demo mode can open Share. Use a disposable owner workspace.
async function sharing() {
  process.env.PARAPH__DEMO__ENABLED = "false";
  const oidc = await startMockOidcProvider(OIDC_CLIENT_ID, OIDC_CLIENT_SECRET);
  const base = await server(join(scratchDir, "owner.db"), oidc.issuer);
  const page = await browser("owner");
  oidc.setNextIdentity({ sub: "maya", name: "Maya Ferreira", email: "maya@fernway.test", groups: ["paraph-users"] });
  await page.navigate(base);
  await page.clickSelector(test("btn-oidc-login"));
  await page.waitForSelector(test("btn-new-doc"));
  const doc = await api(page, "/api/v1/docs", "POST", { title: "Spring launch plan" });
  await size(page, 554, 1100);
  for (const theme of ["light", "dark"]) {
    await open(page, base + "/d/" + doc.slug, theme);
    await page.waitForSelector(test("btn-open-share"));
    await page.evaluate(`document.querySelector('${test("btn-open-share")}').click()`);
    await page.clickSelector(test("btn-new-share-link"));
    await page.setInputValue(test("share-link-label"), "Spring launch review");
    await page.setSelectValue(test("share-link-role"), "suggest");
    await page.setSelectValue(test("share-link-expiry"), "7d");
    await settle(page);
    const form = await box(page, ".dialog-section:has(.new-link-form)");
    await detail("share-link", theme, 444, await capture(page, {
      x: form.x + 4, y: form.y + 3, width: form.width - 8, height: form.height - 8,
    }));
  }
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
    await launch(main, first, base, theme);
    await otherDocs(main, base, theme);
    await phone(main, base, theme);
  }
  await sharing();
  await socialCard();
} finally {
  await Promise.allSettled(browsers.map(b => b.shutdown()));
  await Promise.allSettled(servers.map(s => s.stopGraceful()));
  cleanup();
}
