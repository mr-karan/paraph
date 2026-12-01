(function () {
  "use strict";

  const THEME_STORAGE_KEY = "paraph-site-theme";

  const proposalState = {
    "agent-wal": "open",
    "human-attest": "open",
  };

  let activeMode = "proof";
  let activeMcpTab = "http";

  const MCP_SNIPPETS = {
    http: {
      caption:
        "Connects over Streamable HTTP using a suggest-capped Bearer token created in Paraph settings.",
      code: [
        "{",
        '  "mcpServers": {',
        '    "paraph": {',
        '      "type": "http",',
        '      "url": "https://docs.example.com/mcp",',
        '      "headers": {',
        '        "Authorization": "Bearer ${PARAPH_TOKEN}"',
        "      }",
        "    }",
        "  }",
        "}",
      ].join("\n"),
    },
    stdio: {
      caption:
        "Bridges local desktop assistants over stdin and stdout using the same paraph binary.",
      code: [
        "{",
        '  "mcpServers": {',
        '    "paraph": {',
        '      "command": "paraph",',
        '      "args": ["mcp"],',
        '      "env": {',
        '        "PARAPH_URL": "https://docs.example.com",',
        '        "PARAPH_TOKEN": "${PARAPH_TOKEN}"',
        "      }",
        "    }",
        "  }",
        "}",
      ].join("\n"),
    },
    curl: {
      caption:
        "Sends Streamable HTTP JSON-RPC requests directly to POST /mcp with MCP-Protocol-Version 2025-03-26.",
      code: [
        "curl -fsS 'https://docs.example.com/mcp' \\",
        '  -H "Authorization: Bearer ${PARAPH_TOKEN}" \\',
        "  -H 'Accept: application/json, text/event-stream' \\",
        "  -H 'Content-Type: application/json' \\",
        "  -H 'MCP-Protocol-Version: 2025-03-26' \\",
        "  --data '{",
        '    "jsonrpc": "2.0",',
        '    "id": 1,',
        '    "method": "initialize",',
        '    "params": {',
        '      "protocolVersion": "2025-03-26",',
        '      "capabilities": {},',
        '      "clientInfo": { "name": "curl", "version": "1.0" }',
        "    }",
        "  }'",
        "",
        "curl -fsS 'https://docs.example.com/mcp' \\",
        '  -H "Authorization: Bearer ${PARAPH_TOKEN}" \\',
        "  -H 'Accept: application/json, text/event-stream' \\",
        "  -H 'Content-Type: application/json' \\",
        "  -H 'MCP-Protocol-Version: 2025-03-26' \\",
        '  --data \'{"jsonrpc":"2.0","id":2,"method":"tools/list"}\'',
      ].join("\n"),
    },
  };

  function initHeaderScroll() {
    const header = document.getElementById("site-header");
    if (!header) return;

    function sync() {
      header.classList.toggle("is-scrolled", window.scrollY > 12);
    }

    sync();
    window.addEventListener("scroll", sync, { passive: true });
  }

  function initThemeToggle() {
    const toggle = document.getElementById("theme-toggle");
    const label = document.getElementById("theme-toggle-label");
    if (!toggle || !label) return;

    function applyTheme(theme, persist) {
      document.documentElement.setAttribute("data-theme", theme);
      const isDark = theme === "dark";
      toggle.setAttribute("aria-pressed", String(isDark));
      toggle.setAttribute(
        "aria-label",
        isDark ? "Switch to light theme" : "Switch to dark theme"
      );
      label.textContent = isDark ? "Light" : "Dark";
      if (persist) {
        try {
          localStorage.setItem(THEME_STORAGE_KEY, theme);
        } catch (_) {}
      }
    }

    const current =
      document.documentElement.getAttribute("data-theme") === "dark"
        ? "dark"
        : "light";
    applyTheme(current, false);

    toggle.addEventListener("click", function () {
      const next =
        document.documentElement.getAttribute("data-theme") === "dark"
          ? "light"
          : "dark";
      applyTheme(next, true);
    });
  }

  function appendSpan(parent, className, text) {
    const span = document.createElement("span");
    if (className) span.className = className;
    span.textContent = text;
    parent.appendChild(span);
  }

  function buildMarkdownLines() {
    const container = document.getElementById("wb-markdown-lines");
    if (!container) return;

    const lines = [
      {
        gutter: "",
        gutterClass: "",
        segments: [
          { cls: "md-heading", text: "# RFC-014: Snapshot compaction" },
        ],
      },
      { gutter: "", gutterClass: "", segments: [{ cls: "", text: "" }] },
      {
        gutter: "",
        gutterClass: "",
        segments: [
          { cls: "md-heading", text: "## Snapshot compaction policy" },
        ],
      },
      { gutter: "", gutterClass: "", segments: [{ cls: "", text: "" }] },
    ];

    const p1Segments = [
      { cls: "", text: "Active document rooms buffer CRDT operations in memory and " },
    ];
    if (proposalState["agent-wal"] === "open") {
      p1Segments.push({
        cls: "md-critic-del",
        text: "{--flush WAL updates every 500 milliseconds--}",
      });
      p1Segments.push({
        cls: "md-critic-ins-agent",
        text: "{++flush WAL updates every 250 milliseconds or at 64 KiB++}",
      });
    } else if (proposalState["agent-wal"] === "accepted") {
      p1Segments.push({
        cls: "",
        text: "flush WAL updates every 250 milliseconds or at 64 KiB",
      });
    } else {
      p1Segments.push({
        cls: "",
        text: "flush WAL updates every 500 milliseconds",
      });
    }
    p1Segments.push({
      cls: "",
      text: " before writing to SQLite WAL or PostgreSQL 15+.",
    });

    lines.push({
      gutter: proposalState["agent-wal"] === "open" ? "±" : "¶",
      gutterClass:
        proposalState["agent-wal"] === "open"
          ? "md-gutter-agent"
          : "md-gutter-comment",
      segments: p1Segments,
    });

    lines.push({
      gutter: "",
      gutterClass: "",
      segments: [{ cls: "", text: "" }],
    });

    const p2Segments = [
      {
        cls: "",
        text: "Once a room reaches 200 persisted WAL updates, Paraph triggers a rolling shallow snapshot",
      },
    ];
    if (proposalState["human-attest"] === "open") {
      p2Segments.push({ cls: "", text: " " });
      p2Segments.push({
        cls: "md-critic-ins-human",
        text: "{++and preserves prior version attestations across compaction++}",
      });
    } else if (proposalState["human-attest"] === "accepted") {
      p2Segments.push({
        cls: "",
        text: " and preserves prior version attestations across compaction",
      });
    }
    p2Segments.push({
      cls: "",
      text: " so readers never replay full edit histories on reconnect.",
    });

    lines.push({
      gutter: proposalState["human-attest"] === "open" ? "+" : "",
      gutterClass:
        proposalState["human-attest"] === "open" ? "md-gutter-human" : "",
      segments: p2Segments,
    });

    lines.push({
      gutter: "",
      gutterClass: "",
      segments: [{ cls: "", text: "" }],
    });

    lines.push({
      gutter: "",
      gutterClass: "",
      segments: [
        {
          cls: "",
          text: "Idle rooms unload after five minutes and rehydrate cleanly on the next WebSocket join.",
        },
      ],
    });

    lines.push({
      gutter: "",
      gutterClass: "",
      segments: [{ cls: "", text: "" }],
    });

    lines.push({
      gutter: "¶",
      gutterClass: "md-gutter-comment",
      segments: [
        {
          cls: "md-comment-note",
          text: "<!-- Anchor: SQLite WAL or PostgreSQL 15+ (Priya Nair, @platform-eng) -->",
        },
      ],
    });

    const fragment = document.createDocumentFragment();
    lines.forEach(function (line, index) {
      const row = document.createElement("div");
      row.className = "md-line";

      const num = document.createElement("span");
      num.className = "md-ln";
      num.textContent = String(index + 1);

      const gutter = document.createElement("span");
      gutter.className = line.gutterClass
        ? "md-gutter " + line.gutterClass
        : "md-gutter";
      gutter.textContent = line.gutter;

      const code = document.createElement("span");
      code.className = "md-code";
      line.segments.forEach(function (seg) {
        appendSpan(code, seg.cls, seg.text);
      });

      row.appendChild(num);
      row.appendChild(gutter);
      row.appendChild(code);
      fragment.appendChild(row);
    });

    container.replaceChildren(fragment);
  }

  function renderWorkbench() {
    let openCount = 0;

    Object.keys(proposalState).forEach(function (id) {
      const status = proposalState[id];
      if (status === "open") openCount += 1;

      const inlineEl = document.querySelector(
        '.redline[data-proposal="' + id + '"]'
      );
      if (inlineEl) {
        inlineEl.classList.toggle("is-accepted", status === "accepted");
        inlineEl.classList.toggle("is-rejected", status === "rejected");
      }

      const actionsEl = document.querySelector('[data-actions="' + id + '"]');
      const resolvedEl = document.querySelector('[data-resolved="' + id + '"]');
      const resolvedText = document.querySelector(
        '[data-resolved-text="' + id + '"]'
      );

      if (actionsEl && resolvedEl && resolvedText) {
        const isOpen = status === "open";
        actionsEl.hidden = !isOpen;
        resolvedEl.hidden = isOpen;
        resolvedText.classList.toggle("is-accepted", status === "accepted");
        resolvedText.classList.toggle("is-rejected", status === "rejected");
        if (status === "accepted") {
          resolvedText.textContent = "Accepted into baseline";
        } else if (status === "rejected") {
          resolvedText.textContent = "Rejected";
        } else {
          resolvedText.textContent = "";
        }
      }
    });

    const statusEl = document.getElementById("wb-status");
    if (statusEl) {
      if (openCount === 0) {
        statusEl.textContent = "All suggestions resolved";
      } else if (openCount === 1) {
        statusEl.textContent = "1 open suggestion";
      } else {
        statusEl.textContent = openCount + " open suggestions";
      }
    }

    const resetBtn = document.getElementById("wb-reset");
    if (resetBtn) {
      resetBtn.disabled = openCount === Object.keys(proposalState).length;
    }

    const proofPanel = document.getElementById("wb-panel-proof");
    const mdPanel = document.getElementById("wb-panel-markdown");
    if (proofPanel && mdPanel) {
      proofPanel.hidden = activeMode !== "proof";
      mdPanel.hidden = activeMode !== "markdown";
    }

    document.querySelectorAll("[data-wb-mode]").forEach(function (btn) {
      const selected = btn.getAttribute("data-wb-mode") === activeMode;
      btn.classList.toggle("is-active", selected);
      btn.setAttribute("aria-selected", String(selected));
      btn.setAttribute("tabindex", selected ? "0" : "-1");
    });

    buildMarkdownLines();
  }

  function bindTablistKeyboard(tabs, onSelect) {
    const list = Array.from(tabs);
    list.forEach(function (tab, index) {
      tab.addEventListener("keydown", function (event) {
        let nextIndex = -1;
        if (event.key === "ArrowRight") {
          nextIndex = (index + 1) % list.length;
        } else if (event.key === "ArrowLeft") {
          nextIndex = (index - 1 + list.length) % list.length;
        } else if (event.key === "Home") {
          nextIndex = 0;
        } else if (event.key === "End") {
          nextIndex = list.length - 1;
        }
        if (nextIndex === -1) return;
        event.preventDefault();
        const nextTab = list[nextIndex];
        onSelect(nextTab);
        nextTab.focus();
      });
    });
  }

  function setLinkedFocus(type, id, focused) {
    if (type === "proposal") {
      const inlineEl = document.querySelector(
        '.redline[data-proposal="' + id + '"]'
      );
      const cardEl = document.querySelector(
        '.margin-item[data-card="' + id + '"]'
      );
      if (inlineEl) inlineEl.classList.toggle("is-focused", focused);
      if (cardEl) cardEl.classList.toggle("is-focused", focused);
    } else if (type === "comment") {
      const anchorEl = document.querySelector(
        '.comment-anchor[data-comment="' + id + '"]'
      );
      const cardEl = document.querySelector(
        '.margin-item[data-comment-card="' + id + '"]'
      );
      if (anchorEl) anchorEl.classList.toggle("is-focused", focused);
      if (cardEl) cardEl.classList.toggle("is-focused", focused);
    }
  }

  function initWorkbench() {
    const modeTabs = document.querySelectorAll("[data-wb-mode]");
    function selectMode(btn) {
      const mode = btn.getAttribute("data-wb-mode");
      if (mode === "proof" || mode === "markdown") {
        activeMode = mode;
        renderWorkbench();
      }
    }

    modeTabs.forEach(function (btn) {
      btn.addEventListener("click", function () {
        selectMode(btn);
      });
    });
    bindTablistKeyboard(modeTabs, selectMode);

    document.querySelectorAll("[data-action]").forEach(function (btn) {
      btn.addEventListener("click", function () {
        const action = btn.getAttribute("data-action");
        const target = btn.getAttribute("data-target");
        if (!target || !(target in proposalState)) return;
        if (action === "accept") {
          proposalState[target] = "accepted";
        } else if (action === "reject") {
          proposalState[target] = "rejected";
        } else if (action === "undo") {
          proposalState[target] = "open";
        }
        renderWorkbench();
      });
    });

    const resetBtn = document.getElementById("wb-reset");
    if (resetBtn) {
      resetBtn.addEventListener("click", function () {
        Object.keys(proposalState).forEach(function (id) {
          proposalState[id] = "open";
        });
        renderWorkbench();
      });
    }

    Object.keys(proposalState).forEach(function (id) {
      const inlineEl = document.querySelector(
        '.redline[data-proposal="' + id + '"]'
      );
      const cardEl = document.querySelector(
        '.margin-item[data-card="' + id + '"]'
      );
      [inlineEl, cardEl].forEach(function (el) {
        if (!el) return;
        el.addEventListener("mouseenter", function () {
          setLinkedFocus("proposal", id, true);
        });
        el.addEventListener("mouseleave", function () {
          setLinkedFocus("proposal", id, false);
        });
        el.addEventListener("focusin", function () {
          setLinkedFocus("proposal", id, true);
        });
        el.addEventListener("focusout", function () {
          setLinkedFocus("proposal", id, false);
        });
      });
    });

    const commentAnchor = document.querySelector(
      '.comment-anchor[data-comment="db-engine"]'
    );
    const commentCard = document.querySelector(
      '.margin-item[data-comment-card="db-engine"]'
    );
    [commentAnchor, commentCard].forEach(function (el) {
      if (!el) return;
      el.addEventListener("mouseenter", function () {
        setLinkedFocus("comment", "db-engine", true);
      });
      el.addEventListener("mouseleave", function () {
        setLinkedFocus("comment", "db-engine", false);
      });
      el.addEventListener("focusin", function () {
        setLinkedFocus("comment", "db-engine", true);
      });
      el.addEventListener("focusout", function () {
        setLinkedFocus("comment", "db-engine", false);
      });
    });

    renderWorkbench();
  }

  function copyText(text) {
    if (navigator.clipboard && navigator.clipboard.writeText) {
      return navigator.clipboard.writeText(text).catch(function () {
        return fallbackCopy(text);
      });
    }
    return Promise.resolve(fallbackCopy(text));
  }

  function fallbackCopy(text) {
    const area = document.createElement("textarea");
    area.value = text;
    area.setAttribute("readonly", "");
    area.style.position = "fixed";
    area.style.opacity = "0";
    document.body.appendChild(area);
    area.select();
    try {
      document.execCommand("copy");
    } catch (_) {}
    document.body.removeChild(area);
  }

  function flashCopied(button, labelEl) {
    button.classList.add("is-copied");
    labelEl.textContent = "Copied";
    window.clearTimeout(button._copyTimer);
    button._copyTimer = window.setTimeout(function () {
      button.classList.remove("is-copied");
      labelEl.textContent = "Copy";
    }, 1800);
  }

  function initMcpTabs() {
    const codeEl = document.getElementById("mcp-code-content");
    const captionEl = document.getElementById("mcp-code-caption");
    const panelEl = document.getElementById("mcp-panel");
    const copyBtn = document.getElementById("mcp-copy");
    const copyLabel = document.getElementById("mcp-copy-label");
    const mcpTabs = document.querySelectorAll("[data-mcp-tab]");
    if (!codeEl || !captionEl) return;

    function renderMcp() {
      const entry = MCP_SNIPPETS[activeMcpTab] || MCP_SNIPPETS.http;
      codeEl.textContent = entry.code;
      captionEl.textContent = entry.caption;

      mcpTabs.forEach(function (btn) {
        const selected = btn.getAttribute("data-mcp-tab") === activeMcpTab;
        btn.classList.toggle("is-active", selected);
        btn.setAttribute("aria-selected", String(selected));
        btn.setAttribute("tabindex", selected ? "0" : "-1");
        if (selected && panelEl && btn.id) {
          panelEl.setAttribute("aria-labelledby", btn.id);
        }
      });
    }

    function selectMcpTab(btn) {
      const tab = btn.getAttribute("data-mcp-tab");
      if (tab && tab in MCP_SNIPPETS) {
        activeMcpTab = tab;
        renderMcp();
      }
    }

    mcpTabs.forEach(function (btn) {
      btn.addEventListener("click", function () {
        selectMcpTab(btn);
      });
    });
    bindTablistKeyboard(mcpTabs, selectMcpTab);

    if (copyBtn && copyLabel) {
      copyBtn.addEventListener("click", function () {
        const entry = MCP_SNIPPETS[activeMcpTab] || MCP_SNIPPETS.http;
        copyText(entry.code).then(function () {
          flashCopied(copyBtn, copyLabel);
        });
      });
    }

    renderMcp();
  }

  function initQuickStartCopy() {
    const copyBtn = document.getElementById("qs-copy");
    const copyLabel = document.getElementById("qs-copy-label");
    const codeEl = document.getElementById("qs-code");
    if (!copyBtn || !copyLabel || !codeEl) return;

    copyBtn.addEventListener("click", function () {
      copyText(codeEl.textContent || "").then(function () {
        flashCopied(copyBtn, copyLabel);
      });
    });
  }

  initHeaderScroll();
  initThemeToggle();
  initWorkbench();
  initMcpTabs();
  initQuickStartCopy();
})();
