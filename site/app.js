(function () {
  "use strict";

  const THEME_STORAGE_KEY = "paraph-site-theme";
  const reducedMotion =
    window.matchMedia && window.matchMedia("(prefers-reduced-motion: reduce)").matches;

  // Each proposal is "absent" (not yet proposed), "open", "accepted" or "rejected".
  const INITIAL_PROPOSALS = { wal: "open", attest: "open", acl: "absent" };

  const PROPOSAL_TEXT = {
    wal: {
      kind: "agent",
      oldText: "flush every 500 ms",
      newText: "flush every 250 ms or at 64 KiB",
    },
    attest: {
      kind: "human",
      newText: "Sign-off attestations survive compaction.",
    },
    acl: {
      kind: "agent",
      oldText: "any workspace member",
      newText: "members of this document",
    },
  };

  const DOC_ID = "01938f2c-7d1e-7a40-9b6e-3c5d2f81a0b4";

  // SHA-256 hex of the Loro frontiers, as returned by doc_read and every write tool.
  const HASH_BEFORE = "36db25be89af49707baf9a7ae03bce0802c63e6f2e8527c0396fc3401b56ca88";
  const HASH_AFTER = "3e00d1cc6e08b84efb3788897cdbbda4fe14c3600889e9ed100dcd20c79521e5";

  const AGENT_STEPS = 4;

  // Mirrors mcp/tools.rs: doc_read returns the hash an edit must quote, and the
  // MCP layer strips suggestionId from write responses. Each step reads live state
  // when it runs, so its counts match the document at that moment.
  function agentStep(index) {
    const docId = '"docId":"' + DOC_ID + '"';
    switch (index) {
      case 0:
        return { dir: "out", text: "tools/call doc_read {" + docId + ',"mode":"critic"}' };
      case 1:
        return {
          dir: "in",
          text:
            "{" + docId + ',"title":"RFC-014: Snapshot compaction",' +
            '"markdown":"## Compaction policy\\n\\n…","frontiersHash":"' + HASH_BEFORE + '",' +
            '"openSuggestionsCount":' + openCount() + "}",
        };
      case 2:
        return {
          dir: "out",
          text:
            "tools/call doc_patch_section {" + docId + "," +
            '"oldText":"any workspace member","newText":"members of this document",' +
            '"mode":"suggest","expectedFrontiersHash":"' + HASH_BEFORE + '"}',
        };
      default:
        return {
          dir: "in",
          text: "{" + docId + ',"frontiersHash":"' + HASH_AFTER + '","openSuggestionsCount":' + openCount() + "}",
        };
    }
  }

  const state = {
    proposals: Object.assign({}, INITIAL_PROPOSALS),
    threadOpen: false,
    agent: "idle", // idle, running, done
    trace: [],
  };
  let agentTimers = [];
  let arrivalCleanups = [];
  let lastSignoff = "";

  const $ = function (selector, root) {
    return (root || document).querySelector(selector);
  };
  const $$ = function (selector, root) {
    return Array.from((root || document).querySelectorAll(selector));
  };

  /* Header and theme */

  function initHeader() {
    const header = $("#site-header");
    function sync() {
      header.classList.toggle("is-scrolled", window.scrollY > 8);
    }
    sync();
    window.addEventListener("scroll", sync, { passive: true });
  }

  function initTheme() {
    const toggle = $("#theme-toggle");
    const root = document.documentElement;

    function apply(theme, persist) {
      root.setAttribute("data-theme", theme);
      const dark = theme === "dark";
      toggle.setAttribute("aria-pressed", String(dark));
      toggle.setAttribute("aria-label", dark ? "Switch to light theme" : "Switch to dark theme");
      if (persist) {
        try {
          localStorage.setItem(THEME_STORAGE_KEY, theme);
        } catch (_) {
          // Private windows can refuse storage; the toggle still works for this visit.
        }
      }
    }

    apply(root.getAttribute("data-theme") === "dark" ? "dark" : "light", false);
    toggle.addEventListener("click", function () {
      apply(root.getAttribute("data-theme") === "dark" ? "light" : "dark", true);
    });
  }

  /* Tabs: one implementation for the workbench, MCP and install switchers. */

  function initTabs(tablist) {
    const tabs = $$('[role="tab"]', tablist);

    function select(tab, focus) {
      tabs.forEach(function (t) {
        const on = t === tab;
        t.classList.toggle("is-active", on);
        t.setAttribute("aria-selected", String(on));
        t.setAttribute("tabindex", on ? "0" : "-1");
        const panel = document.getElementById(t.getAttribute("aria-controls"));
        if (panel) {
          panel.hidden = !on;
          if (panel.id === "wb-panel-proof" && !on) clearArrivalAnimations();
        }
      });
      if (focus) tab.focus();
    }

    tabs.forEach(function (tab, index) {
      tab.addEventListener("click", function () {
        select(tab, false);
      });
      tab.addEventListener("keydown", function (event) {
        // Array.at wraps negative positions, so ArrowLeft on the first tab lands on the last.
        const targets = {
          ArrowRight: (index + 1) % tabs.length,
          ArrowLeft: index + -1,
          Home: 0,
          End: -1,
        };
        if (!(event.key in targets)) return;
        event.preventDefault();
        select(tabs.at(targets[event.key]), true);
      });
    });
  }

  /* Workbench */

  function openCount() {
    return Object.keys(state.proposals).filter(function (id) {
      return state.proposals[id] === "open";
    }).length;
  }

  // Reviewers approved v4 as the full projection, with the wal and attest redlines open
  // and no agent redline. check_approval_staleness compares that projection with the
  // live one, so accepting or rejecting a v4 redline, or adding a new one, outdates v4
  // until it is undone. store/approvals.rs reports open suggestions as in review first;
  // with none open, both v4 redlines are resolved, so v4 is always outdated.
  function signoff() {
    const p = state.proposals;
    const matchesV4 =
      p.wal === "open" && p.attest === "open" && (p.acl === "absent" || p.acl === "rejected");
    if (openCount() > 0) {
      return { cls: "is-review", text: matchesV4 ? "In review · v4 approved" : "In review · edited after v4" };
    }
    return { cls: "is-stale", text: "Stale: edited after v4" };
  }

  function isPristine() {
    return (
      state.agent === "idle" &&
      !state.threadOpen &&
      Object.keys(INITIAL_PROPOSALS).every(function (id) {
        return state.proposals[id] === INITIAL_PROPOSALS[id];
      })
    );
  }

  function seg(cls, text) {
    return { cls: cls, text: text };
  }

  // Mirrors paraph-core's CriticMarkup projection: {~~old~>new~~}, {++new++},
  // and {==anchor==}{>>author: note<<} for comment threads.
  function proposalSegments(id) {
    const status = state.proposals[id];
    const t = PROPOSAL_TEXT[id];
    const cls = "md-critic-" + t.kind;
    if (status === "open") {
      return [seg(cls, t.oldText ? "{~~" + t.oldText + "~>" + t.newText + "~~}" : "{++" + t.newText + "++}")];
    }
    if (status === "accepted") return [seg("", t.newText)];
    return t.oldText ? [seg("", t.oldText)] : [];
  }

  function markdownLines() {
    const p = state.proposals;
    const blank = { segments: [] };

    const para1 = [seg("", "Active rooms buffer CRDT updates in memory and ")]
      .concat(proposalSegments("wal"))
      .concat([
        seg("", " before writing to "),
        seg("md-critic-comment", "{==SQLite WAL or PostgreSQL==}{>>Priya Nair: @platform Ran the compaction path on both backends. No replay on reconnect.<<}"),
        seg("", "."),
      ]);

    const attest = proposalSegments("attest");
    const para2 = [
      seg("", "After 200 persisted updates, Paraph compacts the room, switching to a shallow snapshot once it is idle and above 10 MiB."),
    ].concat(attest.length ? [seg("", " ")].concat(attest) : []);

    const para3 = [seg("", "Compacted snapshots are readable by ")]
      .concat(p.acl === "absent" ? [seg("", PROPOSAL_TEXT.acl.oldText)] : proposalSegments("acl"))
      .concat([seg("", ".")]);

    function marker(id) {
      if (p[id] !== "open") return {};
      const kind = PROPOSAL_TEXT[id].kind;
      return { gutter: PROPOSAL_TEXT[id].oldText ? "±" : "+", gutterClass: "md-gutter-" + kind };
    }

    return [
      { segments: [seg("md-heading", "## Compaction policy")] },
      blank,
      Object.assign({ gutter: "¶", gutterClass: "md-gutter-comment" }, marker("wal"), { segments: para1 }),
      blank,
      Object.assign(marker("attest"), { segments: para2 }),
      blank,
      Object.assign(marker("acl"), { segments: para3 }),
    ];
  }

  function renderMarkdown() {
    const fragment = document.createDocumentFragment();
    markdownLines().forEach(function (line, index) {
      const row = document.createElement("div");
      row.className = "md-line";

      const num = document.createElement("span");
      num.className = "md-ln";
      num.textContent = String(index + 1);

      const gutter = document.createElement("span");
      gutter.className = "md-gutter" + (line.gutterClass ? " " + line.gutterClass : "");
      gutter.textContent = line.gutter || "";

      const code = document.createElement("span");
      code.className = "md-code";
      line.segments.forEach(function (s) {
        const span = document.createElement("span");
        if (s.cls) span.className = s.cls;
        span.textContent = s.text;
        code.appendChild(span);
      });

      row.append(num, gutter, code);
      fragment.appendChild(row);
    });
    $("#wb-markdown-lines").replaceChildren(fragment);
  }

  function renderWorkbench() {
    Object.keys(state.proposals).forEach(function (id) {
      const status = state.proposals[id];

      const inline = $('.redline[data-proposal="' + id + '"]');
      inline.classList.toggle("is-accepted", status === "accepted");
      inline.classList.toggle("is-rejected", status === "rejected");
      inline.classList.toggle("is-absent", status === "absent");
      if (status === "absent") {
        inline.removeAttribute("tabindex");
      } else {
        inline.setAttribute("tabindex", "0");
      }

      const card = $('[data-card="' + id + '"]');
      card.hidden = status === "absent";
      $('[data-actions="' + id + '"]', card).hidden = status !== "open";
      $('[data-resolved="' + id + '"]', card).hidden = status === "open" || status === "absent";
      const label = $('[data-resolved-text="' + id + '"]', card);
      label.classList.toggle("is-accepted", status === "accepted");
      label.classList.toggle("is-rejected", status === "rejected");
      label.textContent =
        status === "accepted" ? "Accepted" : status === "rejected" ? "Rejected" : "";
    });

    const open = openCount();
    $("#wb-status").textContent =
      open === 0 ? "All suggestions resolved" : open === 1 ? "1 open suggestion" : open + " open suggestions";

    const status = signoff();
    const pill = $("#signoff-pill");
    ["is-review", "is-stale"].forEach(function (cls) {
      pill.classList.toggle(cls, cls === status.cls);
    });
    $("#signoff-text").textContent = status.text;
    if (lastSignoff && status.text !== lastSignoff && !reducedMotion) {
      pill.classList.remove("is-flipping");
      void pill.offsetWidth;
      pill.classList.add("is-flipping");
    }
    lastSignoff = status.text;

    // The agent quoted the hash it read, so proposals stay put until its edit lands.
    $$("[data-action]").forEach(function (btn) {
      btn.disabled = state.agent === "running";
    });

    const runBtn = $("#run-agent");
    runBtn.disabled = state.agent !== "idle";
    runBtn.classList.toggle("is-running", state.agent === "running");
    $("#run-agent-label").textContent =
      state.agent === "running" ? "Agent reviewing" : state.agent === "done" ? "Agent review added" : "Run MCP agent review";

    renderTrace();

    const toggle = $("#thread-toggle");
    toggle.setAttribute("aria-expanded", String(state.threadOpen));
    $("#thread-replies").hidden = !state.threadOpen;
    $("#thread-toggle-label").textContent = state.threadOpen ? "Hide replies" : "2 replies";

    $("#wb-reset").disabled = isPristine();

    renderMarkdown();
  }

  function renderTrace() {
    const trace = $("#mcp-trace");
    const list = $("#mcp-trace-lines");
    trace.hidden = state.agent === "idle";
    if (state.trace.length < list.children.length) {
      list.replaceChildren();
    }
    for (let i = list.children.length; i < state.trace.length; i += 1) {
      const step = state.trace[i];
      const li = document.createElement("li");
      li.className = "trace-line trace-" + step.dir;
      const dir = document.createElement("span");
      dir.className = "trace-dir";
      dir.textContent = step.dir === "out" ? "→" : "←";
      const body = document.createElement("span");
      body.textContent = step.text;
      li.append(dir, body);
      list.appendChild(li);
    }
  }

  function clearAgentTimers() {
    agentTimers.forEach(window.clearTimeout);
    agentTimers = [];
  }

  function clearArrivalAnimations() {
    arrivalCleanups.forEach(function (cleanup) {
      cleanup();
    });
    arrivalCleanups = [];
    $('.redline[data-proposal="acl"]').classList.remove("is-new");
    $('[data-card="acl"]').classList.remove("is-arriving");
  }

  function runAgent() {
    if (state.agent !== "idle") return;
    clearArrivalAnimations();
    state.agent = "running";
    state.trace = [];
    renderWorkbench();

    const stepDelay = reducedMotion ? 0 : 420;
    for (let index = 0; index < AGENT_STEPS; index += 1) {
      agentTimers.push(
        window.setTimeout(function () {
          // The redline lands when the server answers doc_patch_section.
          if (index === 3) {
            state.proposals.acl = "open";
            const inline = $('.redline[data-proposal="acl"]');
            const card = $('[data-card="acl"]');
            // Animate only when the proof is on screen: a hidden panel would start the
            // animation late, when the visitor switches back. Drop the classes once played.
            const arrivals = $("#wb-panel-proof").hidden ? [] : [[inline, "is-new"], [card, "is-arriving"]];
            arrivals.forEach(function (pair) {
              const el = pair[0];
              const cls = pair[1];
              function done() {
                el.classList.remove(cls);
                el.removeEventListener("animationend", done);
                el.removeEventListener("animationcancel", done);
              }
              arrivalCleanups.push(done);
              el.classList.add(cls);
              el.addEventListener("animationend", done);
              el.addEventListener("animationcancel", done);
            });
          }
          state.trace.push(agentStep(index));
          if (index + 1 === AGENT_STEPS) state.agent = "done";
          renderWorkbench();
        }, stepDelay * (index + 1))
      );
    }
  }

  function resetWorkbench() {
    clearAgentTimers();
    clearArrivalAnimations();
    state.proposals = Object.assign({}, INITIAL_PROPOSALS);
    state.agent = "idle";
    state.trace = [];
    state.threadOpen = false;
    renderWorkbench();
  }

  function initLinkedFocus() {
    const ids = Array.from(
      new Set(
        $$("[data-link]").map(function (el) {
          return el.getAttribute("data-link");
        })
      )
    );
    ids.forEach(function (id) {
      const group = $$('[data-link="' + id + '"]');
      function set(on) {
        group.forEach(function (el) {
          el.classList.toggle("is-focused", on);
        });
      }
      group.forEach(function (el) {
        el.addEventListener("mouseenter", function () {
          set(true);
        });
        el.addEventListener("mouseleave", function () {
          set(false);
        });
        el.addEventListener("focusin", function () {
          set(true);
        });
        el.addEventListener("focusout", function () {
          set(false);
        });
      });
    });
  }

  function initWorkbench() {
    initTabs($('[data-tabs="workbench"]'));

    $$("[data-action]").forEach(function (btn) {
      btn.addEventListener("click", function () {
        const target = btn.getAttribute("data-target");
        const action = btn.getAttribute("data-action");
        const next = { accept: "accepted", reject: "rejected", undo: "open" }[action];
        if (!next || !(target in state.proposals) || state.proposals[target] === "absent") return;
        state.proposals[target] = next;
        renderWorkbench();
        // The clicked button is now hidden; move focus to its replacement in the card.
        const card = $('[data-card="' + target + '"]');
        $(next === "open" ? ".action-accept" : ".action-undo", card).focus();
      });
    });

    // Each button disables itself, so focus moves to the one that just became enabled.
    $("#run-agent").addEventListener("click", function () {
      runAgent();
      $("#wb-reset").focus();
    });
    $("#wb-reset").addEventListener("click", function () {
      resetWorkbench();
      $("#run-agent").focus();
    });
    $("#thread-toggle").addEventListener("click", function () {
      state.threadOpen = !state.threadOpen;
      renderWorkbench();
    });

    initLinkedFocus();
    renderWorkbench();
  }

  /* Copy buttons */

  function fallbackCopy(text) {
    const area = document.createElement("textarea");
    area.value = text;
    area.setAttribute("readonly", "");
    area.style.position = "fixed";
    area.style.opacity = "0";
    document.body.appendChild(area);
    area.select();
    const ok = document.execCommand("copy");
    area.remove();
    return ok;
  }

  function copyText(text) {
    if (navigator.clipboard && window.isSecureContext) {
      return navigator.clipboard.writeText(text).then(
        function () {
          return true;
        },
        function () {
          return fallbackCopy(text);
        }
      );
    }
    return Promise.resolve(fallbackCopy(text));
  }

  function initCopyButtons() {
    $$("[data-copy]").forEach(function (btn) {
      const root = btn.closest("[data-tabs-root]");
      const label = $(".copy-label", btn);
      btn.addEventListener("click", function () {
        const panel = $$('[role="tabpanel"]', root).find(function (p) {
          return !p.hidden;
        });
        const code = $("pre code", panel);
        copyText(code.textContent).then(function (ok) {
          btn.classList.toggle("is-copied", ok);
          label.textContent = ok ? "Copied" : "Press Ctrl+C";
          if (!ok) {
            const range = document.createRange();
            range.selectNodeContents(code);
            const sel = window.getSelection();
            sel.removeAllRanges();
            sel.addRange(range);
          }
          window.clearTimeout(btn._copyTimer);
          btn._copyTimer = window.setTimeout(function () {
            btn.classList.remove("is-copied");
            label.textContent = "Copy";
          }, 1800);
        });
      });
    });
  }

  initHeader();
  initTheme();
  initWorkbench();
  initTabs($('[data-tabs="mcp"]'));
  initTabs($('[data-tabs="install"]'));
  initCopyButtons();
})();
