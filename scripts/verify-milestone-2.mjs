#!/usr/bin/env bun
import { spawn, spawnSync } from "node:child_process";
import { mkdirSync, mkdtempSync, rmSync } from "node:fs";
import { createServer } from "node:net";
import { join, resolve } from "node:path";

const REPO_ROOT = resolve(import.meta.dir, "..");
const PARAPH_BIN = join(REPO_ROOT, "target", "debug", "paraph");

// Keep Chromium's Unix domain SingletonSocket well under the 108-byte sockaddr_un limit.
const scratchDir = mkdtempSync("/tmp/paraph-m2-");
const trackedChildren = new Set();
let activePgDataDir = null;
let cleanedUp = false;

function stopEphemeralPostgres() {
  if (!activePgDataDir) {
    return;
  }
  const dir = activePgDataDir;
  activePgDataDir = null;
  try {
    spawnSync("pg_ctl", ["-D", dir, "-m", "immediate", "stop"], {
      stdio: "ignore",
      timeout: 5000,
    });
  } catch {
    // Best-effort shutdown.
  }
}

function cleanup() {
  if (cleanedUp) {
    return;
  }
  cleanedUp = true;

  for (const child of trackedChildren) {
    if (child.exitCode === null && !child.killed) {
      try {
        child.kill("SIGTERM");
      } catch {
        // Already exited.
      }
    }
  }
  const deadline = Date.now() + 1500;
  while (Date.now() < deadline) {
    const alive = [...trackedChildren].some((c) => c.exitCode === null);
    if (!alive) {
      break;
    }
    Bun.sleepSync(40);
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

  stopEphemeralPostgres();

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

async function pollUntil(label, fn, timeoutMs = 12_000, intervalMs = 50) {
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
    await Bun.sleep(intervalMs);
  }
  const detail = lastError ? ` (${lastError.message ?? String(lastError)})` : "";
  throw new Error(`Timed out after ${timeoutMs}ms waiting for: ${label}${detail}`);
}

async function allocateFreeTcpPort() {
  return await new Promise((resolvePromise, rejectPromise) => {
    const srv = createServer();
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

async function startParaphServer(dbUrl, label) {
  const proc = spawn(PARAPH_BIN, ["serve"], {
    cwd: REPO_ROOT,
    env: {
      ...process.env,
      PARAPH__SERVER__LISTEN: "127.0.0.1:0",
      PARAPH__DB__URL: dbUrl,
      PARAPH__CRDT__COMPACT_INTERVAL_SECS: "5",
      PARAPH__AUTH__DEV_OPEN_ACCESS: "true",
    },
    stdio: ["ignore", "pipe", "pipe"],
  });
  trackedChildren.add(proc);

  let listenAddr = null;
  let stdoutBuf = "";
  let stderrBuf = "";
  const compactions = [];
  const roomLoads = [];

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
        const fields = parsed?.fields ?? {};
        const message = fields.message ?? parsed?.message ?? "";
        const addr = fields.listen_addr ?? parsed?.listen_addr;
        if (typeof addr === "string" && addr.length > 0) {
          listenAddr = addr;
        }
        if (message === "compacted document snapshot") {
          compactions.push({
            docId: fields.doc_id,
            lastSeq: Number(fields.last_seq ?? 0),
            snapshotBytes: Number(fields.snapshot_bytes ?? 0),
          });
        }
        if (message === "loaded document room") {
          roomLoads.push({
            docId: fields.doc_id,
            coldLoadUs: Number(fields.cold_load_us),
            tailUpdates: Number(fields.tail_updates ?? 0),
            compacted: Boolean(fields.compacted),
          });
        }
      } catch {
        // Ignore non-JSON lines if any.
      }
    }
  });

  proc.stderr.on("data", (chunk) => {
    stderrBuf += chunk;
  });

  await pollUntil(`${label} listen_addr on stdout`, () => {
    if (proc.exitCode !== null) {
      throw new Error(`${label} exited early (${proc.exitCode}): ${stderrBuf}`);
    }
    return listenAddr;
  });

  const baseUrl = `http://${listenAddr}`;
  const healthRes = await fetch(`${baseUrl}/api/v1/health`);
  assert(healthRes.status === 200, `${label} expected health 200, got ${healthRes.status}`);

  async function killHard() {
    if (proc.exitCode !== null) {
      return;
    }
    const exitPromise = new Promise((resolveExit) => {
      const timer = setTimeout(resolveExit, 5000);
      proc.once("exit", () => {
        clearTimeout(timer);
        resolveExit();
      });
    });
    proc.kill("SIGKILL");
    await exitPromise;
  }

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

  return {
    proc,
    baseUrl,
    compactions,
    roomLoads,
    killHard,
    stopGraceful,
  };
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
    this.allowCrashSseDisconnect = false;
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
            const isExpectedCrashSse =
              this.allowCrashSseDisconnect &&
              entry.source === "network" &&
              String(entry.url ?? "").includes("/api/v1/notifications/stream") &&
              /ERR_INCOMPLETE_CHUNKED_ENCODING|ERR_CONNECTION_REFUSED/.test(entry.text ?? "");
            if (!isExpectedCrashSse) {
              this.consoleErrors.push(`[Log.${entry.source}] ${entry.text}`);
            }
          }
        }
      });
    });

    await this.send("Runtime.enable");
    await this.send("Page.enable");
    await this.send("Log.enable");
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

async function launchChromiumBrowser(label, userDataDir) {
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

  const pageWsUrl = await pollUntil(`${label} page target`, async () => {
    const res = await fetch(`http://127.0.0.1:${devtoolsPort}/json/list`);
    if (!res.ok) {
      return null;
    }
    const targets = await res.json();
    const page = targets.find((t) => t.type === "page" && t.webSocketDebuggerUrl);
    return page?.webSocketDebuggerUrl ?? null;
  });

  const cdp = new CdpPageSession(pageWsUrl, label);
  await cdp.connect();
  return { proc, cdp };
}

async function getDocSnapshot(cdp) {
  return await cdp.evaluate(`(() => {
    const hook = window.__PARAPH_TEST_HOOK__;
    return {
      html: hook.getHtml(),
      json: hook.getJson(),
      text: hook.editor.getText(),
      peerId: hook.getPeerId(),
      status: hook.getConnectionStatus(),
    };
  })()`);
}

async function assertConverged(cdpA, cdpB, phaseName, predicate = null, timeoutMs = 20_000) {
  return await pollUntil(
    `CRDT convergence (${phaseName})`,
    async () => {
      const [snapA, snapB] = await Promise.all([getDocSnapshot(cdpA), getDocSnapshot(cdpB)]);
      if (snapA.html !== snapB.html) {
        return null;
      }
      if (JSON.stringify(snapA.json) !== JSON.stringify(snapB.json)) {
        return null;
      }
      if (predicate && !predicate(snapA)) {
        return null;
      }
      return snapA;
    },
    timeoutMs,
  );
}

function assertAll500TokensPresent(text, sentinel) {
  assert(text.includes(sentinel), `missing FTS sentinel '${sentinel}' in converged text`);
  for (let i = 1; i <= 250; i += 1) {
    const tokA = `A${String(i).padStart(3, "0")}`;
    const tokB = `B${String(i).padStart(3, "0")}`;
    assert(text.includes(tokA), `missing Alice edit token ${tokA} in document`);
    assert(text.includes(tokB), `missing Bob edit token ${tokB} in document`);
  }
}

async function runConcurrent500Edits(alice, bob, server, slug, sentinel) {
  // Seed two distinct paragraphs so Alice & Bob's 250+250 concurrent CRDT ops
  // interleave cleanly on the live room while remaining 100% verifiable.
  await alice.evaluate(`(() => {
    const ed = window.__PARAPH_TEST_HOOK__.editor;
    ed.chain()
      .focus("start")
      .insertContent("AliceStream:")
      .enter()
      .insertContent("BobStream:")
      .run();
    return true;
  })()`);

  await assertConverged(
    alice,
    bob,
    "initial stream paragraphs",
    (snap) => snap.text.includes("AliceStream:") && snap.text.includes("BobStream:"),
  );

  // Run 250 real CRDT transactions in Alice and 250 in Bob concurrently!
  const runPeerBatch = (cdp, markerPrefix, tokenPrefix, count, finalSuffix) =>
    cdp.evaluate(
      `(async () => {
      const ed = window.__PARAPH_TEST_HOOK__.editor;
      const prefix = ${JSON.stringify(markerPrefix)};
      const tokPrefix = ${JSON.stringify(tokenPrefix)};
      const total = ${count};
      const suffix = ${JSON.stringify(finalSuffix)};

      for (let i = 1; i <= total; i += 1) {
        const token = tokPrefix + String(i).padStart(3, "0");
        const chunk = i === total && suffix ? " " + token + " " + suffix : " " + token;
        let insertPos = null;
        ed.state.doc.descendants((node, pos) => {
          if (insertPos !== null || node.type.name !== "paragraph") {
            return;
          }
          if (node.textContent.startsWith(prefix)) {
            insertPos = pos + node.nodeSize - 1;
          }
        });
        if (insertPos === null) {
          throw new Error("Could not locate stream paragraph for " + prefix);
        }
        ed.view.dispatch(ed.state.tr.insertText(chunk, insertPos));
        await new Promise((r) => setTimeout(r, 6));
      }
      return total;
    })()`,
      45_000,
    );

  const [countA, countB] = await Promise.all([
    runPeerBatch(alice, "AliceStream:", "A", 250, sentinel),
    runPeerBatch(bob, "BobStream:", "B", 250, ""),
  ]);
  assert(countA === 250 && countB === 250, `expected 250+250 ops, got ${countA}+${countB}`);

  const converged = await assertConverged(
    alice,
    bob,
    "500 concurrent CRDT edits",
    (snap) =>
      snap.text.includes("A250") &&
      snap.text.includes("B250") &&
      snap.text.includes(sentinel),
    25_000,
  );
  assertAll500TokensPresent(converged.text, sentinel);

  // A WAL entry can contain multiple editor transactions. Check the content
  // saved by compaction before killing the server.
  await pollUntil(
    "rolling compaction + settled compacted snapshot + FTS persistence",
    async () => {
      if (server.compactions.length < 3) {
        return false;
      }
      const query = encodeURIComponent(`A250 B250 ${sentinel}`);
      const res = await fetch(`${server.baseUrl}/api/v1/docs?q=${query}`);
      if (!res.ok) {
        return false;
      }
      const body = await res.json();
      const items = body?.data?.items ?? [];
      const doc = items.find((item) => item.slug === slug);
      if (!doc) return false;
      const versionsUrl = `${server.baseUrl}/api/v1/docs/${doc.id}/versions`;
      const versions = await (await fetch(versionsUrl)).json();
      const latest = versions.data.find((version) => version.kind === "auto");
      if (!latest) return false;
      const detail = await (await fetch(`${versionsUrl}/${latest.id}`)).json();
      assertAll500TokensPresent(detail.data.markdown, sentinel);
      return true;
    },
    20_000,
    100,
  );

  return converged;
}

async function renameInlineInHeader(cdp, newTitle) {
  await pollUntil("editor header title button ready", async () => {
    return await cdp.evaluate(`(() => {
      const btn = document.querySelector('button[data-testid="editor-doc-title"]');
      return Boolean(btn);
    })()`);
  });

  await cdp.evaluate(`(() => {
    const btn = document.querySelector('button[data-testid="editor-doc-title"]');
    btn.click();
    return true;
  })()`);

  await pollUntil("editor header title input visible", async () => {
    return await cdp.evaluate(
      `Boolean(document.querySelector('[data-testid="editor-doc-title-input"]'))`,
    );
  });

  await cdp.evaluate(`(() => {
    const input = document.querySelector('[data-testid="editor-doc-title-input"]');
    input.focus();
    input.value = ${JSON.stringify(newTitle)};
    input.dispatchEvent(new Event("input", { bubbles: true }));
    input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
    return true;
  })()`);

  await pollUntil(`editor header title updated to '${newTitle}'`, async () => {
    return await cdp.evaluate(`(() => {
      const el = document.querySelector('[data-testid="editor-doc-title"]');
      return el && el.textContent && el.textContent.trim() === ${JSON.stringify(newTitle)};
    })()`);
  });
}

async function searchOnDocsHome(cdp, query) {
  await pollUntil("docs search input visible", async () => {
    return await cdp.evaluate(
      `Boolean(document.querySelector('[data-testid="docs-search-input"]'))`,
    );
  });

  await cdp.evaluate(`(() => {
    const input = document.querySelector('[data-testid="docs-search-input"]');
    input.focus();
    input.value = ${JSON.stringify(query)};
    input.dispatchEvent(new Event("input", { bubbles: true }));
    return true;
  })()`);
}

async function startEphemeralPostgres() {
  const pgPort = await allocateFreeTcpPort();
  const pgData = join(scratchDir, "pgdata");
  const pgSock = join(scratchDir, "pgsock");
  const pgLog = join(scratchDir, "postgres.log");
  mkdirSync(pgSock, { recursive: true });

  const initRes = spawnSync(
    "initdb",
    [
      "-D",
      pgData,
      "-U",
      "paraph",
      "--auth=trust",
      "--encoding=UTF8",
      "--locale=C",
      "--no-instructions",
    ],
    { encoding: "utf8" },
  );
  assert(
    initRes.status === 0,
    `initdb failed (${initRes.status}): ${initRes.stderr || initRes.stdout}`,
  );

  activePgDataDir = pgData;
  const startRes = spawnSync(
    "pg_ctl",
    [
      "-D",
      pgData,
      "-l",
      pgLog,
      "-o",
      `-p ${pgPort} -k ${pgSock} -h 127.0.0.1`,
      "-w",
      "start",
    ],
    { encoding: "utf8" },
  );
  assert(
    startRes.status === 0,
    `pg_ctl start failed (${startRes.status}): ${startRes.stderr || startRes.stdout}`,
  );

  const createDbRes = spawnSync(
    "psql",
    [
      "-h",
      "127.0.0.1",
      "-p",
      String(pgPort),
      "-U",
      "paraph",
      "-d",
      "postgres",
      "-v",
      "ON_ERROR_STOP=1",
      "-c",
      "CREATE DATABASE paraph;",
    ],
    { encoding: "utf8" },
  );
  assert(
    createDbRes.status === 0,
    `CREATE DATABASE paraph failed (${createDbRes.status}): ${createDbRes.stderr || createDbRes.stdout}`,
  );

  return {
    pgPort,
    pgUrl: `postgres://paraph@127.0.0.1:${pgPort}/paraph`,
  };
}

async function runVerification() {
  console.log("=== Part A: SQLite WAL + FTS5 full E2E ===");
  const sqliteDbPath = join(scratchDir, "m2-sqlite.db");
  const sqliteUrl = `sqlite://${sqliteDbPath}`;

  console.log("[A1] Starting paraph server with SQLite WAL...");
  const sqliteServer1 = await startParaphServer(sqliteUrl, "paraph-sqlite-1");
  console.log(`     Listening at ${sqliteServer1.baseUrl}`);

  const [browserA, browserB] = await Promise.all([
    launchChromiumBrowser("BrowserA(Alice)", join(scratchDir, "profile-alice")),
    launchChromiumBrowser("BrowserB(Bob)", join(scratchDir, "profile-bob")),
  ]);
  const { cdp: alice } = browserA;
  const { cdp: bob } = browserB;

  try {
    console.log("[A2] Docs Home badge check, New doc, inline header rename, and tag filtering...");
    await alice.navigate(`${sqliteServer1.baseUrl}/`);
    await pollUntil("SQLite WAL badge on Docs Home", async () => {
      return await alice.evaluate(`(() => {
        const badge = document.querySelector('[data-testid="db-backend-badge"]');
        return Boolean(badge && badge.textContent && badge.textContent.includes("SQLite WAL"));
      })()`);
    });

    await alice.evaluate(`(() => {
      document.querySelector('[data-testid="btn-new-doc"]').click();
      return true;
    })()`);

    const sqliteSlug = await pollUntil("navigation to /d/{slug}", async () => {
      return await alice.evaluate(`(() => {
        const m = window.location.pathname.match(/^\\/d\\/([^/?#]+)$/);
        return m ? decodeURIComponent(m[1]) : null;
      })()`);
    });
    await alice.waitForEditorLive();

    await renameInlineInHeader(alice, "RFC-014: Persistence Verification");

    // Click Paraph brand lockup back to Docs Home.
    await alice.evaluate(`(() => {
      document.querySelector('[data-testid="nav-docs-home"]').click();
      return true;
    })()`);

    await pollUntil("renamed doc visible on Docs Home", async () => {
      return await alice.evaluate(`(() => {
        const row = document.querySelector('[data-testid="doc-row"][data-doc-slug=${JSON.stringify(sqliteSlug)}]');
        return Boolean(row && row.textContent && row.textContent.includes("RFC-014: Persistence Verification"));
      })()`);
    });

    // Add tag 'milestone2' via reka-ui Tags popover and verify tag filtering.
    await alice.evaluate(`(() => {
      const btn = document.querySelector('[data-testid="doc-row"][data-doc-slug=${JSON.stringify(sqliteSlug)}] [data-testid="btn-doc-tags"]');
      btn.click();
      return true;
    })()`);

    await pollUntil("tag popover input visible", async () => {
      return await alice.evaluate(
        `Boolean(document.querySelector('[data-testid="doc-tags-input"]'))`,
      );
    });

    await alice.evaluate(`(async () => {
      const input = document.querySelector('[data-testid="doc-tags-input"]');
      input.focus();
      input.value = "milestone2";
      input.dispatchEvent(new Event("input", { bubbles: true }));
      await new Promise((r) => setTimeout(r, 30));
      const addBtn = document.querySelector('[data-testid="btn-doc-tag-add"]');
      addBtn.click();
      return true;
    })()`);

    await pollUntil("#milestone2 tag option available", async () => {
      return await alice.evaluate(
        `Boolean(document.querySelector('[data-testid="tag-chip-milestone2"]'))`,
      );
    });

    // Close the tag popover via Escape before selecting the tag filter.
    await alice.send("Input.dispatchKeyEvent", {
      type: "rawKeyDown",
      key: "Escape",
      code: "Escape",
      windowsVirtualKeyCode: 27,
    });
    await alice.send("Input.dispatchKeyEvent", {
      type: "keyUp",
      key: "Escape",
      code: "Escape",
      windowsVirtualKeyCode: 27,
    });

    await alice.evaluate(`(() => {
      const select = document.querySelector('select[aria-label="Tag"]');
      select.value = "milestone2";
      select.dispatchEvent(new Event("change", { bubbles: true }));
      return true;
    })()`);

    await pollUntil("tag filter keeps matching doc visible", async () => {
      return await alice.evaluate(`(() => {
        const option = document.querySelector('[data-testid="tag-chip-milestone2"]');
        const row = document.querySelector('[data-testid="doc-row"][data-doc-slug=${JSON.stringify(sqliteSlug)}]');
        return Boolean(option?.selected && row && document.querySelector('[role="tabpanel"][aria-busy="false"]'));
      })()`);
    });

    console.log("[A3] Executing 500 concurrent CRDT edits across Alice & Bob (SQLite)...");
    await Promise.all([
      alice.navigate(`${sqliteServer1.baseUrl}/d/${encodeURIComponent(sqliteSlug)}?name=Alice&color=0&role=edit`),
      bob.navigate(`${sqliteServer1.baseUrl}/d/${encodeURIComponent(sqliteSlug)}?name=Bob&color=1&role=edit`),
    ]);
    await Promise.all([alice.waitForEditorLive(), bob.waitForEditorLive()]);

    const sqlitePreCrash = await runConcurrent500Edits(
      alice,
      bob,
      sqliteServer1,
      sqliteSlug,
      "zstdcompactionsentinel942",
    );
    console.log(
      `     Converged 500 edits (${sqliteServer1.compactions.length} rolling compactions recorded).`,
    );

    console.log("[A4] Sending SIGKILL (kill -9) to SQLite paraph server and restarting...");
    alice.allowCrashSseDisconnect = true;
    bob.allowCrashSseDisconnect = true;
    try {
      await sqliteServer1.killHard();
      // Navigate away immediately so browsers do not reconnect to the dead port before restart.
      await Promise.all([alice.navigate("about:blank"), bob.navigate("about:blank")]);
    } finally {
      alice.allowCrashSseDisconnect = false;
      bob.allowCrashSseDisconnect = false;
    }

    const sqliteServer2 = await startParaphServer(sqliteUrl, "paraph-sqlite-2");
    console.log(`     Restarted SQLite server at ${sqliteServer2.baseUrl}`);

    await Promise.all([
      alice.navigate(`${sqliteServer2.baseUrl}/d/${encodeURIComponent(sqliteSlug)}?name=Alice&color=0&role=edit`),
      bob.navigate(`${sqliteServer2.baseUrl}/d/${encodeURIComponent(sqliteSlug)}?name=Bob&color=1&role=edit`),
    ]);
    await Promise.all([alice.waitForEditorLive(), bob.waitForEditorLive()]);

    const sqlitePostCrash = await assertConverged(
      alice,
      bob,
      "SQLite post-SIGKILL recovery",
      (snap) => snap.html === sqlitePreCrash.html,
    );
    assert(
      sqlitePostCrash.html === sqlitePreCrash.html &&
        JSON.stringify(sqlitePostCrash.json) === JSON.stringify(sqlitePreCrash.json),
      "SQLite post-crash state diverged from pre-crash state",
    );
    assertAll500TokensPresent(sqlitePostCrash.text, "zstdcompactionsentinel942");

    const sqliteColdLoad = await pollUntil("SQLite cold room load metric", () => {
      return sqliteServer2.roomLoads[0] ?? null;
    });
    const sqliteColdMs = (sqliteColdLoad.coldLoadUs / 1000).toFixed(2);
    console.log(
      `     SQLite cold room load: ${sqliteColdMs} ms (${sqliteColdLoad.coldLoadUs} us, compacted=${sqliteColdLoad.compacted}, tail_updates=${sqliteColdLoad.tailUpdates})`,
    );
    assert(
      sqliteColdLoad.compacted === true && sqliteColdLoad.tailUpdates === 0,
      `SQLite cold room load must load from compacted snapshot with 0 tail updates (compacted=${sqliteColdLoad.compacted}, tailUpdates=${sqliteColdLoad.tailUpdates})`,
    );
    assert(
      sqliteColdLoad.coldLoadUs < 10_000,
      `SQLite cold room load exceeded 10ms budget: ${sqliteColdMs} ms (${sqliteColdLoad.coldLoadUs} us)`,
    );

    console.log("[A5] Verifying FTS5 body-prose search, inline Rename, Soft-Trash & Restore...");
    await alice.navigate(`${sqliteServer2.baseUrl}/`);
    await searchOnDocsHome(alice, "zstdcompactionsentinel942");

    await pollUntil("FTS5 search matches body prose", async () => {
      return await alice.evaluate(`(() => {
        const rows = [...document.querySelectorAll('[data-testid="doc-row"]')];
        return rows.length === 1 && rows[0].textContent.includes("RFC-014: Persistence Verification");
      })()`);
    });

    // Clear search, inline rename on Docs Home, Trash, verify gone, open Trash tab, Restore.
    await searchOnDocsHome(alice, "");
    await pollUntil("doc row visible after clearing search", async () => {
      return await alice.evaluate(
        `Boolean(document.querySelector('[data-testid="doc-row"][data-doc-slug=${JSON.stringify(sqliteSlug)}]'))`,
      );
    });

    await alice.evaluate(`(() => {
      const btn = document.querySelector('[data-testid="doc-row"][data-doc-slug=${JSON.stringify(sqliteSlug)}] [data-testid="btn-doc-rename"]');
      btn.click();
      return true;
    })()`);

    await pollUntil("Docs Home inline rename input visible", async () => {
      return await alice.evaluate(
        `Boolean(document.querySelector('[data-testid="doc-rename-input"]'))`,
      );
    });

    await alice.evaluate(`(() => {
      const input = document.querySelector('[data-testid="doc-rename-input"]');
      input.focus();
      input.value = "RFC-014: Renamed on Home";
      input.dispatchEvent(new Event("input", { bubbles: true }));
      input.dispatchEvent(new KeyboardEvent("keydown", { key: "Enter", bubbles: true, cancelable: true }));
      return true;
    })()`);

    await pollUntil("Docs Home inline rename saved", async () => {
      return await alice.evaluate(`(() => {
        const row = document.querySelector('[data-testid="doc-row"][data-doc-slug=${JSON.stringify(sqliteSlug)}]');
        return Boolean(row && row.textContent && row.textContent.includes("RFC-014: Renamed on Home"));
      })()`);
    });

    // Soft-trash the document while Bob still has it open and verify live doc.trashed UI lock.
    const bobHtmlBeforeTrash = await bob.evaluate(`window.__PARAPH_TEST_HOOK__.getHtml()`);
    await alice.evaluate(`(() => {
      const btn = document.querySelector('[data-testid="doc-row"][data-doc-slug=${JSON.stringify(sqliteSlug)}] [data-testid="btn-doc-trash"]');
      btn.click();
      return true;
    })()`);

    await pollUntil("Bob live doc.trashed banner + full UI lock", async () => {
      return await bob.evaluate(`(() => {
        const banner = document.querySelector('[data-testid="doc-trashed-banner"]');
        const hook = window.__PARAPH_TEST_HOOK__;
        const btnBold = document.querySelector('[data-testid="btn-bold"]');
        const btnH1 = document.querySelector('[data-testid="btn-h1"]');
        const modeEdit = document.querySelector('[data-testid="mode-editing"]');
        const modeSuggest = document.querySelector('[data-testid="mode-suggesting"]');
        const modeView = document.querySelector('[data-testid="mode-viewing"]');
        return Boolean(
          banner &&
          banner.textContent &&
          banner.textContent.includes("Document moved to Trash") &&
          hook &&
          hook.isEditable() === false &&
          btnBold?.disabled === true &&
          btnH1?.disabled === true &&
          modeEdit?.disabled === true &&
          modeSuggest?.disabled === true &&
          modeView?.disabled === true
        );
      })()`);
    });

    await bob.evaluate(`(() => {
      const btnBold = document.querySelector('[data-testid="btn-bold"]');
      btnBold.click();
      return true;
    })()`);
    const bobHtmlAfterTrashClick = await bob.evaluate(`window.__PARAPH_TEST_HOOK__.getHtml()`);
    assert(
      bobHtmlAfterTrashClick === bobHtmlBeforeTrash,
      "clicking Bold in a trashed document must not mutate document content",
    );

    await pollUntil("trashed doc removed from All list", async () => {
      return await alice.evaluate(
        `!document.querySelector('[data-testid="doc-row"][data-doc-slug=${JSON.stringify(sqliteSlug)}]')`,
      );
    });

    // Confirm trashed doc is excluded from FTS search.
    await searchOnDocsHome(alice, "zstdcompactionsentinel942");
    await pollUntil("trashed doc excluded from FTS search", async () => {
      return await alice.evaluate(
        `Boolean(document.querySelector('[data-testid="docs-empty-state"]'))`,
      );
    });

    // Clear search, open Trash tab, and Restore.
    await searchOnDocsHome(alice, "");
    await alice.evaluate(`(() => {
      document.querySelector('[data-testid="filter-status-trash"]').click();
      return true;
    })()`);

    await pollUntil("trashed doc visible in Trash tab", async () => {
      return await alice.evaluate(`(() => {
        const row = document.querySelector('[data-testid="doc-row"][data-doc-slug=${JSON.stringify(sqliteSlug)}]');
        const btn = row?.querySelector('[data-testid="btn-doc-restore"]');
        return Boolean(row && btn);
      })()`);
    });

    await alice.evaluate(`(() => {
      const btn = document.querySelector('[data-testid="doc-row"][data-doc-slug=${JSON.stringify(sqliteSlug)}] [data-testid="btn-doc-restore"]');
      btn.click();
      return true;
    })()`);

    await pollUntil("restored doc leaves Trash tab", async () => {
      return await alice.evaluate(
        `!document.querySelector('[data-testid="doc-row"][data-doc-slug=${JSON.stringify(sqliteSlug)}]')`,
      );
    });

    await alice.evaluate(`(() => {
      document.querySelector('#space-all').click();
      return true;
    })()`);

    await pollUntil("restored doc reappears in All list", async () => {
      return await alice.evaluate(`(() => {
        const row = document.querySelector('[data-testid="doc-row"][data-doc-slug=${JSON.stringify(sqliteSlug)}]');
        return Boolean(row && row.textContent && row.textContent.includes("RFC-014: Renamed on Home"));
      })()`);
    });

    await Promise.all([alice.navigate("about:blank"), bob.navigate("about:blank")]);
    await sqliteServer2.stopGraceful();
    alice.assertZeroErrors();
    bob.assertZeroErrors();

    console.log("");
    console.log("=== Part B: Ephemeral PostgreSQL E2E ===");
    console.log("[B1] Starting ephemeral local PostgreSQL instance...");
    const { pgPort, pgUrl } = await startEphemeralPostgres();
    console.log(`     PostgreSQL ready on 127.0.0.1:${pgPort}`);

    const pgServer1 = await startParaphServer(pgUrl, "paraph-pg-1");
    console.log(`     Listening at ${pgServer1.baseUrl}`);

    console.log("[B2] Verifying PostgreSQL badge and creating doc...");
    await alice.navigate(`${pgServer1.baseUrl}/`);
    await pollUntil("PostgreSQL badge on Docs Home", async () => {
      return await alice.evaluate(`(() => {
        const badge = document.querySelector('[data-testid="db-backend-badge"]');
        return Boolean(badge && badge.textContent && badge.textContent.includes("PostgreSQL"));
      })()`);
    });

    await alice.evaluate(`(() => {
      document.querySelector('[data-testid="btn-new-doc"]').click();
      return true;
    })()`);

    const pgSlug = await pollUntil("navigation to /d/{pgSlug}", async () => {
      return await alice.evaluate(`(() => {
        const m = window.location.pathname.match(/^\\/d\\/([^/?#]+)$/);
        return m ? decodeURIComponent(m[1]) : null;
      })()`);
    });
    await alice.waitForEditorLive();
    await renameInlineInHeader(alice, "RFC-015: PostgreSQL Persistence");

    console.log("[B3] Executing 500 concurrent CRDT edits across Alice & Bob (PostgreSQL)...");
    await Promise.all([
      alice.navigate(`${pgServer1.baseUrl}/d/${encodeURIComponent(pgSlug)}?name=Alice&color=0&role=edit`),
      bob.navigate(`${pgServer1.baseUrl}/d/${encodeURIComponent(pgSlug)}?name=Bob&color=1&role=edit`),
    ]);
    await Promise.all([alice.waitForEditorLive(), bob.waitForEditorLive()]);

    const pgPreCrash = await runConcurrent500Edits(
      alice,
      bob,
      pgServer1,
      pgSlug,
      "pgcompactionsentinel731",
    );
    console.log(
      `     Converged 500 edits (${pgServer1.compactions.length} rolling compactions recorded).`,
    );

    console.log("[B4] Sending SIGKILL (kill -9) to PostgreSQL paraph server and restarting...");
    alice.allowCrashSseDisconnect = true;
    bob.allowCrashSseDisconnect = true;
    try {
      await pgServer1.killHard();
      await Promise.all([alice.navigate("about:blank"), bob.navigate("about:blank")]);
    } finally {
      alice.allowCrashSseDisconnect = false;
      bob.allowCrashSseDisconnect = false;
    }

    const pgServer2 = await startParaphServer(pgUrl, "paraph-pg-2");
    console.log(`     Restarted PostgreSQL server at ${pgServer2.baseUrl}`);

    await Promise.all([
      alice.navigate(`${pgServer2.baseUrl}/d/${encodeURIComponent(pgSlug)}?name=Alice&color=0&role=edit`),
      bob.navigate(`${pgServer2.baseUrl}/d/${encodeURIComponent(pgSlug)}?name=Bob&color=1&role=edit`),
    ]);
    await Promise.all([alice.waitForEditorLive(), bob.waitForEditorLive()]);

    const pgPostCrash = await assertConverged(
      alice,
      bob,
      "PostgreSQL post-SIGKILL recovery",
      (snap) => snap.html === pgPreCrash.html,
    );
    assert(
      pgPostCrash.html === pgPreCrash.html &&
        JSON.stringify(pgPostCrash.json) === JSON.stringify(pgPreCrash.json),
      "PostgreSQL post-crash state diverged from pre-crash state",
    );
    assertAll500TokensPresent(pgPostCrash.text, "pgcompactionsentinel731");

    const pgColdLoad = await pollUntil("PostgreSQL cold room load metric", () => {
      return pgServer2.roomLoads[0] ?? null;
    });
    const pgColdMs = (pgColdLoad.coldLoadUs / 1000).toFixed(2);
    console.log(
      `     PostgreSQL cold room load: ${pgColdMs} ms (${pgColdLoad.coldLoadUs} us, compacted=${pgColdLoad.compacted}, tail_updates=${pgColdLoad.tailUpdates})`,
    );
    assert(
      pgColdLoad.compacted === true && pgColdLoad.tailUpdates === 0,
      `PostgreSQL cold room load must load from compacted snapshot with 0 tail updates (compacted=${pgColdLoad.compacted}, tailUpdates=${pgColdLoad.tailUpdates})`,
    );
    assert(
      pgColdLoad.coldLoadUs < 10_000,
      `PostgreSQL cold room load exceeded 10ms budget: ${pgColdMs} ms (${pgColdLoad.coldLoadUs} us)`,
    );

    console.log("[B5] Verifying PostgreSQL prefix & full-token FTS body-prose search on Docs Home...");
    await alice.navigate(`${pgServer2.baseUrl}/`);
    await searchOnDocsHome(alice, "pgcompactionsent");

    await pollUntil("PostgreSQL prefix FTS matches body prose", async () => {
      return await alice.evaluate(`(() => {
        const rows = [...document.querySelectorAll('[data-testid="doc-row"]')];
        return rows.length === 1 && rows[0].textContent.includes("RFC-015: PostgreSQL Persistence");
      })()`);
    });

    await searchOnDocsHome(alice, "pgcompactionsentinel731");

    await pollUntil("PostgreSQL full-token FTS matches body prose", async () => {
      return await alice.evaluate(`(() => {
        const rows = [...document.querySelectorAll('[data-testid="doc-row"]')];
        return rows.length === 1 && rows[0].textContent.includes("RFC-015: PostgreSQL Persistence");
      })()`);
    });

    await Promise.all([alice.navigate("about:blank"), bob.navigate("about:blank")]);
    await pgServer2.stopGraceful();

    alice.assertZeroErrors();
    bob.assertZeroErrors();
    console.log("");
    console.log(
      `PASS: Milestone 2 E2E verified (SQLite cold load ${sqliteColdMs} ms, PostgreSQL cold load ${pgColdMs} ms, zero lost chars after kill -9, zero console/page errors).`,
    );
  } finally {
    alice.close();
    bob.close();
  }
}

try {
  await runVerification();
  cleanup();
  process.exit(0);
} catch (err) {
  console.error("FAIL:", err);
  cleanup();
  process.exit(1);
}
