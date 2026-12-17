#!/usr/bin/env bun
import { join } from "node:path";
import { assert, scratchDir } from "./verify-milestone-3.mjs";
import { api, clickButton, key, screenshot, snapshot, type, verify, waitFor } from "./verify-milestone-5.mjs";

const submit = "dialog[open] .btn-primary:enabled";
const theme = '[data-testid="toggle-theme"]';
const wiki = ".wiki-menu [role=option]";
process.env.PARAPH__STORAGE__DATA_DIR = join(scratchDir, "data");

await verify("PASS: Milestone 14 folders, wiki-links and backlinks", async login => {
  const page = await login("Editor");
  async function capture(name) {
    if (!process.env.PARAPH_M14_PREVIEW_DIR) return;
    await page.evaluate(`new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve)))`);
    await page.evaluate(`Promise.allSettled(document.getAnimations()
      .filter(a => a.effect?.getTiming().iterations !== Infinity).map(a => a.finished))`);
    await screenshot(page, "PARAPH_M14_PREVIEW_DIR", name);
  }
  const base = await page.evaluate("location.origin");
  await page.waitForSelector('[data-testid="docs-empty-state"] [data-testid="btn-empty-new-doc"]:enabled');
  await screenshot(page, "PARAPH_LIST_SCREENSHOTS", "empty");
  const target = await api(page, "/api/v1/docs", "POST", { title: "Style guide", slug: "style-guide" });
  await api(page, `/api/v1/docs/${target.id}`, "DELETE");
  await page.clickSelector("#space-trash");
  await page.waitForSelector('[data-doc-slug="style-guide"] [data-testid="btn-doc-restore"]');
  await screenshot(page, "PARAPH_LIST_SCREENSHOTS", "trash");
  await page.clickSelector('[data-testid="btn-doc-restore"]');
  await page.waitForSelector('[data-testid="docs-empty-state"]');
  await page.clickSelector("#space-all");
  await page.waitForSelector('[data-doc-slug="style-guide"]');
  const source = await api(page, "/api/v1/docs", "POST", { title: "Editorial notes", slug: "editorial-notes" });
  await page.navigate(base);
  async function folder(button, name) {
    await page.clickSelector(button);
    await page.setInputValue("dialog input", name);
    await page.clickSelector(submit);
    await waitFor(page, name, `[...document.querySelectorAll(".folder-name")].some(el => el.textContent.trim() === ${JSON.stringify(name)})`);
  }
  await folder(".new-folder", "Publications");
  await folder('[aria-label="New subfolder"]', "Editorial");
  const { items } = await api(page, "/api/v1/folders");
  const parent = items.find(f => f.name === "Publications");
  const child = items.find(f => f.name === "Editorial");
  assert(child.parentId === parent.id, "Expected nested folder");
  const row = `[data-doc-slug="${source.slug}"]`;
  await page.clickSelector(row + ' [aria-label="Move to folder"]');
  await page.waitForSelector(`dialog option[value="${child.id}"]`);
  await page.setInputValue("dialog select", child.id);
  await page.clickSelector(submit);
  await waitFor(page, "document in nested folder", `document.querySelector('${row}')?.style.getPropertyValue("--depth") === "2"`);
  await page.clickSelector(".folder-toggle");
  await waitFor(page, "collapsed contents", `!document.querySelector('${row}')`);
  await page.clickSelector(".folder-toggle");
  await capture("folders-light");
  await page.clickSelector(theme);
  await capture("folders-dark");
  await page.clickSelector(theme);
  await page.send("Emulation.setDeviceMetricsOverride", { width: 390, height: 844, deviceScaleFactor: 1, mobile: true });
  assert(await page.evaluate("document.documentElement.scrollWidth <= innerWidth"), "Folder tree overflows phone viewport");
  await page.send("Emulation.clearDeviceMetricsOverride");
  await page.evaluate(`document.querySelector('${row} .doc-row-title').focus()`);
  await page.send("Input.dispatchKeyEvent", { type: "keyDown", key: "Enter", windowsVirtualKeyCode: 13, text: "\r" });
  await page.send("Input.dispatchKeyEvent", { type: "keyUp", key: "Enter", windowsVirtualKeyCode: 13 });
  await page.waitForEditorLive();
  await page.clickSelector('.editor-header [aria-label="Move to folder"]');
  await page.waitForSelector(`dialog option[value="${child.id}"]`);
  await page.setSelectValue("dialog select", "");
  await page.clickSelector(submit);
  await waitFor(page, "header moved document to root", `fetch('/api/v1/docs/${source.id}').then(r => r.json()).then(r => r.data.folderId === null)`);
  await page.clickSelector(".ProseMirror");
  await type(page, "[[");
  await page.waitForSelector(wiki);
  await type(page, "style");
  await capture("autocomplete-light");
  await page.clickSelector(theme);
  await page.evaluate("window.__PARAPH_TEST_HOOK__.editor.commands.focus('end')");
  await type(page, "-");
  await page.waitForSelector(wiki);
  await capture("autocomplete-dark");
  await key(page, "Enter");
  const link = `.ProseMirror a.wiki-link[href="/d/${target.slug}"]`;
  await page.waitForSelector(link);
  const exportText = `fetch('/api/v1/docs/${source.id}/export?format=md').then(r => r.text())`;
  await waitFor(page, "persisted Markdown", `(async () => (await ${exportText}).includes("[[style-guide]]"))()`);
  await waitFor(page, "wiki-link committed", "!window.__PARAPH_TEST_HOOK__.hasUnsentEdits()");
  await page.navigate(base + "/d/" + source.slug);
  await page.waitForEditorLive();
  assert(await page.evaluate(`document.querySelector('${link}')?.textContent === "[[style-guide]]"`), "Stored wiki-link changed");
  await clickButton(page, ".surface-toggle", "Markdown");
  await page.waitForSelector(".cm-content .wiki-link");
  await clickButton(page, ".surface-toggle", "Rich");
  await page.clickSelector(link);
  await waitFor(page, "wiki-link navigation", `location.pathname === "/d/${target.slug}"`);
  const backlink = `.backlinks a[href="/d/${source.slug}"]`;
  await page.waitForSelector(backlink);
  assert(await page.evaluate(`document.querySelector('${backlink}').textContent.includes("Editorial notes")`), "Missing backlink title");
  await capture("backlinks-dark");
  await page.clickSelector(theme);
  await capture("backlinks-light");
  await page.clickSelector('[data-testid="mode-suggesting"]');
  await page.clickSelector(".ProseMirror");
  await type(page, "[[editorial");
  await page.waitForSelector(wiki);
  await key(page, "Enter");
  await waitFor(page, "suggested wiki-link", 'document.querySelector(".ProseMirror").textContent.includes("[[editorial-notes]]")');
  await waitFor(page, "suggested Markdown export", `fetch("/api/v1/docs/${target.id}/export?format=critic").then(r => r.text()).then(md => md.includes("{++[[editorial-notes]]++}"))`);
  await waitFor(page, "suggestion committed", "!window.__PARAPH_TEST_HOOK__.hasUnsentEdits()");
  const proposed = await snapshot(page);
  assert(proposed.open.length > 0 && !proposed.markdown.includes("editorial"), "Autocomplete must leave the accepted baseline unchanged");

  await page.navigate(base);
  const nested = '.folder-row:has(.folder-toggle)';
  await page.clickSelector(nested + ' [aria-label="Rename folder"]');
  await page.setInputValue("dialog input", "Archive");
  await page.clickSelector(submit);
  await waitFor(page, "renamed folder", 'document.querySelector(".folder-toggle").textContent.includes("Archive")');
  await page.clickSelector('.folder-row + .folder-row [aria-label="Move folder"]');
  await page.waitForSelector("dialog select:enabled");
  await page.setSelectValue("dialog select", "");
  await page.clickSelector(submit);
  await waitFor(page, "folder moved to root", `fetch('/api/v1/folders').then(r => r.json()).then(r =>
    r.data.items.find(f => f.id === '${child.id}').parentId === null)`);
  await page.clickSelector(nested + ' [aria-label="Delete folder"]');
  await page.clickSelector(submit);
  await waitFor(page, "empty folder deleted", `fetch('/api/v1/folders').then(r => r.json()).then(r =>
    !r.data.items.some(f => f.id === '${parent.id}'))`);

  const broken = await api(page, "/api/v1/docs", "POST", { title: "Missing reference", markdown: "[[missing-guide]]" });
  await page.navigate(base + "/d/" + broken.slug);
  await page.waitForEditorLive();
  await page.waitForSelector('.ProseMirror .wiki-link.broken[href="/d/missing-guide"]');
  await page.clickSelector('[data-testid="mode-viewing"]');
  await waitFor(page, "clean viewing surface", '!document.querySelector(".ProseMirror .wiki-link")');
});
