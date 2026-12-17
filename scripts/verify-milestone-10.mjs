#!/usr/bin/env bun
import { join, resolve } from "node:path";
import {
  allocateFreeTcpPort, assert, cleanup, launchChromiumBrowser, pollUntil, scratchDir,
} from "./verify-milestone-3.mjs";
import { api, card, clickButton, key, waitFor } from "./verify-milestone-5.mjs";

const binary = resolve(import.meta.dir, "../target/debug/paraph");
const tokenName = "Claude Code";
const targetTitle = "Release copy";
const otherTitle = "Support notes";
const baseline = ["The release is ready.", "Support updated the guide."];
const httpText = "The release is ready for review.";
const stdioText = "Support updated the guide with screenshots.";
const commentText = "Please review the proposed release copy.";
const protocolVersion = "2025-03-26";
const initialize = {
  protocolVersion,
  capabilities: {},
  clientInfo: { name: "paraph-m10-e2e", version: "1.0" },
};

let server;
let bridge;
let browser;
let rawToken;
function killChildren() {
  for (const child of [bridge, server]) {
    if (child && child.exitCode === null) child.kill("SIGKILL");
  }
}
process.prependListener("SIGTERM", killChildren);
process.prependListener("SIGINT", killChildren);

function rpc(method, params, id) {
  return { jsonrpc: "2.0", method, params, id };
}

function tool(name, args) {
  return { name, arguments: args };
}

function result(reply, id, label) {
  assert(reply.jsonrpc === "2.0" && reply.id === id, `${label} returned the wrong JSON-RPC envelope`);
  assert(reply.result && !reply.error, `${label} failed: ${reply.error?.message ?? "missing result"}`);
  return reply.result;
}

function toolData(name, reply) {
  assert(!reply.isError && reply.structuredContent, `${name} failed: ${reply.content?.[0]?.text}`);
  return reply.structuredContent;
}

async function hasText(session, selector, text) {
  await waitFor(session, `${selector} shows "${text}"`,
    `[...document.querySelectorAll(${JSON.stringify(selector)})].some(el =>
      el.getClientRects().length && el.textContent.trim().includes(${JSON.stringify(text)}))`);
}

async function openAdminTokens(session, baseUrl) {
  await session.navigate(`${baseUrl}/admin`);
  await hasText(session, '[role="tab"]', "Tokens & MCP");
  await session.evaluate(`[...document.querySelectorAll('[role="tab"]')]
    .find(el => el.textContent.trim() === "Tokens & MCP").focus()`);
  await key(session, "Enter");
  await hasText(session, "#admin-tokens-heading", "Workspace tokens");
}

async function verifyTheme(session, page, theme, color) {
  await session.waitForSelector(`html[data-theme="${theme}"]`);
  const layout = await session.evaluate(`(async () => {
    await document.fonts.ready;
    return {
      background: getComputedStyle(document.querySelector(".paraph-shell")).backgroundColor,
      width: document.documentElement.clientWidth,
      scrollWidth: Math.max(document.documentElement.scrollWidth, document.body.scrollWidth,
        document.querySelector(".paraph-shell").scrollWidth),
    };
  })()`);
  assert(layout.background === color, `${page} did not render the ${theme} palette: ${layout.background}`);
  assert(layout.scrollWidth <= layout.width, `${page} overflows horizontally in the ${theme} theme`);
}

async function verifySnippets(session, endpoint) {
  for (const [label, marker] of [
    ["Streamable HTTP", '"type": "http"'],
    ["CLI stdio", "paraph mcp --url"],
    ["curl", "notifications/initialized"],
  ]) {
    const button = `[aria-label="Copy ${label} snippet"]`;
    const url = label === "CLI stdio" ? new URL(endpoint).origin : endpoint;
    const matches = await session.evaluate(`(() => {
      const snippet = document.querySelector(${JSON.stringify(button)})?.closest(".token-snippet");
      const code = snippet?.querySelector("pre code")?.textContent;
      return !!code && snippet.querySelector("h3").textContent === ${JSON.stringify(label)}
        && code.includes(${JSON.stringify(marker)})
        && code.includes(${JSON.stringify(url)})
        && code.includes(${JSON.stringify(rawToken)});
    })()`);
    assert(matches, `${label} snippet should contain the endpoint and minted token`);
    await session.clickSelector(button);
    await hasText(session, button, "Copied");
    assert(await session.evaluate(`(async () => {
      const snippet = document.querySelector(${JSON.stringify(button)}).closest(".token-snippet");
      return await navigator.clipboard.readText() === snippet.querySelector("pre code").textContent;
    })()`), `${label} copy button did not copy the full snippet`);
  }
  // Clear the real clipboard before leaving the one-time reveal.
  await session.evaluate('navigator.clipboard.writeText("")');
}

function watchDocumentUpdates(session, slug) {
  const sockets = new Set();
  let updates = 0;
  session.ws.addEventListener("message", ({ data }) => {
    const { method, params } = JSON.parse(data);
    if (method === "Network.webSocketCreated" &&
        new URL(params.url).pathname === `/api/v1/docs/${slug}/ws`) {
      sockets.add(params.requestId);
    }
    if (method === "Network.webSocketFrameReceived" && sockets.has(params.requestId) &&
        params.response.opcode === 2) {
      const bytes = Buffer.from(params.response.payloadData, "base64");
      if (bytes[0] === 0 && bytes[1] === 2) updates += 1;
    }
  });
  return () => updates;
}

try {
  const port = await allocateFreeTcpPort();
  assert(port !== 8080, "Expected an ephemeral port");
  const baseUrl = `http://127.0.0.1:${port}`;
  const endpoint = `${baseUrl}/mcp`;
  const env = Object.fromEntries(Object.entries(process.env).filter(([name]) => !name.startsWith("PARAPH__")));
  server = Bun.spawn([binary, "serve"], {
    cwd: scratchDir,
    env: {
      ...env,
      PARAPH__SERVER__LISTEN: `127.0.0.1:${port}`,
      PARAPH__APP__PUBLIC_URL: baseUrl,
      PARAPH__DB__URL: `sqlite://${join(scratchDir, "m10.db")}`,
      PARAPH__STORAGE__DATA_DIR: join(scratchDir, "data"),
      PARAPH__AUTH__DEV_OPEN_ACCESS: "true",
      PARAPH__AUTH__DISABLE_LOCAL: "true",
    },
    stdout: "pipe",
    stderr: "inherit",
  });
  const serverLog = new Response(server.stdout).text();
  await pollUntil("disposable SQLite server", async () => {
    if (server.exitCode !== null) throw new Error(await serverLog);
    const response = await fetch(`${baseUrl}/api/v1/health`, { signal: AbortSignal.timeout(1000) });
    return response.ok && (await response.json()).data.db === "sqlite";
  });

  browser = await launchChromiumBrowser("Milestone 10", join(scratchDir, "chromium"));
  const { session } = browser;
  await session.send("Emulation.setEmulatedMedia", {
    features: [{ name: "prefers-color-scheme", value: "light" }],
  });
  await session.send("Browser.grantPermissions", {
    origin: baseUrl,
    permissions: ["clipboardReadWrite", "clipboardSanitizedWrite"],
  });

  console.log("[1/5] Docs navigation, document scope search, and one-time token reveal");
  await session.navigate(baseUrl);
  await session.waitForSelector('[data-testid="link-api-tokens"][href="/settings/tokens"]');
  const { user, devOpenAccess } = await api(session, "/api/v1/auth/me");
  assert(devOpenAccess && user?.isInstanceAdmin, "Expected the disposable workspace owner in dev open access");

  const targetTeam = await api(session, "/api/v1/admin/teams", "POST", { name: "Release team" });
  const otherTeam = await api(session, "/api/v1/admin/teams", "POST", { name: "Support team" });
  const target = await api(session, "/api/v1/docs", "POST", {
    title: targetTitle, teamId: targetTeam.id, markdown: baseline.join("\n\n"),
  });
  const other = await api(session, "/api/v1/docs", "POST", {
    title: otherTitle, teamId: otherTeam.id, markdown: "Private support draft.",
  });

  const shortcut = { key: "k", code: "KeyK", modifiers: 2, windowsVirtualKeyCode: 75 };
  await session.send("Input.dispatchKeyEvent", { type: "keyDown", ...shortcut });
  await session.send("Input.dispatchKeyEvent", { type: "keyUp", ...shortcut });
  await hasText(session, '.palette-dialog [role="option"]', "Manage API & Agent Tokens (MCP)");
  await key(session, "Escape");
  await waitFor(session, "palette closes", '!document.querySelector(".palette-dialog")');
  await session.clickSelector('[data-testid="link-api-tokens"]');
  await waitFor(session, "token settings route", 'location.pathname === "/settings/tokens"');
  await hasText(session, "h1", "API & agent tokens");

  const form = 'section[aria-labelledby="create-token-heading"] form';
  const docSelect = `${form} select[required]`;
  await session.setInputValue(`${form} input[autocomplete="off"]`, tokenName);
  await session.setSelectValue(`${form} select[aria-describedby="token-role-hint"]`, "suggest");
  await session.setSelectValue(`${form} select:has(option[value="doc"])`, "doc");
  await session.waitForSelector(`${docSelect}:enabled option[value="${other.id}"]`);
  await session.setInputValue(`${form} input[type="search"]`, "Release");
  await waitFor(session, "document search filters the scope choices", `(() => {
    const select = document.querySelector(${JSON.stringify(docSelect)});
    return select && !select.disabled && [...select.options].slice(1)
      .map(option => option.textContent).join(",") === ${JSON.stringify(targetTitle)};
  })()`);
  await session.setSelectValue(docSelect, target.id);
  await session.clickSelector(`${form} button[type="submit"]:enabled`);
  await hasText(session, ".token-reveal", "This is your only chance to see it.");
  rawToken = await session.evaluate('document.querySelector(".token-reveal code")?.textContent.trim()');
  assert(/^paraph_tok_[A-Za-z0-9]{40}$/.test(rawToken), "The reveal did not show a raw API token");
  await verifySnippets(session, endpoint);

  const revealNavigation = await session.evaluate("performance.timeOrigin");
  await session.send("Page.reload");
  await waitFor(session, "settings reload completes", `performance.timeOrigin !== ${revealNavigation}`);
  await hasText(session, ".token-table tbody tr", tokenName);
  await hasText(session, ".token-table .token-role", "suggest");
  await hasText(session, ".token-table .token-scope", `Doc: ${targetTitle}`);
  assert(await session.evaluate(`!document.querySelector(".token-reveal") &&
    !document.body.textContent.includes(${JSON.stringify(rawToken)}) &&
    document.querySelector(".token-snippets").textContent.includes("<YOUR_PARAPH_TOKEN>")`),
  "Reload should preserve token metadata and replace the one-time secret with a placeholder");

  console.log("[2/5] HTTP MCP and stdio proposals reach the open Chromium editor over WebSocket");
  const readUpdates = watchDocumentUpdates(session, target.slug);
  await session.navigate(`${baseUrl}/d/${target.slug}`);
  await session.waitForEditorLive();
  await hasText(session, ".ProseMirror", baseline[0]);
  assert(!await session.evaluate('document.querySelector(".ProseMirror [data-suggestion-id]")'),
    "The document should start without redlines");
  const editorNavigation = await session.evaluate("performance.timeOrigin");

  let requestId = 0;
  function post(message, bearer = rawToken) {
    return fetch(endpoint, {
      method: "POST",
      headers: {
        Authorization: `Bearer ${bearer}`,
        Accept: "application/json, text/event-stream",
        "Content-Type": "application/json",
        "MCP-Protocol-Version": protocolVersion,
      },
      body: JSON.stringify(message),
      signal: AbortSignal.timeout(10_000),
    });
  }
  async function request(method, params) {
    const id = ++requestId;
    const response = await post(rpc(method, params, id));
    assert(response.status === 200, `${method} returned HTTP ${response.status}`);
    return result(await response.json(), id, params?.name ?? method);
  }
  const call = (name, args) => request("tools/call", tool(name, args));
  const success = async (name, args) => toolData(name, await call(name, args));
  const docId = target.id;
  // The same tool handles both suggestion mode and direct edits.
  const proposal = (paragraphs) => tool("doc_edit_markdown", {
    docId, mode: "suggest", markdown: paragraphs.join("\n\n"),
  });

  const greeting = await request("initialize", initialize);
  assert(greeting.protocolVersion === protocolVersion && greeting.serverInfo.name === "paraph" &&
    greeting.capabilities.tools, "Unexpected MCP initialization result");
  const notification = await post(rpc("notifications/initialized"));
  assert(notification.status === 202 && await notification.text() === "", "Unexpected initialized notification response");
  const { tools } = await request("tools/list");
  for (const name of ["doc_read", "doc_edit_markdown", "comment_create", "suggestion_resolve", "doc_update_meta", "teams_list"]) {
    assert(tools.some((entry) => entry.name === name), `MCP tools/list should advertise ${name}`);
  }
  const original = await success("doc_read", { docId });
  assert(original.role === "suggest" && original.markdown.trim() === baseline.join("\n\n"),
    "The token should read the scoped document with the suggest role");

  const updatesBeforeHttp = readUpdates();
  const first = toolData("HTTP proposal", await request("tools/call", proposal([httpText, baseline[1]])));
  assert(first.openSuggestionsCount === 1, "HTTP should create one proposal");
  await hasText(session, ".ProseMirror [data-suggestion-id]", "for review");
  const firstCard = await session.evaluate('document.querySelector(".ProseMirror [data-suggestion-id]").dataset.suggestionId');
  await session.waitForSelector(card(firstCard));
  const author = await session.evaluate(`(() => {
    const head = document.querySelector('${card(firstCard)} .m-author');
    return {
      title: head.querySelector(".m-author-name").title,
      person: head.querySelector("strong")?.textContent,
      tool: head.querySelector(".author-tool")?.textContent.trim(),
      icon: !!head.querySelector('.author-tool svg[aria-hidden="true"] path'),
      initials: head.querySelector(".avatar").textContent.trim(),
      suffix: head.querySelector(".sr-only")?.textContent,
    };
  })()`);
  assert(author.title === `${user.displayName} via ${tokenName}` && author.person === user.displayName &&
    author.tool === `via ${tokenName}` && author.icon && author.initials === "WO" && author.suffix === ", agent",
    `Unexpected suggestion attribution: ${JSON.stringify(author)}`);
  assert(readUpdates() > updatesBeforeHttp, "HTTP proposal did not reach Chromium on the document WebSocket");

  const updatesBeforeStdio = readUpdates();
  const lines = [
    rpc("initialize", initialize, 1),
    rpc("notifications/initialized"),
    rpc("tools/call", proposal([baseline[0], stdioText]), 2),
  ].map((message) => JSON.stringify(message)).join("\n");
  bridge = Bun.spawn([binary, "mcp", "--url", endpoint], {
    env: { ...env, PARAPH_TOKEN: rawToken },
    stdin: new Blob([`${lines}\n`]),
    stdout: "pipe",
    stderr: "pipe",
    signal: AbortSignal.timeout(15_000),
  });
  const [stdout, stderr, exitCode] = await Promise.all([
    new Response(bridge.stdout).text(), new Response(bridge.stderr).text(), bridge.exited,
  ]);
  assert(exitCode === 0 && !stderr.trim(), `paraph mcp exited with ${exitCode}: ${stderr.trim()}`);
  const replies = stdout.trim().split("\n").map((line) => JSON.parse(line));
  assert(replies.length === 2, `Expected two stdio replies, got ${replies.length}`);
  assert(result(replies[0], 1, "stdio initialize").protocolVersion === protocolVersion,
    "Unexpected stdio MCP protocol version");
  const second = toolData("stdio proposal", result(replies[1], 2, "stdio proposal"));
  assert(second.openSuggestionsCount === 2, "Stdio should add one proposal alongside HTTP");
  await hasText(session, ".ProseMirror [data-suggestion-id]", "with screenshots");
  await hasText(session, `.ProseMirror [data-suggestion-id="${firstCard}"]`, "for review");
  await waitFor(session, "both independent proposal cards appear", `document.querySelectorAll(".comment-rail [data-suggestion-card]").length === 2`);
  assert(readUpdates() > updatesBeforeStdio && await session.evaluate("performance.timeOrigin") === editorNavigation,
    "Both proposals should reach the same open editor over WebSocket without a reload");

  const created = await success("comment_create", { docId, bodyMd: commentText, quotedText: baseline[0] });
  const threads = await success("comments_list", { docId });
  assert(created.comment?.id && threads.comments.some((thread) => thread.id === created.comment.id &&
    thread.messages.some((message) => message.bodyMd === commentText)), "The MCP comment did not persist");

  console.log("[3/5] Role ceiling, document and team isolation, and MCP method and auth checks");
  const deleteId = ++requestId;
  const deleteResponse = await post(rpc("tools/call", tool("doc_delete", { docId }), deleteId));
  assert(deleteResponse.status === 200, "Expected a JSON-RPC response to doc_delete");
  const deleteReply = await deleteResponse.json();
  assert(deleteReply.id === deleteId && deleteReply.error?.code === -32602 &&
    deleteReply.error.message === "unknown tool", "The unregistered doc_delete call should be rejected");
  const reviewed = await success("suggestions_list", { docId });
  // Trashing via doc_update_meta separately verifies the role check on the real operation.
  for (const [name, args, errorCode] of [
    ["doc_edit_markdown", { docId, mode: "edit", markdown: "Unreviewed edit." }, "FORBIDDEN"],
    ["suggestion_resolve", { docId, action: "accept", suggestionId: firstCard, revision: reviewed.items.find(item => item.id === firstCard).revision }, "FORBIDDEN"],
    ["doc_update_meta", { docId, trashed: true }, "FORBIDDEN"],
    ["doc_read", { docId: other.id }, "TOKEN_SCOPE_DENIED"],
  ]) {
    const denied = await call(name, args);
    assert(denied.isError === true && denied.content[0]?.text.includes(errorCode),
      `${name} should fail with ${errorCode}`);
  }
  const scopedTeams = await success("teams_list", {});
  assert(scopedTeams.items.length === 1 && scopedTeams.items[0].id === targetTeam.id,
    "The token should list exactly the scoped document's team");
  async function readTeam(teamId, status) {
    const response = await fetch(`${baseUrl}/api/v1/teams/${teamId}`, {
      headers: { Authorization: `Bearer ${rawToken}` },
      signal: AbortSignal.timeout(10_000),
    });
    assert(response.status === status, `Team detail should return HTTP ${status}, got ${response.status}`);
    return response.json();
  }
  assert((await readTeam(targetTeam.id, 200)).data.id === targetTeam.id, "The scoped team should be readable");
  assert((await readTeam(otherTeam.id, 403)).error.code === "TOKEN_SCOPE_DENIED", "The other team should be scope denied");
  const getMcp = await fetch(endpoint, { signal: AbortSignal.timeout(10_000) });
  assert(getMcp.status === 405, `GET /mcp should return 405, got ${getMcp.status}`);
  await getMcp.body?.cancel();
  const invalid = await post(rpc("initialize", initialize, 1), `paraph_tok_${"0".repeat(40)}`);
  assert(invalid.status === 401 && (await invalid.json()).error.code === "INVALID_API_TOKEN",
    "An invalid bearer should return 401 in dev open access");

  console.log("[4/5] Human acceptance updates clean Markdown");
  await clickButton(session, card(firstCard), "Accept suggestion");
  await waitFor(session, "accepted redline renders as clean text", `(() => {
    const editor = document.querySelector(".ProseMirror");
    return editor?.querySelector("p")?.textContent === ${JSON.stringify(httpText)}
      && !editor.querySelector('[data-suggestion-id="${firstCard}"]')
      && editor.textContent.includes("with screenshots");
  })()`);
  await pollUntil("accepted Markdown and remaining proposal persist", async () => {
    const doc = await success("doc_read", { docId });
    return doc.markdown.trim() === [httpText, baseline[1]].join("\n\n") && doc.openSuggestionsCount === 1;
  });

  console.log("[5/5] Warm Vellum and Deep Carbon Inkwell layouts, workspace listing, and immediate revocation");
  for (const [theme, color] of [["light", "rgb(243, 240, 232)"], ["dark", "rgb(14, 16, 19)"]]) {
    await session.navigate(`${baseUrl}/settings/tokens`);
    await hasText(session, ".token-table tbody tr", tokenName);
    if (theme === "dark") await session.clickSelector('[aria-label="Switch to dark theme"]');
    await verifyTheme(session, "Token settings", theme, color);
    await openAdminTokens(session, baseUrl);
    await hasText(session, ".token-table tbody tr", tokenName);
    await hasText(session, ".token-table tbody tr", user.displayName);
    await verifyTheme(session, "Admin Tokens & MCP", theme, color);
  }

  await session.clickSelector(`[aria-label="Revoke ${tokenName}"]:enabled`);
  await hasText(session, ".token-revoke", "Revoke this token?");
  await clickButton(session, ".token-revoke", "Confirm");
  await hasText(session, 'section[aria-labelledby="admin-tokens-heading"]', "No active tokens.");
  const revoked = await post(rpc("initialize", initialize, 1));
  assert(revoked.status === 401 && (await revoked.json()).error.code === "INVALID_API_TOKEN",
    "The once-valid bearer should return 401 immediately after revocation");
  await session.clickSelector('section[aria-labelledby="admin-tokens-heading"] input[type="checkbox"]');
  await hasText(session, ".token-table tbody tr", tokenName);
  await hasText(session, ".token-table tbody tr", "Revoked");

  session.assertZeroErrors();
  console.log("PASS: Milestone 10 verified with zero console and page errors.");
} catch (error) {
  const detail = String(error.stack ?? error);
  console.error("FAIL:", rawToken ? detail.replaceAll(rawToken, "[redacted]") : detail);
  process.exitCode = 1;
} finally {
  if (server?.exitCode === null) server.kill("SIGTERM");
  if (bridge?.exitCode === null) bridge.kill("SIGTERM");
  const forceStop = setTimeout(killChildren, 5_000);
  try {
    await Promise.all([bridge?.exited, server?.exited, browser?.shutdown()]);
  } finally {
    clearTimeout(forceStop);
    cleanup();
  }
}
