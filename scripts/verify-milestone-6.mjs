#!/usr/bin/env bun
import { setTimeout as sleep } from "node:timers/promises";
import { assert } from "./verify-milestone-3.mjs";
import {
  card, cards, clickButton, converge, createDocument, key, paste, screenshot,
  selectText, snapshot, type, verify, waitFor,
} from "./verify-milestone-5.mjs";

await verify("Milestone 6 verified with zero console/page errors", async (login) => {
  const owner = await login("Reviewer");
  const alice = await login("Alice");
  const bob = await login("Bob");
  const team = [owner, alice, bob];
  const members = [[alice, "suggest"], [bob, "suggest"]];
  const paragraph = "The baseline stays.";
  const first = "Nightly verification.";
  const second = "Restore drills run monthly.";
  const proposedText = `${first}\n\n${second}`;
  const paths = [
    ["Accept child first", "Accept suggestion", "Accept suggestion", "weekly"],
    ["Reject child first", "Reject suggestion", "Accept suggestion", "monthly"],
    ["Accept parent first, accept promoted child", "Accept suggestion", "Accept suggestion", "weekly", true],
    ["Accept parent first, reject promoted child", "Accept suggestion", "Reject suggestion", "monthly", true],
    ["Reject parent with cascade", "Reject suggestion", null, null, true],
  ];

  async function undoRedo(previous, next) {
    await owner.evaluate("window.__PARAPH_TEST_HOOK__.editor.view.focus()");
    await key(owner, "z", 2);
    const undone = await converge(team, previous.markdown, previous.open.length);
    assert(undone.pm === previous.pm, "Mod-Z did not restore the exact ProseMirror state");
    await key(owner, "Z", 10);
    const redone = await converge(team, next.markdown, next.open.length);
    assert(redone.pm === next.pm, "Mod-Shift-Z did not restore the resolved ProseMirror state");
  }

  for (const [label, firstAction, secondAction, finalPhrase, parentFirst = false] of paths) {
    console.log(`[matrix] ${label}`);
    await createDocument(owner, [paragraph, ""], members);
    const baseline = (await snapshot(owner)).markdown;
    await alice.evaluate(`(() => {
      const editor = window.__PARAPH_TEST_HOOK__.editor;
      editor.view.focus();
      editor.commands.setTextSelection(editor.state.doc.content.size - 1);
    })()`);
    await paste(alice, proposedText);
    const [parent] = await cards(owner, 1);
    assert(parent.text.includes("2 blocks"), `Expected one two-block card, got ${JSON.stringify(parent)}`);
    await waitFor(bob, "Alice's proposed second paragraph", `document.querySelector(".ProseMirror").innerText.includes(${JSON.stringify(second)})`);
    await selectText(bob, "monthly");
    await type(bob, "weekly");

    const nested = await converge(team, baseline, 2);
    const child = nested.open.find((item) => item.parentId === parent.id);
    assert(child, "Bob's edit did not link to Alice's parent suggestion");
    await waitFor(owner, "indented nested child", `(() => {
      const parent = document.querySelector(${JSON.stringify(card(parent.id))});
      const child = parent?.querySelector(${JSON.stringify(card(child.id))});
      return child?.innerText.includes("Edit on Alice's suggestion") &&
        child.getBoundingClientRect().left > parent.getBoundingClientRect().left;
    })()`);

    if (label === paths[0][0]) {
      await screenshot(owner, "PARAPH_REVIEW_PREVIEW_DIR", "suggestions-nested");
      await owner.send("Emulation.setDeviceMetricsOverride", { width: 390, height: 844, deviceScaleFactor: 1, mobile: true });
      await clickButton(owner, ".review-strip", "Next");
      await owner.waitForSelector(".mob-sheet .suggestion-card");
      await clickButton(owner, ".mob-sheet", "Next card");
      await owner.waitForSelector(`.mob-sheet ${card(child.id)}`);
      const mobile = await owner.evaluate(`(() => {
        const sheet = document.querySelector(".mob-sheet");
        const header = document.querySelector(".app-header");
        const controls = [...sheet.querySelectorAll(".suggestion-card-actions button")];
        return [innerWidth, sheet.scrollWidth - sheet.clientWidth, header.scrollWidth - header.clientWidth,
          ...controls.map(el => Math.min(el.offsetWidth, el.offsetHeight))];
      })()`);
      assert(mobile[0] === 390 && mobile[1] <= 0 && mobile[2] <= 0 &&
        mobile.length === 5 && mobile.slice(3).every((size) => size >= 44), `Mobile layout: ${JSON.stringify(mobile)}`);
      const layout = await owner.evaluate(`(() => {
        const tools = document.querySelector(".formatting-tools");
        const modes = document.querySelector(".surface-tools").getBoundingClientRect();
        return { width: tools.clientWidth, overflow: tools.scrollWidth > tools.clientWidth,
          separate: tools.getBoundingClientRect().bottom <= modes.top,
          clear: document.querySelector(".mob-sheet").getBoundingClientRect().bottom <= tools.getBoundingClientRect().top };
      })()`);
      assert(layout.width >= 360 && layout.overflow && layout.separate && layout.clear,
        `Phone toolbar must have its own unobstructed row: ${JSON.stringify(layout)}`);
      await screenshot(owner, "PARAPH_REVIEW_PREVIEW_DIR", "suggestions-mobile");
      await owner.clickSelector('.scroll-tools[aria-label="More formatting tools"]');
      await waitFor(owner, "formatting tools scroll", 'document.querySelector(".formatting-tools").scrollLeft > 0');
      await owner.send("Emulation.clearDeviceMetricsOverride");
      await cards(owner, 2);
    }

    await clickButton(owner, card(parentFirst ? parent.id : child.id), firstAction);
    const intermediateMarkdown = parentFirst && secondAction ? `${baseline.trimEnd()}\n\n${proposedText}` : baseline;
    const intermediate = await converge(team, intermediateMarkdown, secondAction ? 1 : 0);

    if (!secondAction) {
      const toast = await owner.evaluate('document.querySelector(".suggestion-toast")?.innerText');
      assert(toast?.includes("Rejected suggestion and 1 nested edit") && toast.includes("Undo"), `Cascade toast missing: ${toast}`);
      await clickButton(owner, ".suggestion-toast", "Undo");
      assert((await converge(team, baseline, 2)).pm === nested.pm, "Cascade toast Undo did not restore the subtree");
      await cards(owner, 2);
      // Undo then redo while the decision is in flight must leave it applied.
      await owner.evaluate(`(() => {
        document.querySelector(${JSON.stringify(`${card(parent.id)} [aria-label="Reject suggestion"]`)}).click();
        for (const shiftKey of [false, true]) window.__PARAPH_TEST_HOOK__.editor.view.dom.dispatchEvent(
          new KeyboardEvent("keydown", { key: shiftKey ? "Z" : "z", ctrlKey: true, shiftKey, bubbles: true, cancelable: true }));
      })()`);
      await waitFor(owner, "the decision to survive a quick undo and redo",
        'document.querySelector(".suggestion-toast")?.innerText.includes("Rejected suggestion")');
      assert((await converge(team, baseline, 0)).pm === intermediate.pm, "Quick undo and redo changed the decision");
    }
    await undoRedo(nested, intermediate);

    if (secondAction) {
      const remaining = intermediate.open[0];
      assert(remaining.parentId === null, "The remaining suggestion must be top-level");
      if (parentFirst) assert(remaining.id === child.id, "Bob's suggestion did not promote");
      else assert(remaining.id === parent.id, "Alice's suggestion did not remain open");
      // The socket may converge before the HTTP response re-enables the next action.
      await owner.waitForSelector(`${card(remaining.id)} [aria-label="${secondAction}"]`);
      await clickButton(owner, card(remaining.id), secondAction);
      const final = `${baseline.trimEnd()}\n\n${proposedText.replace("monthly", finalPhrase)}`;
      const resolved = await converge(team, final, 0);
      await undoRedo(intermediate, resolved);
    }
  }

  console.log("[blocks] Split, join, partial multi-block replacement, and block formatting");
  await createDocument(owner, ["Alpha bravo.", "Charlie delta.", "Echo foxtrot."], members);
  const seed = (await snapshot(owner)).markdown;
  await selectText(alice, "bravo.", 0, 0);
  await key(alice, "Enter");
  let current = await converge(team, seed, 1);
  assert(current.open[0].kind === "block_split", "Enter did not propose a paragraph split");
  await clickButton(owner, card(current.open[0].id), "Reject suggestion");
  await converge(team, seed, 0);
  await selectText(alice, "Charlie", 0, 0);
  await key(alice, "Backspace");
  current = await converge(team, seed, 1);
  assert(current.open[0].kind === "block_join", "Backspace did not propose a block join");
  await clickButton(owner, card(current.open[0].id), "Reject suggestion");
  await converge(team, seed, 0);

  await alice.evaluate(`(() => {
    const editor = window.__PARAPH_TEST_HOOK__.editor;
    editor.view.focus();
    editor.commands.setTextSelection({ from: 7, to: 14 + 1 + 7 });
  })()`);
  await paste(alice, "new one\n\nnew two");
  current = await converge(team, seed, 1);
  assert(current.open[0].kind === "multi_block", "Cross-paragraph paste did not produce one structural suggestion");
  assert(current.pm.includes("Alpha new one") && current.pm.includes("new two delta."), "Replacement dropped unselected text");
  await clickButton(owner, card(current.open[0].id), "Accept suggestion");
  const replacement = "Alpha new one\n\nnew two delta.\n\nEcho foxtrot.";
  await converge(team, replacement, 0);
  await key(owner, "z", 2);
  await converge(team, seed, 1);
  await clickButton(owner, card(current.open[0].id), "Reject suggestion");
  await converge(team, seed, 0);

  await selectText(alice, "Echo");
  await alice.clickSelector('[data-testid="btn-h2"]');
  current = await converge(team, seed, 1);
  assert(current.open[0].kind === "block_attr", "Heading button did not propose block formatting");
  await clickButton(owner, card(current.open[0].id), "Accept suggestion");
  const formatted = seed.replace("Echo foxtrot.", "## Echo foxtrot.");
  await converge(team, formatted, 0);
  await selectText(alice, "Echo");
  await alice.clickSelector('[data-testid="btn-bullet-list"]');
  current = await converge(team, formatted, 1);
  const [listCard] = await cards(owner, 1);
  assert(listCard.text.includes("Format: Bullet list"), `Unexpected list conversion card: ${listCard.text}`);
  await clickButton(owner, card(current.open[0].id), "Reject suggestion");
  await converge(team, formatted, 0);

  console.log("[conflict] Accept all skips changed source blocks, and Reject all is atomic");
  await selectText(alice, "bravo.", 0, 0);
  await key(alice, "Enter");
  await converge(team, formatted, 1);
  await selectText(bob, "Charlie", 0, 0);
  await type(bob, "Review ");
  await converge(team, formatted, 2);

  await selectText(owner, "Alpha", 0, 0);
  await type(owner, "Revised ");
  const revised = formatted.replace("Alpha", "Revised Alpha");
  const conflicting = await converge(team, revised, 2);
  const split = conflicting.open.find((item) => item.kind === "block_split");
  assert(split?.conflict, "Expected Alice's split to be in conflict");
  await waitFor(owner, "conflict reason on the margin card", `document.querySelector(
    ${JSON.stringify(card(split.id))})?.innerText.includes(${JSON.stringify(split.conflict)})`);
  owner.expectedConflict = "/suggestions/resolve";
  await clickButton(owner, card(split.id), "Accept suggestion");
  await waitFor(owner, "plain conflict message", `document.querySelector(".suggestion-toast")?.textContent.includes(
    "This suggestion conflicts with recent edits to that block and could not be applied.")`);
  await waitFor(owner, "conflict message dismisses", '!document.querySelector(".suggestion-toast")');
  await clickButton(owner, ".review-strip", "Accept all");
  const accepted = revised.replace("Charlie", "Review Charlie");
  await converge(team, accepted, 1);
  await waitFor(owner, "conflict count", 'document.querySelector(".suggestion-toast")?.textContent.includes("Skipped 1 conflicting suggestion")');
  await key(owner, "z", 2);
  await converge(team, revised, 2);

  await clickButton(owner, ".review-strip", "Reject all");
  await converge(team, revised, 0);
  await key(owner, "z", 2);
  await converge(team, revised, 2);

  console.log("[undo] Rapid typing groups independently of the immediately following bulk decision");
  await clickButton(owner, ".review-strip", "Reject all");
  await converge(team, revised, 0);
  await selectText(alice, "Charlie", 0, 0);
  await type(alice, "Review ");
  await selectText(bob, "foxtrot", 0, 0);
  await type(bob, "for ");
  await converge(team, revised, 2);
  await cards(owner, 2);
  await sleep(550);
  await selectText(owner, "Revised", 0, 0);
  // Force HTTP to overtake the reviewer's socket updates.
  await owner.evaluate(`(() => {
    const send = WebSocket.prototype.send;
    const delayed = [];
    WebSocket.prototype.send = function(data) {
      if (data[0] === 0 && data[1] === 4) delayed.push(() => send.call(this, data));
      else send.call(this, data);
    };
    window.releaseTyping = () => {
      WebSocket.prototype.send = send;
      delayed.forEach(resume => resume());
      return delayed.length;
    };
    window.typingStarted = performance.now();
  })()`);
  for (const letter of "New ") await type(owner, letter);
  const elapsed = await owner.evaluate(`(() => {
    [...document.querySelectorAll(".review-strip button")].find(el => el.textContent.trim() === "Accept all").click();
    return performance.now() - window.typingStarted;
  })()`);
  assert(elapsed < 500, `Typing and review missed the same merge window: ${elapsed}ms`);
  await waitFor(owner, "decision delivered before typing", "window.__PARAPH_TEST_HOOK__.getOpenSuggestionCount() === 0");
  assert(await owner.evaluate("window.releaseTyping()") > 0, "No live writes held behind the decision");
  const typed = revised.replace("Revised", "New Revised");
  await converge(team, typed.replace("Charlie", "Review Charlie").replace("foxtrot", "for foxtrot"), 0);
  await key(owner, "z", 2);
  await converge(team, typed, 2);
  await key(owner, "z", 2);
  await converge(team, revised, 2);

  console.log("[undo] A later edit from another peer survives decision undo and redo");
  await clickButton(owner, ".review-strip", "Accept all");
  const decided = revised.replace("Charlie", "Review Charlie").replace("foxtrot", "for foxtrot");
  await converge(team, decided, 0);
  await selectText(bob, "Alpha", 0, 0);
  await type(bob, "Peer ");
  const after = await converge(team, decided, 1);
  assert(after.pm.includes("Peer "), "Missing peer edit before undo");
  await owner.evaluate("window.__PARAPH_TEST_HOOK__.editor.view.focus()");
  await key(owner, "z", 2);
  const restored = await converge(team, revised, 3);
  assert(restored.pm.includes("Peer "), "Decision undo lost the peer edit");
  await key(owner, "Z", 10);
  const reapplied = await converge(team, decided, 1);
  assert(reapplied.pm === after.pm, "Decision redo changed the peer edit");
});
