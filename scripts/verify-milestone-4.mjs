#!/usr/bin/env bun
import { setTimeout as sleep } from "node:timers/promises";
import { writeFileSync } from "node:fs";
import { join } from "node:path";
import {
  allocateFreeTcpPort, assert, cleanup, launchChromiumBrowser, OIDC_CLIENT_ID,
  OIDC_CLIENT_SECRET, pollUntil, scratchDir, startMockOidcProvider, startParaphServer,
} from "./verify-milestone-3.mjs";

const paragraph = "The 🐈 exact three words deserve care.";
const phrase = "exact three words";
const pill = '[data-testid="add-comment-selection"]';
const input = '[data-testid="comment-input"]';
const drawer = '[data-testid="comment-history"]';
const drawerToggle = '[data-testid="open-comment-history"]';
const sheet = '[data-testid="comment-sheet"]';
const anchored = ".comment-anchored > .comment-card";
const browsers = [];
let server;
let oidc;

async function page(label, name, sub) {
  const browser = await launchChromiumBrowser(label, join(scratchDir, sub));
  browsers.push(browser);
  oidc.setNextIdentity({ sub, name, email: `${sub}@paraph.test`, groups: ["paraph-users"] });
  await browser.session.navigate(server.baseUrl);
  await browser.session.clickSelector('[data-testid="btn-oidc-login"]');
  await browser.session.waitForSelector('[data-testid="btn-new-doc"]');
  return browser.session;
}

async function api(session, path, method = "GET", body) {
  const result = await session.evaluate(`(async () => {
    const response = await fetch(${JSON.stringify(path)}, {
      method: ${JSON.stringify(method)},
      headers: { "Content-Type": "application/json" },
      body: ${JSON.stringify(JSON.stringify(body))},
    });
    return { status: response.status, envelope: await response.json() };
  })()`);
  assert(result.status >= 200 && result.status < 300, `${method} ${path} returned ${result.status}`);
  return result.envelope.data;
}

async function waitFor(session, label, expr) {
  await pollUntil(`${session.label} ${label}`, () => session.evaluate(expr, 4_000));
}

async function selectText(session, needle, endNeedle = needle) {
  const found = await session.evaluate(`(() => {
    const view = window.__PARAPH_TEST_HOOK__.editor.view;
    const needle = ${JSON.stringify(needle)};
    const endNeedle = ${JSON.stringify(endNeedle)};
    const walker = document.createTreeWalker(view.dom, NodeFilter.SHOW_TEXT);
    const range = document.createRange();
    let start = null;
    for (let text; (text = walker.nextNode()); ) {
      if (!start) {
        const index = text.data.indexOf(needle);
        if (index === -1) continue;
        start = text;
        text.parentElement.scrollIntoView({ block: "nearest" });
        range.setStart(text, index);
      }
      const index = text.data.indexOf(endNeedle);
      if (index === -1) continue;
      range.setEnd(text, index + endNeedle.length);
      const selection = getSelection();
      selection.removeAllRanges();
      selection.addRange(range);
      return selection.toString();
    }
    return "";
  })()`);
  assert(found?.startsWith(needle) && found.endsWith(endNeedle), `Expected native selection from "${needle}" to "${endNeedle}", got "${found}"`);
}

async function press(session, key, code, modifiers = 0) {
  const virtualKeys = { ArrowDown: 40, ArrowUp: 38, Enter: 13, Escape: 27, z: 90, m: 77 };
  const options = { key, code, modifiers, windowsVirtualKeyCode: virtualKeys[key] };
  await session.send("Input.dispatchKeyEvent", { type: "keyDown", ...options });
  await session.send("Input.dispatchKeyEvent", { type: "keyUp", ...options });
}

async function expectHighlight(session, id, text) {
  const selector = `.comment-highlight[data-comment-id="${id}"]`;
  await waitFor(session, `highlight "${text}"`, `(() => {
    const spans = [...document.querySelectorAll(${JSON.stringify(selector)})];
    return spans.length > 0 && spans.map((span) => span.textContent).join("") === ${JSON.stringify(text)}
      && spans.every((span) => span.getBoundingClientRect().width > 0
        && getComputedStyle(span).backgroundColor !== "rgba(0, 0, 0, 0)");
  })()`);
}

function card(id) {
  return `[data-card-id="${id}"]`;
}

async function checkSpacing(session) {
  await waitFor(session, "three cards with at least 8px between them", `(() => {
    const rects = [...document.querySelectorAll(${JSON.stringify(anchored)})]
      .map((el) => el.getBoundingClientRect()).sort((a, b) => a.top - b.top);
    return rects.length === 3 && rects.every((rect, i) => i === 0 || rects[i - 1].bottom <= rect.top - 8);
  })()`);
}

async function deleteCommentedParagraph(session) {
  await session.evaluate(`(() => {
    const view = window.__PARAPH_TEST_HOOK__.editor.view;
    let range;
    view.state.doc.forEach((node, pos) => {
      if (node.textContent.includes("PRE ${phrase} POST")) range = [pos, pos + node.nodeSize];
    });
    if (!range) throw Error("Commented paragraph could not be deleted");
    view.dispatch(view.state.tr.delete(...range));
    view.focus();
  })()`);
}

async function checkMobileHeader(session) {
  const layout = await session.evaluate(`(() => {
    const header = document.querySelector("header.app-header");
    const actions = header.querySelector(".header-right");
    const controls = [...header.querySelectorAll("button, a, input")].flatMap((el) => {
      if (!el.getClientRects().length || getComputedStyle(el).visibility === "hidden") return [];
      const { left, right, height, width } = el.getBoundingClientRect();
      return [{ name: el.dataset.testid, left, right, height, width, action: actions.contains(el) }];
    });
    return {
      viewport: [innerWidth, innerHeight],
      headerOverflow: header.scrollWidth - header.clientWidth,
      actionsOverflow: actions.scrollWidth - actions.clientWidth,
      controls,
    };
  })()`);
  assert(layout.viewport[0] === 390 && layout.viewport[1] === 844, `Unexpected mobile viewport ${layout.viewport}`);
  assert(
    layout.headerOverflow <= 0 && layout.actionsOverflow <= 0 &&
      layout.controls.every(({ left, right, height, width, action }) =>
        left >= 0 && right <= 390 && (!action || (width >= 44 && height >= 44))),
    `${session.label} mobile header layout: ${JSON.stringify(layout)}`,
  );
}

async function clickSubmit(session, id) {
  const selector = `${card(id)} button[type="submit"]`;
  await waitFor(session, "comment submit button is laid out", `(() => {
    const el = document.querySelector(${JSON.stringify(selector)});
    if (!el || el.disabled || !el.closest(".comment-card").style.top) return false;
    const rect = el.getBoundingClientRect();
    return el.contains(document.elementFromPoint(rect.x + rect.width / 2, rect.y + rect.height / 2));
  })()`);
  await session.clickSelector(selector);
}

async function savePreview(session, name) {
  const destination = process.env.PARAPH_M4_PREVIEW_DIR;
  if (!destination) return;
  const { data } = await session.send("Page.captureScreenshot", { format: "png" });
  writeFileSync(join(destination, `${name}.png`), Buffer.from(data, "base64"));
}

async function main() {
  oidc = await startMockOidcProvider(OIDC_CLIENT_ID, OIDC_CLIENT_SECRET);
  server = await startParaphServer({
    dbUrl: `sqlite://${join(scratchDir, "paraph-m4.db")}`,
    oidcIssuer: oidc.issuer,
    port: await allocateFreeTcpPort(),
  });
  const owner = await page("B · Owner", "Briar Owner", "briar-owner");
  const commenter = await page("A · Comment", "Avery Reviewer", "avery-reviewer");
  const viewer = await page("C · View", "Casey Reader", "casey-reader");
  const [reviewerMe, viewerMe] = await Promise.all([
    api(commenter, "/api/v1/auth/me"), api(viewer, "/api/v1/auth/me"),
  ]);

  await owner.clickSelector('[data-testid="btn-new-doc"]');
  await owner.waitForEditorLive();
  const docUrl = await owner.evaluate("location.href");
  const slug = new URL(docUrl).pathname.split("/").at(-1);
  const { id: docId } = await api(owner, `/api/v1/docs/${slug}`);
  const docApi = `/api/v1/docs/${docId}`;
  await api(owner, `${docApi}/members`, "POST", { userId: reviewerMe.user.id, role: "comment" });

  await owner.evaluate(`(() => {
    const ed = window.__PARAPH_TEST_HOOK__.editor;
    ed.commands.setContent({
      type: "doc",
      content: ["Paragraph one can stay.", ${JSON.stringify(paragraph)}, "Paragraph three stays too."].map(
        (text) => ({ type: "paragraph", content: [{ type: "text", text }] }),
      ),
    });
  })()`);
  await commenter.navigate(docUrl);
  await commenter.waitForEditorLive();
  await waitFor(commenter, "Comment role and baseline", `window.__PARAPH_TEST_HOOK__.getRole() === "comment"
    && document.querySelector(".ProseMirror").textContent.includes(${JSON.stringify(paragraph)})`);
  await commenter.evaluate(`(() => {
    const request = window.fetch.bind(window);
    window.commentWrites = 0;
    window.fetch = (...args) => {
      if (args[1]?.method === "POST" && String(args[0]).endsWith("/comments")) window.commentWrites += 1;
      return request(...args);
    };
  })()`);

  console.log("[1/6] Draft, mentions, ACL, and live role visibility");
  await selectText(commenter, phrase);
  await commenter.waitForSelector(pill);
  assert(await commenter.evaluate('document.querySelectorAll(".selection-toolbar button").length === 1'),
    "Comment-only role must see only the comment action");
  await commenter.clickSelector(pill);
  await commenter.waitForSelector(".comment-highlight-draft");
  await commenter.clickSelector(".ProseMirror p:first-child");
  await waitFor(commenter, "empty draft cleared without POST", `!document.querySelector(".comment-highlight-draft") && window.commentWrites === 0`);
  await selectText(commenter, phrase);
  await commenter.waitForSelector(pill);
  await press(commenter, "m", "KeyM", 3);
  await commenter.waitForSelector(".comment-highlight-draft");

  await commenter.setInputValue(input, "Check **this phrase** with @Bri");
  await commenter.waitForSelector('[data-testid="mention-options"] button');
  await press(commenter, "ArrowDown", "ArrowDown");
  await press(commenter, "Enter", "Enter");
  const composer = await commenter.evaluate(`document.querySelector(${JSON.stringify(input)}).value`);
  assert(composer.includes("@[Briar Owner](user:"), "keyboard selection should insert the owner mention");
  await commenter.setInputValue(input, `${composer}and @Casey`);
  await commenter.clickSelector('[data-testid="mention-options"] button');
  await commenter.clickSelector(`${card("draft")} button[type="submit"]`);
  const prompt = '[data-testid="mention-acl-prompt"]';
  await waitFor(commenter, "mention access warning", `document.querySelector('${prompt}')?.textContent.includes("@Casey Reader cannot view this doc")`);
  const aclButtons = await commenter.evaluate(`[...document.querySelectorAll('${prompt} button')].map((el) => el.textContent.trim())`);
  assert(JSON.stringify(aclButtons) === JSON.stringify(["Send anyway"]), "Comment role cannot grant access");
  await commenter.clickSelector(`${prompt} button`);
  const threadId = await pollUntil("owner receives card over WebSocket", () => owner.evaluate(
    `document.querySelector(${JSON.stringify(anchored)})?.dataset.cardId`,
  ));
  await Promise.all([expectHighlight(owner, threadId, phrase), expectHighlight(commenter, threadId, phrase)]);
  const members = await api(owner, `${docApi}/members`);
  assert(!members.items.some((item) => item.userId === viewerMe.user.id), "Sending a mention cannot change document access");

  await api(owner, `${docApi}/members`, "POST", { userId: viewerMe.user.id, role: "view" });
  await viewer.navigate(`${docUrl}#thread-${threadId}`);
  await viewer.waitForEditorLive();
  await expectHighlight(viewer, threadId, phrase);
  await viewer.waitForSelector(`.comment-highlight-active[data-comment-id="${threadId}"]`);
  assert(await viewer.evaluate("window.__PARAPH_TEST_HOOK__.getRole()") === "view", "Browser C must have View access");
  await selectText(viewer, phrase);
  await press(viewer, "m", "KeyM", 3);
  assert(await viewer.evaluate(`!document.querySelector('${pill}, .comment-highlight-draft')`), "View role must suppress comment creation");

  console.log("[2/6] Boundary insertions and block movement");
  await owner.evaluate(`(() => {
    const view = window.__PARAPH_TEST_HOOK__.editor.view;
    const para = (text) => view.state.schema.nodes.paragraph.create(null, view.state.schema.text(text));
    view.dispatch(view.state.tr.insert(0, [para("New introduction."), para("Another paragraph above.")]));
    let from;
    view.state.doc.descendants((node, pos) => {
      if (node.isTextblock && node.textContent.includes(${JSON.stringify(phrase)})) {
        from = pos + 1 + node.textContent.indexOf(${JSON.stringify(phrase)});
      }
    });
    if (from === undefined) throw Error("Commented paragraph disappeared");
    view.dispatch(view.state.tr.insertText(" POST", from + ${phrase.length}).insertText("PRE ", from));
  })()`);
  await waitFor(commenter, "remote boundary insertions", `document.querySelector(".ProseMirror").textContent.includes("PRE ${phrase} POST")`);
  await Promise.all([expectHighlight(owner, threadId, phrase), expectHighlight(commenter, threadId, phrase)]);

  console.log("[3/6] Gutter spacing with default and focused layout");
  for (const [start, end, body] of [
    ["three words", "three words", "Check these words."],
    ["deserve care.", "Paragraph three", "Follow up here."],
  ]) {
    await selectText(commenter, start, end);
    await commenter.clickSelector(pill);
    await commenter.setInputValue(`${card("draft")} ${input}`, body);
    await clickSubmit(commenter, "draft");
    try {
      await waitFor(commenter, "new comment posted", `!document.querySelector('${card("draft")}')`);
    } catch (err) {
      console.error(await commenter.evaluate(`({
        body: document.querySelector('${card("draft")} textarea')?.value,
        writes: window.commentWrites,
        cards: Array.from(document.querySelectorAll(".comment-card"), el => el.innerText),
      })`));
      throw err;
    }
  }
  await checkSpacing(owner);
  await expectHighlight(owner, threadId, phrase);
  const lastId = await owner.evaluate(`[...document.querySelectorAll('${anchored}')].at(-1).dataset.cardId`);
  await owner.clickSelector(`${card(lastId)} .comment-body`);
  await owner.waitForSelector(`${card(lastId)}.comment-card-focused ${input}`);
  await checkSpacing(owner);
  await expectHighlight(owner, lastId, "deserve care.Paragraph three");
  await savePreview(owner, "desktop");

  console.log("[4/6] Reply, resolve, and reopen");
  await commenter.clickSelector(`${card(threadId)} .comment-body`);
  await commenter.setInputValue(`${card(threadId)} ${input}`, "Replied with `inline code`.");
  await press(commenter, "Enter", "Enter", 2);
  await waitFor(owner, "formatted live reply", `document.querySelector('${card(threadId)} code')?.textContent === "inline code"`);
  for (const bodyMd of ["Second reply", "Latest reply"]) {
    await api(owner, `${docApi}/comments/${threadId}/messages`, "POST", { bodyMd });
  }
  await owner.clickSelector(".ProseMirror p:first-child");
  await waitFor(owner, "four messages collapse the middle reply", `(() => {
    const thread = document.querySelector('${card(threadId)}');
    return thread.querySelector(".comment-more")?.textContent.trim() === "Show 1 more reply"
      && thread.querySelectorAll(".comment-message").length === 3;
  })()`);
  await owner.clickSelector(`${card(threadId)} .comment-more`);
  await waitFor(owner, "all four messages are visible", `document.querySelectorAll('${card(threadId)} .comment-message').length === 4`);
  await owner.clickSelector(`${card(threadId)} [data-testid="resolve-comment"]`);
  await waitFor(commenter, "resolved highlight cleared", `!document.querySelector('[data-comment-id="${threadId}"]')`);
  await owner.clickSelector(drawerToggle);
  await owner.waitForSelector(`${drawer} ${card(threadId)}`);
  await owner.clickSelector(`${drawer} ${card(threadId)} [data-testid="reopen-comment"]`);
  await Promise.all([expectHighlight(owner, threadId, phrase), expectHighlight(commenter, threadId, phrase)]);
  await owner.clickSelector(`${drawer} header button`);

  console.log("[5/6] Block deletion and persisted collaborative undo");
  const beforeDelete = (await api(owner, `${docApi}/comments`)).comments.find((thread) => thread.id === threadId);
  await owner.evaluate(`(() => {
    const fetch = window.fetch.bind(window);
    window.anchorUpdates = [];
    window.rejectAnchorUpdates = false;
    window.fetch = (path, options) => {
      if (options?.method === "PATCH" && String(path).endsWith(${JSON.stringify(`/comments/${threadId}/anchor`)})) {
        window.anchorUpdates.push(JSON.parse(options.body));
        if (window.rejectAnchorUpdates) {
          return Promise.resolve(Response.json(
            { error: { code: "FORBIDDEN", message: "Anchor update rejected" } },
            { status: 403 },
          ));
        }
      }
      return fetch(path, options);
    };
  })()`);
  await sleep(550);
  await deleteCommentedParagraph(owner);
  for (const session of [owner, commenter]) {
    await waitFor(session, "unanchored quote after paragraph deletion", `document.querySelector('[data-testid="unanchored-comments"] ${card(threadId)}')?.textContent.includes("Original text deleted")
      && !document.querySelector('[data-comment-id="${threadId}"]')`);
    await expectHighlight(session, lastId, "Paragraph three");
  }
  await pollUntil("persisted orphan state after deletion", async () => {
    const { comments } = await api(owner, `${docApi}/comments`);
    const thread = comments.find((entry) => entry.id === threadId);
    if (thread.anchorOrphaned !== true) return false;
    for (const field of ["startCursor", "endCursor", "startContainerId", "endContainerId"]) {
      assert(thread[field] === beforeDelete[field], `Orphan transition replaced ${field}`);
    }
    return true;
  });
  await press(owner, "z", "KeyZ", 2);
  await Promise.all([
    expectHighlight(owner, threadId, phrase), expectHighlight(commenter, threadId, phrase),
    expectHighlight(owner, lastId, "deserve care.Paragraph three"),
    expectHighlight(commenter, lastId, "deserve care.Paragraph three"),
  ]);
  await pollUntil("persisted anchor to use a recreated container", async () => {
    const data = await api(owner, `${docApi}/comments`);
    const thread = data.comments.find((entry) => entry.id === threadId);
    return thread.startContainerId !== beforeDelete.startContainerId && thread.anchorOrphaned === false;
  });
  const updates = await owner.evaluate("window.anchorUpdates");
  assert(updates.length === 2 && updates[0].anchorOrphaned === true && updates[1].anchorOrphaned === false,
    `Expected one PATCH per anchor transition, got ${JSON.stringify(updates)}`);
  await commenter.navigate(docUrl);
  await commenter.waitForEditorLive();
  await expectHighlight(commenter, threadId, phrase);

  console.log("[6/6] Mobile comment inspector");
  for (const session of [owner, commenter]) {
    await session.send("Emulation.setDeviceMetricsOverride", { width: 390, height: 844, deviceScaleFactor: 1, mobile: true });
    await session.send("Emulation.setTouchEmulationEnabled", { enabled: true });
    await waitFor(session, "mobile viewport resized", "innerWidth === 390 && innerHeight === 844");
    await checkMobileHeader(session);
  }
  await commenter.clickSelector(`[data-comment-id="${threadId}"]`);
  await commenter.waitForSelector(`${sheet} ${card(threadId)}`);
  assert(await commenter.evaluate(`[...document.querySelectorAll('${sheet} button')].every((el) => {
    const { width, height } = el.getBoundingClientRect();
    return width >= 44 && height >= 44;
  })`), "All mobile inspector buttons must be at least 44px in both dimensions");
  await commenter.waitForSelector(`${sheet} ${input}`);
  await commenter.waitForSelector(`${sheet} [data-testid="resolve-comment"]`);
  await savePreview(commenter, "mobile");
  const { data: mobilePng } = await commenter.send("Page.captureScreenshot", { format: "png" });
  writeFileSync("/tmp/m4-mobile-verify.png", Buffer.from(mobilePng, "base64"));
  await commenter.clickSelector(`${sheet} .comment-stepper button:last-child`);
  await waitFor(commenter, "mobile stepper changes the thread", `!!document.querySelector('${sheet} [data-card-id]:not(${card(threadId)})')`);
  await commenter.clickSelector(`${sheet} [data-testid="collapse-comment-sheet"]`);
  await waitFor(commenter, "mobile inspector collapses", `!document.querySelector('${sheet}')`);
  console.log("Checking that a rejected anchor update is attempted once");
  await owner.evaluate("window.rejectAnchorUpdates = true");
  await deleteCommentedParagraph(owner);
  await waitFor(owner, "anchor error shown", `document.querySelector(".comment-service-error")?.textContent === "Anchor update rejected"`);
  await owner.evaluate(`(() => {
    const { view } = window.__PARAPH_TEST_HOOK__.editor;
    view.dispatch(view.state.tr.insertText("A", 1));
    view.dispatch(view.state.tr.insertText("B", 1));
  })()`);
  await waitFor(commenter, "both edits synchronized after the rejection", `document.querySelector(".ProseMirror").textContent.startsWith("BANew introduction.")`);
  const rejected = await owner.evaluate("window.anchorUpdates.slice(2)");
  assert(rejected.length === 1 && rejected[0].anchorOrphaned === true,
    `Expected one rejected PATCH, got ${JSON.stringify(rejected)}`);
  for (const session of [owner, commenter, viewer]) session.assertZeroErrors();
  console.log("Milestone 4 verified");
}

try {
  await main();
} catch (err) {
  console.error("FAIL:", err instanceof Error ? err.stack ?? err.message : String(err));
  process.exitCode = 1;
} finally {
  oidc?.server.close();
  await Promise.allSettled([
    ...browsers.map((browser) => browser.shutdown()),
    server?.stopGraceful(),
  ]);
  cleanup();
}
