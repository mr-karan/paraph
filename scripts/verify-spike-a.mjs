#!/usr/bin/env bun
import { setTimeout as sleep } from "node:timers/promises";
import { spawn } from "node:child_process";
import { mkdtempSync, rmSync } from "node:fs";
import { join, resolve } from "node:path";

const REPO_ROOT = resolve(import.meta.dirname, "..");
const PARAPH_BIN = join(REPO_ROOT, "target", "debug", "paraph");

// Use /tmp directly rather than nested nix-shell TMPDIR so Chromium's Unix domain
// SingletonSocket path stays well under the 108-byte sockaddr_un limit.
const scratchDir = mkdtempSync("/tmp/paraph-sa-");
const trackedChildren = new Set();
let cleanedUp = false;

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
    // Best-effort removal on exit.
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

async function pollUntil(label, fn, timeoutMs = 8000, intervalMs = 50) {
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

async function startParaphServer() {
  const serverProc = spawn(PARAPH_BIN, ["serve"], {
    cwd: REPO_ROOT,
    env: {
      ...process.env,
      PARAPH__SERVER__LISTEN: "127.0.0.1:0",
      PARAPH__DB__URL: `sqlite://${join(scratchDir, "paraph.db")}`,
      PARAPH__AUTH__DEV_OPEN_ACCESS: "true",
    },
    stdio: ["ignore", "pipe", "pipe"],
  });
  trackedChildren.add(serverProc);

  let listenAddr = null;
  let stdoutBuf = "";
  let stderrBuf = "";

  serverProc.stdout.setEncoding("utf8");
  serverProc.stderr.setEncoding("utf8");

  serverProc.stdout.on("data", (chunk) => {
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
        // Ignore non-JSON lines if any.
      }
    }
  });

  serverProc.stderr.on("data", (chunk) => {
    stderrBuf += chunk;
  });

  await pollUntil("paraph server listen_addr on stdout", () => {
    if (serverProc.exitCode !== null) {
      throw new Error(`paraph server exited early (${serverProc.exitCode}): ${stderrBuf}`);
    }
    return listenAddr;
  });

  const healthRes = await fetch(`http://${listenAddr}/api/v1/health`);
  assert(healthRes.status === 200, `expected health 200, got ${healthRes.status}`);
  return { serverProc, baseUrl: `http://${listenAddr}` };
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
            this.consoleErrors.push(`[Log.${entry.source}] ${entry.text}`);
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

async function launchChromiumBrowser(label, userDataDir, targetUrl) {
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
  await cdp.send("Page.navigate", { url: targetUrl });

  await pollUntil(
    `${label} editor live + hydrated + WASM ready`,
    async () => {
      return await cdp.evaluate(
        `(() => {
          const hook = window.__PARAPH_TEST_HOOK__;
          const pill = document.querySelector('[data-testid="connection-pill"]');
          const wasm = document.querySelector('[data-testid="wasm-status"]');
          return Boolean(
            hook &&
            hook.isHydrated() &&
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

  cdp.assertZeroErrors();
  return { proc, cdp };
}

async function getDocSnapshot(cdp) {
  return await cdp.evaluate(`(() => {
    const hook = window.__PARAPH_TEST_HOOK__;
    return {
      html: hook.getHtml(),
      json: hook.getJson(),
      peerId: hook.getPeerId(),
      status: hook.getConnectionStatus(),
    };
  })()`);
}

async function assertConverged(cdpA, cdpB, phaseName) {
  return await pollUntil(`CRDT convergence (${phaseName})`, async () => {
    const [snapA, snapB] = await Promise.all([getDocSnapshot(cdpA), getDocSnapshot(cdpB)]);
    if (snapA.html !== snapB.html) {
      return null;
    }
    if (JSON.stringify(snapA.json) !== JSON.stringify(snapB.json)) {
      return null;
    }
    return snapA;
  });
}

async function runVerification() {
  console.log("[1/7] Starting paraph server on ephemeral loopback port...");
  const { baseUrl } = await startParaphServer();
  console.log(`      Server listening at ${baseUrl}`);

  console.log("[2/7] Launching two headless Chromium instances over raw CDP...");
  const urlAlice = `${baseUrl}/d/spike?name=Alice&color=0&role=edit`;
  const urlBob = `${baseUrl}/d/spike?name=Bob&color=1&role=edit`;

  const [browserA, browserB] = await Promise.all([
    launchChromiumBrowser("BrowserA(Alice)", join(scratchDir, "profile-alice"), urlAlice),
    launchChromiumBrowser("BrowserB(Bob)", join(scratchDir, "profile-bob"), urlBob),
  ]);

  const { cdp: alice } = browserA;
  const { cdp: bob } = browserB;

  try {
    const [initA, initB] = await Promise.all([getDocSnapshot(alice), getDocSnapshot(bob)]);
    assert(initA.peerId !== initB.peerId, "each browser tab must have a unique CSPRNG PeerID");

    console.log("[3/7] Verifying live presence avatars and non-occluding remote cursors...");
    await Promise.all([
      alice.evaluate(`(() => {
        const ed = window.__PARAPH_TEST_HOOK__.editor;
        ed.commands.focus("start");
        return true;
      })()`),
      bob.evaluate(`(() => {
        const ed = window.__PARAPH_TEST_HOOK__.editor;
        ed.commands.focus("end");
        return true;
      })()`),
    ]);

    await pollUntil("mutual presence avatars and remote cursor flags", async () => {
      const [presA, presB] = await Promise.all([
        alice.evaluate(`(() => {
          const avatars = [...document.querySelectorAll('[data-testid="presence-cluster"] [data-user-name]')].map((el) => el.getAttribute('data-user-name'));
          const bobCursor = document.querySelector('.ProseMirror .remote-cursor[data-user="Bob"] .cursor-flag');
          return {
            avatars,
            remoteFlagText: bobCursor ? bobCursor.textContent : null,
          };
        })()`),
        bob.evaluate(`(() => {
          const avatars = [...document.querySelectorAll('[data-testid="presence-cluster"] [data-user-name]')].map((el) => el.getAttribute('data-user-name'));
          const aliceCursor = document.querySelector('.ProseMirror .remote-cursor[data-user="Alice"] .cursor-flag');
          return {
            avatars,
            remoteFlagText: aliceCursor ? aliceCursor.textContent : null,
          };
        })()`),
      ]);
      return (
        presA.avatars.includes("Alice") &&
        presA.avatars.includes("Bob") &&
        presA.remoteFlagText === "Bob" &&
        presB.avatars.includes("Bob") &&
        presB.avatars.includes("Alice") &&
        presB.remoteFlagText === "Alice"
      );
    });

    console.log("[4/7] Simultaneously editing headings, nested task lists, fenced code block, and GFM table...");
    await Promise.all([
      alice.evaluate(`(() => {
        const ed = window.__PARAPH_TEST_HOOK__.editor;
        ed.chain()
          .focus("start")
          .setHeading({ level: 1 })
          .insertContent("RFC-012: Storage & Sync Architecture")
          .enter()
          .setHeading({ level: 2 })
          .insertContent("Verification Checklist")
          .enter()
          .toggleTaskList()
          .insertContent("Validate Loro 1.18.0 sync")
          .splitListItem("taskItem")
          .sinkListItem("taskItem")
          .insertContent("Nested cursor stickiness check")
          .run();
        return true;
      })()`),
      bob.evaluate(`(() => {
        const ed = window.__PARAPH_TEST_HOOK__.editor;
        ed.chain()
          .focus("end")
          .insertContent([
            {
              type: "codeBlock",
              attrs: { language: "rust" },
              content: [{ type: "text", text: "pub fn verify_spike_a() -> bool { true }" }],
            },
            {
              type: "table",
              content: [
                {
                  type: "tableRow",
                  content: [
                    {
                      type: "tableHeader",
                      content: [{ type: "paragraph", content: [{ type: "text", text: "Subsystem" }] }],
                    },
                    {
                      type: "tableHeader",
                      content: [{ type: "paragraph", content: [{ type: "text", text: "Choice" }] }],
                    },
                  ],
                },
                {
                  type: "tableRow",
                  content: [
                    {
                      type: "tableCell",
                      content: [{ type: "paragraph", content: [{ type: "text", text: "CRDT" }] }],
                    },
                    {
                      type: "tableCell",
                      content: [{ type: "paragraph", content: [{ type: "text", text: "Loro 1.18.0" }] }],
                    },
                  ],
                },
              ],
            },
          ])
          .run();
        return true;
      })()`),
    ]);

    let converged = await assertConverged(alice, bob, "concurrent GFM structure creation");

    // Cross-edit each other's blocks concurrently: Alice checks the nested task item & edits Bob's table cell; Bob edits Alice's heading.
    await Promise.all([
      alice.evaluate(`(() => {
        const ed = window.__PARAPH_TEST_HOOK__.editor;
        const checkbox = document.querySelectorAll('.ProseMirror ul[data-type="taskList"] input[type="checkbox"]')[1];
        if (checkbox) {
          checkbox.click();
        }
        let targetPos = null;
        ed.state.doc.descendants((node, pos) => {
          if (node.isText && node.text === "Loro 1.18.0") {
            targetPos = pos + node.text.length;
          }
        });
        if (targetPos !== null) {
          ed.chain().focus(targetPos).insertContent(" + WASM").run();
        }
        return true;
      })()`),
      bob.evaluate(`(() => {
        const ed = window.__PARAPH_TEST_HOOK__.editor;
        let h1End = null;
        ed.state.doc.descendants((node, pos) => {
          if (node.type.name === "heading" && node.attrs.level === 1) {
            h1End = pos + node.nodeSize - 1;
          }
        });
        if (h1End !== null) {
          ed.chain().focus(h1End).insertContent(" (v1)").run();
        }
        return true;
      })()`),
    ]);

    converged = await assertConverged(alice, bob, "concurrent cross-block GFM edits");
    assert(converged.html.includes("<h1"), "missing <h1> in converged HTML");
    assert(converged.html.includes("RFC-012: Storage &amp; Sync Architecture (v1)"), "missing merged H1 text");
    assert(converged.html.includes("<h2"), "missing <h2> in converged HTML");
    assert(
      (converged.html.match(/data-type="taskList"/g) ?? []).length >= 2,
      "expected nested taskList in converged HTML",
    );
    assert(
      converged.html.includes('data-checked="true"'),
      `expected checked nested taskItem (data-checked="true") in converged HTML, got: ${converged.html}`,
    );
    assert(
      JSON.stringify(converged.json).includes('"checked":true'),
      "expected checked taskItem in converged JSON",
    );
    assert(converged.html.includes("<pre><code"), "missing fenced codeBlock in converged HTML");
    assert(converged.html.includes("<table"), "missing GFM table in converged HTML");
    assert(converged.html.includes("Loro 1.18.0 + WASM"), "missing cross-edited table cell text");

    console.log("[5/7] Verifying offline toggle, concurrent partitioned edits, and reconnect reconciliation...");
    await bob.evaluate(`(() => {
      document.querySelector('[data-testid="toggle-offline"]').click();
      return true;
    })()`);

    await pollUntil("Bob offline status + disconnect presence cleanup on Alice", async () => {
      const [bobStatus, aliceHasBobCursor] = await Promise.all([
        bob.evaluate(`document.querySelector('[data-testid="connection-pill"]')?.textContent?.trim()`),
        alice.evaluate(`Boolean(document.querySelector('.ProseMirror .remote-cursor[data-user="Bob"]'))`),
      ]);
      return bobStatus === "Offline · keep this tab open" && !aliceHasBobCursor;
    });

    await Promise.all([
      alice.evaluate(`(() => {
        const ed = window.__PARAPH_TEST_HOOK__.editor;
        const endPos = ed.state.doc.content.size;
        ed.chain()
          .insertContentAt(endPos, {
            type: "paragraph",
            content: [{ type: "text", text: "Alice online edit while partitioned." }],
          })
          .run();
        return true;
      })()`),
      bob.evaluate(`(() => {
        const ed = window.__PARAPH_TEST_HOOK__.editor;
        const endPos = ed.state.doc.content.size;
        ed.chain()
          .insertContentAt(endPos, {
            type: "paragraph",
            content: [{ type: "text", text: "Bob offline edit buffered locally." }],
          })
          .run();
        return true;
      })()`),
    ]);

    const midPartitionAlice = await getDocSnapshot(alice);
    assert(
      !midPartitionAlice.html.includes("Bob offline edit buffered locally."),
      "offline edit leaked before reconnect",
    );

    // Toggle Bob back online.
    await bob.evaluate(`(() => {
      document.querySelector('[data-testid="toggle-offline"]').click();
      return true;
    })()`);

    await pollUntil("Bob reconnected Live pill", async () => {
      const status = await bob.evaluate(
        `document.querySelector('[data-testid="connection-pill"]')?.textContent?.trim()`,
      );
      return status === "Live";
    });

    converged = await assertConverged(alice, bob, "post-offline reconnect");
    assert(
      converged.html.includes("Alice online edit while partitioned."),
      "missing Alice online edit after reconnect",
    );
    assert(
      converged.html.includes("Bob offline edit buffered locally."),
      "missing Bob offline edit after reconnect",
    );

    console.log("[6/7] Verifying per-peer collaborative Undo (Mod-Z) in shared paragraph...");
    await alice.evaluate(`(() => {
      const ed = window.__PARAPH_TEST_HOOK__.editor;
      const endPos = ed.state.doc.content.size;
      ed.chain()
        .insertContentAt(endPos, {
          type: "paragraph",
          content: [{ type: "text", text: "UndoBase:" }],
        })
        .run();
      return true;
    })()`);

    await assertConverged(alice, bob, "shared UndoBase paragraph");
    // Seal UndoBase undo group (> 500ms mergeInterval) so Alice's next edit is its own undo item.
    await sleep(650);

    await alice.evaluate(`(() => {
      const ed = window.__PARAPH_TEST_HOOK__.editor;
      let target = null;
      ed.state.doc.descendants((node, pos) => {
        if (node.isText && node.text?.startsWith("UndoBase:")) {
          target = pos + node.text.length;
        }
      });
      ed.chain().focus(target).insertContent(" [ALICE_TYPED]").run();
      return true;
    })()`);

    await assertConverged(alice, bob, "Alice typed in shared paragraph");

    await bob.evaluate(`(() => {
      const ed = window.__PARAPH_TEST_HOOK__.editor;
      let target = null;
      ed.state.doc.descendants((node, pos) => {
        if (node.isText && node.text?.includes("UndoBase: [ALICE_TYPED]")) {
          target = pos + node.text.length;
        }
      });
      ed.chain().focus(target).insertContent(" [BOB_TYPED]").run();
      return true;
    })()`);

    const beforeUndo = await assertConverged(alice, bob, "Bob typed in shared paragraph");
    assert(
      beforeUndo.html.includes("UndoBase: [ALICE_TYPED] [BOB_TYPED]"),
      `expected combined shared paragraph before undo, got: ${beforeUndo.html}`,
    );

    await sleep(650);

    // Focus Alice's editor and dispatch Mod-Z (Ctrl+Z on Linux headless Chromium) via CDP Input.dispatchKeyEvent!
    await alice.evaluate(`(() => {
      window.__PARAPH_TEST_HOOK__.editor.commands.focus();
      return true;
    })()`);
    await alice.send("Input.dispatchKeyEvent", {
      type: "rawKeyDown",
      modifiers: 2, // Ctrl
      windowsVirtualKeyCode: 90,
      code: "KeyZ",
      key: "z",
    });
    await alice.send("Input.dispatchKeyEvent", {
      type: "keyUp",
      modifiers: 2,
      windowsVirtualKeyCode: 90,
      code: "KeyZ",
      key: "z",
    });

    const afterUndo = await pollUntil("collaborative Undo convergence", async () => {
      const [snapA, snapB] = await Promise.all([getDocSnapshot(alice), getDocSnapshot(bob)]);
      if (snapA.html !== snapB.html) {
        return null;
      }
      if (JSON.stringify(snapA.json) !== JSON.stringify(snapB.json)) {
        return null;
      }
      if (snapA.html.includes("[ALICE_TYPED]")) {
        return null;
      }
      if (!snapA.html.includes("UndoBase:") || !snapA.html.includes("[BOB_TYPED]")) {
        return null;
      }
      return snapA;
    });

    assert(!afterUndo.html.includes("[ALICE_TYPED]"), "Alice's undone text must be removed");
    assert(afterUndo.html.includes("UndoBase:"), "shared base text must survive Alice undo");
    assert(afterUndo.html.includes("[BOB_TYPED]"), "Bob's concurrent edit must survive Alice undo");

    console.log("[7/7] Verifying View-role client connects cleanly without ERR_READ_ONLY and enforces read-only UI...");
    const urlViewer = `${baseUrl}/d/spike?name=Viewer&color=3&role=view`;
    const browserViewer = await launchChromiumBrowser(
      "BrowserC(Viewer)",
      join(scratchDir, "profile-viewer"),
      urlViewer,
    );
    const { cdp: viewer } = browserViewer;
    try {
      await pollUntil("Viewer hydrated convergence", async () => {
        const snapV = await getDocSnapshot(viewer);
        return snapV.html === afterUndo.html && JSON.stringify(snapV.json) === JSON.stringify(afterUndo.json);
      });

      const viewerState = await viewer.evaluate(`(() => {
        const hook = window.__PARAPH_TEST_HOOK__;
        const canvas = document.querySelector('[data-testid="editor-canvas"]');
        const modeEditing = document.querySelector('[data-testid="mode-editing"]');
        const modeSuggesting = document.querySelector('[data-testid="mode-suggesting"]');
        const btnBold = document.querySelector('[data-testid="btn-bold"]');
        const btnH1 = document.querySelector('[data-testid="btn-h1"]');
        const btnUndo = document.querySelector('[data-testid="btn-undo"]');
        return {
          role: hook.getRole(),
          mode: hook.getMode(),
          editable: hook.isEditable(),
          syncError: hook.getSyncError(),
          viewingCleanClass: canvas?.classList.contains("viewing-clean") ?? false,
          editingDisabled: Boolean(modeEditing?.disabled),
          suggestingDisabled: Boolean(modeSuggesting?.disabled),
          boldDisabled: Boolean(btnBold?.disabled),
          h1Disabled: Boolean(btnH1?.disabled),
          undoDisabled: Boolean(btnUndo?.disabled),
          undoReturned: hook.triggerUndo(),
        };
      })()`);

      assert(viewerState.role === "view", `expected viewer role 'view', got ${viewerState.role}`);
      assert(viewerState.mode === "viewing", `expected viewer mode 'viewing', got ${viewerState.mode}`);
      assert(viewerState.editable === false, "viewer editor must not be editable");
      assert(
        viewerState.syncError === null,
        `View client triggered unexpected syncError on connect: ${JSON.stringify(viewerState.syncError)}`,
      );
      assert(viewerState.viewingCleanClass, "viewer canvas must have .viewing-clean class");
      assert(viewerState.editingDisabled, "Editing button must be disabled for View role");
      assert(viewerState.suggestingDisabled, "Suggesting button must be disabled for View role");
      assert(viewerState.boldDisabled && viewerState.h1Disabled && viewerState.undoDisabled, "mutating toolbar controls must be disabled in Viewing mode");
      assert(viewerState.undoReturned === false, "undo command must return false when not editable");
      viewer.assertZeroErrors();
    } finally {
      viewer.close();
    }

    alice.assertZeroErrors();
    bob.assertZeroErrors();
    console.log("PASS: Spike A end-to-end verification succeeded with zero console/page errors.");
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
