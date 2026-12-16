#!/usr/bin/env bun
import { createHmac } from "node:crypto";
import { mkdtempSync, rmSync } from "node:fs";
import { join } from "node:path";
import {
  allocateFreeTcpPort, assert, cleanup, launchChromiumBrowser, OIDC_CLIENT_ID,
  OIDC_CLIENT_SECRET, pollUntil, startMockOidcProvider, startParaphServer,
} from "./verify-milestone-3.mjs";
import { api, clickButton, key, selectText, type, waitFor } from "./verify-milestone-5.mjs";

const testId = (id) => `[data-testid="${id}"]`;
const bell = ".inbox-trigger";
const inbox = ".notification-inbox";
const panel = testId("review-sign-off-panel");
const notifications = "/api/v1/notifications";
const title = "Release copy and editorial sign-off for the publishing team before the October announcement";
const anchors = ["Check the release date here.", "Double-check the launch time here."];
const webhookAnchors = ["Verify the publishing checklist.", "Verify the release checklist."];
const webhooksPath = "/api/v1/admin/webhooks";
const webhookName = "Milestone 12 capture";
const phone = { width: 390, height: 844, deviceScaleFactor: 1, mobile: true };
const scratch = mkdtempSync("/tmp/paraph-m12-");
const browsers = [];
const deliveries = [];
let server;
let capture;

function removeScratch() {
  rmSync(scratch, { recursive: true, force: true });
}

// The shared CDP harness exits synchronously on signals.
process.once("exit", removeScratch);

async function hasText(session, selector, expected) {
  await waitFor(session, `${selector} shows "${expected}"`,
    `[...document.querySelectorAll(${JSON.stringify(selector)})].some(el =>
      el.getClientRects().length && el.textContent.includes(${JSON.stringify(expected)}))`);
}

async function login(oidc, name, isAdmin) {
  const sub = name.toLowerCase();
  oidc.setNextIdentity({
    sub, name, email: `${sub}@paraph.test`, groups: isAdmin ? ["paraph-admins"] : ["paraph-users"],
  });
  const browser = await launchChromiumBrowser(name, join(scratch, sub));
  browsers.push(browser);
  const { session } = browser;
  await session.send("Emulation.setEmulatedMedia", {
    features: [{ name: "prefers-color-scheme", value: "light" }],
  });
  await session.navigate(`${server.baseUrl}/login`);
  await session.clickSelector(testId("btn-oidc-login"));
  await waitFor(session, "signed in on Documents",
    `location.pathname === "/" && !!document.querySelector('${testId("btn-new-doc")}')`);
  const { user } = await api(session, "/api/v1/auth/me");
  assert(user?.displayName === name && user.isInstanceAdmin === isAdmin, `Expected ${name}'s own session`);
  return { session, user };
}

function watchNotifications(session, pathname) {
  const streamRequests = new Set();
  const streams = new Set();
  const readAll = new Set();
  const payloads = [];
  const routes = [];
  let readAllResponses = 0;
  session.ws.addEventListener("message", ({ data }) => {
    const { method, params } = JSON.parse(data);
    if (method === "Network.requestWillBeSent") {
      const path = new URL(params.request.url).pathname;
      if (path === `${notifications}/stream` && new URL(params.documentURL).pathname === pathname) {
        streamRequests.add(params.requestId);
      }
      if (path === `${notifications}/read-all` && params.request.method === "POST") {
        readAll.add(params.requestId);
      }
    }
    if (method === "Network.responseReceived") {
      const { response, requestId } = params;
      if (streamRequests.has(requestId) &&
          response.status === 200 && response.mimeType === "text/event-stream") {
        streams.add(requestId);
      }
      if (readAll.has(requestId) && response.status === 200) readAllResponses += 1;
    }
    if (method === "Network.eventSourceMessageReceived" && streams.has(params.requestId) &&
        params.eventName === "notification") {
      payloads.push(JSON.parse(params.data));
    }
    if (method === "Page.navigatedWithinDocument") {
      const url = new URL(params.url);
      routes.push(url.pathname + url.search);
    }
  });
  return {
    ready: () => pollUntil(`${session.label} notification stream is connected`, () => streams.size > 0, 20_000),
    message: (kind, targetId, slug) => pollUntil(`${session.label} SSE delivers ${kind} for ${targetId}`, () =>
      payloads.find(({ notification }) =>
        notification.kind === kind && notification.targetId === targetId && notification.docSlug === slug)),
    readAllResponses: () => readAllResponses,
    routes,
  };
}

async function unread(session, count) {
  const label = count ? `Notifications, ${count} unread` : "Notifications";
  await waitFor(session, `inbox unread count is ${count}`, `(() => {
    const trigger = document.querySelector('${bell}[aria-label="${label}"]');
    const badge = trigger?.querySelector(".inbox-count");
    return !!trigger && (badge?.textContent.trim() ?? "") === ${JSON.stringify(count ? String(count) : "")};
  })()`);
}

async function postMention(session, anchor, prefix) {
  await hasText(session, ".ProseMirror p", anchor);
  await session.evaluate(`[...document.querySelectorAll(".ProseMirror p")]
    .find(el => el.textContent.includes(${JSON.stringify(anchor)})).scrollIntoView({ block: "center" })`);
  await selectText(session, anchor);
  await session.clickSelector(testId("add-comment-selection"));
  const draft = '[data-card-id="draft"]';
  await session.waitForSelector(`${draft} ${testId("comment-input")}:focus`);
  await type(session, `${prefix} @alice`);
  await hasText(session, `${testId("mention-options")} .mention-selected`, "Alice");
  await key(session, "Enter");
  await waitFor(session, "the selected Alice mention is inserted",
    `document.querySelector('${draft} textarea')?.value.includes("@[Alice](user:")`);
  const submit = `${draft} button[type="submit"]:enabled`;
  await session.waitForSelector(submit);
  await session.evaluate(`(() => {
    const button = document.querySelector('${submit}');
    button.form.requestSubmit(button);
  })()`);
  const cards = `${testId("comment-card")}:not(${draft})`;
  await hasText(session, cards, prefix);
  return session.evaluate(`[...document.querySelectorAll('${cards}')]
    .find(el => el.textContent.includes(${JSON.stringify(prefix)})).dataset.cardId`);
}

async function followNotification(session, network, pathname, label, query) {
  await session.clickSelector(bell);
  await hasText(session, ".inbox-item.is-unread .inbox-meta", label);
  const index = await session.evaluate(`[...document.querySelectorAll(".inbox-items li")].findIndex(el =>
    el.querySelector(".inbox-item.is-unread .inbox-meta span")?.textContent === ${JSON.stringify(label)})`);
  assert(index >= 0, `${session.label} should have an unread ${label}`);
  const routesBefore = network.routes.length;
  const historyBefore = await session.evaluate("history.length");
  await session.clickSelector(`.inbox-items li:nth-child(${index + 1}) .inbox-item.is-unread:enabled`);
  const deepLink = pathname + query;
  await pollUntil(`${session.label} visits ${deepLink} then replaces it with ${pathname}`, () => {
    const visited = network.routes.slice(routesBefore);
    const index = visited.indexOf(deepLink);
    return index >= 0 && visited.slice(index + 1).includes(pathname);
  });
  await waitFor(session, "query is cleared", 'location.search === ""');
  assert(await session.evaluate("history.length") === historyBefore + 1,
    "Clearing the notification query added a second history entry");
  await unread(session, 0);
}

async function paletteAction(session, action, label) {
  await session.clickSelector(testId("open-command-palette"));
  const input = '.palette-dialog [role="combobox"]';
  await session.setInputValue(input, label);
  await session.waitForSelector(`${input}:focus[aria-activedescendant="palette-option-${action}"]`);
  await key(session, "Enter");
  await waitFor(session, "command palette closes", '!document.querySelector(".palette-dialog")');
}

async function openWebhooks(session) {
  await session.clickSelector(testId("link-admin-console"));
  await hasText(session, "h1", "Admin console");
  const tab = '[role="tab"][id$="-trigger-webhooks"]';
  await session.clickSelector(tab);
  await session.waitForSelector(`${tab}[aria-selected="true"]`);
  await hasText(session, "#create-webhook-title", "Create webhook");
}

function verifySignedMention({ method, path, headers, body }, capturePath, secret) {
  assert(method === "POST" && path === capturePath, "Expected a webhook POST to the configured path");
  const timestamp = headers.get("X-Paraph-Timestamp");
  const signature = headers.get("X-Paraph-Signature-256");
  assert(/^\d+$/.test(timestamp) && /^sha256=[a-f0-9]{64}$/.test(signature),
    "Webhook timestamp or signature header is missing or malformed");
  const expected = createHmac("sha256", secret).update(`${timestamp}.`).update(body).digest("hex");
  assert(signature === `sha256=${expected}`, "Webhook signature did not match the timestamp and raw request body");
  const payload = JSON.parse(body.toString("utf8"));
  assert(headers.get("X-Paraph-Event") === "mention" && payload.event === "mention", "Expected a mention webhook");
  return payload;
}

async function verifyWebhooks(session, bob, doc) {
  const form = 'section[aria-labelledby="create-webhook-title"] form';
  const url = new URL("/capture", capture.url).href;
  await session.setInputValue(`${form} input[type="text"]`, webhookName);
  await session.setInputValue(`${form} input[type="url"]`, url);
  await session.clickSelector(`${form} input[value="mention"]`);
  await session.clickSelector(`${form} button[type="submit"]:enabled`);
  await hasText(session, ".webhook-secret", "Signing secret");
  await hasText(session, ".webhook-secret", "shown once");
  await hasText(session, ".webhook-secret code", "X-Paraph-Timestamp");
  await hasText(session, ".webhook-secret code", 'X-Paraph-Signature-256: sha256=HMAC_SHA256(secret, "{timestamp}.{body}")');
  const secret = await session.evaluate('document.querySelector(".webhook-secret .admin-actions code").textContent.trim()');
  assert(/^whsec_[A-Za-z0-9_-]+$/.test(secret), "Expected a one-time webhook signing secret");
  await session.clickSelector('[aria-label="Dismiss signing secret"]');
  await waitFor(session, "signing secret and hint are dismissed", `!document.querySelector(".webhook-secret")
    && !document.body.textContent.includes(${JSON.stringify(secret)})`);

  const row = ".webhook-row";
  await hasText(session, `${row} h3`, webhookName);
  await hasText(session, `${row} .webhook-url`, url);
  await hasText(session, `${row} .webhook-heading .badge`, "Enabled");
  await clickButton(session, row, "Test");
  await hasText(session, `${row} [role="status"]`, "Test passed (HTTP 204)");
  assert(deliveries.length === 1, "Expected one captured test delivery");
  assert(verifySignedMention(deliveries[0], "/capture", secret).docTitle === "Webhook test",
    "Unexpected webhook test payload");

  const enabledThread = await postMention(bob, webhookAnchors[0], "Webhook enabled for");
  const liveDelivery = await pollUntil("webhook receives Bob's live mention", () => deliveries[1]);
  const payload = verifySignedMention(liveDelivery, "/capture", secret);
  assert(payload.docId === doc.id && payload.docTitle === doc.title && payload.actorName === "Bob" &&
    payload.targetId === enabledThread, "Webhook did not identify Bob's new mention");

  await clickButton(session, row, "Disable");
  await hasText(session, `${row} .webhook-heading .badge`, "Disabled");
  // The worker visits hooks in creation order. The later hook proves it processed the same event.
  const controlPath = "/enabled-control";
  const control = await api(session, webhooksPath, "POST", {
    name: "Enabled control", url: new URL(controlPath, capture.url).href, format: "generic", events: ["mention"],
  });
  const disabledThread = await postMention(bob, webhookAnchors[1], "Webhook disabled for");
  const controlDelivery = await pollUntil("control hook receives the mention posted after disabling", () =>
    deliveries.find(delivery => delivery.path === controlPath));
  assert(verifySignedMention(controlDelivery, controlPath, control.signingSecret).targetId === disabledThread,
    "Control hook received the wrong mention");
  assert(deliveries.length === 3, "Disabled webhook sent an additional delivery");
  await api(session, `${webhooksPath}/${control.webhook.id}`, "DELETE");

  await clickButton(session, row, "Delete");
  await hasText(session, `${row} button`, "Confirm delete");
  await hasText(session, `${row} h3`, webhookName);
  await clickButton(session, row, "Confirm delete");
  await hasText(session, 'section[aria-labelledby="webhook-list-title"]', "No webhooks configured.");
}

async function verifyThemedSurface(session, selector, theme, color, expectedViewport) {
  await session.waitForSelector(`html[data-theme="${theme}"] ${selector}`);
  const layout = await session.evaluate(`(async () => {
    await document.fonts.ready;
    const surface = document.querySelector('${selector}');
    const { left, right, width } = surface.getBoundingClientRect();
    return {
      color: getComputedStyle(surface).backgroundColor,
      left, right, width,
      viewport: { width: innerWidth, height: innerHeight },
      scrollWidth: Math.max(document.documentElement.scrollWidth, document.body.scrollWidth, surface.scrollWidth),
    };
  })()`);
  assert(layout.color === color, `${selector} did not render the ${theme} colors`);
  if (expectedViewport) {
    assert(layout.viewport.width === expectedViewport.width && layout.viewport.height === expectedViewport.height,
      `${selector} rendered at the wrong viewport: ${JSON.stringify(layout.viewport)}`);
  }
  assert(layout.width > 0 && layout.left >= 0 && layout.right <= layout.viewport.width &&
    layout.scrollWidth <= layout.viewport.width, `${selector} overflows in ${theme}: ${JSON.stringify(layout)}`);
}

async function verifyMobileHeader(session, theme, pageColor) {
  await verifyThemedSurface(session, ".editor-header", theme, pageColor, phone);
  const layout = await session.evaluate(`(() => {
    const header = document.querySelector(".editor-header");
    const first = header.querySelector(".header-left").getBoundingClientRect();
    const actions = header.querySelector(".header-right");
    const second = actions.getBoundingClientRect();
    const actionRows = new Set([...actions.children].filter(el => el.getClientRects().length).map(el => {
      const rect = el.getBoundingClientRect();
      return Math.round(rect.top + rect.height / 2);
    }));
    const title = header.querySelector('${testId("editor-doc-title")}');
    const style = getComputedStyle(title);
    return {
      twoRows: first.height > 0 && second.top >= first.bottom && actionRows.size === 1,
      title: title.textContent.trim(),
      titleWidth: title.clientWidth,
      fontSize: parseFloat(style.fontSize),
      ellipsis: style.textOverflow === "ellipsis" && style.whiteSpace === "nowrap" &&
        style.overflowX === "hidden" && title.scrollWidth > title.clientWidth,
      scrollWidth: header.scrollWidth,
    };
  })()`);
  assert(layout.twoRows && layout.scrollWidth <= phone.width,
    `Expected two header rows with no overflow at 390x844: ${JSON.stringify(layout)}`);
  assert(layout.title === title && layout.titleWidth >= 80 && layout.fontSize >= 13 && layout.ellipsis,
    `Expected a readable, truncated mobile document title: ${JSON.stringify(layout)}`);
}

try {
  const oidc = await startMockOidcProvider(OIDC_CLIENT_ID, OIDC_CLIENT_SECRET);
  assert(new URL(oidc.issuer).port !== "8080", "Expected an ephemeral OIDC port");
  capture = Bun.serve({
    hostname: "127.0.0.1",
    port: 0,
    async fetch(request) {
      deliveries.push({
        method: request.method,
        path: new URL(request.url).pathname,
        headers: request.headers,
        body: Buffer.from(await request.arrayBuffer()),
      });
      return new Response(null, { status: 204 });
    },
  });
  assert(capture.port !== 8080, "Expected an ephemeral webhook capture port");
  const port = await allocateFreeTcpPort();
  assert(port !== 8080, "Expected an ephemeral Paraph port");

  for (const name of Object.keys(process.env)) {
    if (name.startsWith("PARAPH__")) delete process.env[name];
  }
  Object.assign(process.env, {
    PARAPH__OIDC__ADMIN_GROUPS: "paraph-admins",
    PARAPH__STORAGE__DATA_DIR: join(scratch, "data"),
    PARAPH__WEBHOOKS__ALLOW_PRIVATE_IPS: "true",
  });
  server = await startParaphServer({ dbUrl: `sqlite://${join(scratch, "m12.db")}`, oidcIssuer: oidc.issuer, port });
  const { session: alice } = await login(oidc, "Alice", true);
  const { session: bob, user: bobUser } = await login(oidc, "Bob", false);

  const paragraphs = [
    ...Array.from({ length: 48 }, (_, index) => `Release checklist item ${index + 1}.`),
    ...anchors, ...webhookAnchors,
  ];
  const doc = await api(alice, "/api/v1/docs", "POST", { title, markdown: paragraphs.join("\n\n") });
  const pathname = `/d/${doc.slug}`;
  const docUrl = server.baseUrl + pathname;
  const aliceNetwork = watchNotifications(alice, pathname);
  const bobNetwork = watchNotifications(bob, pathname);
  const member = await api(alice, `/api/v1/docs/${doc.id}/members`, "POST", { userId: bobUser.id, role: "edit" });
  assert(member.role === "edit", "Alice did not grant Bob edit access");
  for (const session of [alice, bob]) {
    await session.navigate(docUrl);
    await session.waitForEditorLive();
    await hasText(session, ".ProseMirror", anchors[0]);
    await unread(session, 0);
  }
  await waitFor(bob, "Bob has the edit role", 'window.__PARAPH_TEST_HOOK__.getRole() === "edit"');
  await Promise.all([aliceNetwork.ready(), bobNetwork.ready()]);

  console.log("[1/6] Bob's comment reaches Alice's open editor over SSE");
  const timeOrigin = await alice.evaluate('document.querySelector(".ProseMirror").m12Sentinel = "mounted"; performance.timeOrigin');
  const threadId = await postMention(bob, anchors[0], "Could you check this,");
  const mention = await aliceNetwork.message("mention", threadId, doc.slug);
  await unread(alice, 1);
  assert(mention.unreadCount === 1 && mention.notification.actorName === "Bob" &&
    mention.notification.targetType === "comment", "The mention SSE payload did not identify Bob's comment");
  assert(await alice.evaluate("performance.timeOrigin") === timeOrigin, "The live badge update reloaded Alice's page");
  await unread(bob, 0);

  console.log("[2/6] Mention navigation scrolls to and focuses the exact thread");
  const anchor = `.ProseMirror [data-comment-id="${threadId}"]`;
  const focused = `[data-card-id="${threadId}"].comment-card-focused`;
  await waitFor(alice, "comment anchor is below the viewport",
    `document.querySelector('${anchor}')?.getBoundingClientRect().top > innerHeight`);
  await followNotification(alice, aliceNetwork, pathname, "Mention", `?comment=${threadId}`);
  await hasText(alice, focused, "Could you check this,");
  await alice.waitForSelector(`${anchor}.comment-highlight-active`);
  await waitFor(alice, "the exact comment anchor is scrolled into view", `(() => {
    const rect = document.querySelector('${anchor}')?.getBoundingClientRect();
    const frame = document.querySelector(".workspace-split").getBoundingClientRect();
    return !!rect && rect.height > 0 && rect.top >= frame.top && rect.bottom <= frame.bottom;
  })()`);
  assert(await alice.evaluate(`performance.timeOrigin === ${timeOrigin} &&
    document.querySelector(".ProseMirror")?.m12Sentinel === "mounted"`), "Mention query cleanup remounted the editor");
  const read = await api(alice, notifications);
  assert(read.unreadCount === 0 && read.items.some(item => item.id === mention.notification.id && item.readAt),
    "Following the mention did not persist its read status");

  console.log("[3/6] Review request, approval, and notification actions");
  await alice.evaluate(`document.querySelector("#app").__vue_app__.config.globalProperties.$router
    .push(${JSON.stringify(`${pathname}?review=1&keep=yes`)})`);
  await hasText(alice, panel, "Review and approvals");
  await waitFor(alice, "valid review link preserves only keep=yes",
    `location.pathname === ${JSON.stringify(pathname)} && location.search === "?keep=yes"`);
  assert(await alice.evaluate(`performance.timeOrigin === ${timeOrigin} &&
    document.querySelector(".ProseMirror")?.m12Sentinel === "mounted"`), "Review query cleanup remounted the editor");
  await alice.clickSelector(`${panel} .signoff-candidates input[value="${bobUser.id}"]`);
  const filter = panel + ' input[aria-label="Filter reviewers"]';
  await alice.setInputValue(filter, "No such person");
  await alice.evaluate(`document.querySelector('${filter}').form.addEventListener("submit", () => window.filterSubmitted = true)`);
  await alice.send("Input.dispatchKeyEvent", { type: "keyDown", key: "Enter", windowsVirtualKeyCode: 13, text: "\r" });
  await alice.send("Input.dispatchKeyEvent", { type: "keyUp", key: "Enter", windowsVirtualKeyCode: 13 });
  assert(await alice.evaluate("!window.filterSubmitted"), "Enter in the filter submitted the review form");
  await hasText(alice, panel, "No matching reviewers");
  await hasText(alice, panel, "1 selected");
  await clickButton(alice, panel, "Request review");
  await hasText(alice, `${panel} .signoff-status`, "In review 0/1");
  await clickButton(alice, panel, "Close review");

  await unread(bob, 1);
  await followNotification(bob, bobNetwork, pathname, "Review requested", "?review=1");
  await hasText(bob, panel, "Review and approvals");
  await clickButton(bob, panel, "Approve");
  await hasText(bob, `${panel} .signoff-status`, "Approved 1/1");
  await clickButton(bob, panel, "Close review");
  await waitFor(bob, "review panel closes", `!document.querySelector('${panel}')`);

  await unread(alice, 1);
  await paletteAction(alice, "notifications", "Open Notifications");
  await hasText(alice, ".inbox-item.is-unread .inbox-meta", "Document approved");
  const markAllBefore = aliceNetwork.readAllResponses();
  await clickButton(alice, inbox, "Mark all read");
  await unread(alice, 0);
  await pollUntil("inbox Mark all read POST succeeds", () => aliceNetwork.readAllResponses() === markAllBefore + 1);
  await clickButton(alice, inbox, "Unread");
  await hasText(alice, inbox, "No unread notifications.");
  await alice.clickSelector(bell);
  await waitFor(alice, "inbox closes", `!document.querySelector('${inbox}')`);

  await postMention(bob, anchors[1], "One more check for");
  await unread(alice, 1);
  await paletteAction(alice, "read-notifications", "Mark All Notifications Read");
  await unread(alice, 0);
  await pollUntil("palette Mark All Notifications Read POST succeeds",
    () => aliceNetwork.readAllResponses() === markAllBefore + 2);
  const allRead = await api(alice, notifications);
  assert(allRead.unreadCount === 0 && allRead.items.length === 3 && allRead.items.every(item => item.readAt),
    "Mark all read did not persist across all three notifications");

  console.log("[4/6] Unknown comment query shows a toast and preserves the other query");
  await alice.navigate(`${docUrl}?comment=missing-id-check&keep=yes`);
  await hasText(alice, ".suggestion-toast", "This comment is no longer available.");
  await waitFor(alice, "only the comment parameter is removed",
    `location.pathname === ${JSON.stringify(pathname)} && location.search === "?keep=yes"`);
  await alice.waitForEditorLive();

  console.log("[5/6] Admin webhook UI and signed loopback delivery");
  await alice.clickSelector(testId("nav-docs-home"));
  await openWebhooks(alice);
  await verifyWebhooks(alice, bob, doc);

  console.log("[6/6] Light and Dark layouts, including the 390x844 inbox and editor header");
  for (const [theme, pageColor, surfaceColor] of [
    ["light", "rgb(251, 249, 245)", "rgb(255, 255, 255)"],
    ["dark", "rgb(21, 24, 29)", "rgb(28, 32, 39)"],
  ]) {
    await alice.clickSelector('.admin-shell a[href="/"]');
    if (theme === "dark") await alice.clickSelector(testId("toggle-theme"));
    await alice.send("Emulation.setDeviceMetricsOverride", phone);
    try {
      await alice.clickSelector(bell);
      await clickButton(alice, inbox, "All");
      await hasText(alice, ".inbox-item .inbox-doc", title);
      await verifyThemedSurface(alice, inbox, theme, surfaceColor, phone);
      await alice.clickSelector(bell);
      await alice.clickSelector(`${testId("doc-row")}[data-doc-slug="${doc.slug}"]`);
      await alice.waitForEditorLive();
      await hasText(alice, testId("editor-doc-title"), title);
      await verifyMobileHeader(alice, theme, pageColor);
    } finally {
      await alice.send("Emulation.clearDeviceMetricsOverride");
    }
    await alice.clickSelector(testId("nav-docs-home"));
    await openWebhooks(alice);
    await hasText(alice, ".webhook-layout", "No webhooks configured.");
    await verifyThemedSurface(alice, 'section[aria-labelledby="create-webhook-title"]', theme, pageColor);
  }

  alice.assertZeroErrors();
  bob.assertZeroErrors();
} finally {
  try {
    await Promise.all(browsers.map(browser => browser.shutdown()));
  } finally {
    try {
      await server?.stopGraceful();
    } finally {
      try {
        await capture?.stop(true);
      } finally {
        cleanup();
        removeScratch();
      }
    }
  }
}
assert(server.proc.exitCode === 0, "Paraph did not shut down cleanly");
console.log("PASS: Milestone 12 verified with zero console and page errors.");
