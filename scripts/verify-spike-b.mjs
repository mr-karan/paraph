#!/usr/bin/env bun
import { spawn } from "node:child_process";
import { mkdtempSync, rmSync } from "node:fs";
import { join, resolve } from "node:path";
import { LoroDoc, LoroList, LoroMap, LoroText } from "../web/node_modules/loro-crdt/nodejs/index.js";

const REPO_ROOT = resolve(import.meta.dir, "..");
const PARAPH_BIN = join(REPO_ROOT, "target", "debug", "paraph");

const MSG_SYNC = 0x00;
const MSG_AUTH_STATUS = 0x02;
const SYNC_STEP_1 = 0x00;
const SYNC_STEP_2 = 0x01;
const SYNC_UPDATE = 0x02;

// Use /tmp directly so Chromium's SingletonSocket stays under the 108-byte sockaddr_un limit.
const scratchDir = mkdtempSync("/tmp/paraph-sb-");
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
    await Bun.sleep(intervalMs);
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
  return { serverProc, listenAddr, baseUrl: `http://${listenAddr}` };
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

  async typeText(text) {
    await this.send("Input.insertText", { text });
  }

  async pressKey(key, code, windowsVirtualKeyCode) {
    await this.send("Input.dispatchKeyEvent", {
      type: "rawKeyDown",
      key,
      code,
      windowsVirtualKeyCode,
    });
    await this.send("Input.dispatchKeyEvent", {
      type: "keyUp",
      key,
      code,
      windowsVirtualKeyCode,
    });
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

  cdp.assertZeroErrors();
  return { proc, cdp };
}

async function getDocSnapshot(cdp) {
  return await cdp.evaluate(`(() => {
    const hook = window.__PARAPH_TEST_HOOK__;
    return {
      html: hook.getHtml(),
      json: hook.getJson(),
      role: hook.getRole(),
      mode: hook.getMode(),
      actorKey: hook.getActorKey(),
      openSuggestions: hook.getOpenSuggestionCount(),
    };
  })()`);
}

async function assertConverged(cdpA, cdpB, phaseName, predicate = null) {
  return await pollUntil(`CRDT convergence (${phaseName})`, async () => {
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
  });
}

async function selectSubstringInFirstParagraph(cdp, needle, collapseTo = null) {
  const found = await cdp.evaluate(`(() => {
    const ed = window.__PARAPH_TEST_HOOK__.editor;
    const target = ${JSON.stringify(needle)};
    let matchFrom = null;
    let matchTo = null;
    ed.state.doc.descendants((node, pos) => {
      if (matchFrom !== null || !node.isTextblock) {
        return;
      }
      const full = node.textContent;
      const idx = full.indexOf(target);
      if (idx !== -1) {
        matchFrom = pos + 1 + idx;
        matchTo = matchFrom + target.length;
      }
    });
    if (matchFrom === null || matchTo === null) {
      return null;
    }
    const sel = ${JSON.stringify(collapseTo)} === "start"
      ? { from: matchFrom, to: matchFrom }
      : ${JSON.stringify(collapseTo)} === "end"
        ? { from: matchTo, to: matchTo }
        : { from: matchFrom, to: matchTo };
    ed.view.focus();
    ed.chain().setTextSelection(sel).run();
    return sel;
  })()`);
  assert(found !== null, `could not locate substring ${JSON.stringify(needle)} in document`);
  return found;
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

function configureClientStyles(doc) {
  doc.configTextStyle({
    bold: { expand: "after" },
    italic: { expand: "after" },
    strike: { expand: "after" },
    code: { expand: "none" },
    link: { expand: "none" },
    suggestionInsert: { expand: "none" },
    suggestionDelete: { expand: "none" },
    suggestionFormat: { expand: "none" },
  });
  doc.configDefaultTextStyle({ expand: "none" });
}

async function injectForgedSuggestAttack(wsUrl, attackName, buildForgedUpdate) {
  return await new Promise((resolvePromise, rejectPromise) => {
    const doc = new LoroDoc();
    configureClientStyles(doc);

    let auth = null;
    let synced = false;
    let sentAttack = false;
    let settled = false;

    const timer = setTimeout(() => {
      if (!settled) {
        settled = true;
        try {
          ws.close();
        } catch {
          // Ignore.
        }
        rejectPromise(new Error(`Timed out waiting for Close(4403) on attack: ${attackName}`));
      }
    }, 6000);

    const ws = new WebSocket(wsUrl);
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
        auth = JSON.parse(new TextDecoder().decode(bytes.subarray(2)));
      } else if (bytes[0] === MSG_SYNC && bytes[1] === SYNC_STEP_2) {
        doc.import(bytes.subarray(10));
        synced = true;
      }
      if (auth && synced && !sentAttack) {
        sentAttack = true;
        try {
          const forgedBytes = buildForgedUpdate(doc, auth);
          ws.send(encodeSyncUpdate(forgedBytes));
        } catch (err) {
          clearTimeout(timer);
          settled = true;
          ws.close();
          rejectPromise(err);
        }
      }
    });

    ws.addEventListener("close", (ev) => {
      clearTimeout(timer);
      if (settled) {
        return;
      }
      settled = true;
      if (ev.code === 4403) {
        resolvePromise(ev.code);
      } else {
        rejectPromise(
          new Error(
            `Attack '${attackName}' expected WebSocket Close(4403), got Close(${ev.code}, ${JSON.stringify(ev.reason)})`,
          ),
        );
      }
    });

    ws.addEventListener("error", (ev) => {
      if (!settled) {
        clearTimeout(timer);
        settled = true;
        rejectPromise(new Error(`WebSocket error on attack '${attackName}': ${String(ev)}`));
      }
    });
  });
}

async function runVerification() {
  console.log("[1/8] Starting paraph server on ephemeral loopback port...");
  const { listenAddr, baseUrl } = await startParaphServer();
  console.log(`      Server listening at ${baseUrl}`);

  console.log("[2/8] Launching Alice (role=edit) and Bob (role=suggest) on /d/spike-b...");
  const urlAlice = `${baseUrl}/d/spike-b?name=Alice&color=0&role=edit`;
  const urlBob = `${baseUrl}/d/spike-b?name=Bob&color=1&role=suggest`;

  const [browserA, browserB] = await Promise.all([
    launchChromiumBrowser("BrowserA(Alice)", join(scratchDir, "profile-alice"), urlAlice),
    launchChromiumBrowser("BrowserB(Bob)", join(scratchDir, "profile-bob"), urlBob),
  ]);

  const { cdp: alice } = browserA;
  const { cdp: bob } = browserB;

  try {
    // Verify Bob's Suggest-role UI gating.
    const bobGate = await bob.evaluate(`(() => {
      const hook = window.__PARAPH_TEST_HOOK__;
      const editingBtn = document.querySelector('[data-testid="mode-editing"]');
      const suggestingBtn = document.querySelector('[data-testid="mode-suggesting"]');
      return {
        role: hook.getRole(),
        mode: hook.getMode(),
        editable: hook.isEditable(),
        editingDisabled: Boolean(editingBtn?.disabled),
        suggestingDisabled: Boolean(suggestingBtn?.disabled),
      };
    })()`);
    assert(bobGate.role === "suggest", `expected Bob role 'suggest', got ${bobGate.role}`);
    assert(bobGate.mode === "suggesting", `expected Bob mode 'suggesting', got ${bobGate.mode}`);
    assert(bobGate.editable === true, "Bob must be editable in suggesting mode");
    assert(bobGate.editingDisabled === true, "Bob's Editing mode button must be disabled");
    assert(bobGate.suggestingDisabled === false, "Bob's Suggesting mode button must be enabled");

    console.log("[3/8] Alice writes baseline prose + one Alice suggestion, confirming convergence...");
    await alice.evaluate(`(() => {
      const ed = window.__PARAPH_TEST_HOOK__.editor;
      ed.chain()
        .focus("start")
        .insertContent("We will standardize on Postgres 14 for all primary homelab deployments.")
        .run();
      return true;
    })()`);
    await assertConverged(alice, bob, "Alice baseline prose");

    // Alice switches briefly to Suggesting mode and adds " (RFC)" so we can also test
    // forged unmark of Alice's suggestion later, then returns to Editing mode.
    await alice.evaluate(`(() => {
      document.querySelector('[data-testid="mode-suggesting"]').click();
      return true;
    })()`);
    await selectSubstringInFirstParagraph(alice, "deployments.", "end");
    await alice.typeText(" (RFC)");
    await alice.evaluate(`(() => {
      document.querySelector('[data-testid="mode-editing"]').click();
      return true;
    })()`);

    const afterAliceSug = await assertConverged(alice, bob, "Alice baseline + Alice suggestion");
    assert(
      afterAliceSug.html.includes("sug-ins") && afterAliceSug.html.includes("(RFC)"),
      `expected Alice's suggestionInsert in converged HTML, got: ${afterAliceSug.html}`,
    );

    const aliceInfo = await getDocSnapshot(alice);
    const aliceSugId = await alice.evaluate(`(() => {
      const el = document.querySelector('.ProseMirror .sug-ins');
      return el?.getAttribute('data-suggestion-insert') ?? null;
    })()`);
    assert(typeof aliceSugId === "string" && aliceSugId.length > 0, "missing Alice sug_id");

    console.log("[4/8] Bob types insertion, performs atomic replace 14->16, and deletes 'primary ' via real browser inputs...");
    // 4a. Type insertion "soon " before "deployments."
    await selectSubstringInFirstParagraph(bob, "deployments.", "start");
    await bob.typeText("soon ");
    let converged = await assertConverged(
      alice,
      bob,
      "Bob typed insertion 'soon '",
      (snap) => snap.html.includes("soon "),
    );
    assert(
      converged.html.includes("sug-ins") && converged.html.includes("soon "),
      `expected Bob's .sug-ins 'soon ' on both browsers, got: ${converged.html}`,
    );

    // 4b. Select "14" and type "16" -> atomic replacement sharing one sug_id!
    await selectSubstringInFirstParagraph(bob, "14");
    await bob.typeText("16");
    converged = await assertConverged(
      alice,
      bob,
      "Bob atomic replacement 14 -> 16",
      (snap) => snap.html.includes("sug-del") && snap.html.includes("16"),
    );
    const replacementCheck = await alice.evaluate(`(() => {
      const spanText = (el) => {
        const clone = el.cloneNode(true);
        clone.querySelectorAll('.remote-cursor').forEach((c) => c.remove());
        return clone.textContent ?? "";
      };
      const del = [...document.querySelectorAll('.ProseMirror .sug-del')].find((el) => spanText(el) === "14");
      const ins = [...document.querySelectorAll('.ProseMirror .sug-ins')].find((el) => spanText(el) === "16");
      return {
        delId: del?.getAttribute('data-suggestion-delete') ?? null,
        insId: ins?.getAttribute('data-suggestion-insert') ?? null,
      };
    })()`);
    assert(
      replacementCheck.delId !== null && replacementCheck.delId === replacementCheck.insId,
      `expected atomic replacement 14->16 to share one sug_id, got: ${JSON.stringify(replacementCheck)}`,
    );

    // 4c. Select "primary " and press Backspace -> stays inline as .sug-del!
    await selectSubstringInFirstParagraph(bob, "primary ");
    await bob.pressKey("Backspace", "Backspace", 8);
    converged = await assertConverged(
      alice,
      bob,
      "Bob deleted 'primary ' as suggestionDelete",
      (snap) => snap.html.includes('sug-del') && snap.html.includes("primary "),
    );
    const delPrimaryOk = await alice.evaluate(`(() => {
      const spanText = (el) => {
        const clone = el.cloneNode(true);
        clone.querySelectorAll('.remote-cursor').forEach((c) => c.remove());
        return clone.textContent ?? "";
      };
      return [...document.querySelectorAll('.ProseMirror .sug-del')].some((el) => spanText(el) === "primary ");
    })()`);
    assert(delPrimaryOk, `expected 'primary ' to remain inline as .sug-del, got: ${converged.html}`);

    console.log("[5/8] Bob backspaces part of own insertion in place (zero nested .sug-del) and clicks Bold toolbar button...");
    // 5a. Place caret at end of Bob's "soon " insertion and press Backspace twice -> "soo" with zero nested .sug-del.
    await selectSubstringInFirstParagraph(bob, "soon ", "end");
    await bob.pressKey("Backspace", "Backspace", 8);
    await bob.pressKey("Backspace", "Backspace", 8);
    converged = await assertConverged(
      alice,
      bob,
      "Bob backspaced own insertion in place",
      (snap) => !snap.html.includes("soon ") && snap.html.includes("soo"),
    );
    const ownBackspaceCheck = await alice.evaluate(`(() => {
      const spanText = (el) => {
        const clone = el.cloneNode(true);
        clone.querySelectorAll('.remote-cursor').forEach((c) => c.remove());
        return clone.textContent ?? "";
      };
      const insTexts = [...document.querySelectorAll('.ProseMirror .sug-ins')].map((el) => spanText(el));
      const delTexts = [...document.querySelectorAll('.ProseMirror .sug-del')].map((el) => spanText(el));
      return { insTexts, delTexts };
    })()`);
    assert(
      ownBackspaceCheck.insTexts.includes("soo"),
      `expected Bob's own insertion edited in place to 'soo', got: ${JSON.stringify(ownBackspaceCheck)}`,
    );
    assert(
      !ownBackspaceCheck.delTexts.some((t) => t.includes("n") || t === " "),
      `own-insertion backspace must not create nested .sug-del, got: ${JSON.stringify(ownBackspaceCheck)}`,
    );

    // 5b. Select "Postgres" and click Bold toolbar button -> .sug-fmt converges on both!
    await selectSubstringInFirstParagraph(bob, "Postgres");
    await bob.evaluate(`(() => {
      document.querySelector('[data-testid="btn-bold"]').click();
      return true;
    })()`);
    converged = await assertConverged(
      alice,
      bob,
      "Bob toolbar Bold suggestionFormat",
      (snap) => snap.html.includes("sug-fmt"),
    );
    const fmtCheck = await alice.evaluate(`(() => {
      const spanText = (el) => {
        const clone = el.cloneNode(true);
        clone.querySelectorAll('.remote-cursor').forEach((c) => c.remove());
        return clone.textContent ?? "";
      };
      const el = [...document.querySelectorAll('.ProseMirror .sug-fmt')].find((n) => spanText(n) === "Postgres");
      const allSug = [...document.querySelectorAll('.ProseMirror .sug-span')];
      const hasRawIdAttr = allSug.some((n) => n.hasAttribute('id'));
      const hasObjObjAttr = allSug.some((n) =>
        [...n.attributes].some((a) => a.value.includes('[object Object]')),
      );
      return {
        found: Boolean(el),
        markType: el?.getAttribute('data-mark-type') ?? null,
        hasRawIdAttr,
        hasObjObjAttr,
      };
    })()`);
    assert(fmtCheck.found, `expected .sug-fmt on 'Postgres', got HTML: ${converged.html}`);
    assert(fmtCheck.markType === "bold", `expected data-mark-type="bold", got: ${JSON.stringify(fmtCheck)}`);
    assert(!fmtCheck.hasRawIdAttr, "suggestion mark spans must not emit raw HTML id attributes");
    assert(!fmtCheck.hasObjObjAttr, "suggestion mark spans must not emit [object Object] HTML attributes");

    // 5c. Major #1 + #2 + #3 E2E checks:
    // - Alice creates a brand-new empty paragraph (via Enter), and Bob (Suggesting) types inside it -> .sug-ins converges!
    // - Alice inserts a table (with empty cells) and a codeBlock; Bob types inside an empty table cell -> .sug-ins converges!
    // - Bob presses Ctrl+Z (Mod-Z) in Suggesting mode -> blocked cleanly (no raw undo, no 4403)!
    // - Bob selects text inside the codeBlock and clicks Bold (and Mod-B) -> disabled/skipped with zero errors!
    console.log("      Verifying empty paragraph/table cell Suggest typing, Mod-Z block, and codeBlock Bold safety...");
    await alice.evaluate(`(() => {
      const ed = window.__PARAPH_TEST_HOOK__.editor;
      const endPos = ed.state.doc.content.size;
      ed.chain().focus().setTextSelection(endPos).run();
      return true;
    })()`);
    await alice.pressKey("Enter", "Enter", 13);
    await assertConverged(alice, bob, "Alice created empty paragraph via Enter", (snap) =>
      Array.isArray(snap.json?.content) && snap.json.content.length >= 2,
    );

    // Bob places caret inside the brand-new empty second paragraph and types.
    const emptyParaPos = await bob.evaluate(`(() => {
      const ed = window.__PARAPH_TEST_HOOK__.editor;
      let targetPos = null;
      ed.state.doc.descendants((node, pos) => {
        if (targetPos !== null) return false;
        if (node.type.name === "paragraph" && node.content.size === 0) {
          targetPos = pos + 1;
          return false;
        }
      });
      if (targetPos === null) return null;
      ed.view.focus();
      ed.chain().setTextSelection({ from: targetPos, to: targetPos }).run();
      return targetPos;
    })()`);
    assert(emptyParaPos !== null, "could not find brand-new empty paragraph created via Enter");
    await bob.typeText("Fresh empty para");
    const afterEmptyPara = await assertConverged(
      alice,
      bob,
      "Bob typed into brand-new empty paragraph",
      (snap) => snap.html.includes("Fresh empty para"),
    );
    assert(
      afterEmptyPara.html.includes("sug-ins") && afterEmptyPara.html.includes("Fresh empty para"),
      `expected .sug-ins in empty paragraph, got: ${afterEmptyPara.html}`,
    );

    // Alice appends a table with empty cells and a codeBlock.
    await alice.evaluate(`(() => {
      const ed = window.__PARAPH_TEST_HOOK__.editor;
      const endPos = ed.state.doc.content.size;
      ed.chain()
        .focus()
        .insertContentAt(endPos, [
          {
            type: "table",
            content: [
              {
                type: "tableRow",
                content: [
                  { type: "tableHeader", content: [{ type: "paragraph", content: [{ type: "text", text: "Key" }] }] },
                  { type: "tableHeader", content: [{ type: "paragraph", content: [{ type: "text", text: "Val" }] }] },
                ],
              },
              {
                type: "tableRow",
                content: [
                  { type: "tableCell", content: [{ type: "paragraph" }] },
                  { type: "tableCell", content: [{ type: "paragraph" }] },
                ],
              },
            ],
          },
          {
            type: "codeBlock",
            attrs: { language: "rust" },
            content: [{ type: "text", text: "let port = 8080;" }],
          },
        ])
        .run();
      return true;
    })()`);
    await assertConverged(alice, bob, "Alice table + codeBlock", (snap) =>
      snap.html.includes("let port = 8080;"),
    );

    // Bob places caret inside an empty tableCell paragraph and types.
    const emptyCellPos = await bob.evaluate(`(() => {
      const ed = window.__PARAPH_TEST_HOOK__.editor;
      let targetPos = null;
      ed.state.doc.descendants((node, pos) => {
        if (targetPos !== null) return false;
        if (node.type.name === "tableCell") {
          node.forEach((child, offset) => {
            if (targetPos === null && child.type.name === "paragraph" && child.content.size === 0) {
              targetPos = pos + 1 + offset + 1;
            }
          });
          return false;
        }
      });
      if (targetPos === null) return null;
      ed.view.focus();
      ed.chain().setTextSelection({ from: targetPos, to: targetPos }).run();
      return targetPos;
    })()`);
    assert(emptyCellPos !== null, "could not find empty tableCell paragraph");
    await bob.typeText("Cell suggestion");
    const afterEmptyCell = await assertConverged(
      alice,
      bob,
      "Bob typed into empty tableCell",
      (snap) => snap.html.includes("Cell suggestion"),
    );
    assert(
      afterEmptyCell.html.includes("sug-ins") && afterEmptyCell.html.includes("Cell suggestion"),
      `expected .sug-ins in empty tableCell, got: ${afterEmptyCell.html}`,
    );

    // Verify Mod-Z (Ctrl+Z) in Suggesting mode is blocked cleanly and undo/redo buttons are disabled.
    const undoBtnState = await bob.evaluate(`(() => ({
      undoDisabled: Boolean(document.querySelector('[data-testid="btn-undo"]')?.disabled),
      redoDisabled: Boolean(document.querySelector('[data-testid="btn-redo"]')?.disabled),
    }))()`);
    assert(
      undoBtnState.undoDisabled && undoBtnState.redoDisabled,
      `expected Undo/Redo disabled in Suggesting mode, got: ${JSON.stringify(undoBtnState)}`,
    );
    const beforeCtrlZ = await getDocSnapshot(bob);
    await bob.send("Input.dispatchKeyEvent", {
      type: "rawKeyDown",
      key: "z",
      code: "KeyZ",
      windowsVirtualKeyCode: 90,
      modifiers: 2, // Control
    });
    await bob.send("Input.dispatchKeyEvent", {
      type: "keyUp",
      key: "z",
      code: "KeyZ",
      windowsVirtualKeyCode: 90,
      modifiers: 2,
    });
    await Bun.sleep(150);
    const afterCtrlZ = await getDocSnapshot(bob);
    assert(
      afterCtrlZ.html === beforeCtrlZ.html,
      "Ctrl+Z in Suggesting mode must not emit raw mutations",
    );
    const bobStatusAfterUndo = await bob.evaluate(
      `window.__PARAPH_TEST_HOOK__.getConnectionStatus()`,
    );
    assert(
      bobStatusAfterUndo === "connected",
      `Ctrl+Z in Suggesting mode must not disconnect Bob, got ${bobStatusAfterUndo}`,
    );

    // Select "port" inside the codeBlock in Suggesting mode: Bold button must be disabled,
    // and pressing Mod-B produces zero console/page errors and does not alter the codeBlock.
    await selectSubstringInFirstParagraph(bob, "port");
    const cbBoldState = await bob.evaluate(`(() => {
      const btn = document.querySelector('[data-testid="btn-bold"]');
      btn?.click();
      return { boldDisabled: Boolean(btn?.disabled) };
    })()`);
    assert(cbBoldState.boldDisabled, "Bold button must be disabled inside codeBlock in Suggesting mode");
    await bob.send("Input.dispatchKeyEvent", {
      type: "rawKeyDown",
      key: "b",
      code: "KeyB",
      windowsVirtualKeyCode: 66,
      modifiers: 2,
    });
    await bob.send("Input.dispatchKeyEvent", {
      type: "keyUp",
      key: "b",
      code: "KeyB",
      windowsVirtualKeyCode: 66,
      modifiers: 2,
    });
    await Bun.sleep(100);
    bob.assertZeroErrors();

    // Verify openSuggestionCount updated via paraph-core WASM on both browsers.
    await pollUntil("openSuggestionCount >= 5 on both browsers", async () => {
      const [aCount, bCount] = await Promise.all([
        alice.evaluate(`window.__PARAPH_TEST_HOOK__.getOpenSuggestionCount()`),
        bob.evaluate(`window.__PARAPH_TEST_HOOK__.getOpenSuggestionCount()`),
      ]);
      return aCount >= 5 && bCount >= 5;
    });

    console.log("[6/8] Switching Bob to Viewing mode and verifying clean baseline CSS rendering...");
    await bob.evaluate(`(() => {
      document.querySelector('[data-testid="mode-viewing"]').click();
      return true;
    })()`);
    const viewingCheck = await bob.evaluate(`(() => {
      const canvas = document.querySelector('[data-testid="editor-canvas"]');
      const ins = document.querySelector('.ProseMirror .sug-ins');
      const del = document.querySelector('.ProseMirror .sug-del');
      const insStyle = ins ? getComputedStyle(ins) : null;
      const delStyle = del ? getComputedStyle(del) : null;
      return {
        mode: window.__PARAPH_TEST_HOOK__.getMode(),
        hasViewingClean: canvas?.classList.contains('viewing-clean') ?? false,
        insDisplay: insStyle?.display ?? null,
        delTextDecorationLine: delStyle?.textDecorationLine ?? null,
      };
    })()`);
    assert(viewingCheck.mode === "viewing", `expected Bob mode 'viewing', got ${viewingCheck.mode}`);
    assert(viewingCheck.hasViewingClean, "Bob canvas must have .viewing-clean in Viewing mode");
    assert(
      viewingCheck.insDisplay === "none",
      `expected .sug-ins display:none in Viewing mode, got ${viewingCheck.insDisplay}`,
    );
    assert(
      viewingCheck.delTextDecorationLine === "none",
      `expected .sug-del text-decoration-line:none in Viewing mode, got ${viewingCheck.delTextDecorationLine}`,
    );

    // Switch Bob back to Suggesting mode.
    await bob.evaluate(`(() => {
      document.querySelector('[data-testid="mode-suggesting"]').click();
      return true;
    })()`);

    console.log("[7/8] Injecting 5 forged binary WebSocket MsgSync/Update frames as role=suggest (asserting Close(4403))...");
    const preAttackAlice = await getDocSnapshot(alice);
    const preAttackBob = await getDocSnapshot(bob);
    assert(preAttackAlice.html === preAttackBob.html, "pre-attack HTML mismatch");

    const rogueWsUrl = `ws://${listenAddr}/api/v1/docs/spike-b/ws?name=Rogue&role=suggest&color=4`;

    // Attack 1: Raw baseline deletion.
    await injectForgedSuggestAttack(rogueWsUrl, "raw baseline deletion", (doc) => {
      const vv = doc.oplogVersion();
      getFirstLoroText(doc).delete(0, 7);
      doc.commit();
      return doc.export({ mode: "update", from: vv });
    });

    // Attack 2: Unmarked insertion.
    await injectForgedSuggestAttack(rogueWsUrl, "unmarked insertion", (doc) => {
      const vv = doc.oplogVersion();
      getFirstLoroText(doc).insert(0, "INJECTED ");
      doc.commit();
      return doc.export({ mode: "update", from: vv });
    });

    // Attack 3: Spoofed authorId (claiming Alice's actorKey).
    await injectForgedSuggestAttack(rogueWsUrl, "spoofed authorId", (doc) => {
      const vv = doc.oplogVersion();
      const text = getFirstLoroText(doc);
      text.insert(0, "Spoof ");
      text.mark({ start: 0, end: 6 }, "suggestionInsert:sug_spoof_ws", {
        id: "sug_spoof_ws",
        authorId: aliceInfo.actorKey,
        authorName: "Alice",
        createdAt: Date.now(),
        parentId: null,
      });
      doc.commit();
      return doc.export({ mode: "update", from: vv });
    });

    // Attack 4: Retroactive suggestionInsert on pre-existing baseline text.
    await injectForgedSuggestAttack(
      rogueWsUrl,
      "retroactive suggestionInsert on baseline",
      (doc, auth) => {
        const vv = doc.oplogVersion();
        const text = getFirstLoroText(doc);
        text.mark({ start: 0, end: 7 }, "suggestionInsert:sug_retro_ws", {
          id: "sug_retro_ws",
          authorId: auth.actorKey,
          authorName: auth.displayName ?? "Rogue",
          createdAt: Date.now(),
          parentId: null,
        });
        doc.commit();
        return doc.export({ mode: "update", from: vv });
      },
    );

    // Attack 5: Unauthorized unmark of Alice's suggestionInsert (forged Accept).
    await injectForgedSuggestAttack(
      rogueWsUrl,
      "unauthorized unmark of Alice suggestion",
      (doc) => {
        const vv = doc.oplogVersion();
        const text = getFirstLoroText(doc);
        const full = text.toString();
        const idx = full.indexOf(" (RFC)");
        assert(idx !== -1, "could not find Alice's ' (RFC)' span in synced rogue doc");
        text.unmark({ start: idx, end: idx + 6 }, `suggestionInsert:${aliceSugId}`);
        doc.commit();
        return doc.export({ mode: "update", from: vv });
      },
    );

    console.log("[8/8] Verifying live browser DOMs remain completely untouched with zero errors...");
    await Bun.sleep(250);
    const postAttackAlice = await getDocSnapshot(alice);
    const postAttackBob = await getDocSnapshot(bob);
    assert(
      postAttackAlice.html === preAttackAlice.html &&
        JSON.stringify(postAttackAlice.json) === JSON.stringify(preAttackAlice.json),
      "Alice DOM changed after forged attacks!",
    );
    assert(
      postAttackBob.html === preAttackBob.html &&
        JSON.stringify(postAttackBob.json) === JSON.stringify(preAttackBob.json),
      "Bob DOM changed after forged attacks!",
    );

    alice.assertZeroErrors();
    bob.assertZeroErrors();
    console.log(
      "PASS: Spike B end-to-end verification succeeded (WASM Suggest interactions + 5 forged WS attacks rejected with 4403 + zero console/page errors).",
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
