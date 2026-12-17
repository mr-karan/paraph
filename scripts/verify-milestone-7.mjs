#!/usr/bin/env bun
import { mkdirSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";
import { inflateRawSync } from "node:zlib";
import { LoroDoc } from "../packages/loro-prosemirror/src/wasm/paraph-core/paraph_core.js";
import { assert, pollUntil, scratchDir } from "./verify-milestone-3.mjs";
import {
  api, card, clickButton, converge, createDocument, key, selectText, snapshot, type, verify, waitFor,
} from "./verify-milestone-5.mjs";

const source = ".cm-content";
const criticToggle = '.raw-markdown input[type="checkbox"]';
const opener = '[data-testid="open-command-palette"]';
const dialog = ".palette-dialog";
const search = `${dialog} input`;
const option = `${dialog} [role="option"]`;
const documentOption = `${dialog} [aria-label="Documents"] [role="option"]`;
const previewDir = process.env.PARAPH_REVIEW_PREVIEW_DIR || scratchDir;
const png = Buffer.from("iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+jRZkAAAAASUVORK5CYII=", "base64");

async function press(session, char, code, modifiers = 0) {
  const args = { key: char, code, modifiers, windowsVirtualKeyCode: code.startsWith("Key") ? code.charCodeAt(3) : undefined };
  await session.send("Input.dispatchKeyEvent", { type: "keyDown", ...args });
  await session.send("Input.dispatchKeyEvent", { type: "keyUp", ...args });
}

async function replaceSource(session, markdown) {
  await session.evaluate(`document.querySelector(${JSON.stringify(source)}).focus()`);
  await press(session, "a", "KeyA", 2);
  await type(session, markdown);
}

async function addComment(session, phrase, body, { sendAnyway = false } = {}) {
  await selectText(session, phrase);
  await press(session, "m", "KeyM", 3);
  await session.setInputValue('[data-testid="comment-input"]', body);
  await session.clickSelector('[data-card-id="draft"] button[type="submit"]');
  if (sendAnyway) {
    await session.waitForSelector('[data-testid="mention-acl-prompt"] > button:not(:disabled)');
    await clickButton(session, '[data-testid="mention-acl-prompt"]', "Send anyway");
  }
  await waitFor(session, `comment on ${phrase}`, `[...document.querySelectorAll("[data-comment-id]")].some(
    el => el.textContent === ${JSON.stringify(phrase)} && el.dataset.commentId !== "draft")`);
}

async function chooseFile(session, selector, file) {
  await session.send("Page.setInterceptFileChooserDialog", { enabled: true });
  let timer;
  let onMessage;
  try {
    const chosen = new Promise((resolve, reject) => {
      timer = setTimeout(() => reject(new Error(`File chooser did not open for ${selector}`)), 5_000);
      onMessage = ({ data }) => {
        const event = JSON.parse(data);
        if (event.method === "Page.fileChooserOpened") resolve(event.params.backendNodeId);
      };
      session.ws.addEventListener("message", onMessage);
    });
    const [backendNodeId] = await Promise.all([chosen, session.clickSelector(selector)]);
    await session.send("DOM.setFileInputFiles", { backendNodeId, files: [file] });
  } finally {
    clearTimeout(timer);
    session.ws.removeEventListener("message", onMessage);
    await session.send("Page.setInterceptFileChooserDialog", { enabled: false });
  }
}

async function screenshot(session, name) {
  await session.evaluate("new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))");
  const { data } = await session.send("Page.captureScreenshot", { format: "png" });
  writeFileSync(join(previewDir, `${name}.png`), Buffer.from(data, "base64"));
}

async function openPalette(session) {
  await press(session, "k", "KeyK", 2);
  await waitFor(session, "palette search focused", `document.activeElement === document.querySelector(${JSON.stringify(search)})`);
}

async function paletteOption(session, query, label, selector = option) {
  await session.setInputValue(search, query);
  await waitFor(session, `palette result ${label}`, `[...document.querySelectorAll(${JSON.stringify(selector)})]
    .some(el => !el.disabled && el.querySelector("span")?.textContent === ${JSON.stringify(label)})`);
}

async function request(session, path) {
  const origin = await session.evaluate("location.origin");
  const cookies = await session.getCookies(origin);
  return fetch(new URL(path, origin), { headers: { Cookie: cookies.map(({ name, value }) => `${name}=${value}`).join("; ") } });
}

function zipEntries(buffer) {
  const entries = new Map();
  let offset = 0;
  while (buffer.readUInt32LE(offset) === 0x04034b50) {
    const flags = buffer.readUInt16LE(offset + 6);
    const method = buffer.readUInt16LE(offset + 8);
    const size = buffer.readUInt32LE(offset + 18);
    const nameLength = buffer.readUInt16LE(offset + 26);
    const extraLength = buffer.readUInt16LE(offset + 28);
    const name = buffer.toString("utf8", offset + 30, offset + 30 + nameLength);
    assert((flags & 8) === 0 && (method === 0 || method === 8), `Unsupported ZIP entry ${name}`);
    const start = offset + 30 + nameLength + extraLength;
    const data = buffer.subarray(start, start + size);
    entries.set(name, method === 8 ? inflateRawSync(data) : data);
    offset = start + size;
  }
  assert(buffer.readUInt32LE(offset) === 0x02014b50, "Missing ZIP central directory");
  return entries;
}

await verify("Milestone 7 verified with zero console/page errors", async (login) => {
  mkdirSync(previewDir, { recursive: true });
  // Chromium pointer flags: coarse = 2, fine = 4. Model a laptop with a trackpad and touch.
  const owner = await login("Morgan", ["--blink-settings=primaryPointerType=4,availablePointerTypes=6"]);

  await openPalette(owner);
  await paletteOption(owner, "new document", "New Document");
  await key(owner, "Enter");
  await owner.waitForEditorLive();
  await owner.waitForSelector(".ProseMirror:focus");
  await type(owner, "First draft");
  await waitFor(owner, "typing immediately after palette creation", 'document.querySelector(".ProseMirror").textContent === "First draft"');

  const writer = await login("Taylor");
  const reader = await login("Casey");
  const outsider = await login("Riley");
  const paragraphs = ["Para 1 🐈 anchor phraze", "Para 2 draft text", "Para 3 baseline"];
  const prefix = "Please keep the original wording. ".repeat(3);
  const names = "@Priya Nair and @Fernway";
  const mentions = "@[Priya Nair](user:00000000-0000-4000-8000-000000000001) and @[Fernway](team:00000000-0000-4000-8000-000000000002)";
  const tail = ". Check the context before editing. Review complete.";
  const body = prefix + mentions + tail;
  const note = prefix + names + tail;
  const docPath = await createDocument(owner, paragraphs, [[writer, "suggest"], [reader, "view"]]);
  const docUrl = await owner.evaluate("location.href");
  const baseline = (await snapshot(owner)).markdown;

  console.log("[source] Cursor alignment, preserved suggestions, and grouped undo");
  await addComment(owner, "anchor", body, { sendAnyway: true });
  await addComment(owner, "baseline", "Keep the baseline wording.");
  await selectText(writer, "Para 3");
  await type(writer, "Section 3");
  const original = await converge([owner, writer], baseline, 1);
  const suggestion = original.open[0];
  await clickButton(owner, card(suggestion.id), "Reply");
  await owner.setInputValue(`${card(suggestion.id)} textarea`, "Reply on this suggestion.");
  await owner.clickSelector(`${card(suggestion.id)} button[type="submit"]`);
  const threads = await pollUntil("persisted suggestion reply", async () => {
    const { comments } = await api(owner, `${docPath}/comments`);
    return comments.some((thread) => thread.suggestionId === suggestion.id) && comments;
  });
  const reply = threads.find((thread) => thread.suggestionId === suggestion.id);
  const anchored = threads.filter((thread) => !thread.suggestionId);
  assert(reply && anchored.length === 2, "Expected one suggestion thread and two anchored comment threads");
  await clickButton(owner, ".surface-toggle", "Markdown");
  await owner.waitForSelector(source);
  await owner.navigate(`${docUrl}#thread-${reply.id}`);
  await waitFor(owner, "suggestion deep link returns to Rich", `!document.querySelector(".raw-markdown")
    && document.querySelector(${JSON.stringify(`${card(suggestion.id)}.suggestion-focused`)}) !== null`);

  await press(owner, "M", "KeyM", 10);
  await owner.waitForSelector(source);
  await waitFor(owner, "merged gutter badges", `(() => {
    const rows = [...document.querySelectorAll(".source-badges")].filter(el => !el.closest('[style*="hidden"]'));
    return rows.some(el => el.querySelector(".source-badge-comment") && el.querySelector(".source-badge-suggestion"));
  })()`);
  await owner.clickSelector(criticToggle);
  await waitFor(owner, "exact CriticMarkup UTF-16 spans", `(() => {
    const lines = [...document.querySelectorAll(".cm-line")].map(line => line.textContent).join("\\n");
    return lines.includes(${JSON.stringify(`🐈 {==anchor==}{>>Morgan: ${note.slice(0, 160)}<<}`)}) &&
      lines.includes("{==baseline==}{>>Morgan: Keep the baseline wording.<<}") && !lines.includes("Review complete.");
  })()`);
  await screenshot(owner, "raw-markdown-light");
  await owner.clickSelector(criticToggle);

  const rewritten = baseline.replace("draft text", "revised text");
  await replaceSource(owner, rewritten);
  await pollUntil("first idle Markdown save", async () => (await snapshot(owner)).markdown === rewritten);
  const corrected = rewritten.replace("phraze", "phrase");
  await replaceSource(owner, corrected);
  await clickButton(owner, ".surface-toggle", "Rich");
  const updated = await converge([owner, writer], corrected, 1);
  assert(updated.open[0].id === suggestion.id, "Untouched suggestion was replaced");
  for (const thread of anchored) {
    await waitFor(owner, `retained anchor for ${thread.quotedText}`, `document.querySelector(
      '[data-comment-id="${thread.id}"]')?.textContent === ${JSON.stringify(thread.quotedText)}`);
  }
  const refreshed = await api(owner, `${docPath}/comments`);
  assert(refreshed.comments.filter(({ id }) => anchored.some((thread) => thread.id === id))
    .every(({ anchorOrphaned }) => !anchorOrphaned), "An untouched comment was orphaned");
  await waitFor(owner, "rich focus restored", 'document.activeElement?.classList.contains("ProseMirror")');
  await key(owner, "z", 2);
  const undone = await converge([owner, writer], baseline, 1);
  assert(undone.pm === original.pm, "A single Mod-Z did not undo both Markdown commits");

  console.log("[recovery] Discard a Markdown draft rejected by the parser");
  await clickButton(owner, ".surface-toggle", "Markdown");
  await replaceSource(owner, `${"> ".repeat(64)}Too deeply nested`);
  await waitFor(owner, "failed Markdown save", 'document.querySelector(".raw-markdown [role=alert]")?.textContent.includes("Could not save Markdown")');
  await screenshot(owner, "raw-markdown-error");
  const discard = '.raw-markdown [data-testid="discard-markdown"]';
  assert(await owner.evaluate(`Boolean(document.querySelector(${JSON.stringify(discard)}))`),
    "The rejected source draft has no discard control");
  await clickButton(owner, ".raw-markdown", "Discard changes");
  await waitFor(owner, "discarded draft and cleared failure", `!document.querySelector(${JSON.stringify(discard)})
    && !document.querySelector(".raw-markdown [role='alert'], .suggestion-toast")
    && document.querySelector(".cm-line")?.textContent.includes("anchor phraze")`);
  await clickButton(owner, ".surface-toggle", "Rich");
  await waitFor(owner, "returned to Rich after discarding", '!document.querySelector(".raw-markdown")');
  assert((await snapshot(owner)).pm === original.pm, "Discarding a rejected draft changed the accepted document");

  console.log("[roles] Source suggestions are attributed and viewing is read-only");
  await clickButton(writer, ".surface-toggle", "Markdown");
  await writer.waitForSelector(source);
  assert(await writer.evaluate('document.querySelector(".cm-content").isContentEditable'), "Suggest-role source is read-only");
  const proposed = baseline.replace("draft text", "proposed text");
  await replaceSource(writer, proposed);
  await writer.evaluate("window.confirm = () => { window.draftPrompt = true; return false; }");
  await writer.clickSelector('[data-testid="nav-docs-home"]');
  await waitFor(writer, "unsubmitted source survived cancelled navigation",
    'window.draftPrompt && document.querySelector(".cm-content")?.textContent.includes("proposed text")');
  await writer.evaluate("delete window.confirm");
  await openPalette(writer);
  assert((await snapshot(writer)).open.length === 1, "Opening the palette submitted an unfinished source suggestion");
  await press(writer, "Escape", "Escape");
  await clickButton(writer, ".surface-toggle", "Rich");
  const suggested = await converge([owner, writer], baseline, 2);
  const newSuggestion = suggested.open.find(({ id }) => id !== suggestion.id);
  assert(newSuggestion?.authorName === "Taylor", `Expected Taylor's source suggestion, got ${JSON.stringify(newSuggestion)}`);
  const fork = new LoroDoc();
  try {
    fork.import(Uint8Array.from(await owner.evaluate("window.__PARAPH_TEST_HOOK__.exportSnapshot()")));
    fork.acceptSuggestion(newSuggestion.id);
    assert(fork.projectMarkdown(false) === proposed, "Accepting Taylor's suggestion did not produce the exact source edit");
  } finally {
    fork.free();
  }

  await owner.clickSelector('[data-testid="mode-suggesting"]');
  await clickButton(owner, ".surface-toggle", "Markdown");
  await replaceSource(owner, baseline.replace("phraze", "phrase"));
  await clickButton(owner, ".raw-markdown", "Suggest changes");
  const ownerSuggestion = await converge([owner, writer], baseline, 3);
  assert(ownerSuggestion.open.some(({ authorName }) => authorName === "Morgan"), "Owner's Suggesting mode changed the baseline");

  await clickButton(reader, ".surface-toggle", "Markdown");
  await reader.waitForSelector(source);
  assert(await reader.evaluate('!document.querySelector(".cm-content").isContentEditable'), "View role can edit Markdown");
  await owner.clickSelector('[data-testid="mode-viewing"]');
  await waitFor(owner, "owner Viewing source read-only", '!document.querySelector(".cm-content").isContentEditable');
  await clickButton(owner, ".surface-toggle", "Rich");
  await owner.clickSelector('[data-testid="mode-editing"]');

  console.log("[attachments and exports] Upload through the picker and verify server artifacts");
  await selectText(owner, "Para 1", 0, 0);
  const pngPath = join(scratchDir, "sample.png");
  writeFileSync(pngPath, png);
  await chooseFile(owner, 'button[aria-label="Insert image"]', pngPath);
  const image = 'img[src^="/api/v1/attachments/"]';
  await waitFor(owner, "decoded image", `(() => {
    const img = document.querySelector(${JSON.stringify(image)});
    return img?.complete && img.naturalWidth > 0;
  })()`);
  const attachment = await owner.evaluate(`document.querySelector(${JSON.stringify(image)}).getAttribute("src")`);
  const attachmentResponse = await request(owner, attachment);
  assert(attachmentResponse.ok && attachmentResponse.headers.get("content-security-policy")?.includes("sandbox"),
    "Authorized image must have sandbox CSP");
  assert((await fetch(new URL(attachment, docUrl))).status === 401, "Anonymous attachment download did not require authentication");
  assert((await request(outsider, attachment)).status === 403, "Unshared attachment download was not forbidden");

  await owner.clickSelector(".export-trigger");
  await owner.waitForSelector(".export-menu [role='menuitem']");
  const exports = await owner.evaluate('[...document.querySelectorAll(".export-menu a")].map(el => el.href)');
  assert(exports.length === 3, "Export menu did not expose all three formats");
  await press(owner, "Escape", "Escape");
  const [md, critic, zip] = await Promise.all(exports.map((url) => request(owner, url)));
  assert([md, critic, zip].every((res) => res.ok), "An export request failed");
  assert(md.headers.get("content-type")?.startsWith("text/markdown") && zip.headers.get("content-type") === "application/zip",
    "Export MIME types do not match the selected formats");
  const clean = await md.text();
  const annotated = await critic.text();
  assert(clean.includes("Para 2 draft text") && !clean.includes("{==") && !clean.includes("Section 3"), "Clean export changed accepted content");
  assert(annotated.includes(`{==anchor==}{>>Morgan: ${note}<<}`), "CriticMarkup export lost anchor characters or comment text");
  assert(annotated.includes("{==baseline==}{>>Morgan: Keep the baseline wording.<<}"), "CriticMarkup export lost the last comment");
  const entries = zipEntries(Buffer.from(await zip.arrayBuffer()));
  assert(entries.get("document.md")?.toString() === clean && entries.get("document.critic.md")?.toString() === annotated,
    "ZIP Markdown differs from the standalone exports");
  assert(entries.get("threads.json")?.toString().includes("Review complete."), "ZIP did not preserve the full thread");
  assert([...entries].some(([name, data]) => name.startsWith("attachments/") && data.equals(png)), "ZIP is missing the uploaded PNG");

  console.log("[palette and import] Import Markdown, jump to a heading, search FTS5, and change theme");
  await owner.clickSelector('[data-testid="nav-docs-home"]');
  await owner.waitForSelector(`.home-header ${opener}`);
  assert(await owner.evaluate('matchMedia("(pointer: fine) and (any-pointer: coarse)").matches'),
    "The laptop check requires a fine primary pointer and an available coarse pointer");
  assert(await owner.evaluate(`document.querySelector('${opener} kbd').checkVisibility()`), "Desktop shortcut is hidden");
  await owner.send("Emulation.setTouchEmulationEnabled", { enabled: true });
  assert(await owner.evaluate('matchMedia("(width >= 768px) and (pointer: coarse)").matches'),
    "The touch check requires a coarse primary pointer at desktop width");
  await waitFor(owner, "touch search icon and hidden shortcuts", `document.querySelector('${opener} svg').checkVisibility()
    && !document.querySelector('${opener} kbd').checkVisibility()
    && !document.querySelector('.search-box .kbd').checkVisibility()`);
  await owner.clickSelector(opener);
  await owner.waitForSelector(search);
  await press(owner, "Escape", "Escape");
  await owner.send("Emulation.setTouchEmulationEnabled", { enabled: false });
  const failedPath = join(scratchDir, "rejected.md");
  writeFileSync(failedPath, "# Rejected import fixture\n");
  await owner.evaluate(`(() => {
    const request = window.fetch;
    window.fetch = (input, init) => {
      if (typeof input !== "string" || !input.endsWith("/import-markdown")) return request(input, init);
      window.fetch = request;
      return Promise.reject(new TypeError("Test import unavailable"));
    };
  })()`);
  await chooseFile(owner, 'button[aria-label="Import .md"]', failedPath);
  await waitFor(owner, "failed import feedback", `document.querySelector('[data-testid="docs-error-banner"]')?.textContent.includes("Could not import")`);
  const trash = await api(owner, "/api/v1/docs?status=trash");
  assert(trash.items.some(({ title }) => title === "Rejected import fixture"),
    "A failed import left the new document outside Trash");

  const mdPath = join(scratchDir, "meeting.md");
  writeFileSync(mdPath, "# Review notes\n\nOpening paragraph.\n\n## Deployment checklist\n\nReady for review.\n");
  await chooseFile(owner, 'button[aria-label="Import .md"]', mdPath);
  await owner.waitForEditorLive();
  await waitFor(owner, "imported heading and paragraph", `document.querySelector(".ProseMirror h2")?.textContent === "Deployment checklist"
    && document.querySelector(".ProseMirror p:last-child")?.textContent === "Ready for review."`);
  const title = await owner.evaluate('document.querySelector(".ProseMirror h1")?.textContent');
  assert(title === "Review notes", "The import dropped the title heading");
  const other = await api(owner, "/api/v1/docs", "POST", { title: "Release handover" });

  await owner.evaluate('window.__PARAPH_TEST_HOOK__.editor.view.focus()');
  await openPalette(owner);
  await paletteOption(owner, "deploy", "Deployment checklist");
  await press(owner, "End", "End");
  await key(owner, "Enter");
  await waitFor(owner, "heading focused with selection", `(() => {
    const editor = window.__PARAPH_TEST_HOOK__.editor;
    return editor.view.hasFocus() && editor.state.selection.$from.parent.textContent === "Deployment checklist"
      && editor.state.selection.$from.parentOffset === 0;
  })()`);

  await openPalette(owner);
  await press(owner, "Escape", "Escape");
  await waitFor(owner, "editor focus after Escape", 'document.activeElement?.classList.contains("ProseMirror")');
  await openPalette(owner);
  await paletteOption(owner, "toggle dark theme", "Toggle Dark Theme");
  await key(owner, "Enter");
  await waitFor(owner, "dark theme", 'document.documentElement.dataset.theme === "dark"');
  await owner.clickSelector(opener);
  await waitFor(owner, "palette results loaded", `document.querySelector(${JSON.stringify(dialog + ' [aria-label="Documents"]')}) !== null`);
  await screenshot(owner, "palette-dark");

  await owner.send("Emulation.setDeviceMetricsOverride", { width: 390, height: 844, deviceScaleFactor: 1, mobile: true });
  const widths = await owner.evaluate(`(() => {
    const nodes = [document.documentElement, document.querySelector(".palette-dialog"), document.querySelector(".app-header")];
    return [innerWidth, ...nodes.map(el => el.scrollWidth - el.clientWidth)];
  })()`);
  assert(widths[0] === 390 && widths.slice(1).every((width) => width <= 0), `Horizontal overflow at 390px: ${widths}`);
  const nativeHeaderFits = await owner.evaluate(`(() => {
    document.documentElement.dataset.native = "true";
    const header = document.querySelector(".editor-header");
    const fits = header.scrollWidth <= header.clientWidth && header.getBoundingClientRect().right <= innerWidth
      && header.querySelector('${opener} svg').checkVisibility();
    delete document.documentElement.dataset.native;
    return fits;
  })()`);
  assert(nativeHeaderFits, "The native editor header must fit its search icon at 390px");
  assert(await owner.evaluate(`document.querySelector('${opener} svg').checkVisibility()
    && !document.querySelector('${opener} kbd').checkVisibility()
    && !document.querySelector('.palette-search kbd').checkVisibility()`), "Phone palette shortcuts are visible or the search icon is hidden");
  await press(owner, "Escape", "Escape");
  await owner.clickSelector(opener);
  await owner.waitForSelector(search);
  await screenshot(owner, "palette-mobile");
  await owner.send("Emulation.clearDeviceMetricsOverride");

  await owner.evaluate(`(() => {
    const request = window.fetch;
    window.fetch = async (input, init) => {
      if (typeof input !== "string" || !input.startsWith("/api/v1/docs?q=")) return request(input, init);
      window.fetch = request;
      await new Promise(resolve => { window.releasePaletteSearch = resolve; });
      return request(input, init);
    };
  })()`);
  await owner.setInputValue(search, "release hand");
  await waitFor(owner, "palette query in flight", 'typeof window.releasePaletteSearch === "function"');
  assert(await owner.evaluate(`document.querySelectorAll(${JSON.stringify(documentOption)}).length > 1`),
    "The palette cleared its previous results during a search");
  await owner.evaluate("window.releasePaletteSearch()");
  await waitFor(owner, "matching FTS5 results", `document.querySelector(${JSON.stringify(documentOption + ':not(:disabled)')})?.textContent.includes(${JSON.stringify(other.title)})`);
  assert(await owner.evaluate(`document.querySelectorAll(${JSON.stringify(documentOption)}).length === 1`),
    "The FTS5 query should exclude unrelated documents");
  await key(owner, "Enter");
  await waitFor(owner, "FTS5 result navigation", `location.pathname === ${JSON.stringify(`/d/${other.slug}`)}`);
  await owner.waitForEditorLive();
  await owner.clickSelector(".export-trigger");
  await waitFor(owner, "revision import menu", `[...document.querySelectorAll('.export-menu [role="menuitem"]')]
    .some(el => el.textContent.includes("Import .md revision"))`);
  await owner.clickSelector('.export-menu [role="menuitem"]:last-child');
  const revisionInput = '.import-dialog input[type="file"]';
  await owner.waitForSelector(revisionInput);
  await chooseFile(owner, revisionInput, mdPath);
  await clickButton(owner, ".import-dialog", "Import revision");
  await waitFor(owner, "imported revision stats and editor update", `document.querySelector(".suggestion-toast")?.textContent.includes("Imported Markdown")
    && document.querySelector(".ProseMirror h2")?.textContent === "Deployment checklist"`);

  await owner.clickSelector('[data-testid="nav-docs-home"]');
  await openPalette(owner);
  await paletteOption(owner, "toggle light theme", "Toggle Light Theme");
  await key(owner, "Enter");
  await waitFor(owner, "light theme on Documents", 'document.documentElement.dataset.theme === "light"');

  console.log("[source] Repository Markdown, inert destinations and collaborative undo");
  const repositoryPath = await createDocument(owner, ["Repository"], [[writer, "suggest"]]);
  await clickButton(owner, ".surface-toggle", "Markdown");
  await owner.waitForSelector(source);
  const repository = "Nearby [guide](docs/index.md) ![shot](./assets/a.png)\n\n[![CI](https://img.shields.io/a)](https://example.com/build)\n\nClaim.[^1]\n\n[^1]: One\n\n    Two\n\n2. [x] deploy";
  await replaceSource(owner, repository);
  await clickButton(owner, ".surface-toggle", "Rich");
  await converge([owner, writer], repository, 0);
  await waitFor(writer, "inert paths and structured footnotes", `(() => {
    const root = document.querySelector(".ProseMirror");
    return root.querySelector('[data-destination="docs/index.md"]') && root.querySelector("ol[start='2']")
      && root.querySelector("sup") && root.querySelector("aside")?.textContent.includes("Two")
      && root.textContent.includes("./assets/a.png") && !root.querySelector("a[href], img[src]");
  })()`);
  // Keep the nearby rich edit outside the 500 ms undo group for the import.
  await sleep(550);
  await selectText(owner, "Nearby");
  await type(owner, "Edited");
  await converge([owner, writer], repository.replace("Nearby", "Edited"), 0);
  await key(owner, "z", 2);
  await converge([owner, writer], repository, 0);
  await clickButton(writer, ".surface-toggle", "Markdown");
  await writer.waitForSelector(source);
  await replaceSource(writer, repository.replace("docs/index.md", "../new.md"));
  await clickButton(writer, ".surface-toggle", "Rich");
  const redirect = await converge([owner, writer], repository, 1);
  await waitFor(owner, "old and proposed link in card", `(() => {
    const text = document.querySelector(".suggestion-summary")?.textContent;
    return text?.includes("docs/index.md") && text.includes("../new.md");
  })()`);
  await clickButton(owner, card(redirect.open[0].id), "Reject suggestion");
  await converge([owner, writer], repository, 0);
  await clickButton(owner, ".surface-toggle", "Markdown");
  await owner.waitForSelector(source);
  await replaceSource(owner, repository + "\n\n<b>raw</b>");
  await waitFor(owner, "HTML warning", 'document.querySelector(".raw-markdown [role=alert]")?.textContent.includes("HTML")');

  console.log("[recovery] Preserve unsubmitted source when write access is removed");
  await waitFor(writer, "last rich edit", 'document.querySelector(".ProseMirror")?.textContent.includes("raw")');
  const { user } = await api(writer, "/api/v1/auth/me");
  await clickButton(writer, ".surface-toggle", "Markdown");
  await writer.waitForSelector(source);
  const draft = "Unsubmitted **proposal** with a trailing space ";
  await replaceSource(writer, draft);
  const visibleDraft = await writer.evaluate(`Array.from(document.querySelectorAll(".cm-line"), line => line.textContent).join("\\n")`);
  assert(visibleDraft.includes(draft), "Source edit was missing before downgrade");
  await writer.evaluate(`Object.defineProperty(navigator, "clipboard", {
    value: { writeText: async text => { window.copiedDraft = text; } }
  })`);
  await api(owner, `${repositoryPath}/members/${user.id}`, "PATCH", { role: "view" });
  await writer.waitForSelector('[data-testid="offline-rescue-banner"]');
  await clickButton(writer, ".rescue-actions", "Copy Markdown diff");
  const copied = await writer.evaluate("window.copiedDraft");
  assert(copied === visibleDraft, `Role downgrade changed the source draft to ${JSON.stringify(copied)}`);
});
