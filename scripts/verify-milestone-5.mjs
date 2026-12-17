#!/usr/bin/env bun
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";
import {
  allocateFreeTcpPort, assert, cleanup, launchChromiumBrowser, OIDC_CLIENT_ID,
  OIDC_CLIENT_SECRET, pollUntil, scratchDir, startMockOidcProvider, startParaphServer,
} from "./verify-milestone-3.mjs";
import initParaphCore, { LoroDoc } from "../packages/loro-prosemirror/src/wasm/paraph-core/paraph_core.js";

export async function verify(passMessage, run) {
  const browsers = [];
  let server;
  let oidc;
  try {
    await initParaphCore({
      module_or_path: readFileSync(new URL("../packages/loro-prosemirror/src/wasm/paraph-core/paraph_core_bg.wasm", import.meta.url)),
    });
    oidc = await startMockOidcProvider(OIDC_CLIENT_ID, OIDC_CLIENT_SECRET);
    server = await startParaphServer({
      dbUrl: `sqlite://${join(scratchDir, "review.db")}`,
      oidcIssuer: oidc.issuer,
      port: await allocateFreeTcpPort(),
    });
    await run(async (name, browserArgs) => {
      const sub = name.toLowerCase();
      const browser = await launchChromiumBrowser(name, join(scratchDir, sub), browserArgs);
      browsers.push(browser);
      oidc.setNextIdentity({ sub, name, email: `${sub}@paraph.test`, groups: ["paraph-users"] });
      const session = browser.session;
      await session.navigate(server.baseUrl);
      await session.clickSelector('[data-testid="btn-oidc-login"]');
      await session.waitForSelector('[data-testid="btn-new-doc"]');
      return session;
    });
    for (const browser of browsers) browser.session.assertZeroErrors();
    console.log(passMessage);
  } catch (error) {
    console.error("FAIL:", error instanceof Error ? error.stack : error);
    process.exitCode = 1;
  } finally {
    oidc?.server.close();
    await Promise.allSettled([...browsers.map((browser) => browser.shutdown()), server?.stopGraceful()]);
    cleanup();
  }
}

export async function api(session, path, method = "GET", body) {
  const result = await session.evaluate(`(async () => {
    const response = await fetch(${JSON.stringify(path)}, {
      method: ${JSON.stringify(method)},
      headers: { "Content-Type": "application/json" },
      body: ${JSON.stringify(JSON.stringify(body))},
    });
    return { status: response.status, envelope: await response.json() };
  })()`);
  assert(result.status >= 200 && result.status < 300, `${method} ${path} returned ${JSON.stringify(result)}`);
  return result.envelope.data;
}

export async function waitFor(session, label, expression) {
  return pollUntil(`${session.label} ${label}`, () => session.evaluate(expression, 4_000));
}

export async function createDocument(owner, paragraphs, members) {
  const home = await owner.evaluate("location.origin");
  await owner.navigate(home);
  await owner.clickSelector('[data-testid="btn-new-doc"]');
  await owner.waitForEditorLive();
  const url = await owner.evaluate("location.href");
  const slug = new URL(url).pathname.split("/").at(-1);
  const { id } = await api(owner, `/api/v1/docs/${slug}`);
  const path = `/api/v1/docs/${id}`;
  await owner.evaluate(`window.__PARAPH_TEST_HOOK__.editor.commands.setContent({
    type: "doc", content: ${JSON.stringify(paragraphs)}.map(text =>
      ({ type: "paragraph", content: text ? [{ type: "text", text }] : [] })),
  })`);
  for (const [session, role] of members) {
    const { user } = await api(session, "/api/v1/auth/me");
    await api(owner, `${path}/members`, "POST", { userId: user.id, role });
    await session.navigate(url);
    await session.waitForEditorLive();
    await waitFor(session, `role ${role} and seeded prose`, `window.__PARAPH_TEST_HOOK__.getRole() === ${JSON.stringify(role)}
      && window.__PARAPH_TEST_HOOK__.editor.state.doc.firstChild.textContent === ${JSON.stringify(paragraphs[0])}`);
  }
  return path;
}

export async function selectText(session, text, start = 0, end = text.length) {
  const found = await session.evaluate(`(() => {
    const editor = window.__PARAPH_TEST_HOOK__.editor;
    const text = ${JSON.stringify(text)};
    let found;
    editor.state.doc.descendants((node, pos) => {
      if (found === undefined && node.isTextblock && node.textContent.includes(text)) {
        found = pos + 1 + node.textContent.indexOf(text);
      }
    });
    if (found === undefined) return false;
    editor.view.focus();
    return editor.commands.setTextSelection({ from: found + ${start}, to: found + ${end} });
  })()`);
  assert(found, `${session.label} could not select "${text}"`);
  // The selection toolbar follows on a later frame. A click before that uses its old position.
  await session.evaluate(`new Promise(resolve => {
    let frames = 3;
    (function next() { frames-- ? requestAnimationFrame(next) : resolve(true); })();
  })`);
}

export async function key(session, key, modifiers = 0) {
  const codes = { Escape: 27, ArrowUp: 38, Tab: 9, ArrowRight: 39, ArrowDown: 40, Enter: 13, Backspace: 8, Delete: 46, z: 90, Z: 90 };
  const data = { key, modifiers, code: key.toLowerCase() === "z" ? "KeyZ" : key, windowsVirtualKeyCode: codes[key] };
  await session.send("Input.dispatchKeyEvent", { type: "keyDown", ...data });
  await session.send("Input.dispatchKeyEvent", { type: "keyUp", ...data });
}

export async function type(session, text) {
  await session.send("Input.insertText", { text });
}

export async function paste(session, text) {
  await session.evaluate(`(() => {
    const clipboardData = new DataTransfer();
    clipboardData.setData("text/plain", ${JSON.stringify(text)});
    window.__PARAPH_TEST_HOOK__.editor.view.dom.dispatchEvent(
      new ClipboardEvent("paste", { clipboardData, bubbles: true, cancelable: true }),
    );
  })()`);
}

export function card(id) {
  return `[data-suggestion-card="${id}"]`;
}

export async function cards(session, count) {
  await waitFor(session, `${count} suggestion cards`, `document.querySelectorAll(".comment-rail [data-suggestion-card]").length === ${count}`);
  return session.evaluate(`Array.from(document.querySelectorAll(".comment-rail [data-suggestion-card]"),
    el => ({ id: el.dataset.suggestionCard, parent: el.dataset.parentSuggestion ?? null, text: el.innerText }))`);
}

export async function clickButton(session, container, label) {
  const selector = `${container} button`;
  const id = await session.evaluate(`(() => {
    const button = [...document.querySelectorAll(${JSON.stringify(selector)})].find(
      el => (el.getAttribute("aria-label") || el.textContent.trim()) === ${JSON.stringify(label)});
    if (!button || button.disabled) return null;
    button.dataset.verifyButton = "true";
    return "[data-verify-button]";
  })()`);
  assert(id, `${session.label} could not find enabled "${label}" in ${container}`);
  try {
    await session.clickSelector(id);
  } finally {
    await session.evaluate('document.querySelector("[data-verify-button]")?.removeAttribute("data-verify-button")');
  }
}

export async function snapshot(session) {
  const bytes = await session.evaluate("window.__PARAPH_TEST_HOOK__.exportSnapshot()");
  const doc = new LoroDoc();
  try {
    doc.import(Uint8Array.from(bytes));
    doc.validateSchema();
    return { markdown: doc.projectMarkdown(false), pm: doc.exportPmJson(false), open: doc.extractOpenSuggestions() };
  } finally {
    doc.free();
  }
}

export async function converge(sessions, expected, count) {
  let latest;
  try {
    return await pollUntil(`${count} open suggestions and Markdown ${JSON.stringify(expected)} converge`, async () => {
      latest = await Promise.all(sessions.map(snapshot));
      return latest.every((state) => state.open.length === count && state.markdown === expected && state.pm === latest[0].pm)
        ? latest[0] : false;
    });
  } catch (error) {
    throw new Error(`${error.message}
${JSON.stringify(latest?.map(({ markdown, open }) => ({ markdown, open })))}`);
  }
}

export async function screenshot(session, env, name) {
  const dir = process.env[env];
  if (!dir) return;
  const { data } = await session.send("Page.captureScreenshot", { format: "png" });
  writeFileSync(join(dir, `${name}.png`), Buffer.from(data, "base64"));
}

async function verifySelectionAndBlocks(owner, writer) {
  const original = ["First", "Keep these words", "Last"];
  await createDocument(owner, original, [[writer, "suggest"]]);
  const bar = ".selection-toolbar";
  const link = bar + ' [aria-label="Link"]';
  const field = bar + " input";
  await selectText(owner, "these");
  await owner.waitForSelector(bar);
  assert(await owner.evaluate('document.activeElement.matches(".ProseMirror")'), "Selection toolbar stole focus");
  for (const title of ["Bold", "Italic", "Strikethrough", "Inline Code"]) {
    const button = bar + ' [aria-label="' + title + '"]';
    await owner.clickSelector(button);
    await owner.waitForSelector(button + ".is-active");
    await owner.clickSelector(button);
    await waitFor(owner, "format removed", `!document.querySelector('${button}.is-active')`);
  }
  await owner.clickSelector(link);
  await owner.waitForSelector(field + ":focus");
  await key(owner, "Escape");
  await owner.waitForSelector(link);
  await owner.clickSelector(link);
  await owner.setInputValue(field, "javascript:alert(1)");
  await key(owner, "Enter");
  await owner.waitForSelector(bar + ' [role="alert"]');
  for (const url of ["https://example.org/a", "https://example.org/b"]) {
    await owner.setInputValue(field, url);
    await key(owner, "Enter");
    await owner.waitForSelector('.ProseMirror a[href="' + url + '"]');
    await owner.clickSelector(link);
    await waitFor(owner, "existing URL", `document.querySelector('${field}')?.value === '${url}'`);
  }
  await clickButton(owner, bar, "Remove");
  await waitFor(owner, "link removed", '!document.querySelector(".ProseMirror a")');
  await key(owner, "Escape");
  await waitFor(owner, "selection toolbar dismissed", `!document.querySelector('${bar}')`);
  await selectText(owner, "Keep");
  await owner.clickSelector('[data-testid="add-comment-selection"]');
  await owner.setInputValue('[data-testid="comment-input"]', "Keep this anchor");
  await owner.clickSelector('[data-card-id="draft"] button[type="submit"]');
  const highlight = '.comment-highlight:not([data-comment-id="draft"])';
  await writer.waitForSelector(highlight);
  const thread = await writer.evaluate(`document.querySelector('${highlight}').dataset.commentId`);
  await selectText(writer, "words");
  await writer.clickSelector(bar + ' [aria-label="Italic"]');
  await selectText(writer, "these");
  await writer.clickSelector(link);
  await writer.setInputValue(field, "https://example.org/notes");
  await key(writer, "Enter");
  const sessions = [owner, writer];
  const proposed = await converge(sessions, original.join("\n\n"), 2);
  assert(proposed.open.every(s => s.kind === "format"), "Expected two formatting proposals");
  const ids = state => state.open.map(s => s.id + ":" + s.authorId).sort().join();
  async function order(...indices) {
    const state = await converge(sessions, indices.map(i => original[i]).join("\n\n"), 2);
    assert(ids(state) === ids(proposed), "A move changed a proposal's identity");
    for (const session of sessions) {
      await waitFor(session, "original comment on moved block", `[...document.querySelectorAll(
        '.ProseMirror > p:nth-of-type(${indices.indexOf(1) + 1}) [data-comment-id="${thread}"]')]
        .map(span => span.textContent).join("") === "Keep"`);
    }
  }
  async function point(session, selector, fraction = 0.5) {
    return session.evaluate(`(() => {
      const r = document.querySelector('${selector}').getBoundingClientRect();
      return { x: r.left + r.width / 2, y: r.top + r.height * ${fraction} };
    })()`);
  }
  const mouse = (session, point, type = "mouseMoved", buttons = 0) =>
    session.send("Input.dispatchMouseEvent", { type, ...point, button: type === "mouseMoved" && !buttons ? "none" : "left", buttons, clickCount: 1 });
  const middle = ".ProseMirror > p:nth-child(2)";
  await mouse(writer, await point(writer, middle));
  await key(writer, "ArrowDown", 9);
  assert(await writer.evaluate('!document.querySelector(".block-grip")'), "Suggest role exposed a raw block move");
  await order(0, 1, 2);
  await selectText(owner, "Keep", 1, 1);
  await mouse(owner, await point(owner, middle));
  await owner.waitForSelector(".block-grip");
  await mouse(owner, await point(owner, ".block-grip"), "mousePressed", 1);
  const end = await point(owner, ".ProseMirror > p:last-child", 0.9);
  await mouse(owner, end, "mouseMoved", 1);
  await owner.waitForSelector(".block-drop");
  await mouse(owner, end, "mouseReleased");
  await order(0, 2, 1);
  await key(owner, "z", 2);
  await order(0, 1, 2);
  await selectText(owner, "Keep", 1, 1);
  await key(owner, "ArrowUp", 9);
  await order(1, 0, 2);
  await key(owner, "ArrowDown", 9);
  await order(0, 1, 2);
  for (const [selector, action] of [[middle, "Move up"], [".ProseMirror > p:first-child", "Move down"]]) {
    await mouse(owner, await point(owner, selector));
    await owner.clickSelector(".block-grip");
    await owner.waitForSelector(".block-menu");
    await clickButton(owner, ".block-menu", action);
    if (action === "Move up") await order(1, 0, 2);
    else await order(0, 1, 2);
  }
  // A plain block can cross a protected one without detaching its anchors.
  await selectText(owner, "First", 1, 1);
  await key(owner, "ArrowDown", 9);
  await order(1, 0, 2);
  await key(owner, "z", 2);
  await order(0, 1, 2);

  async function blockIds() {
    const doc = new LoroDoc();
    try {
      doc.import(Uint8Array.from(await owner.evaluate("window.__PARAPH_TEST_HOOK__.exportSnapshot()")));
      return doc.getMap("doc").get("children").toArray().map(block => block.id);
    } finally {
      doc.free();
    }
  }

  await waitFor(owner, "annotated moves committed before navigation", "!window.__PARAPH_TEST_HOOK__.hasUnsentEdits()");
  console.log("Checking drag across three siblings with offline typing and live cursor protection");
  // Hold the writer's update until after a drag across three siblings.
  await createDocument(owner, ["North", "East", "South", "West"], [[writer, "edit"]]);
  const before = await blockIds();
  await writer.evaluate("window.__PARAPH_TEST_HOOK__.setOffline(true)");
  await selectText(writer, "East", 4, 4);
  await type(writer, " coast");
  await converge([writer], "North\n\nEast coast\n\nSouth\n\nWest", 0);
  await selectText(owner, "West", 2, 2);
  await mouse(owner, await point(owner, ".ProseMirror > p:last-child"));
  await owner.waitForSelector(".block-grip");
  await mouse(owner, await point(owner, ".block-grip"), "mousePressed", 1);
  const top = await point(owner, ".ProseMirror > p:first-child", 0.1);
  await mouse(owner, top, "mouseMoved", 1);
  await owner.waitForSelector(".block-drop");
  await mouse(owner, top, "mouseReleased");
  await converge([owner], "West\n\nNorth\n\nEast\n\nSouth", 0);
  assert(await owner.evaluate("window.__PARAPH_TEST_HOOK__.editor.state.selection.from === 3"),
    "Drag lost the caret in the moved paragraph");
  const after = await blockIds();
  assert(after[0] !== before[3] && after.slice(1).every((id, i) => id === before[i]),
    "Moving a plain block rewrote a crossed sibling");
  await writer.evaluate("window.__PARAPH_TEST_HOOK__.setOffline(false)");
  await converge(sessions, "West\n\nNorth\n\nEast coast\n\nSouth", 0);
  await key(owner, "z", 2);
  await converge(sessions, "North\n\nEast coast\n\nSouth\n\nWest", 0);

  // A remote caret on the selected block should keep that block attached.
  await selectText(writer, "East coast", 3, 3);
  await owner.waitForSelector(".ProseMirror > p:nth-child(2) .remote-cursor");
  await selectText(owner, "East coast", 1, 1);
  await key(owner, "ArrowDown", 9);
  await converge(sessions, "North\n\nSouth\n\nEast coast\n\nWest", 0);
  assert((await blockIds())[2] === before[1], "Move recreated a paragraph containing a peer's cursor");
  await waitFor(owner, "cursor move committed before navigation", "!window.__PARAPH_TEST_HOOK__.hasUnsentEdits()");
}

async function verifyTableExit(owner, writer) {
  await createDocument(owner, ["Before", ""], [[writer, "suggest"]]);
  await owner.evaluate(`(() => {
    const editor = window.__PARAPH_TEST_HOOK__.editor;
    editor.view.focus();
    editor.commands.setTextSelection(editor.state.doc.content.size - 1);
  })()`);
  await owner.clickSelector('[data-testid="btn-table"]');
  await owner.waitForSelector(".ProseMirror:focus table");
  for (let i = 0; i < 8; i++) await key(owner, "Tab");
  await type(owner, "End");
  const last = "window.__PARAPH_TEST_HOOK__.editor.state.doc.lastChild";
  await waitFor(writer, "Tab reaches the last cell", `${last}.lastChild?.lastChild?.textContent === "End"`);
  await writer.navigate(await writer.evaluate("location.href"));
  await writer.waitForEditorLive();
  assert(await writer.evaluate('window.__PARAPH_TEST_HOOK__.editor.state.doc.lastChild.type.name === "table"'),
    "Opening the document added a trailing block");
  await selectText(owner, "End", 3, 3);
  await key(owner, "ArrowDown");
  await type(owner, "After");
  const below = `${last}.type.name === "paragraph" && ${last}.textContent`;
  assert(await owner.evaluate(`${below} === "After"`), "Down did not create a paragraph after the final table");
  await selectText(owner, "End", 3, 3);
  await key(owner, "ArrowRight");
  assert(await owner.evaluate(`(() => {
    const { doc, selection } = window.__PARAPH_TEST_HOOK__.editor.state;
    return doc.childCount === 3 && selection.$from.parent === doc.lastChild && selection.$from.parentOffset === 0;
  })()`), "Right did not reuse the existing paragraph");

  await owner.evaluate(`(() => {
    const editor = window.__PARAPH_TEST_HOOK__.editor;
    const doc = editor.state.doc;
    editor.commands.deleteRange({ from: doc.content.size - doc.lastChild.nodeSize, to: doc.content.size });
  })()`);
  await waitFor(writer, "final table", 'window.__PARAPH_TEST_HOOK__.editor.state.doc.lastChild.type.name === "table"');
  const baseline = (await snapshot(writer)).markdown;
  await selectText(writer, "End", 3, 3);
  await key(writer, "ArrowRight");
  await type(writer, "Proposed");
  await waitFor(owner, "server accepted the Suggest-role paragraph", `${below} === "Proposed"`);
  assert((await snapshot(owner)).markdown === baseline, "Suggested paragraph changed the accepted Markdown");
  await clickButton(owner, ".review-strip", "Accept all");
  await converge([owner, writer], baseline.trimEnd() + "\n\nProposed", 0);
}

if (import.meta.main) await verify("Milestone 5 verified with zero console/page errors", async (login) => {
  const owner = await login("Owner");
  const writer = await login("Writer");
  const reader = await login("Reader");
  await verifySelectionAndBlocks(owner, writer);
  await verifyTableExit(owner, writer);
  const original = [
    "We should ship soon.",
    "Remove the temporary flag.",
    "Start with Postgres 14.",
    "Track the migration.",
    "Notify the support team.",
  ];
  const docPath = await createDocument(owner, original, [[writer, "suggest"], [reader, "view"]]);
  const baseline = (await snapshot(owner)).markdown;

  console.log("[1/5] Suggesting inserts, deletes, replaces, formats, and coalesces contiguous typing");
  await selectText(writer, "soon.", 0, 0);
  for (const letter of "very very ") await type(writer, letter);
  const extraWidth = await writer.evaluate(`(() => {
    const range = document.createRange();
    return [...document.querySelectorAll(".ProseMirror .sug-ins")].reduce((extra, span) => {
      range.selectNodeContents(span);
      return extra + span.getBoundingClientRect().width - range.getBoundingClientRect().width;
    }, 0);
  })()`);
  assert(Math.abs(extraWidth) < 1, `Suggestion fragments added ${extraWidth}px to typed text`);
  await selectText(writer, "temporary ");
  await key(writer, "Backspace");
  await selectText(writer, "Postgres 14");
  await type(writer, "Postgres 16");
  await selectText(writer, "migration");
  await writer.clickSelector('[data-testid="btn-bold"]');
  await selectText(writer, "support", 0, 0);
  await type(writer, "customer ");

  const proposed = await converge([owner, writer, reader], baseline, 5);
  assert(proposed.open.map(({ kind }) => kind).sort().join(",") === "delete,format,insert,insert,replace", "Unexpected suggestion kinds");
  assert(proposed.open.some(({ summaryText }) => summaryText.includes("very very ")), "Contiguous typing did not coalesce");
  const byText = (needle) => {
    const suggestion = proposed.open.find(({ summaryText }) => summaryText.includes(needle));
    assert(suggestion, `Missing suggestion for ${needle}`);
    return card(suggestion.id);
  };

  console.log("[2/5] Viewing baseline, read-only toggle, and suggestion navigation");
  await waitFor(reader, "clean prose", `document.querySelector(".ProseMirror").innerText.trim() === ${JSON.stringify(original.join("\n\n"))}
    && !document.querySelector(".suggestion-card")
    && [...document.querySelectorAll(".sug-ins")].every(el => getComputedStyle(el).display === "none")
    && [...document.querySelectorAll(".sug-del")].every(el => getComputedStyle(el).textDecorationLine === "none")`);
  await cards(writer, 5);
  assert(await writer.evaluate(`!document.querySelector('[aria-label="Accept suggestion"], [aria-label="Reject suggestion"], .review-strip .suggestion-accept, .review-strip .suggestion-reject')
    && [...document.querySelectorAll(".suggestion-card button")].filter(el => el.textContent.trim() === "Withdraw").length === 5`),
  "Suggest author must have Withdraw controls only");
  await clickButton(reader, ".editor-toolbar", "Show suggestions (5)");
  await cards(reader, 5);
  await clickButton(reader, ".review-strip", "Next");
  await reader.waitForSelector(".suggestion-card.suggestion-focused");
  assert(await reader.evaluate(`!document.querySelector('[aria-label="Accept suggestion"],[aria-label="Reject suggestion"]')
    && !document.querySelector(".ProseMirror").isContentEditable`), "Viewer can mutate a suggestion");
  await clickButton(reader, ".editor-toolbar", "Hide suggestions");
  await cards(reader, 0);

  console.log("[3/5] Aligned suggestion cards and inline reply API");
  await cards(owner, 5);
  await waitFor(owner, "writer presence and proposal colors match", `(() => {
    const avatar = document.querySelector('.avatar-live[data-user-name="Writer"]');
    const palette = [...(avatar?.classList ?? [])].find(name => /^a[1-8]$/.test(name));
    const proposals = [...document.querySelectorAll(".suggestion-card, .suggestion-card .avatar, .sug-span")];
    return palette && proposals.length >= 15 && proposals.every(el => el.classList.contains(palette));
  })()`);
  await waitFor(owner, "collision-free gutter", `(() => {
    const rects = [...document.querySelectorAll(".comment-anchored > [data-card-id]")]
      .map(el => el.getBoundingClientRect()).sort((a, b) => a.top - b.top);
    return rects.length === 5 && rects.every((rect, i) => !i || rect.top >= rects[i - 1].bottom + 8);
  })()`);
  await screenshot(owner, "PARAPH_REVIEW_PREVIEW_DIR", "suggestions-desktop");
  await owner.clickSelector('[data-testid="toggle-theme"]');
  await waitFor(owner, "dark palette", 'document.documentElement.dataset.theme === "dark"');
  await owner.evaluate(`(async () => {
    await new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)));
    await Promise.allSettled(document.getAnimations().filter((animation) =>
      Number.isFinite(animation.effect?.getComputedTiming().endTime)).map((animation) => animation.finished));
  })()`);
  const darkButtons = await owner.evaluate(`[...document.querySelectorAll(".suggestion-card-actions .btn-icon")]
    .map(el => getComputedStyle(el).backgroundColor)`);
  assert(darkButtons.length === 10 && darkButtons.every((color) => color === "rgb(28, 32, 39)"),
    `Dark action background must match the card surface: ${darkButtons}`);
  await screenshot(owner, "PARAPH_REVIEW_PREVIEW_DIR", "suggestions-dark");
  await owner.clickSelector('[data-testid="toggle-theme"]');
  const replyCard = byText("Format:");
  await clickButton(owner, replyCard, "Reply");
  await owner.setInputValue(`${replyCard} textarea`, "Bold matches the deployment checklist.");
  await owner.clickSelector(`${replyCard} button[type="submit"]`);
  await waitFor(writer, "live reply on the suggestion card", `document.querySelector(${JSON.stringify(replyCard)})?.innerText.includes("Bold matches the deployment checklist.")`);
  const replyId = proposed.open.find(({ kind }) => kind === "format").id;
  const { comments } = await api(owner, `${docPath}/comments`);
  const thread = comments.find((thread) => thread.suggestionId === replyId);
  assert(thread?.messages[0].bodyMd.includes("deployment checklist"), "Reply did not persist with suggestionId");
  assert(await owner.evaluate(`!document.querySelector('[data-comment-id="${thread.id}"]') &&
    document.querySelector('[data-testid="open-comment-history"]').getAttribute("aria-label").includes("0 open")`),
  "Suggestion reply must stay out of the comment highlights and count");

  console.log("[4/5] Single accept and reject, atomic Accept all and Mod-Z");
  await clickButton(owner, byText("very very "), "Accept suggestion");
  await cards(owner, 4);
  await clickButton(owner, byText("Postgres 16"), "Accept suggestion");
  await cards(owner, 3);
  await clickButton(owner, byText("temporary"), "Reject suggestion");
  await cards(owner, 2);
  const beforeBulk = (await snapshot(owner)).markdown;
  await clickButton(owner, ".review-strip", "Accept all");
  await cards(owner, 0);
  assert(await owner.evaluate(`!document.querySelector('[data-card-id="${thread.id}"]')`), "Resolved suggestion reply appeared as a comment card");
  const accepted = beforeBulk.replace("migration", "**migration**").replace("support", "customer support");
  await converge([owner, writer, reader], accepted, 0);
  await key(owner, "z", 2);
  await converge([owner, writer, reader], beforeBulk, 2);

  console.log("[5/5] Suggest author can withdraw their own open proposal");
  await cards(writer, 2);
  await clickButton(writer, byText("customer"), "Withdraw");
  await converge([owner, writer, reader], beforeBulk, 1);
  await clickButton(writer, ".suggestion-toast", "Undo");
  await converge([owner, writer, reader], beforeBulk, 2);
});
