#!/usr/bin/env bun
import { createHash, generateKeyPairSync, randomUUID, sign } from "node:crypto";
import { writeFileSync } from "node:fs";
import { join } from "node:path";
import {
  allocateFreeTcpPort, assert, cleanup, launchChromiumBrowser, OIDC_CLIENT_ID,
  OIDC_CLIENT_SECRET, pollUntil, scratchDir, startParaphServer,
} from "./verify-milestone-3.mjs";
import { api, clickButton, key, selectText, type, waitFor } from "./verify-milestone-5.mjs";

const testId = (id) => `[data-testid="${id}"]`;
const adminLink = testId("link-admin-console");
const newDoc = testId("btn-new-doc");
const oidcLogin = testId("btn-oidc-login");
const adminMain = ".admin-wrap";
const spaces = '[role="tablist"][aria-label="Spaces"]';
const share = testId("share-dialog");
const signoff = testId("review-sign-off-panel");
const adminName = "Acme Admin";
const adminRoles = ["paraph-users", "paraph-admins", "eng-team"];
const teammateName = "Regular Teammate";
const teammateRoles = ["paraph-users", "eng-team"];
const browsers = [];

async function ephemeralPort() {
  const port = await allocateFreeTcpPort();
  assert(port !== 8080, "Expected an ephemeral port");
  return port;
}

async function startMockOidcProvider() {
  const { publicKey, privateKey } = generateKeyPairSync("rsa", { modulusLength: 2048 });
  const keyId = "m9-rs256";
  const jwk = { ...publicKey.export({ format: "jwk" }), kid: keyId, use: "sig", alg: "RS256" };
  const codes = new Map();
  const tokens = new Map();
  const port = await ephemeralPort();
  const issuer = `http://127.0.0.1:${port}`;
  const invalid = () => Response.json({ error: "invalid_request" }, { status: 400 });
  let claims;
  const server = Bun.serve({
    hostname: "127.0.0.1",
    port,
    async fetch(req) {
      const { pathname, searchParams } = new URL(req.url);
      switch (pathname) {
        case "/.well-known/openid-configuration":
          return Response.json({
            issuer, authorization_endpoint: `${issuer}/authorize`,
            token_endpoint: `${issuer}/token`, jwks_uri: `${issuer}/jwks`,
            userinfo_endpoint: `${issuer}/userinfo`, response_types_supported: ["code"],
            subject_types_supported: ["public"], id_token_signing_alg_values_supported: ["RS256"],
            code_challenge_methods_supported: ["S256"],
          });
        case "/jwks":
          return Response.json({ keys: [jwk] });
        case "/authorize": {
          const [clientId, redirect, state, nonce, challenge, method, responseType] = [
            "client_id", "redirect_uri", "state", "nonce", "code_challenge",
            "code_challenge_method", "response_type",
          ].map((name) => searchParams.get(name));
          if (clientId !== OIDC_CLIENT_ID || !redirect || !state || !nonce ||
            !challenge || method !== "S256" || responseType !== "code" || !claims) return invalid();
          const code = randomUUID();
          codes.set(code, { claims, redirect, nonce, challenge });
          const url = new URL(redirect);
          url.searchParams.set("code", code);
          url.searchParams.set("state", state);
          return Response.redirect(url);
        }
        case "/token": {
          const form = new URLSearchParams(await req.text());
          const basic = Buffer.from(`${OIDC_CLIENT_ID}:${OIDC_CLIENT_SECRET}`).toString("base64");
          const authenticated = req.headers.get("authorization") === `Basic ${basic}` ||
            (form.get("client_id") === OIDC_CLIENT_ID && form.get("client_secret") === OIDC_CLIENT_SECRET);
          const code = form.get("code");
          const issued = codes.get(code);
          codes.delete(code);
          const challenge = createHash("sha256").update(form.get("code_verifier") ?? "").digest("base64url");
          if (!authenticated || form.get("grant_type") !== "authorization_code" ||
            !issued || issued.redirect !== form.get("redirect_uri") || issued.challenge !== challenge) return invalid();
          const iat = Math.floor(Date.now() / 1000);
          const accessToken = randomUUID();
          const atHash = createHash("sha256").update(accessToken).digest().subarray(0, 16).toString("base64url");
          const encode = (value) => Buffer.from(JSON.stringify(value)).toString("base64url");
          const jwt = [
            encode({ alg: "RS256", typ: "JWT", kid: keyId }),
            encode({
              ...issued.claims, iss: issuer, aud: OIDC_CLIENT_ID, iat, exp: iat + 3600,
              nonce: issued.nonce, at_hash: atHash,
            }),
          ].join(".");
          const signature = sign("RSA-SHA256", Buffer.from(jwt), privateKey).toString("base64url");
          tokens.set(`Bearer ${accessToken}`, issued.claims);
          return Response.json({
            access_token: accessToken, token_type: "Bearer", expires_in: 3600,
            id_token: `${jwt}.${signature}`,
          });
        }
        case "/userinfo": {
          const identity = tokens.get(req.headers.get("authorization"));
          return identity ? Response.json(identity) : new Response(null, { status: 401 });
        }
        default:
          return new Response(null, { status: 404 });
      }
    },
  });
  process.once("exit", () => { void server.stop(true); });
  return {
    issuer,
    stop: () => server.stop(true),
    setNextIdentity(sub, name, roles) {
      claims = {
        sub, name, email: `${sub}@paraph.test`, email_verified: true,
        realm_access: { roles },
      };
    },
  };
}

async function browserSession(label) {
  const browser = await launchChromiumBrowser(label, join(scratchDir, label));
  browsers.push(browser);
  const { session } = browser;
  // Chromium's resource log reports intentional HTTP errors such as LAST_ADMIN.
  // Runtime console.error and uncaught page exceptions stay enabled.
  await session.send("Log.disable");
  return session;
}

async function hasText(session, selector, expected) {
  await waitFor(session, `${selector} shows "${expected}"`,
    `[...document.querySelectorAll(${JSON.stringify(selector)})].some(el =>
      el.getClientRects().length && el.textContent.trim().includes(${JSON.stringify(expected)}))`);
}

async function tab(session, name) {
  const selector = '[role="tab"]';
  await hasText(session, selector, name);
  const target = await session.evaluate(`[...document.querySelectorAll('${selector}')]
    .find(el => el.textContent.trim() === ${JSON.stringify(name)}).id`);
  await session.clickSelector(`[id="${target}"]`);
  await session.waitForSelector(`[id="${target}"][aria-selected="true"]`);
}

async function login(session, server, oidc, sub, name, roles) {
  oidc.setNextIdentity(sub, name, roles);
  await session.navigate(`${server.baseUrl}/login`);
  await hasText(session, oidcLogin, "Sign in with Acme SSO");
  await session.clickSelector(oidcLogin);
  await waitFor(session, "redirects to Documents", `location.pathname === "/" && document.querySelector('${newDoc}')`);
  const { user } = await api(session, "/api/v1/auth/me");
  assert(user?.displayName === name, `Expected to be signed in as ${name}`);
  return user;
}

async function signedInFetch(session, server, path) {
  const cookies = await session.getCookies(server.baseUrl);
  const cookie = cookies.map(({ name, value }) => `${name}=${value}`).join("; ");
  return fetch(new URL(path, server.baseUrl), { headers: { cookie }, redirect: "manual" });
}

function observeNetwork(session) {
  const requests = new Map();
  const responses = [];
  session.ws.addEventListener("message", (event) => {
    const { method, params } = JSON.parse(event.data);
    if (method === "Network.requestWillBeSent") requests.set(params.requestId, params.request);
    if (method === "Network.responseReceived") {
      const { requestId, response } = params;
      responses.push({ requestId, ...requests.get(requestId), status: response.status });
    }
  });
  return { requests, responses };
}

async function overview(session, expected) {
  await session.waitForSelector(".admin-kpis");
  const values = await session.evaluate(`Object.fromEntries(
    [...document.querySelectorAll(".admin-kpis dt, .admin-facts dt")].map(el =>
      [el.textContent.trim(), el.nextElementSibling.textContent.trim()]))`);
  for (const [label, value] of Object.entries(expected)) {
    assert(values[label] === value, `Overview ${label}: expected ${value}, got ${values[label]}`);
  }
}

async function createTeam(session, name, group, color) {
  const form = ".admin-form";
  await session.setInputValue(`${form} label:first-child input`, name);
  await session.setInputValue(`${form} label:last-of-type input`, group);
  await session.clickSelector(`${form} [aria-label="Color ${color}"]`);
  await clickButton(session, form, "Create team");
  await hasText(session, ".admin-team-row strong", name);
  const { items } = await api(session, "/api/v1/teams?scope=all");
  const team = items.find((item) => item.name === name);
  assert(team?.oidcGroupName === (group || null), `${name} should have OIDC group ${group || "(none)"}`);
  return team;
}

async function showTeamMembers(session, team) {
  await waitFor(session, `${team} row`, `(() => {
    const row = [...document.querySelectorAll(".admin-team-row")].find(el =>
      el.querySelector(".team-chip")?.textContent.trim() === ${JSON.stringify(team)});
    if (!row) return false;
    row.dataset.verifyTeam = "true";
    return true;
  })()`);
  await clickButton(session, '.admin-team-row[data-verify-team]', "Members");
  await session.evaluate('document.querySelector("[data-verify-team]")?.removeAttribute("data-verify-team")');
  await hasText(session, "#team-members-title", `${team} members`);
}

async function setSpace(session, name) {
  await hasText(session, `${spaces} button`, name);
  await clickButton(session, spaces, name);
  await hasText(session, `${spaces} [aria-selected="true"]`, name);
}

async function createDoc(session, title) {
  await session.clickSelector(newDoc);
  await session.waitForEditorLive();
  const url = await session.evaluate("location.href");
  const slug = new URL(url).pathname.split("/").at(-1);
  const doc = await api(session, `/api/v1/docs/${slug}`);
  const path = `/api/v1/docs/${doc.id}`;
  await api(session, path, "PATCH", { title });
  return { ...doc, slug, url, path, row: `${testId("doc-row")}[data-doc-id="${doc.id}"]` };
}

async function verifyGrant(session, doc, team, role) {
  const { items } = await api(session, `${doc.path}/teams`);
  assert(items.find(({ teamId }) => teamId === team.id)?.role === role,
    `Expected ${team.name} grant ${role ?? "to be absent"}`);
}

async function watchDocumentSocket(session, slug) {
  await session.send("Page.addScriptToEvaluateOnNewDocument", {
    source: `(() => {
      const NativeWebSocket = window.WebSocket;
      window.WebSocket = class extends NativeWebSocket {
        constructor(...args) {
          super(...args);
          if (new URL(this.url).pathname === ${JSON.stringify(`/api/v1/docs/${encodeURIComponent(slug)}/ws`)}) {
            this.addEventListener("close", event => { window.m9CloseCode = event.code; });
          }
        }
      };
    })()`,
  });
}

async function capture(session, page, theme) {
  await session.evaluate(`(async () => {
    window.scrollTo({ top: 0, behavior: "instant" });
    await document.fonts.ready;
    await Promise.all(document.getAnimations()
      .filter(animation => Number.isFinite(animation.effect?.getComputedTiming().endTime))
      .map(animation => animation.finished));
  })()`);
  assert(await session.evaluate("document.documentElement.scrollWidth <= innerWidth"),
    `${page} overflows horizontally in ${theme} mode`);
  const { data } = await session.send("Page.captureScreenshot", { format: "png" });
  const destination = process.env.PARAPH_M9_PREVIEW_DIR || scratchDir;
  writeFileSync(join(destination, `${page}-${theme}.png`), Buffer.from(data, "base64"));
}

let oidc;
let server;
try {
  Object.assign(process.env, {
    PARAPH__AUTH__DISABLE_LOCAL: "true",
    PARAPH__OIDC__DISPLAY_NAME: "Acme SSO",
    PARAPH__OIDC__GROUPS_CLAIM: "realm_access.roles",
    PARAPH__OIDC__ADMIN_GROUPS: "paraph-admins",
    PARAPH__OIDC__SYNC_GROUPS_TO_TEAMS: "true",
    PARAPH__STORAGE__DATA_DIR: join(scratchDir, "data"),
  });
  oidc = await startMockOidcProvider();
  server = await startParaphServer({
    dbUrl: `sqlite://${join(scratchDir, "m9.db")}`, oidcIssuer: oidc.issuer, port: await ephemeralPort(),
  });

  console.log("[1/6] OIDC label, nested claims, and instance admin assignment");
  const admin = await browserSession("admin");
  const adminUser = await login(admin, server, oidc, "acme-admin", adminName, adminRoles);
  assert(adminUser.isInstanceAdmin, "The nested admin group should grant instance admin access");
  await hasText(admin, adminLink, "Admin");
  const teammate = await browserSession("teammate");
  const teammateUser = await login(teammate, server, oidc, "teammate", teammateName, teammateRoles);
  assert(!teammateUser.isInstanceAdmin, "Regular teammate should not be an instance admin");
  assert(!await teammate.evaluate(`document.querySelector('${adminLink}') != null`),
    "Regular teammate should not see the Admin link");

  console.log("[2/6] Admin access control, overview, last-admin protection, teams, and audit");
  const teammateTraffic = observeNetwork(teammate);
  await teammate.navigate(`${server.baseUrl}/admin`);
  await hasText(teammate, ".admin-card h2", "Access denied");
  const adminPaths = ["/overview", "/users", "/audit-logs"];
  for (const path of adminPaths) {
    const response = await signedInFetch(teammate, server, `/api/v1/admin${path}`);
    assert(response.status === 403, `Regular teammate received HTTP ${response.status} for admin${path}`);
  }
  assert(![...teammateTraffic.requests.values()].some(({ url }) => new URL(url).pathname.startsWith("/api/v1/admin/")),
    "Access denied screen should not request admin data");
  teammate.assertZeroErrors();

  await admin.clickSelector(adminLink);
  await hasText(admin, "h1", "Admin console");
  await overview(admin, { Users: "3", "Active sessions": "2", Documents: "0", Teams: "0" });
  await admin.clickSelector('.home-header a[href="/"]');
  await admin.waitForSelector(adminLink);
  await admin.send("Input.dispatchKeyEvent", {
    type: "keyDown", key: "k", code: "KeyK", modifiers: 2, windowsVirtualKeyCode: 75,
  });
  await admin.send("Input.dispatchKeyEvent", {
    type: "keyUp", key: "k", code: "KeyK", modifiers: 2, windowsVirtualKeyCode: 75,
  });
  const paletteInput = '.palette-dialog [role="combobox"]';
  await admin.setInputValue(paletteInput, "Open Admin Console");
  await hasText(admin, '.palette-dialog [role="option"]', "Open Admin Console");
  await key(admin, "Enter");
  await waitFor(admin, "command palette opened the admin route", 'location.pathname === "/admin"');
  await overview(admin, {
    "OIDC provider": "Acme SSO", "Groups claim": "realm_access.roles",
    "Admin groups": "paraph-admins", "Sync groups to teams": "On",
  });

  const adminTraffic = observeNetwork(admin);
  await tab(admin, "Users & Sessions");
  // The database seeds a Workspace Owner even when local login is disabled.
  const workspaceOwner = '[role="switch"][aria-label="Instance admin for Workspace Owner"]';
  await admin.clickSelector(`${workspaceOwner}[aria-checked="true"]:enabled`);
  await admin.waitForSelector(`${workspaceOwner}[aria-checked="false"]:enabled`);
  const adminSwitch = `[role="switch"][aria-label="Instance admin for ${adminName}"]`;
  await admin.clickSelector(`${adminSwitch}[aria-checked="true"]:enabled`);
  await hasText(admin, `${adminMain} [role="alert"]`, "The last instance admin must keep admin access.");
  const demotion = adminTraffic.responses.find(({ method, url }) =>
    method === "PATCH" && url.endsWith(`/api/v1/admin/users/${adminUser.id}`));
  assert(demotion?.status === 409, "Demoting the sole admin should return HTTP 409");
  const { body: rejected } = await admin.send("Network.getResponseBody", { requestId: demotion.requestId });
  assert(JSON.parse(rejected).error?.code === "LAST_ADMIN", "Expected LAST_ADMIN error code");
  await admin.waitForSelector(`${adminSwitch}[aria-checked="true"]:enabled`);
  assert((await api(admin, "/api/v1/auth/me")).user.isInstanceAdmin, "Rejected demotion changed the admin role");

  await tab(admin, "Teams & OIDC");
  const engineering = await createTeam(admin, "Engineering", "eng-team", 3);
  const design = await createTeam(admin, "Design", "", 6);
  await showTeamMembers(admin, "Design");
  await admin.setInputValue('.admin-members input[type="search"]', teammateName);
  await admin.waitForSelector(`.admin-members select option[value="${teammateUser.id}"]`);
  await admin.setSelectValue(".admin-members select", teammateUser.id);
  await clickButton(admin, ".admin-members", "Add member");
  await hasText(admin, ".admin-members .admin-team-row strong", teammateName);
  await hasText(admin, ".admin-members .admin-team-row .badge", "Manual");

  await tab(admin, "Audit Logs");
  const filters = ".admin-filter-bar";
  const docIdFilter = `${filters} label:nth-of-type(2) input`;
  await admin.setInputValue(docIdFilter, "invalid-uuid");
  await hasText(admin, "#audit-doc-id-error", "Enter a valid document UUID.");
  await admin.waitForSelector(`${filters} input[aria-invalid="true"]`);
  await admin.waitForSelector(`${filters} button[type="submit"]:disabled`);
  const disabledExports = await admin.evaluate(`document.querySelectorAll(
    '${adminMain} a[download][aria-disabled="true"]:not([href])').length`);
  assert(disabledExports === 2, "Invalid UUID should disable both export links");
  await admin.setInputValue(docIdFilter, "");
  await admin.setInputValue(`${filters} label:nth-of-type(1) input`, "team.create");
  await admin.setInputValue(`${filters} label:nth-of-type(3) input`, adminUser.id);
  await admin.waitForSelector(`${filters} button[type="submit"]:enabled`);
  await clickButton(admin, filters, "Apply filters");
  await waitFor(admin, "audit table contains only team creation events by the admin",
    `(() => {
      const rows = [...document.querySelectorAll(".admin-table tbody tr")];
      return rows.length === 2 && rows.every(row => row.cells[1].textContent.trim() === "team.create"
        && row.cells[2].textContent.trim() === ${JSON.stringify(adminName)});
    })()`);
  for (const format of ["jsonl", "csv"]) {
    const href = await admin.evaluate(`[...document.querySelectorAll('${adminMain} a[download]')]
      .find(el => el.textContent.trim() === "Download ${format.toUpperCase()}")?.href`);
    assert(href, `Missing ${format} export link`);
    const params = new URL(href).searchParams;
    assert(params.get("limit") === "1000" && params.get("action") === "team.create" &&
      params.get("actorUserId") === adminUser.id, `Unexpected audit export query: ${params}`);
    const response = await signedInFetch(admin, server, href);
    const lines = (await response.text()).trim().split("\n");
    const expectedLines = format === "csv" ? 3 : 2;
    assert(response.ok && lines.length === expectedLines && lines.slice(-2).every(line => line.includes("team.create")),
      `Expected ${format} export to include both filtered team creation events`);
  }

  console.log("[3/6] OIDC membership sync and Team Spaces");
  for (const [session, sub, name, roles, user] of [
    [admin, "acme-admin", adminName, adminRoles, adminUser],
    [teammate, "teammate", teammateName, teammateRoles, teammateUser],
  ]) {
    await session.navigate(server.baseUrl);
    await session.clickSelector(testId("btn-sign-out"));
    await session.waitForSelector(oidcLogin);
    assert((await login(session, server, oidc, sub, name, roles)).id === user.id,
      `Signing in again should preserve the identity of ${name}`);
    for (const space of ["All", "Personal", "Engineering"]) {
      await hasText(session, `${spaces} button`, space);
    }
  }
  await admin.clickSelector(adminLink);
  await tab(admin, "Teams & OIDC");
  await showTeamMembers(admin, "Engineering");
  await hasText(admin, ".admin-members .admin-team-row strong", teammateName);
  const engineeringMembers = await admin.evaluate(`[...document.querySelectorAll(".admin-members .admin-team-row")]
    .map(el => [el.querySelector("strong").textContent.trim(), el.querySelector(".badge").textContent.trim()])`);
  assert(engineeringMembers.some(([name, badge]) => name === teammateName && badge === "OIDC"),
    "The resynced teammate should have the OIDC member badge");

  await admin.clickSelector('.home-header a[href="/"]');
  await setSpace(admin, "Engineering");
  const teamDoc = await createDoc(admin, "Engineering handover");
  assert(teamDoc.teamId === engineering.id, "New document should belong to Engineering");
  await admin.navigate(server.baseUrl);
  await hasText(admin, `section:has(${teamDoc.row}) .folder-space`, "Engineering");
  await hasText(admin, `${spaces} [aria-selected="true"]`, "All");
  await setSpace(admin, "Personal");
  await admin.waitForSelector(testId("docs-empty-state"));
  assert(!await admin.evaluate(`document.querySelector('${teamDoc.row}') != null`),
    "Engineering document should be absent under Personal");
  await setSpace(admin, "Engineering");
  await admin.waitForSelector(teamDoc.row);
  assert(!await admin.evaluate('Boolean(document.querySelector(".folder-space"))'),
    "The team tab should omit the redundant space heading");
  await teammate.navigate(server.baseUrl);
  await hasText(teammate, `section:has(${teamDoc.row}) .folder-space`, "Engineering");
  await setSpace(teammate, "Engineering");
  await teammate.clickSelector(teamDoc.row);
  await teammate.waitForEditorLive();
  await waitFor(teammate, "Engineering grants Edit without a document invite",
    'window.__PARAPH_TEST_HOOK__.getRole() === "edit" && window.__PARAPH_TEST_HOOK__.isEditable()');
  const teamDocMembers = await api(admin, `${teamDoc.path}/members`);
  assert(!teamDocMembers.items.some(({ userId }) => userId === teammateUser.id),
    "Engineering access must not rely on a direct document membership");

  console.log("[4/6] Team grants, comment mentions, and team review requests");
  await setSpace(admin, "Personal");
  const personalDoc = await createDoc(admin, "Design review notes");
  assert(personalDoc.teamId === null, "Personal document must have no team space");
  const prose = "Please review the new design before launch.";
  await admin.clickSelector(".ProseMirror");
  await type(admin, prose);
  await admin.clickSelector(testId("btn-open-share"));
  await admin.waitForSelector(`${share} [aria-label="Team to share with"] option[value="${design.id}"]`);
  await admin.setSelectValue(`${share} [aria-label="Team to share with"]`, design.id);
  await admin.setSelectValue(`${share} [aria-label="Team access role"]`, "comment");
  await clickButton(admin, share, "Add team");
  const grant = `${share} ${testId("team-grant-row")}`;
  const designRole = `${grant} [aria-label="Design role"]`;
  await hasText(admin, grant, "Design");
  await verifyGrant(admin, personalDoc, design, "comment");
  await admin.setInputValue(designRole, "edit");
  await waitFor(admin, "Design grant updated to Edit",
    `document.querySelector('${designRole}')?.value === "edit" && !document.querySelector('${designRole}')?.disabled`);
  await verifyGrant(admin, personalDoc, design, "edit");
  await admin.clickSelector(`${grant} [aria-label="Remove Design"]:enabled`);
  await hasText(admin, share, "No team grants.");
  await verifyGrant(admin, personalDoc, design, undefined);
  await admin.clickSelector(testId("btn-close-share"));

  await selectText(admin, prose);
  await admin.clickSelector(testId("add-comment-selection"));
  const composer = '[data-card-id="draft"]';
  const input = `${composer} ${testId("comment-input")}`;
  await admin.waitForSelector(`${input}:focus`);
  await type(admin, "Can @Design");
  await hasText(admin, `${testId("mention-options")} .mention-selected`, "Design");
  await key(admin, "Enter");
  const token = `@[Design](team:${design.id})`;
  await waitFor(admin, "team mention inserted by keyboard",
    `document.querySelector('${input}')?.value.includes(${JSON.stringify(token)})`);
  await admin.clickSelector(`${composer} button[type="submit"]:enabled`);
  const prompt = testId("mention-acl-prompt");
  await hasText(admin, prompt, "@Design cannot view this doc");
  await clickButton(admin, prompt, "Grant Comment access");
  await admin.waitForSelector(`${input}:focus`);
  await waitFor(admin, "grant prompt dismissed", `!document.querySelector('${prompt}')`);
  await verifyGrant(admin, personalDoc, design, "comment");
  await type(admin, "check this?");
  await admin.clickSelector(`${composer} button[type="submit"]:enabled`);
  await hasText(admin, `${testId("comment-card")}:not([data-card-id="draft"]) .mention-team`, "@Design");

  await watchDocumentSocket(teammate, personalDoc.slug);
  await teammate.navigate(personalDoc.url);
  await teammate.waitForEditorLive();
  await waitFor(teammate, "Design grant provides Comment access", 'window.__PARAPH_TEST_HOOK__.getRole() === "comment"');
  await admin.clickSelector(testId("review-status-pill"));
  await admin.clickSelector(`${signoff} [aria-label="Teams"] input[value="${design.id}"]`);
  await clickButton(admin, signoff, "Request review");
  await hasText(admin, `${signoff} .signoff-reviewer`, teammateName);
  const nomination = adminTraffic.responses.find(({ method, url }) =>
    method === "POST" && url.endsWith(`${personalDoc.path}/review-request`));
  assert(nomination?.status >= 200 && nomination?.status < 300, "Team review request did not succeed");
  const nominationBody = JSON.parse(nomination.postData);
  assert(nominationBody.reviewerIds.length === 0 && nominationBody.teamIds.length === 1 &&
    nominationBody.teamIds[0] === design.id, "Expected the review request to nominate only Design");
  await hasText(teammate, ".signoff-banner", "Your review is requested");
  await clickButton(teammate, ".signoff-banner", "Review document");
  await teammate.setInputValue("#signoff-note", "Ready for launch.");
  await clickButton(teammate, signoff, "Approve");
  await hasText(teammate, `${signoff} .signoff-reviewer .badge`, "Approved");
  await hasText(admin, `${signoff} .signoff-reviewer .badge`, "Approved");
  await clickButton(teammate, signoff, "Close review");

  console.log("[5/6] Removing a manual team member revokes a live editor connection");
  await admin.navigate(`${server.baseUrl}/admin`);
  await tab(admin, "Teams & OIDC");
  await showTeamMembers(admin, "Design");
  await admin.clickSelector(`.admin-members [aria-label="Remove ${teammateName}"]:enabled`);
  await pollUntil("Teammate socket closes with 4401 and editor shows Access revoked", () =>
    teammate.evaluate(`window.m9CloseCode === 4401 &&
      document.querySelector('${testId("access-revoked-banner")}')?.textContent.includes("Access revoked") &&
      !window.__PARAPH_TEST_HOOK__.isEditable()`), 5_000);
  await hasText(admin, ".admin-members", "No members yet.");
  await teammate.send("Page.reload");
  await hasText(teammate, testId("access-denied-banner"), "Access denied");

  console.log("[6/6] Admin Teams and Docs Home in light and dark themes");
  const backToDocs = '.home-header a[href="/"]';
  await admin.clickSelector(backToDocs);
  for (const theme of ["light", "dark"]) {
    if (theme === "dark") {
      await admin.clickSelector(testId("toggle-theme"));
    }
    await hasText(admin, `${spaces} button`, "Engineering");
    await hasText(admin, `section:has(${teamDoc.row}) .folder-space`, "Engineering");
    await admin.waitForSelector(`html[data-theme="${theme}"]`);
    await capture(admin, "team-spaces", theme);
    await admin.clickSelector(adminLink);
    await overview(admin, { Users: "3", "Active sessions": "2", Documents: "2", Teams: "2" });
    await tab(admin, "Teams & OIDC");
    await hasText(admin, ".admin-team-row strong", "Engineering");
    await admin.waitForSelector(`html[data-theme="${theme}"]`);
    await capture(admin, "admin-teams", theme);
    if (theme === "light") await admin.clickSelector(backToDocs);
  }
  for (const { session } of browsers) session.assertZeroErrors();
  console.log("PASS: Milestone 9 verified with zero console and page errors.");
} catch (error) {
  console.error("FAIL:", error instanceof Error ? error.stack : error);
  for (const { session } of browsers) {
    if (session.consoleErrors.length || session.pageErrors.length) {
      console.error(session.label, { consoleErrors: session.consoleErrors, pageErrors: session.pageErrors });
    }
  }
  process.exitCode = 1;
} finally {
  await Promise.allSettled([
    ...browsers.map((browser) => browser.shutdown()), server?.stopGraceful(), oidc?.stop(),
  ]);
  cleanup();
}
