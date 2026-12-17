#!/usr/bin/env bun
import { mkdtempSync, rmSync } from "node:fs";
import { join } from "node:path";
import {
  allocateFreeTcpPort, assert, cleanup, launchChromiumBrowser, OIDC_CLIENT_ID,
  OIDC_CLIENT_SECRET, pollUntil, startMockOidcProvider, startParaphServer,
} from "./verify-milestone-3.mjs";
import { api, clickButton, key, paste, selectText, type, waitFor } from "./verify-milestone-5.mjs";

const testId = (id) => `[data-testid="${id}"]`;
const editor = ".ProseMirror";
const docTitle = testId("editor-doc-title");
const outline = `#document-outline${testId("document-outline-rail")}`;
const outlineToggle = testId("toggle-outline-btn");
const outlineStats = testId("outline-stats");
const picker = testId("template-picker-dialog");
const saveDialog = testId("save-template-dialog");
const visibility = `${saveDialog} select[aria-describedby="template-visibility-hint"]`;
const save = `${saveDialog} button[type="submit"]`;
const diagramBlock = `${editor} .doc-codeblock.is-mermaid`;
const diagramToggle = `${diagramBlock} .doc-codebar ${testId("mermaid-view-toggle")}`;
const diagramSource = `${diagramBlock} pre code`;
const svg = `${diagramBlock} .mermaid-preview > svg`;
const codeBlock = `${editor} .doc-codeblock:not(.is-mermaid)`;
const language = `${codeBlock} ${testId("codeblock-lang-select")}`;
const highlight = `${codeBlock} pre code span[class*="hljs-"]`;
const title = "Release architecture and staged rollout for the distributed job processing service";
const templateName = "Milestone 13 workspace RFC";
const phone = { width: 390, height: 844, deviceScaleFactor: 1, mobile: true };
const more = 'button[aria-label="More document actions"]';
const scratch = mkdtempSync("/tmp/paraph-m13-");
const browsers = [];
let server;

function removeScratch() {
  rmSync(scratch, { recursive: true, force: true });
}

// The shared harness calls process.exit on signals.
process.once("exit", removeScratch);

function expression(fn, ...args) {
  return `(${fn})(${args.map(arg => JSON.stringify(arg)).join(", ")})`;
}

function hasText(session, selector, text) {
  return waitFor(session, `${selector} shows "${text}"`, expression((selector, text) =>
    [...document.querySelectorAll(selector)].some(el => el.getClientRects().length && el.textContent.includes(text)),
  selector, text));
}

function absent(session, selector) {
  return waitFor(session, `${selector} is absent`, `!document.querySelector(${JSON.stringify(selector)})`);
}

function watchNetwork(session) {
  const requests = [];
  const documents = [];
  session.ws.addEventListener("message", ({ data }) => {
    const { method, params } = JSON.parse(data);
    if (method === "Network.requestWillBeSent") requests.push(params.request);
    if (method === "Network.responseReceived" && params.type === "Document") {
      documents.push(params.response);
    }
  });
  return { requests, documents };
}

function assets(requests, pattern) {
  return requests.map(({ url }) => new URL(url).pathname).filter(path =>
    path.startsWith("/assets/") && path.endsWith(".js") && pattern.test(path));
}

async function login(oidc, name, isAdmin) {
  const sub = name.toLowerCase();
  oidc.setNextIdentity({
    sub, name, email: `${sub}@paraph.test`, groups: isAdmin ? ["paraph-admins"] : ["paraph-users"],
  });
  const browser = await launchChromiumBrowser(name, join(scratch, sub));
  browsers.push(browser);
  const { session } = browser;
  const network = watchNetwork(session);
  await session.send("Emulation.setEmulatedMedia", {
    features: [
      { name: "prefers-color-scheme", value: "light" },
      { name: "prefers-reduced-motion", value: "reduce" },
    ],
  });
  await session.navigate(`${server.baseUrl}/login`);
  await session.clickSelector(testId("btn-oidc-login"));
  await waitFor(session, "signed in on Docs Home",
    `location.pathname === "/" && !!document.querySelector('${testId("new-from-template-btn")}')`);
  const { user } = await api(session, "/api/v1/auth/me");
  assert(user?.displayName === name && user.isInstanceAdmin === isAdmin, `Expected ${name}'s own session`);
  return { session, network, user };
}

async function openEditor(session, doc) {
  await session.navigate(`${server.baseUrl}/d/${doc.slug}`);
  await hasText(session, docTitle, doc.title);
  await session.waitForEditorLive();
}

async function openPicker(session, category) {
  await session.clickSelector(testId("new-from-template-btn"));
  await session.waitForSelector(`${picker} .template-list button`);
  await clickButton(session, `${picker} .template-filters`, category);
}

async function verifyNewDocument(session, network) {
  const home = network.documents.find(({ url, status }) => url === `${server.baseUrl}/` && status === 200);
  const csp = Object.entries(home?.headers ?? {}).find(([name]) => name.toLowerCase() === "content-security-policy")?.[1];
  const directives = csp?.split(";").map(directive => directive.trim()) ?? [];
  assert(directives.includes("script-src 'self' 'wasm-unsafe-eval'") && directives.includes("object-src 'none'"),
    "Docs Home must run with the server's enforced CSP");
  const lazyAssets = assets(network.requests, /mermaid|lowlight|syntax/i);
  assert(lazyAssets.length === 0, `Docs Home requested editor assets: ${lazyAssets.join(", ")}`);

  await session.clickSelector(testId("btn-new-doc"));
  await session.waitForEditorLive();
  await hasText(session, docTitle, "Untitled");
  assert(await session.evaluate("window.__PARAPH_TEST_HOOK__.editor.isEmpty"),
    "One-click New doc should open an empty editor");
  const focused = 'document.activeElement.matches(".ProseMirror")';
  await waitFor(session, "new document autofocus", focused);
  await session.send("Emulation.setDeviceMetricsOverride", phone);
  await session.navigate(await session.evaluate("location.href"));
  await session.waitForEditorLive();
  assert(!await session.evaluate(focused), "Reopening a document stole focus");
  const taps = [];
  for (const size of ["phone", "desktop"]) {
    if (size === "desktop") await session.send("Emulation.clearDeviceMetricsOverride");
    const point = await session.evaluate(`(() => {
      document.activeElement.blur();
      const rect = document.querySelector(".reading-col").getBoundingClientRect();
      return { x: rect.left + rect.width / 2, y: rect.bottom - 20 };
    })()`);
    for (const type of ["mousePressed", "mouseReleased"]) {
      await session.send("Input.dispatchMouseEvent", { type, ...point, button: "left", clickCount: 1 });
    }
    taps.push(await session.evaluate(focused));
  }
  assert(taps.every(Boolean), `Empty sheet taps (phone, desktop): ${taps}`);
  await absent(session, outline);
  await session.clickSelector(`${outlineToggle}[aria-expanded="false"]`);
  await hasText(session, `${outline} .outline-empty`, "No headings yet.");
  const stats = await session.evaluate(`document.querySelector('${outlineStats}').textContent.trim()`);
  assert(stats === "0 words", `Expected only 0 words for the empty document, got "${stats}"`);
  await session.clickSelector(`${outlineToggle}[aria-expanded="true"]`);
  await absent(session, outline);
}

async function paletteOutline(session) {
  await session.clickSelector(testId("open-command-palette"));
  const input = '.palette-dialog [role="combobox"]';
  await session.setInputValue(input, "Toggle document outline");
  await session.waitForSelector(`${input}:focus[aria-activedescendant="palette-option-outline"]`);
  await key(session, "Enter");
  await absent(session, ".palette-dialog");
}

async function verifyPlainOutline(session, network) {
  const headings = ["Overview", "Design", "Components", "Rollout details"];
  const prose = Array.from({ length: 18 }, (_, i) =>
    `Step ${i + 1} documents the release process and the criteria for continuing the rollout.`).join("\n\n");
  const markdown = headings.map((heading, i) => `${"#".repeat(i + 1)} ${heading}\n\n${prose}`).join("\n\n");
  const doc = await api(session, "/api/v1/docs", "POST", { title: "Plain rollout guide", markdown });

  const start = network.requests.length;
  await openEditor(session, doc);
  await hasText(session, `${editor} h4`, headings[3]);
  await session.waitForSelector(`${outlineToggle}[aria-expanded="false"]`);
  await absent(session, outline);
  await paletteOutline(session);
  await hasText(session, `${outline} li[data-level="4"] button`, headings[3]);
  const entries = await session.evaluate(expression(outline =>
    [...document.querySelectorAll(`${outline} nav li`)].map(li => [Number(li.dataset.level), li.textContent.trim()]),
  outline));
  assert(JSON.stringify(entries) === JSON.stringify(headings.map((heading, i) => [i + 1, heading])),
    `Unexpected outline hierarchy: ${JSON.stringify(entries)}`);

  await hasText(session, outlineStats, "min read");
  const words = await session.evaluate(`parseInt(document.querySelector('${outlineStats}').textContent, 10)`);
  await selectText(session, "Step 1 documents", 0, 0);
  await type(session, "Updated today. ");
  await hasText(session, outlineStats, `${words + 2} words`);
  await hasText(session, `${editor} p`, "Updated today. Step 1");

  await hasText(session, `${outline} [aria-current="location"]`, headings[0]);
  const inView = expression(selector => {
    const heading = document.querySelector(selector).getBoundingClientRect();
    const viewport = document.querySelector(".workspace-split").getBoundingClientRect();
    return heading.top >= viewport.top && heading.bottom <= viewport.bottom;
  }, `${editor} h4`);
  assert(!await session.evaluate(inView), "The lower heading should start outside the editor viewport");
  await session.clickSelector(`${outline} li[data-level="4"] button`);
  await waitFor(session, "the lower heading scrolls into view", inView);
  await hasText(session, `${outline} [aria-current="location"]`, headings[3]);

  const timeOrigin = await session.evaluate("performance.timeOrigin");
  await waitFor(session, "edits committed before reload", "!window.__PARAPH_TEST_HOOK__.hasUnsentEdits()");
  await session.send("Page.reload");
  await waitFor(session, "the document has reloaded", `performance.timeOrigin !== ${timeOrigin}`);
  await session.waitForEditorLive();
  await hasText(session, `${outline} li[data-level="4"] button`, headings[3]);
  assert(await session.evaluate('localStorage.getItem("paraph.outlineOpen")') === "true",
    "The open outline should persist across a reload");
  const mermaidAssets = assets(network.requests.slice(start), /mermaid/i);
  assert(mermaidAssets.length === 0, `Plain document requested Mermaid assets: ${mermaidAssets.join(", ")}`);
}

async function createRfc(session, network) {
  await session.clickSelector(testId("nav-docs-home"));
  await openPicker(session, "Engineering");
  await session.waitForSelector(`${picker} .template-filters button[aria-pressed="true"]`);
  await hasText(session, `${picker} .template-filters button[aria-pressed="true"]`, "Engineering");
  await clickButton(session, `${picker} .template-list`, "RFC / Technical spec");
  await hasText(session, `${picker} .template-preview h3`, "RFC / Technical spec");
  await session.setInputValue(`${picker} input[placeholder="Optional"]`, title);
  const start = network.requests.length;
  await session.clickSelector(`${picker} button[type="submit"]:enabled`);
  await session.waitForEditorLive();
  await hasText(session, docTitle, title);
  const created = network.requests.slice(start).find(({ url, method }) =>
    new URL(url).pathname === "/api/v1/docs" && method === "POST");
  const payload = JSON.parse(created?.postData ?? "null");
  assert(payload?.templateId === "builtin:rfc" && payload.title === title,
    "The picker must create the custom-titled document from builtin:rfc");

  await hasText(session, `${editor} h1`, "RFC: Proposal title");
  await hasText(session, `${editor} h2`, "Rollout");
  await hasText(session, `${editor} h3`, "Architecture");
  await hasText(session, `${editor} table`, "Absorbs bursts");
  await hasText(session, `${editor} .doc-tasklist li[data-checked="false"]`, "Pilot with one team.");
  await session.waitForSelector(highlight);
  await hasText(session, svg, "Worker");
  assert(assets(network.requests, /lowlight|syntax/i).length > 0, "The editor should request the syntax chunk");
  assert(assets(network.requests.slice(start), /mermaid/i).length > 0,
    "Rendering the RFC diagram should request the Mermaid chunk");

  const slug = await session.evaluate(`document.querySelector('${docTitle}').dataset.docSlug`);
  const doc = await api(session, `/api/v1/docs/${encodeURIComponent(slug)}`);
  assert(doc.teamId === null, "The RFC fixture should be a personal document");
  await hasText(session, outlineStats, "min read");
  const stats = await session.evaluate(`document.querySelector('${outlineStats}').textContent.trim()`);
  const [, words, minutes] = stats.match(/^(\d+) words\s+\S\s+(\d+) min read$/u) ?? [];
  assert(Number(words) > 0 && Number(minutes) === Math.ceil(Number(words) / 200),
    `Unexpected RFC outline stats: "${stats}"`);
  return doc;
}

async function verifySafeDiagram(session) {
  const unsafe = await session.evaluate(expression(selector => {
    const svg = document.querySelector(selector);
    const banned = svg.querySelector("script, foreignObject, iframe, object, embed");
    const event = [svg, ...svg.querySelectorAll("*")].flatMap(el => [...el.attributes])
      .find(attr => /^on/i.test(attr.name));
    return banned?.localName ?? event?.name ?? null;
  }, svg));
  assert(!unsafe, `Mermaid SVG contains ${unsafe}`);
  await absent(session, ".mermaid-staging");
}

async function replaceDiagram(session, source) {
  await hasText(session, diagramToggle, "Source");
  await session.clickSelector(diagramToggle);
  await hasText(session, diagramToggle, "Diagram");
  const before = await session.evaluate(`document.querySelector('${diagramSource}').textContent`);
  await hasText(session, diagramSource, before);
  await waitFor(session, "diagram is hidden in Source mode",
    `!document.querySelector('${svg}')?.getClientRects().length`);
  await selectText(session, before);
  await paste(session, source);
  await hasText(session, diagramSource, source);
  await session.clickSelector(diagramToggle);
  await hasText(session, diagramToggle, "Source");
  await waitFor(session, "raw source is hidden in Diagram mode",
    `!document.querySelector('${diagramSource}').getClientRects().length`);
}

async function diagramTheme(session, theme, color) {
  await session.waitForSelector(`html[data-theme="${theme}"]`);
  await waitFor(session, `the SVG uses the ${theme} palette`, expression((selector, color) =>
    [...document.querySelectorAll(`${selector} .node rect`)].some(node => getComputedStyle(node).fill === color),
  svg, color));
  return session.evaluate(`document.querySelector('${svg}').id`);
}

async function verifyMermaid(session) {
  await verifySafeDiagram(session);
  await replaceDiagram(session, "flowchart LR\n  Intake --> Delivery");
  await hasText(session, svg, "Delivery");
  assert(!await session.evaluate(`document.querySelector('${svg}').textContent.includes("Worker")`),
    "The updated diagram still contains the original node");
  await verifySafeDiagram(session);

  await replaceDiagram(session, "flowchart LR\n  Intake --> [");
  await hasText(session, `${diagramBlock} .mermaid-error`,
    "Could not render this diagram. Open Source to check its syntax.");
  await absent(session, svg);
  await absent(session, ".mermaid-staging");
  session.assertZeroErrors();

  await replaceDiagram(session, "flowchart LR\n  Intake --> Release");
  await hasText(session, svg, "Release");
  const light = await diagramTheme(session, "light", "rgb(220, 235, 229)");
  await session.clickSelector(testId("toggle-theme"));
  const dark = await diagramTheme(session, "dark", "rgb(35, 58, 55)");
  assert(light !== dark, "The Light to Dark switch should render a new diagram");
  await session.clickSelector(testId("toggle-theme"));
  const lightAgain = await diagramTheme(session, "light", "rgb(220, 235, 229)");
  assert(dark !== lightAgain, "The Dark to Light switch should render a new diagram");
  await verifySafeDiagram(session);
}

async function verifyCodeSuggestion(session, name) {
  await session.waitForSelector(`${language}:enabled`);
  assert(await session.evaluate(`document.querySelector('${language}').value`) === "typescript",
    "The RFC code block should start in TypeScript");
  await session.setSelectValue(language, "javascript");
  await waitFor(session, "the code block stores JavaScript as its language",
    `document.querySelector('${codeBlock} .code-print-language').textContent === "javascript"`);
  await session.waitForSelector(highlight);

  for (const mode of ["viewing", "suggesting"]) {
    await session.clickSelector(testId(`mode-${mode}`));
    await session.waitForSelector(`${testId(`mode-${mode}`)}.active`);
    await waitFor(session, `code language picker is disabled and muted in ${mode}`, expression(selector => {
      const select = document.querySelector(selector);
      return select.disabled && Number(getComputedStyle(select).opacity) < 1;
    }, language));
  }

  await selectText(session, "type JobReceipt", 0, 0);
  await type(session, "export ");
  const inserted = `${codeBlock} code [data-suggestion-insert][data-author-id]`;
  await hasText(session, inserted, "export");
  const marker = await session.evaluate(expression(selector => {
    const mark = document.querySelector(selector);
    return { id: mark.dataset.suggestionInsert, author: mark.dataset.authorId };
  }, inserted));
  assert(marker.author === await session.evaluate("window.__PARAPH_TEST_HOOK__.getActorKey()"),
    "The inline code suggestion should belong to the active editor actor");
  const card = `.comment-rail [data-suggestion-card="${marker.id}"]`;
  await hasText(session, `${card} .m-author-name`, name);
  await hasText(session, card, "export");
  await session.clickSelector(testId("mode-editing"));
  await session.waitForSelector(`${language}:enabled`);
}

async function openSaveTemplate(session) {
  await session.clickSelector('.editor-header [aria-label="Export or import document"]');
  await session.clickSelector(testId("save-as-template-menuitem"));
  await session.waitForSelector(visibility);
}

async function verifySavedTemplate(alice, bob, doc) {
  const owner = alice.session;
  await openSaveTemplate(owner);
  await owner.setInputValue(`${saveDialog} input[required]`, templateName);
  await owner.waitForSelector(`${save}:disabled`);
  assert(await owner.evaluate(`document.querySelector('${visibility}').value`) === "__choose__",
    "A personal document should require an explicit template visibility");
  await hasText(owner, "#template-visibility-hint", "Choose who can use this template.");
  assert(await owner.evaluate(`document.querySelector('${visibility} option[value=""]').textContent`) ===
    "Workspace (all members)", "Expected the workspace visibility option");
  await owner.setSelectValue(visibility, "");
  await hasText(owner, "#template-visibility-hint", "Visible to every signed-in member of this workspace.");
  await owner.clickSelector(`${save}:enabled`);
  await absent(owner, saveDialog);
  const { items } = await api(owner, "/api/v1/templates");
  const template = items.find(item => item.name === templateName);
  assert(template?.createdBy === alice.user.id && template.teamId === null &&
    template.bodyMd.includes("RFC: Proposal title"), "Expected the RFC to be saved as a workspace template");

  await openPicker(bob.session, "Custom");
  await clickButton(bob.session, `${picker} .template-list`, templateName);
  await hasText(bob.session, `${picker} .template-preview h3`, templateName);
  await hasText(bob.session, `${picker} .template-preview pre`, "RFC: Proposal title");
  await absent(bob.session, `${picker} .template-delete`);
  await clickButton(bob.session, picker, "Close template picker");
  await absent(bob.session, picker);

  await owner.clickSelector(testId("nav-docs-home"));
  await openPicker(owner, "Custom");
  await clickButton(owner, `${picker} .template-list`, templateName);
  await hasText(owner, `${picker} .template-preview h3`, templateName);
  const start = alice.network.requests.length;
  await clickButton(owner, picker, "Delete template");
  await hasText(owner, `${picker} .template-delete`, "Confirm delete");
  await hasText(owner, `${picker} .template-preview h3`, templateName);
  assert(!alice.network.requests.slice(start).some(({ method }) => method === "DELETE"),
    "The first click should only ask for confirmation");
  await clickButton(owner, picker, "Confirm delete");
  await hasText(owner, `${picker} [role="status"]`, "No templates in this category.");
  const after = await api(bob.session, "/api/v1/templates");
  assert(!after.items.some(item => item.id === template.id), "The deleted template is still visible to Bob");
  await clickButton(owner, picker, "Close template picker");

  const team = await api(owner, "/api/v1/admin/teams", "POST", { name: "Release Engineering" });
  const teamDoc = await api(owner, "/api/v1/docs", "POST", { title: "Team rollout guide", teamId: team.id });
  assert(teamDoc.teamId === team.id, "Expected a document owned by the fixture team");
  await openEditor(owner, teamDoc);
  await openSaveTemplate(owner);
  await hasText(owner, "#template-visibility-hint", `Visible only to members of ${team.name} and workspace admins.`);
  assert(await owner.evaluate(`document.querySelector('${visibility}').value`) === team.id,
    "Save as template should default to the document's team");
  await owner.waitForSelector(`${save}:enabled`);
  await clickButton(owner, saveDialog, "Cancel");
  await absent(owner, saveDialog);
  await openEditor(owner, doc);
}

async function verifyPrint(session) {
  await hasText(session, svg, "Release");
  const hidden = [".editor-header", ".editor-toolbar", outline, ".comment-rail",
    ".doc-codebar select", diagramToggle];
  const styles = expression(selectors => selectors.map(selector => {
    const elements = [...document.querySelectorAll(selector)];
    return elements.length ? elements.map(el => getComputedStyle(el).display) : [];
  }), hidden);
  const screen = await session.evaluate(styles);
  for (const [index, displays] of screen.entries()) {
    assert(displays.length && displays.every(value => value !== "none"),
      `Expected ${hidden[index]} to be shown before emulating print`);
  }

  try {
    await session.send("Emulation.setEmulatedMedia", { media: "print" });
    const printed = await session.evaluate(styles);
    for (const [index, displays] of printed.entries()) {
      assert(displays.length && displays.every(value => value === "none"),
        `Print should hide ${hidden[index]}`);
    }
    await hasText(session, `${editor} p`, "Describe the problem");
    await hasText(session, `${editor} h1`, "RFC: Proposal title");
    await hasText(session, ".print-document-title", title);
    await hasText(session, svg, "Release");
  } finally {
    await session.send("Emulation.setEmulatedMedia", { media: "" });
  }
  const restored = await session.evaluate(styles);
  assert(JSON.stringify(restored) === JSON.stringify(screen), "Clearing print media should restore screen controls");
}

async function verifyMobileLayout(session, theme) {
  await session.waitForSelector(`html[data-theme="${theme}"]`);
  const layout = await session.evaluate(expression(async (titleSelector) => {
    await document.fonts.ready;
    const header = document.querySelector(".editor-header");
    const first = header.querySelector(".header-left").getBoundingClientRect();
    const actions = header.querySelector(".header-right");
    const second = actions.getBoundingClientRect();
    const rows = new Set([...actions.children].filter(el => el.getClientRects().length).map(el => {
      const rect = el.getBoundingClientRect();
      return Math.round(rect.top + rect.height / 2);
    }));
    const title = header.querySelector(titleSelector);
    const style = getComputedStyle(title);
    return {
      width: innerWidth,
      height: innerHeight,
      twoRows: first.height > 0 && second.top >= first.bottom && rows.size === 1,
      title: title.textContent.trim(),
      titleWidth: title.clientWidth,
      fontSize: parseFloat(style.fontSize),
      ellipsis: style.textOverflow === "ellipsis" && style.whiteSpace === "nowrap" &&
        style.overflowX === "hidden" && title.scrollWidth > title.clientWidth,
      scrollWidth: Math.max(document.documentElement.scrollWidth, document.body.scrollWidth, header.scrollWidth,
        document.querySelector(".editor-workspace").scrollWidth, document.querySelector(".workspace-split").scrollWidth),
    };
  }, docTitle));
  assert(layout.width === phone.width && layout.height === phone.height && layout.twoRows &&
    layout.scrollWidth <= phone.width && layout.title === title && layout.titleWidth >= 80 &&
    layout.fontSize >= 13 && layout.ellipsis, `Unexpected ${theme} mobile header layout: ${JSON.stringify(layout)}`);
}

async function verifyMobile(session) {
  await session.send("Emulation.setDeviceMetricsOverride", phone);
  try {
    await session.waitForSelector(more);
    for (const theme of ["light", "dark"]) {
      if (theme === "dark") {
        await session.clickSelector(more);
        await session.clickSelector(`.header-utility-menu ${testId("toggle-theme")}`);
      }
      await hasText(session, `html[data-theme="${theme}"] ${svg}`, "Release");
      await verifyMobileLayout(session, theme);
      for (const open of [true, false]) {
        await session.clickSelector(more);
        await session.clickSelector(`.header-utility-menu ${outlineToggle}[aria-expanded="${open}"]`);
        await absent(session, ".header-utility-menu");
        if (open) await absent(session, outline);
        else await hasText(session, outlineStats, "min read");
        await verifyMobileLayout(session, theme);
      }
    }
  } finally {
    await session.send("Emulation.clearDeviceMetricsOverride");
  }
}

try {
  const oidc = await startMockOidcProvider(OIDC_CLIENT_ID, OIDC_CLIENT_SECRET);
  const port = await allocateFreeTcpPort();
  assert(port !== 8080 && new URL(oidc.issuer).port !== "8080", "Expected ephemeral loopback ports");
  for (const name of Object.keys(process.env)) {
    if (name.startsWith("PARAPH__")) delete process.env[name];
  }
  Object.assign(process.env, {
    PARAPH__OIDC__ADMIN_GROUPS: "paraph-admins",
    PARAPH__STORAGE__DATA_DIR: join(scratch, "data"),
  });
  server = await startParaphServer({ dbUrl: `sqlite://${join(scratch, "m13.db")}`, oidcIssuer: oidc.issuer, port });
  const alice = await login(oidc, "Alice", true);
  const bob = await login(oidc, "Bob", false);

  console.log("[1/6] Docs Home asset requests and one-click blank document");
  await verifyNewDocument(alice.session, alice.network);

  console.log("[2/6] Plain document assets, outline hierarchy, scrollspy, and persistence");
  await verifyPlainOutline(alice.session, alice.network);

  console.log("[3/6] Engineering RFC picker and Mermaid editing, validation, and themes");
  const rfc = await createRfc(alice.session, alice.network);
  await verifyMermaid(alice.session);

  console.log("[4/6] Syntax highlighting, language selection, and attributed code suggestions");
  await verifyCodeSuggestion(alice.session, alice.user.displayName);

  console.log("[5/6] Template visibility, workspace sharing, and confirmed deletion");
  await verifySavedTemplate(alice, bob, rfc);

  console.log("[6/6] Print styles and 390x844 header in Light and Dark");
  await verifyPrint(alice.session);
  await verifyMobile(alice.session);

  for (const { session } of browsers) session.assertZeroErrors();
} finally {
  try {
    await Promise.all(browsers.map(browser => browser.shutdown()));
  } finally {
    try {
      await server?.stopGraceful();
    } finally {
      try {
        cleanup();
      } finally {
        removeScratch();
      }
    }
  }
}
assert(server.proc.exitCode === 0, "Paraph did not shut down cleanly");
console.log("PASS: Milestone 13 verified with zero console and page errors.");
