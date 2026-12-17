#!/usr/bin/env bun
import { setTimeout as sleep } from "node:timers/promises";
import { spawn } from "node:child_process";
import { createHash, createSign, generateKeyPairSync, randomBytes } from "node:crypto";
import { mkdirSync, mkdtempSync, readFileSync, rmSync } from "node:fs";
import { createServer as createHttpServer } from "node:http";
import { createServer as createNetServer } from "node:net";
import { join, resolve } from "node:path";
import initParaphCore, {
  LoroDoc,
  LoroList,
  LoroMap,
  LoroText,
} from "../packages/loro-prosemirror/src/wasm/paraph-core/paraph_core.js";

const REPO_ROOT = resolve(import.meta.dirname, "..");
const PARAPH_BIN = join(REPO_ROOT, "target", "debug", "paraph");

const MSG_SYNC = 0x00;
const MSG_AUTH_STATUS = 0x02;
const SYNC_STEP_1 = 0x00;
const SYNC_STEP_2 = 0x01;
const SYNC_UPDATE = 0x02;

const OIDC_CLIENT_ID = "paraph-m3-client";
const OIDC_CLIENT_SECRET = "paraph-m3-secret-value";
const LOCAL_ADMIN_EMAIL = "admin@paraph.test";
const LOCAL_ADMIN_PASSWORD = "ParaphLocalAdmin!2026";

// Keep Chromium's Unix domain SingletonSocket well under the 108-byte sockaddr_un limit.
const scratchDir = mkdtempSync("/tmp/paraph-browser-");
const trackedChildren = new Set();
const trackedServers = new Set();
let cleanedUp = false;

function cleanup() {
  if (cleanedUp) {
    return;
  }
  cleanedUp = true;

  for (const srv of trackedServers) {
    try {
      srv.close();
    } catch {
      // Ignore close error.
    }
  }
  trackedServers.clear();

  for (const child of trackedChildren) {
    if (child.exitCode === null && !child.killed) {
      try {
        child.kill("SIGTERM");
      } catch {
        // Already exited.
      }
    }
  }
  const sleepBuffer = new Int32Array(new SharedArrayBuffer(4));
  const deadline = Date.now() + 1500;
  while (Date.now() < deadline) {
    const alive = [...trackedChildren].some((c) => c.exitCode === null);
    if (!alive) {
      break;
    }
    Atomics.wait(sleepBuffer, 0, 0, 40);
  }
  for (const child of trackedChildren) {
    if (child.exitCode === null) {
      try {
        child.kill("SIGKILL");
      } catch {
        // Already exited.
      }
    }
  }

  try {
    rmSync(scratchDir, { recursive: true, force: true });
  } catch {
    // Best-effort cleanup.
  }
}

process.on("exit", cleanup);
process.on("SIGINT", () => {
  cleanup();
  process.exit(130);
});
process.on("SIGTERM", () => {
  cleanup();
  process.exit(143);
});

function assert(condition, message) {
  if (!condition) {
    throw new Error(`Verification assertion failed: ${message}`);
  }
}

async function pollUntil(label, fn, timeoutMs = 15_000, intervalMs = 50) {
  const start = Date.now();
  let lastError = null;
  while (Date.now() - start < timeoutMs) {
    try {
      const result = await fn();
      if (result) {
        return result;
      }
    } catch (err) {
      lastError = err;
    }
    await sleep(intervalMs);
  }
  const detail = lastError ? ` (${lastError.message ?? String(lastError)})` : "";
  throw new Error(`Timed out after ${timeoutMs}ms waiting for: ${label}${detail}`);
}

async function allocateFreeTcpPort() {
  return await new Promise((resolvePromise, rejectPromise) => {
    const srv = createNetServer();
    srv.once("error", rejectPromise);
    srv.listen(0, "127.0.0.1", () => {
      const addr = srv.address();
      if (!addr || typeof addr === "string") {
        srv.close(() => rejectPromise(new Error("failed to read ephemeral TCP port")));
        return;
      }
      const { port } = addr;
      srv.close((err) => {
        if (err) {
          rejectPromise(err);
        } else {
          resolvePromise(port);
        }
      });
    });
  });
}

function base64url(buf) {
  return Buffer.from(buf)
    .toString("base64")
    .replace(/\+/g, "-")
    .replace(/\//g, "_")
    .replace(/=+$/g, "");
}

function signRs256Jwt(privateKey, kid, payload) {
  const header = { alg: "RS256", typ: "JWT", kid };
  const encodedHeader = base64url(JSON.stringify(header));
  const encodedPayload = base64url(JSON.stringify(payload));
  const signingInput = `${encodedHeader}.${encodedPayload}`;
  const signer = createSign("RSA-SHA256");
  signer.update(signingInput);
  signer.end();
  const sig = signer.sign(privateKey);
  return `${signingInput}.${base64url(sig)}`;
}

async function readRequestBody(req) {
  const chunks = [];
  for await (const chunk of req) {
    chunks.push(typeof chunk === "string" ? Buffer.from(chunk) : chunk);
  }
  return Buffer.concat(chunks).toString("utf8");
}

async function startMockOidcProvider(clientId, clientSecret) {
  const { publicKey, privateKey } = generateKeyPairSync("rsa", {
    modulusLength: 2048,
  });
  const kid = "m3-rs256-kid-1";
  const publicJwk = {
    ...publicKey.export({ format: "jwk" }),
    kid,
    use: "sig",
    alg: "RS256",
  };

  let currentIdentity = {
    sub: "oidc-sub-alice",
    email: "alice@paraph.test",
    name: "Alice Lin",
    groups: ["paraph-users"],
  };

  const issuedCodes = new Map();
  let authorizeCalls = 0;
  let tokenCalls = 0;
  let issuer = "";

  const server = createHttpServer(async (req, res) => {
    try {
      const reqUrl = new URL(req.url ?? "/", issuer);
      if (req.method === "GET" && reqUrl.pathname === "/.well-known/openid-configuration") {
        const body = JSON.stringify({
          issuer,
          authorization_endpoint: `${issuer}/authorize`,
          token_endpoint: `${issuer}/token`,
          jwks_uri: `${issuer}/jwks`,
          response_types_supported: ["code"],
          subject_types_supported: ["public"],
          id_token_signing_alg_values_supported: ["RS256"],
          code_challenge_methods_supported: ["S256"],
        });
        res.writeHead(200, { "Content-Type": "application/json" });
        res.end(body);
        return;
      }

      if (req.method === "GET" && reqUrl.pathname === "/jwks") {
        const body = JSON.stringify({ keys: [publicJwk] });
        res.writeHead(200, { "Content-Type": "application/json" });
        res.end(body);
        return;
      }

      if (req.method === "GET" && reqUrl.pathname === "/authorize") {
        authorizeCalls += 1;
        const reqClientId = reqUrl.searchParams.get("client_id") ?? "";
        const redirectUri = reqUrl.searchParams.get("redirect_uri") ?? "";
        const state = reqUrl.searchParams.get("state") ?? "";
        const nonce = reqUrl.searchParams.get("nonce") ?? "";
        const codeChallenge = reqUrl.searchParams.get("code_challenge") ?? "";
        const codeChallengeMethod = reqUrl.searchParams.get("code_challenge_method") ?? "";
        const responseType = reqUrl.searchParams.get("response_type") ?? "";

        if (
          reqClientId !== clientId ||
          responseType !== "code" ||
          codeChallengeMethod !== "S256" ||
          !codeChallenge ||
          !state ||
          !nonce ||
          !redirectUri
        ) {
          res.writeHead(400, { "Content-Type": "application/json" });
          res.end(JSON.stringify({ error: "invalid_request" }));
          return;
        }

        const code = `code_${randomBytes(16).toString("hex")}`;
        issuedCodes.set(code, {
          nonce,
          codeChallenge,
          redirectUri,
          state,
          identity: { ...currentIdentity },
        });

        const target = new URL(redirectUri);
        target.searchParams.set("code", code);
        target.searchParams.set("state", state);
        res.writeHead(302, { Location: target.toString() });
        res.end();
        return;
      }

      if (req.method === "POST" && reqUrl.pathname === "/token") {
        tokenCalls += 1;
        const rawBody = await readRequestBody(req);
        const form = new URLSearchParams(rawBody);

        let authClientId = form.get("client_id") ?? "";
        let authClientSecret = form.get("client_secret") ?? "";
        const authHeader = req.headers.authorization;
        if (typeof authHeader === "string" && authHeader.startsWith("Basic ")) {
          const decoded = Buffer.from(authHeader.slice(6), "base64").toString("utf8");
          const idx = decoded.indexOf(":");
          if (idx !== -1) {
            authClientId = decodeURIComponent(decoded.slice(0, idx));
            authClientSecret = decodeURIComponent(decoded.slice(idx + 1));
          }
        }

        if (authClientId !== clientId || authClientSecret !== clientSecret) {
          res.writeHead(401, { "Content-Type": "application/json" });
          res.end(JSON.stringify({ error: "invalid_client" }));
          return;
        }

        const grantType = form.get("grant_type") ?? "";
        const code = form.get("code") ?? "";
        const redirectUri = form.get("redirect_uri") ?? "";
        const codeVerifier = form.get("code_verifier") ?? "";

        if (grantType !== "authorization_code") {
          res.writeHead(400, { "Content-Type": "application/json" });
          res.end(JSON.stringify({ error: "unsupported_grant_type" }));
          return;
        }

        const issued = issuedCodes.get(code);
        issuedCodes.delete(code);
        if (!issued || issued.redirectUri !== redirectUri) {
          res.writeHead(400, { "Content-Type": "application/json" });
          res.end(JSON.stringify({ error: "invalid_grant" }));
          return;
        }

        const computedChallenge = base64url(
          createHash("sha256").update(codeVerifier).digest(),
        );
        if (computedChallenge !== issued.codeChallenge) {
          res.writeHead(400, { "Content-Type": "application/json" });
          res.end(
            JSON.stringify({
              error: "invalid_grant",
              error_description: "PKCE S256 verification failed",
            }),
          );
          return;
        }

        const accessToken = `at_${randomBytes(16).toString("hex")}`;
        const atDigest = createHash("sha256").update(accessToken).digest();
        const atHash = base64url(atDigest.subarray(0, 16));
        const nowSecs = Math.floor(Date.now() / 1000);
        const idToken = signRs256Jwt(privateKey, kid, {
          iss: issuer,
          sub: issued.identity.sub,
          aud: [clientId],
          exp: nowSecs + 3600,
          iat: nowSecs,
          nonce: issued.nonce,
          at_hash: atHash,
          email: issued.identity.email,
          email_verified: true,
          name: issued.identity.name,
          groups: issued.identity.groups,
        });

        res.writeHead(200, { "Content-Type": "application/json" });
        res.end(
          JSON.stringify({
            access_token: accessToken,
            token_type: "Bearer",
            expires_in: 3600,
            id_token: idToken,
          }),
        );
        return;
      }

      res.writeHead(404, { "Content-Type": "application/json" });
      res.end(JSON.stringify({ error: "not_found" }));
    } catch (err) {
      res.writeHead(500, { "Content-Type": "application/json" });
      res.end(JSON.stringify({ error: String(err) }));
    }
  });

  trackedServers.add(server);
  await new Promise((resolvePromise, rejectPromise) => {
    server.once("error", rejectPromise);
    server.listen(0, "127.0.0.1", () => {
      const addr = server.address();
      if (!addr || typeof addr === "string") {
        rejectPromise(new Error("failed to bind mock OIDC provider"));
        return;
      }
      issuer = `http://127.0.0.1:${addr.port}`;
      resolvePromise();
    });
  });

  return {
    issuer,
    server,
    setNextIdentity(next) {
      currentIdentity = { ...next };
    },
    getStats() {
      return { authorizeCalls, tokenCalls };
    },
  };
}

async function startParaphServer({ dbUrl, oidcIssuer, port }) {
  const listen = `127.0.0.1:${port}`;
  const publicUrl = `http://${listen}`;
  const proc = spawn(PARAPH_BIN, ["serve"], {
    cwd: REPO_ROOT,
    env: {
      ...process.env,
      PARAPH__SERVER__LISTEN: listen,
      PARAPH__APP__PUBLIC_URL: publicUrl,
      PARAPH__DB__URL: dbUrl,
      PARAPH__AUTH__DEV_OPEN_ACCESS: "false",
      ...(oidcIssuer ? {
        PARAPH__OIDC__ISSUER_URL: oidcIssuer,
        PARAPH__OIDC__CLIENT_ID: OIDC_CLIENT_ID,
        PARAPH__OIDC__CLIENT_SECRET: OIDC_CLIENT_SECRET,
      } : {}),
      PARAPH__AUTH__LOCAL_ADMIN_EMAIL: LOCAL_ADMIN_EMAIL,
      PARAPH__AUTH__LOCAL_ADMIN_PASSWORD: LOCAL_ADMIN_PASSWORD,
    },
    stdio: ["ignore", "pipe", "pipe"],
  });
  trackedChildren.add(proc);

  let listenAddr = null;
  let stdoutBuf = "";
  let stderrBuf = "";

  proc.stdout.setEncoding("utf8");
  proc.stderr.setEncoding("utf8");

  proc.stdout.on("data", (chunk) => {
    stdoutBuf += chunk;
    const lines = stdoutBuf.split("\n");
    stdoutBuf = lines.pop() ?? "";
    for (const line of lines) {
      if (!line.trim()) {
        continue;
      }
      try {
        const parsed = JSON.parse(line);
        const addr = parsed?.fields?.listen_addr ?? parsed?.listen_addr;
        if (typeof addr === "string" && addr.length > 0) {
          listenAddr = addr;
        }
      } catch {
        // Ignore non-JSON lines.
      }
    }
  });

  proc.stderr.on("data", (chunk) => {
    stderrBuf += chunk;
  });

  await pollUntil("paraph server listen_addr on stdout", () => {
    if (proc.exitCode !== null) {
      throw new Error(`paraph server exited early (${proc.exitCode}): ${stderrBuf}`);
    }
    return listenAddr;
  });

  const baseUrl = `http://${listenAddr}`;
  const healthRes = await fetch(`${baseUrl}/api/v1/health`);
  assert(healthRes.status === 200, `expected health 200, got ${healthRes.status}`);

  async function stopGraceful() {
    if (proc.exitCode !== null) {
      return;
    }
    const exitPromise = new Promise((resolveExit) => {
      const timer = setTimeout(() => {
        if (proc.exitCode === null) {
          try {
            proc.kill("SIGKILL");
          } catch {
            // Already exited.
          }
        }
        resolveExit();
      }, 5000);
      proc.once("exit", () => {
        clearTimeout(timer);
        resolveExit();
      });
    });
    proc.kill("SIGTERM");
    await exitPromise;
  }

  return { proc, baseUrl, stopGraceful };
}

class CdpPageSession {
  constructor(wsUrl, label) {
    this.wsUrl = wsUrl;
    this.label = label;
    this.ws = null;
    this.nextId = 1;
    this.pending = new Map();
    this.consoleErrors = [];
    this.pageErrors = [];
    this.networkResponses = [];
  }

  async connect() {
    await new Promise((resolvePromise, rejectPromise) => {
      const socket = new WebSocket(this.wsUrl);
      this.ws = socket;
      let settled = false;
      const connectTimer = setTimeout(() => {
        if (settled) {
          return;
        }
        settled = true;
        try {
          socket.close();
        } catch {
          // Ignore close error.
        }
        rejectPromise(new Error(`CDP WebSocket connect timed out after 10000ms (${this.label})`));
      }, 10_000);

      socket.addEventListener("open", () => {
        if (settled) {
          return;
        }
        settled = true;
        clearTimeout(connectTimer);
        resolvePromise();
      });
      socket.addEventListener("error", (ev) => {
        if (!settled) {
          settled = true;
          clearTimeout(connectTimer);
          rejectPromise(new Error(`CDP WebSocket error (${this.label}): ${String(ev)}`));
          return;
        }
        this._rejectPending(`CDP WebSocket error (${this.label}): ${String(ev)}`);
      });
      socket.addEventListener("close", (ev) => {
        if (!settled) {
          settled = true;
          clearTimeout(connectTimer);
          rejectPromise(
            new Error(`CDP WebSocket closed before open (${this.label}, code=${ev.code})`),
          );
          return;
        }
        this._rejectPending(`CDP WebSocket closed (${this.label}, code=${ev.code})`);
      });
      socket.addEventListener("message", (ev) => {
        const text = typeof ev.data === "string" ? ev.data : new TextDecoder().decode(ev.data);
        const msg = JSON.parse(text);
        if (typeof msg.id === "number") {
          const entry = this.pending.get(msg.id);
          if (entry) {
            this.pending.delete(msg.id);
            clearTimeout(entry.timer);
            if (msg.error) {
              entry.reject(new Error(`CDP ${entry.method} failed: ${JSON.stringify(msg.error)}`));
            } else {
              entry.resolve(msg.result);
            }
          }
          return;
        }
        if (msg.method === "Runtime.consoleAPICalled") {
          if (msg.params?.type === "error") {
            const rendered = (msg.params.args ?? [])
              .map((a) => a.value ?? a.description ?? JSON.stringify(a))
              .join(" ");
            this.consoleErrors.push(rendered);
          }
        } else if (msg.method === "Runtime.exceptionThrown") {
          const detail = msg.params?.exceptionDetails;
          this.pageErrors.push(
            detail?.exception?.description ?? detail?.text ?? JSON.stringify(detail),
          );
        } else if (msg.method === "Log.entryAdded") {
          const entry = msg.params?.entry;
          if (entry?.level === "error") {
            if (entry.source === "network" && this.expectedConflict && entry.url?.endsWith(this.expectedConflict)
                && entry.text.includes("409 (Conflict)")) {
              this.expectedConflict = null;
              return;
            }
            this.consoleErrors.push(`[Log.${entry.source}] ${entry.text}`);
          }
        } else if (msg.method === "Network.requestWillBeSent") {
          const redirectResp = msg.params?.redirectResponse;
          if (redirectResp) {
            this.networkResponses.push({
              url: redirectResp.url,
              status: redirectResp.status,
              location: redirectResp.headers?.location ?? redirectResp.headers?.Location ?? null,
            });
          }
        }
      });
    });

    await this.send("Runtime.enable");
    await this.send("Page.enable");
    await this.send("Log.enable");
    await this.send("Network.enable");
    await this.send("Emulation.setFocusEmulationEnabled", { enabled: true });
  }

  _rejectPending(reason) {
    for (const [id, entry] of this.pending.entries()) {
      this.pending.delete(id);
      clearTimeout(entry.timer);
      entry.reject(new Error(`${reason} (pending CDP ${entry.method})`));
    }
  }

  send(method, params = {}, timeoutMs = 10_000) {
    if (!this.ws || this.ws.readyState !== WebSocket.OPEN) {
      return Promise.reject(
        new Error(`CDP ${method} failed: WebSocket is not open (${this.label})`),
      );
    }
    const id = this.nextId++;
    return new Promise((resolvePromise, rejectPromise) => {
      const timer = setTimeout(() => {
        const entry = this.pending.get(id);
        if (entry) {
          this.pending.delete(id);
          entry.reject(new Error(`CDP ${method} timed out after ${timeoutMs}ms (${this.label})`));
        }
      }, timeoutMs);
      this.pending.set(id, { method, resolve: resolvePromise, reject: rejectPromise, timer });
      try {
        this.ws.send(JSON.stringify({ id, method, params }));
      } catch (err) {
        this.pending.delete(id);
        clearTimeout(timer);
        rejectPromise(err instanceof Error ? err : new Error(String(err)));
      }
    });
  }

  async navigate(url) {
    await this.send("Page.navigate", { url });
  }

  async evaluate(expression, timeoutMs = 10_000) {
    const res = await this.send(
      "Runtime.evaluate",
      {
        expression,
        awaitPromise: true,
        returnByValue: true,
      },
      timeoutMs,
    );
    if (res.exceptionDetails) {
      throw new Error(
        `Runtime.evaluate exception in ${this.label}: ${
          res.exceptionDetails.exception?.description ?? res.exceptionDetails.text
        }`,
      );
    }
    return res.result?.value;
  }

  async getCookies(url) {
    const res = await this.send("Network.getCookies", { urls: [url] });
    return res.cookies ?? [];
  }

  async waitForSelector(selector, timeoutMs = 15_000) {
    return await pollUntil(
      `${this.label} selector ${selector}`,
      async () => {
        return await this.evaluate(
          `Boolean(document.querySelector(${JSON.stringify(selector)}))`,
          4_000,
        );
      },
      timeoutMs,
    );
  }

  async clickSelector(selector) {
    await this.waitForSelector(selector);
    const point = await this.evaluate(`(() => {
      const el = document.querySelector(${JSON.stringify(selector)});
      if (!el) return null;
      el.scrollIntoView({ block: "center", inline: "center" });
      const rect = el.getBoundingClientRect();
      if (rect.width === 0 && rect.height === 0) {
        return null;
      }
      return { x: rect.left + rect.width / 2, y: rect.top + rect.height / 2 };
    })()`);
    assert(point !== null, `${this.label} failed to locate clickable box for ${selector}`);
    await this.send("Input.dispatchMouseEvent", {
      type: "mouseMoved",
      x: point.x,
      y: point.y,
      button: "none",
      clickCount: 0,
    });
    await this.send("Input.dispatchMouseEvent", {
      type: "mousePressed",
      x: point.x,
      y: point.y,
      button: "left",
      clickCount: 1,
    });
    await this.send("Input.dispatchMouseEvent", {
      type: "mouseReleased",
      x: point.x,
      y: point.y,
      button: "left",
      clickCount: 1,
    });
  }

  async setInputValue(selector, value) {
    await this.waitForSelector(selector);
    const ok = await this.evaluate(`(() => {
      const el = document.querySelector(${JSON.stringify(selector)});
      if (!el) return false;
      el.focus();
      const proto = Object.getPrototypeOf(el);
      const desc = Object.getOwnPropertyDescriptor(proto, "value");
      if (desc && desc.set) {
        desc.set.call(el, ${JSON.stringify(value)});
      } else {
        el.value = ${JSON.stringify(value)};
      }
      el.dispatchEvent(new Event("input", { bubbles: true }));
      el.dispatchEvent(new Event("change", { bubbles: true }));
      return true;
    })()`);
    assert(ok, `${this.label} failed to set value on ${selector}`);
  }

  async setSelectValue(selector, value) {
    await this.waitForSelector(selector);
    const ok = await this.evaluate(`(() => {
      const el = document.querySelector(${JSON.stringify(selector)});
      if (!el) return false;
      el.value = ${JSON.stringify(value)};
      el.dispatchEvent(new Event("input", { bubbles: true }));
      el.dispatchEvent(new Event("change", { bubbles: true }));
      return el.value === ${JSON.stringify(value)};
    })()`);
    assert(ok, `${this.label} failed to set select ${selector} to ${value}`);
  }

  async waitForEditorLive() {
    await pollUntil(
      `${this.label} editor live + hydrated + WASM ready`,
      async () => {
        return await this.evaluate(
          `(() => {
            const hook = window.__PARAPH_TEST_HOOK__;
            const pill = document.querySelector('[data-testid="connection-pill"]');
            const wasm = document.querySelector('[data-testid="wasm-status"]');
            return Boolean(
              hook &&
              hook.isHydrated() &&
              hook.getActorKey().length > 0 &&
              pill &&
              pill.textContent &&
              pill.textContent.trim() === "Live" &&
              wasm &&
              wasm.textContent &&
              wasm.textContent.trim().startsWith("v")
            );
          })()`,
          4_000,
        );
      },
      15_000,
    );
  }

  assertZeroErrors() {
    assert(!this.expectedConflict, `Expected HTTP 409 for ${this.expectedConflict}`);
    assert(
      this.consoleErrors.length === 0,
      `${this.label} logged console errors: ${JSON.stringify(this.consoleErrors)}`,
    );
    assert(
      this.pageErrors.length === 0,
      `${this.label} threw uncaught page errors: ${JSON.stringify(this.pageErrors)}`,
    );
  }

  close() {
    this._rejectPending(`CDP session closed (${this.label})`);
    try {
      this.ws?.close();
    } catch {
      // Ignore close error.
    }
  }
}

async function launchChromiumBrowser(label, userDataDir, extraArgs = []) {
  mkdirSync(userDataDir, { recursive: true });
  const args = [
    "--headless",
    "--disable-gpu",
    "--no-sandbox",
    "--no-first-run",
    "--no-default-browser-check",
    "--disable-background-networking",
    "--disable-extensions",
    "--disable-sync",
    "--disable-dev-shm-usage",
    "--window-size=1440,900",
    "--remote-debugging-port=0",
    `--user-data-dir=${userDataDir}`,
    ...extraArgs,
    "about:blank",
  ];

  const proc = spawn("chromium", args, {
    cwd: REPO_ROOT,
    env: {
      ...process.env,
      TMPDIR: scratchDir,
      XDG_CONFIG_HOME: join(scratchDir, "xdg-config"),
      XDG_CACHE_HOME: join(scratchDir, "xdg-cache"),
    },
    stdio: ["ignore", "pipe", "pipe"],
  });
  trackedChildren.add(proc);

  let devtoolsPort = null;
  let stderrLog = "";
  proc.stderr.setEncoding("utf8");
  proc.stderr.on("data", (chunk) => {
    stderrLog += chunk;
    const match = stderrLog.match(/DevTools listening on ws:\/\/[^/:]+:(\d+)\//);
    if (match) {
      devtoolsPort = Number.parseInt(match[1], 10);
    }
  });

  await pollUntil(`${label} DevTools port`, () => {
    if (proc.exitCode !== null) {
      throw new Error(`${label} exited early (${proc.exitCode}): ${stderrLog}`);
    }
    return devtoolsPort;
  });

  const pageTarget = await pollUntil(`${label} initial page target`, async () => {
    const res = await fetch(`http://127.0.0.1:${devtoolsPort}/json/list`);
    if (!res.ok) {
      return null;
    }
    const targets = await res.json();
    return targets.find((t) => t.type === "page" && t.webSocketDebuggerUrl) ?? null;
  });

  const session = new CdpPageSession(pageTarget.webSocketDebuggerUrl, label);
  await session.connect();

  const sessions = [session];

  async function openTab(tabLabel) {
    const { targetId } = await session.send("Target.createTarget", { url: "about:blank" });
    const target = await pollUntil(`${tabLabel} page target`, async () => {
      const res = await fetch(`http://127.0.0.1:${devtoolsPort}/json/list`);
      const targets = await res.json();
      return targets.find((t) => t.id === targetId && t.webSocketDebuggerUrl);
    });
    const tab = new CdpPageSession(target.webSocketDebuggerUrl, tabLabel);
    sessions.push(tab);
    await tab.connect();
    return tab;
  }

  async function shutdown() {
    for (const tab of sessions) {
      tab.close();
    }
    if (proc.exitCode === null) {
      try {
        proc.kill("SIGTERM");
      } catch {
        // Ignore.
      }
      await pollUntil(`${label} exit`, () => proc.exitCode !== null, 3000, 30).catch(() => {
        if (proc.exitCode === null) {
          try {
            proc.kill("SIGKILL");
          } catch {
            // Ignore.
          }
        }
      });
    }
  }

  return { proc, session, openTab, shutdown };
}

function encodeSyncStep1(vvBytes) {
  const frame = new Uint8Array(19 + vvBytes.byteLength);
  frame[0] = MSG_SYNC;
  frame[1] = SYNC_STEP_1;
  frame.set(vvBytes, 19);
  return frame;
}

function encodeSyncUpdate(loroBytes) {
  const frame = new Uint8Array(10 + loroBytes.byteLength);
  frame[0] = MSG_SYNC;
  frame[1] = SYNC_UPDATE;
  frame.set(loroBytes, 10);
  return frame;
}

function getFirstLoroText(doc) {
  const root = doc.getMap("doc");
  const children = root.get("children");
  assert(children instanceof LoroList, "missing doc.children LoroList");
  const para = children.get(0);
  assert(para instanceof LoroMap, "missing first paragraph LoroMap");
  const pChildren = para.get("children");
  assert(pChildren instanceof LoroList, "missing paragraph.children LoroList");
  const text = pChildren.get(0);
  assert(text instanceof LoroText, "missing first LoroText");
  return text;
}

async function sendForgedReadOnlyWrite(wsUrl, cookieHeader) {
  return await new Promise((resolvePromise, rejectPromise) => {
    const doc = new LoroDoc();

    let initialAuth = null;
    let synced = false;
    let sentForge = false;
    let settled = false;

    const timer = setTimeout(() => {
      if (!settled) {
        settled = true;
        try {
          ws.close();
        } catch {
          // Ignore.
        }
        rejectPromise(new Error("Timed out waiting for ERR_READ_ONLY from forged View write"));
      }
    }, 8_000);

    const ws = new WebSocket(wsUrl, {
      headers: { Cookie: cookieHeader },
    });
    ws.binaryType = "arraybuffer";

    ws.addEventListener("open", () => {
      ws.send(encodeSyncStep1(doc.oplogVersion().encode()));
    });

    ws.addEventListener("message", (ev) => {
      const bytes = new Uint8Array(ev.data);
      if (bytes.byteLength < 2) {
        return;
      }
      if (bytes[0] === MSG_AUTH_STATUS && bytes[1] === 0x00) {
        const parsed = JSON.parse(new TextDecoder().decode(bytes.subarray(2)));
        if (!initialAuth) {
          initialAuth = parsed;
        } else if (parsed.errorCode === "ERR_READ_ONLY") {
          clearTimeout(timer);
          if (!settled) {
            settled = true;
            ws.close(1000, "done");
            resolvePromise({ initialAuth, errorAuth: parsed });
          }
          return;
        }
      } else if (bytes[0] === MSG_SYNC && bytes[1] === SYNC_STEP_2) {
        doc.import(bytes.subarray(10));
        synced = true;
      }

      if (initialAuth && synced && !sentForge) {
        sentForge = true;
        try {
          assert(
            initialAuth.role === "view",
            `expected replayed capability cookie WS role='view', got '${initialAuth.role}'`,
          );
          const beforeVv = doc.oplogVersion();
          const text = getFirstLoroText(doc);
          text.insert(text.length, " FORGED_VIEW_WRITE");
          doc.commit();
          const updateBytes = doc.exportUpdates(beforeVv);
          ws.send(encodeSyncUpdate(updateBytes));
        } catch (err) {
          clearTimeout(timer);
          if (!settled) {
            settled = true;
            ws.close();
            rejectPromise(err);
          }
        }
      }
    });

    ws.addEventListener("error", (ev) => {
      clearTimeout(timer);
      if (!settled) {
        settled = true;
        rejectPromise(new Error(`Forged WS error: ${String(ev)}`));
      }
    });

    ws.addEventListener("close", (ev) => {
      if (!settled) {
        clearTimeout(timer);
        settled = true;
        rejectPromise(new Error(`Forged WS closed before ERR_READ_ONLY (code=${ev.code})`));
      }
    });
  });
}

async function holdNextResponse(session, method, pathPattern) {
  await session.evaluate(`(() => {
    const fetchOriginal = window.fetch;
    const path = new RegExp(${JSON.stringify(pathPattern.source)});
    window.fetch = async (url, init) => {
      const response = await fetchOriginal(url, init);
      if (init?.method !== ${JSON.stringify(method)} || !path.test(String(url))) {
        return response;
      }
      window.fetch = fetchOriginal;
      return new Promise((resolve) => {
        window.heldResponse = {
          status: response.status,
          release() {
            delete window.heldResponse;
            resolve(response);
          },
        };
      });
    };
  })()`);
  return {
    async waitForStatus(expected) {
      const status = await pollUntil("held API response", () =>
        session.evaluate("window.heldResponse?.status"),
      );
      assert(status === expected, `held API response status ${status}, expected ${expected}`);
    },
    async release() {
      // Give the awaiting handler and Vue's DOM update time to consume the response.
      await session.evaluate(`new Promise((resolve) => {
        window.heldResponse.release();
        setTimeout(resolve, 100);
      })`);
    },
  };
}

const noOfflineCache = 'indexedDB.databases().then(dbs => !dbs.some(db => db.name === "paraph_offline_v1"))';

async function main() {
  console.log("=== Milestone 3 E2E Verification: OIDC, Share Links, Live ACL & Audit Log ===");

  const oidc = await startMockOidcProvider(OIDC_CLIENT_ID, OIDC_CLIENT_SECRET);
  const paraphPort = await allocateFreeTcpPort();
  const dbPath = join(scratchDir, "paraph-m3.db");
  const server = await startParaphServer({
    dbUrl: `sqlite://${dbPath}`,
    oidcIssuer: oidc.issuer,
    port: paraphPort,
  });

  const browserA = await launchChromiumBrowser("BrowserA-Owner", join(scratchDir, "chrome-a"));
  const browserB = await launchChromiumBrowser("BrowserB-Guest", join(scratchDir, "chrome-b"));
  const browserC = await launchChromiumBrowser("BrowserC-Admin", join(scratchDir, "chrome-c"));

  try {
    // [1/6] Browser A signs in via OIDC PKCE S256
    console.log("[1/6] Browser A signing in via OIDC Authorization Code + PKCE S256...");
    await browserA.session.navigate(`${server.baseUrl}/`);
    await browserA.session.waitForSelector('[data-testid="btn-oidc-login"]');
    const loginPathA = await browserA.session.evaluate(`window.location.pathname`);
    assert(loginPathA === "/login", `expected redirect to /login, got ${loginPathA}`);

    await browserA.session.clickSelector('[data-testid="btn-oidc-login"]');
    await browserA.session.waitForSelector('[data-testid="btn-new-doc"]');

    const oidcStats = oidc.getStats();
    assert(
      oidcStats.authorizeCalls === 1 && oidcStats.tokenCalls === 1,
      `expected 1 OIDC authorize + 1 token exchange, got ${JSON.stringify(oidcStats)}`,
    );

    const docCookieA = await browserA.session.evaluate(`document.cookie`);
    assert(
      !docCookieA.includes("__Host-paraph_session"),
      `__Host-paraph_session leaked to document.cookie: ${docCookieA}`,
    );
    const jarCookiesA = await browserA.session.getCookies(server.baseUrl);
    const sessionCookieA = jarCookiesA.find((c) => c.name === "__Host-paraph_session");
    assert(
      Boolean(sessionCookieA && sessionCookieA.httpOnly && sessionCookieA.secure),
      `expected HttpOnly Secure __Host-paraph_session cookie in jar, got ${JSON.stringify(jarCookiesA)}`,
    );
    const badgeTextA = await browserA.session.evaluate(
      `document.querySelector('[data-testid="header-user-badge"]')?.textContent?.trim() ?? ""`,
    );
    assert(
      badgeTextA.includes("Alice Lin"),
      `expected signed-in user badge for Alice Lin, got '${badgeTextA}'`,
    );

    // [2/6] Browser A creates a doc, writes baseline prose, creates a 1-hour View share link
    console.log("[2/6] Browser A creating document, writing baseline prose, and minting 1-hour View share link...");
    await browserA.session.clickSelector('[data-testid="btn-new-doc"]');
    await browserA.session.waitForEditorLive();

    const slug = await browserA.session.evaluate(`(() => {
      const m = window.location.pathname.match(/^\\/d\\/([^/?#]+)/);
      return m ? decodeURIComponent(m[1]) : "";
    })()`);
    assert(slug.length > 0, "expected Browser A to navigate to /d/{slug}");

    const wsUrlA = await browserA.session.evaluate(`window.__PARAPH_TEST_HOOK__.getWsUrl()`);
    assert(
      new URL(wsUrlA).search === "?schema=2",
      `non-devOpenAccess WS URL must include only the schema version, got ${wsUrlA}`,
    );

    const baselineText = "Milestone 3 baseline specification prose verified.";
    await browserA.session.evaluate(`(() => {
      const ed = window.__PARAPH_TEST_HOOK__.editor;
      ed.view.focus();
      ed.commands.insertContent(${JSON.stringify(baselineText)});
    })()`);

    await pollUntil("Browser A baseline prose committed", async () => {
      const html = await browserA.session.evaluate(`window.__PARAPH_TEST_HOOK__.getHtml()`);
      return html.includes(baselineText);
    });

    await browserA.session.clickSelector('[data-testid="btn-open-share"]');
    await browserA.session.waitForSelector('[data-testid="btn-new-share-link"]');
    // Major 11: Invite role select must NEVER offer an invalid "owner" option.
    const inviteOptions = await browserA.session.evaluate(`Array.from(
      document.querySelectorAll('[data-testid="share-invite-role"] option'),
      (o) => o.value
    )`);
    assert(
      Array.isArray(inviteOptions) && !inviteOptions.includes("owner"),
      `ShareDialog invite select must not contain owner option, got ${JSON.stringify(inviteOptions)}`,
    );
    await browserA.session.clickSelector('[data-testid="btn-new-share-link"]');
    await browserA.session.setInputValue('[data-testid="share-link-label"]', "External Readers");
    await browserA.session.setSelectValue('[data-testid="share-link-role"]', "view");
    await browserA.session.setSelectValue('[data-testid="share-link-expiry"]', "1h");
    await browserA.session.clickSelector('[data-testid="btn-create-share-link"]');
    await browserA.session.waitForSelector('[data-testid="created-share-link-url"]');

    const shareUrl = await browserA.session.evaluate(
      `document.querySelector('[data-testid="created-share-link-url"]')?.textContent?.trim() ?? ""`,
    );
    assert(
      shareUrl.startsWith(`${server.baseUrl}/s/sl_`),
      `expected created share link URL under /s/sl_..., got '${shareUrl}'`,
    );

    // [3/6] Incognito Browser B redeems /s/sl_... -> 303 See Other -> /d/{slug}
    console.log("[3/6] Incognito Browser B redeeming capability link and verifying 303 + HttpOnly cookie + Viewing mode...");
    await browserB.session.navigate(shareUrl);
    await browserB.session.waitForEditorLive();

    const redirectHit = browserB.session.networkResponses.find(
      (r) => r.url === shareUrl && r.status === 303,
    );
    assert(
      Boolean(redirectHit && redirectHit.location === `/d/${slug}`),
      `expected 303 See Other stripping /s/sl_... to /d/${slug}, got ${JSON.stringify(browserB.session.networkResponses)}`,
    );

    const pathB = await browserB.session.evaluate(`window.location.pathname`);
    assert(pathB === `/d/${slug}`, `expected Browser B URL /d/${slug}, got ${pathB}`);

    const docCookieB = await browserB.session.evaluate(`document.cookie`);
    assert(
      !docCookieB.includes("__Host-paraph_cap_"),
      `__Host-paraph_cap_ leaked to document.cookie: ${docCookieB}`,
    );
    const jarCookiesB = await browserB.session.getCookies(server.baseUrl);
    const capCookieB = jarCookiesB.find((c) => c.name.startsWith("__Host-paraph_cap_"));
    assert(
      Boolean(capCookieB && capCookieB.httpOnly && capCookieB.secure),
      `expected HttpOnly Secure __Host-paraph_cap_ cookie in jar, got ${JSON.stringify(jarCookiesB)}`,
    );
    // Blocker 1: Capability cookie must be a minted cap_ grant, never the raw sl_ token!
    const rawShareToken = shareUrl.slice(shareUrl.lastIndexOf("/") + 1);
    assert(
      capCookieB.value.startsWith("cap_") && capCookieB.value !== rawShareToken,
      `expected minted cap_ grant token in capability cookie, got '${capCookieB.value}'`,
    );

    // Blocker 1 + Major 5: Raw sl_ token in cap cookie must fail WS upgrade, and foreign Origin must fail with 403.
    const rawWsUrlCheck = `${server.baseUrl.replace(/^http/, "ws")}/api/v1/docs/${encodeURIComponent(slug)}/ws?schema=2`;
    const rawTokenWsRejected = await new Promise((resolvePromise) => {
      const ws = new WebSocket(rawWsUrlCheck, {
        headers: { Cookie: `${capCookieB.name}=${rawShareToken}` },
      });
      const t = setTimeout(() => {
        try {
          ws.close();
        } catch {
          // Ignore.
        }
        resolvePromise(false);
      }, 5_000);
      ws.addEventListener("open", () => {
        clearTimeout(t);
        ws.close();
        resolvePromise(false);
      });
      ws.addEventListener("error", () => {
        clearTimeout(t);
        resolvePromise(true);
      });
      ws.addEventListener("close", () => {
        clearTimeout(t);
        resolvePromise(true);
      });
    });
    assert(rawTokenWsRejected, "raw sl_ token replayed in __Host-paraph_cap_ cookie must be rejected");

    const cswshRejected = await new Promise((resolvePromise) => {
      const ws = new WebSocket(rawWsUrlCheck, {
        headers: {
          Cookie: `${capCookieB.name}=${capCookieB.value}`,
          Origin: "https://evil.example.com",
        },
      });
      const t = setTimeout(() => {
        try {
          ws.close();
        } catch {
          // Ignore.
        }
        resolvePromise(false);
      }, 5_000);
      ws.addEventListener("open", () => {
        clearTimeout(t);
        ws.close();
        resolvePromise(false);
      });
      ws.addEventListener("error", () => {
        clearTimeout(t);
        resolvePromise(true);
      });
      ws.addEventListener("close", () => {
        clearTimeout(t);
        resolvePromise(true);
      });
    });
    assert(cswshRejected, "cross-origin WebSocket handshake must be rejected (CSWSH guard)");

    const stateB = await browserB.session.evaluate(`({
      role: window.__PARAPH_TEST_HOOK__.getRole(),
      mode: window.__PARAPH_TEST_HOOK__.getMode(),
      editable: window.__PARAPH_TEST_HOOK__.isEditable(),
      html: window.__PARAPH_TEST_HOOK__.getHtml(),
      syncError: window.__PARAPH_TEST_HOOK__.getSyncError(),
    })`);
    assert(stateB.role === "view", `expected Browser B role='view', got ${stateB.role}`);
    assert(stateB.mode === "viewing", `expected Browser B mode='viewing', got ${stateB.mode}`);
    assert(stateB.editable === false, "expected Browser B editor non-editable in Viewing mode");
    assert(
      stateB.html.includes(baselineText),
      `expected Browser B to see baseline prose, got ${stateB.html}`,
    );
    assert(stateB.syncError === null, `unexpected Browser B syncError: ${JSON.stringify(stateB.syncError)}`);

    // [4/6] Replay Browser B's capability cookie over raw WS and send forged MsgSync/Update
    console.log("[4/6] Sending forged MsgSync/Update over raw WS with Browser B capability cookie...");
    const rawWsUrl = `${server.baseUrl.replace(/^http/, "ws")}/api/v1/docs/${encodeURIComponent(slug)}/ws?schema=2`;
    const forgeRes = await sendForgedReadOnlyWrite(
      rawWsUrl,
      `${capCookieB.name}=${capCookieB.value}`,
    );
    assert(
      forgeRes.errorAuth.errorCode === "ERR_READ_ONLY",
      `expected ERR_READ_ONLY on forged View write, got ${JSON.stringify(forgeRes.errorAuth)}`,
    );

    await sleep(200);
    const htmlAfterForgeA = await browserA.session.evaluate(`window.__PARAPH_TEST_HOOK__.getHtml()`);
    const htmlAfterForgeB = await browserB.session.evaluate(`window.__PARAPH_TEST_HOOK__.getHtml()`);
    assert(
      !htmlAfterForgeA.includes("FORGED_VIEW_WRITE") && !htmlAfterForgeB.includes("FORGED_VIEW_WRITE"),
      "forged View write must not mutate document state",
    );

    // Verify sync.auth_violation appears in Owner A's Share Dialog Audit log tab
    await browserA.session.clickSelector('[data-testid="share-tab-audit"]');
    await browserA.session.waitForSelector('[data-testid="audit-log-table"]');
    await pollUntil("sync.auth_violation visible in Audit log tab", async () => {
      const actions = await browserA.session.evaluate(`Array.from(
        document.querySelectorAll('[data-testid="audit-log-row"]'),
        (tr) => tr.getAttribute("data-audit-action")
      )`);
      return Array.isArray(actions) && actions.includes("sync.auth_violation");
    });

    console.log("Checking that a clean guest reconnects under a signed-in account");
    const guest = browserB.session;
    assert(await guest.evaluate('window.__PARAPH_TEST_HOOK__.getActorKey().startsWith("link:")'), "Expected a guest first");
    await guest.evaluate("window.__PARAPH_TEST_HOOK__.setOffline(true)");
    const signedIn = await guest.evaluate(`fetch("/api/v1/auth/local/login", {
      method: "POST", headers: {"content-type":"application/json"},
      body: JSON.stringify(${JSON.stringify({ email: LOCAL_ADMIN_EMAIL, password: LOCAL_ADMIN_PASSWORD })})
    }).then(r => r.ok)`);
    assert(signedIn, "Guest sign-in failed");
    await guest.evaluate("window.__PARAPH_TEST_HOOK__.setOffline(false)");
    await pollUntil("signed-in guest is live without a rescue prompt", () => guest.evaluate(`(() => {
      const hook = window.__PARAPH_TEST_HOOK__;
      return hook?.getActorKey().startsWith("user:") && hook.isHydrated() &&
        hook.getConnectionStatus() === "connected" && !document.querySelector(".rescue-banner");
    })()`));

    // [5/6] Owner A revokes the share link -> Browser B closes immediately with 4401 and locks UI
    console.log("[5/6] Owner A revoking share link and verifying Browser B immediate 4401 revocation lock...");
    await browserA.session.clickSelector('[data-testid="share-tab-people"]');
    await browserA.session.waitForSelector('[data-testid="btn-revoke-share-link"]');
    await browserA.session.clickSelector('[data-testid="btn-revoke-share-link"]');

    await pollUntil("Browser B receives 4401 revocation and locks editor/toolbar", async () => {
      return await browserB.session.evaluate(
        `(() => {
          const hook = window.__PARAPH_TEST_HOOK__;
          const banner = document.querySelector('[data-testid="access-revoked-banner"]');
          const modeEdit = document.querySelector('[data-testid="mode-editing"]');
          const modeSuggest = document.querySelector('[data-testid="mode-suggesting"]');
          const modeView = document.querySelector('[data-testid="mode-viewing"]');
          const btnBold = document.querySelector('[data-testid="btn-bold"]');
          return Boolean(
            hook &&
            hook.getAccessRevoked() === true &&
            hook.isEditable() === false &&
            banner &&
            banner.textContent &&
            banner.textContent.includes("Access revoked") &&
            modeEdit?.disabled &&
            modeSuggest?.disabled &&
            modeView?.disabled &&
            btnBold?.disabled
          );
        })()`,
        4_000,
      );
    });

    // [6/6] Incognito Browser C signs in as break-glass local admin, gets added as Edit, then live-downgraded to Suggest
    console.log("[6/6] Browser C local admin sign-in, Edit membership join, and live Edit -> Suggest downgrade...");
    await browserC.session.navigate(
      `${server.baseUrl}/login?next=%09${encodeURIComponent(`/d/${slug}`)}`,
    );
    await browserC.session.waitForSelector('[data-testid="local-login-email"]');
    await browserC.session.setInputValue('[data-testid="local-login-email"]', LOCAL_ADMIN_EMAIL);
    await browserC.session.setInputValue('[data-testid="local-login-password"]', LOCAL_ADMIN_PASSWORD);
    await browserC.session.clickSelector('[data-testid="btn-local-login"]');
    await browserC.session.waitForSelector('[data-testid="btn-new-doc"]');

    // A search returning after the input is cleared must leave suggestions closed.
    const pendingSearch = await holdNextResponse(browserA.session, "GET", /^\/api\/v1\/users\?/);
    await browserA.session.setInputValue('[data-testid="share-invite-input"]', LOCAL_ADMIN_EMAIL);
    await pendingSearch.waitForStatus(200);
    await browserA.session.setInputValue('[data-testid="share-invite-input"]', "");
    await pendingSearch.release();
    assert(
      await browserA.session.evaluate(`!document.querySelector('[data-testid="share-user-suggestions"]')`),
      "clearing invite input must discard a pending search result",
    );

    // Owner A invites Browser C (admin@paraph.test) with Edit role via Share Dialog
    await browserA.session.setInputValue('[data-testid="share-invite-input"]', LOCAL_ADMIN_EMAIL);
    await browserA.session.setSelectValue('[data-testid="share-invite-role"]', "edit");
    await browserA.session.clickSelector('[data-testid="btn-share-add-member"]');
    const memberSelectSelector = `[data-testid="member-role-select"][data-user-email="${LOCAL_ADMIN_EMAIL}"]`;
    await browserA.session.waitForSelector(memberSelectSelector);

    // Browser C joins /d/{slug} and verifies live Edit access
    await browserC.session.navigate(`${server.baseUrl}/d/${slug}`);
    await browserC.session.waitForEditorLive();
    const stateBeforeDowngradeC = await browserC.session.evaluate(`({
      role: window.__PARAPH_TEST_HOOK__.getRole(),
      mode: window.__PARAPH_TEST_HOOK__.getMode(),
      editable: window.__PARAPH_TEST_HOOK__.isEditable(),
      status: window.__PARAPH_TEST_HOOK__.getConnectionStatus(),
      peerId: window.__PARAPH_TEST_HOOK__.getPeerId(),
    })`);
    assert(stateBeforeDowngradeC.role === "edit", `expected Browser C role='edit', got ${stateBeforeDowngradeC.role}`);
    assert(stateBeforeDowngradeC.mode === "editing", `expected Browser C mode='editing', got ${stateBeforeDowngradeC.mode}`);
    assert(stateBeforeDowngradeC.editable === true, "expected Browser C editable in Edit role");

    // Owner A downgrades Browser C from Edit -> Suggest live
    await browserA.session.setSelectValue(memberSelectSelector, "suggest");

    await pollUntil("Browser C flips live from Edit -> Suggest without disconnecting", async () => {
      return await browserC.session.evaluate(
        `(() => {
          const hook = window.__PARAPH_TEST_HOOK__;
          const modeEdit = document.querySelector('[data-testid="mode-editing"]');
          const pill = document.querySelector('[data-testid="connection-pill"]');
          return Boolean(
            hook &&
            hook.getRole() === "suggest" &&
            hook.getMode() === "suggesting" &&
            hook.getConnectionStatus() === "connected" &&
            hook.getAccessRevoked() === false &&
            hook.getPeerId() === ${JSON.stringify(stateBeforeDowngradeC.peerId)} &&
            modeEdit?.disabled === true &&
            pill?.textContent?.trim() === "Live"
          );
        })()`,
        4_000,
      );
    });

    // Nit 18: Browser C (Suggest role) on DocsHome must NOT see Rename/Tags/Trash action buttons for Alice's doc.
    await browserC.session.clickSelector('[data-testid="nav-docs-home"]');
    await browserC.session.waitForSelector(`[data-testid="doc-row"][data-doc-slug="${slug}"]`);
    const suggestRowButtons = await browserC.session.evaluate(`(() => {
      const row = document.querySelector('[data-testid="doc-row"][data-doc-slug=${JSON.stringify(slug)}]');
      if (!row) return null;
      return {
        hasRename: Boolean(row.querySelector('[data-testid="btn-doc-rename"]')),
        hasTags: Boolean(row.querySelector('[data-testid="btn-doc-tags"]')),
        hasTrash: Boolean(row.querySelector('[data-testid="btn-doc-trash"]')),
      };
    })()`);
    assert(
      suggestRowButtons &&
        !suggestRowButtons.hasRename &&
        !suggestRowButtons.hasTags &&
        !suggestRowButtons.hasTrash,
      `Suggest member must not see Rename/Tags/Trash buttons on DocsHome, got ${JSON.stringify(suggestRowButtons)}`,
    );

    const pendingLink = await holdNextResponse(browserA.session, "POST", /\/share-links$/);
    await browserA.session.clickSelector('[data-testid="btn-new-share-link"]');
    await browserA.session.setInputValue('[data-testid="share-link-label"]', "Delayed link");
    await browserA.session.clickSelector('[data-testid="btn-create-share-link"]');
    await pendingLink.waitForStatus(201);
    await browserA.session.clickSelector('[data-testid="btn-close-share"]');
    await pollUntil("share dialog closes", () =>
      browserA.session.evaluate(`!document.querySelector('[data-testid="share-dialog"]')`),
    );
    await browserA.session.clickSelector('[data-testid="btn-open-share"]');
    await browserA.session.waitForSelector('[data-testid="btn-new-share-link"]');
    await pendingLink.release();
    assert(
      await browserA.session.evaluate(`!document.querySelector('[data-testid="created-share-link-url"]')`),
      "a closed dialog must not reveal its pending create result after reopening",
    );

    console.log("Checking active-editor sign-out across two tabs in the same browser...");
    const otherEditor = await browserC.openTab("BrowserC-OtherEditor");
    const docUrl = `${server.baseUrl}/d/${slug}`;
    await otherEditor.navigate(`${server.baseUrl}/`);
    const docRow = `[data-testid="doc-row"][data-doc-slug="${slug}"]`;
    await otherEditor.waitForSelector(docRow);
    const pendingDoc = await holdNextResponse(otherEditor, "POST", /^\/api\/v1\/docs$/);
    await otherEditor.clickSelector('[data-testid="btn-new-doc"]');
    await pendingDoc.waitForStatus(201);
    await otherEditor.clickSelector(docRow);
    await otherEditor.waitForEditorLive();
    await pendingDoc.release();
    assert(
      await otherEditor.evaluate("window.location.href") === docUrl,
      "a document created after DocsHome unmounts must not navigate away from the editor",
    );

    await browserC.session.evaluate(`new Promise((resolve, reject) => {
      const request = indexedDB.open("paraph_offline_v1", 1);
      request.onupgradeneeded = () => request.result.createObjectStore("doc_snapshots");
      request.onerror = () => reject(request.error);
      request.onsuccess = () => { request.result.close(); resolve(true); };
    })`);
    await browserC.session.navigate(docUrl);
    await browserC.session.waitForEditorLive();
    assert(await otherEditor.evaluate(noOfflineCache), "Legacy offline database survived startup");
    await otherEditor.evaluate("window.__PARAPH_TEST_HOOK__.setOffline(true)");
    await browserC.session.clickSelector('[data-testid="btn-sign-out"]');
    await browserC.session.waitForSelector('[data-testid="local-login-email"]');
    await pollUntil("offline editor receives sign-out from the other tab", () =>
      otherEditor.evaluate(`(() => {
        const hook = window.__PARAPH_TEST_HOOK__;
        return hook?.getAccessRevoked() && !hook.isEditable() &&
          !document.querySelector('[data-testid="btn-sign-out"]');
      })()`),
    );
    await otherEditor.navigate(`${server.baseUrl}/`);
    await otherEditor.waitForSelector('[data-testid="local-login-email"]');
    assert(
      await browserC.session.evaluate(noOfflineCache),
      "Editing or signing out recreated the offline database",
    );
    otherEditor.assertZeroErrors();

    // Verify zero console or page errors across all browsers
    browserA.session.assertZeroErrors();
    browserB.session.assertZeroErrors();
    browserC.session.assertZeroErrors();

    console.log("PASS: Milestone 3 end-to-end verification succeeded across all 3 browsers with zero errors.");
  } finally {
    try {
      oidc.server.closeAllConnections?.();
      oidc.server.close();
    } catch {
      // Ignore close error.
    }
    await Promise.allSettled([
      browserA.shutdown(),
      browserB.shutdown(),
      browserC.shutdown(),
      server.stopGraceful(),
    ]);
  }
}

export {
  allocateFreeTcpPort, assert, cleanup, launchChromiumBrowser, OIDC_CLIENT_ID,
  OIDC_CLIENT_SECRET, pollUntil, scratchDir, startMockOidcProvider, startParaphServer,
};

if (import.meta.main) {
  try {
    await initParaphCore({
      module_or_path: readFileSync(
        new URL("../packages/loro-prosemirror/src/wasm/paraph-core/paraph_core_bg.wasm", import.meta.url),
      ),
    });
    await main();
    cleanup();
    process.exit(0);
  } catch (err) {
    console.error("FAIL:", err instanceof Error ? err.stack ?? err.message : String(err));
    cleanup();
    process.exit(1);
  }
}
