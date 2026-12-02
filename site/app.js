(() => {
  const reduceMotion = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
  const app = document.querySelector(".app");

  if (app) setUpExample(app);
  setUpCopy();
  setUpIndex();

  function setUpExample(app) {
    const doc = app.querySelector("[data-doc]");
    const source = app.querySelector("[data-source]");
    const badge = app.querySelector("[data-badge]");
    const badgeText = app.querySelector("[data-badge-text]");
    const diffToggle = app.querySelector("[data-diff-toggle]");
    const count = app.querySelector("[data-count]");
    const allButtons = app.querySelectorAll("[data-all]");
    const reset = app.querySelector("[data-reset]");
    const pristineDoc = doc.innerHTML;
    const wide = window.matchMedia("(min-width: 48rem)");
    let edits = 0;

    // Margin cards sit level with their passage and push later cards down,
    // the way the editor's margin does. Narrow screens stack them instead.
    function layout() {
      const cards = [...doc.querySelectorAll(".card")];
      if (!wide.matches || doc.hidden) {
        doc.classList.remove("solved");
        doc.style.minHeight = "";
        cards.forEach((card) => { card.style.top = ""; });
        return;
      }
      doc.classList.add("solved");
      const base = doc.getBoundingClientRect().top;
      let floor = 0;
      for (const card of cards) {
        if (card.classList.contains("leaving") || card.offsetParent === null) continue;
        const id = card.dataset.card;
        const anchor = doc.querySelector(`.s[data-s="${id}"], mark[data-c="${id}"]`);
        if (!anchor) continue;
        const top = Math.max(anchor.getBoundingClientRect().top - base - 6, floor);
        card.style.top = `${top}px`;
        floor = top + card.offsetHeight + 8;
      }
      doc.style.minHeight = `${floor}px`;
    }

    const openSuggestions = () => doc.querySelectorAll(".s");

    function render() {
      const open = openSuggestions().length;
      count.textContent = open === 0 ? "No open suggestions" : open === 1 ? "1 suggestion" : `${open} suggestions`;
      allButtons.forEach((b) => { b.hidden = open === 0; });
      reset.hidden = edits === 0;
      diffToggle.hidden = edits === 0;
      if (edits === 0) {
        badge.className = "badge badge-ok";
        badgeText.textContent = "Approved by Priya Nair";
        diffToggle.setAttribute("aria-pressed", "false");
        doc.classList.remove("show-diff");
      } else {
        badge.className = "badge badge-warn";
        badgeText.textContent = `Approved by Priya Nair (outdated, +${edits} ${edits === 1 ? "edit" : "edits"})`;
      }
      if (!source.hidden) renderSource();
      layout();
    }

    function resolve(id, accept) {
      const span = doc.querySelector(`.s[data-s="${id}"]`);
      const card = doc.querySelector(`[data-card="${id}"]`);
      if (!span) return;
      const ins = span.querySelector("ins");
      const del = span.querySelector("del");
      const parts = [];
      if (accept) {
        if (del) parts.push(wrap("diff-del", del.textContent));
        if (ins) parts.push(wrap("diff-ins", ins.textContent));
      } else if (del) {
        parts.push(document.createTextNode(del.textContent));
      }
      span.replaceWith(...parts);
      if (card) {
        card.classList.add("leaving");
        setTimeout(() => { card.remove(); layout(); }, reduceMotion ? 0 : 260);
      }
      edits += 1;
      render();
    }

    function wrap(className, text) {
      const el = document.createElement("span");
      el.className = className;
      el.textContent = text;
      return el;
    }

    doc.addEventListener("click", (event) => {
      const button = event.target.closest("[data-act]");
      if (!button) return;
      const card = button.closest("[data-card]");
      resolve(card.dataset.card, button.dataset.act === "accept");
      const next = doc.querySelector(".card:not(.leaving) [data-act]");
      (next || (reset.hidden ? count : reset)).focus();
    });

    allButtons.forEach((button) => {
      button.addEventListener("click", () => {
        const accept = button.dataset.all === "accept";
        openSuggestions().forEach((span) => resolve(span.dataset.s, accept));
      });
    });

    reset.addEventListener("click", () => {
      doc.innerHTML = pristineDoc;
      edits = 0;
      app.classList.remove("pending", "arrive");
      render();
      count.focus();
    });

    diffToggle.addEventListener("click", () => {
      const on = doc.classList.toggle("show-diff");
      diffToggle.setAttribute("aria-pressed", String(on));
    });

    // Hovering a card or its passage highlights the other.
    const pair = (target) => {
      const el = target.closest("[data-card], .s");
      if (!el || !doc.contains(el)) return [];
      const id = el.dataset.card || el.dataset.s;
      return doc.querySelectorAll(`[data-card="${id}"], .s[data-s="${id}"]`);
    };
    doc.addEventListener("mouseover", (e) => pair(e.target).forEach((el) => el.classList.add("hot")));
    doc.addEventListener("mouseout", (e) => pair(e.target).forEach((el) => el.classList.remove("hot")));

    app.querySelectorAll("[data-mode]").forEach((button) => {
      button.addEventListener("click", () => {
        app.dataset.mode = button.dataset.mode;
        app.querySelectorAll("[data-mode]").forEach((b) => b.setAttribute("aria-pressed", String(b === button)));
        layout();
      });
    });

    app.querySelectorAll("[data-surface]").forEach((button) => {
      button.addEventListener("click", () => {
        const markdown = button.dataset.surface === "markdown";
        app.querySelectorAll("[data-surface]").forEach((b) => b.setAttribute("aria-pressed", String(b === button)));
        doc.hidden = markdown;
        source.hidden = !markdown;
        if (markdown) renderSource();
        layout();
      });
    });

    // The Markdown surface shows the accepted text, with gutter marks on lines
    // that carry an open suggestion or a comment.
    function renderSource() {
      const lines = [{ text: "# RFC-031: Rate limits for the public API" }];
      doc.querySelectorAll("h2, .row > p").forEach((block) => {
        lines.push({ text: "" });
        if (block.tagName === "H2") {
          lines.push({ text: `## ${block.textContent}`, heading: true });
          return;
        }
        const clone = block.cloneNode(true);
        clone.querySelectorAll(".s ins, .diff-del").forEach((n) => n.remove());
        clone.querySelectorAll("code").forEach((n) => { n.textContent = `\`${n.textContent}\``; });
        lines.push({
          text: clone.textContent,
          suggestion: Boolean(block.querySelector(".s")),
          comment: Boolean(block.querySelector("mark.c")),
        });
      });

      source.replaceChildren(...lines.map((line, i) => {
        const row = document.createElement("span");
        row.className = "ln";
        const n = document.createElement("span");
        n.className = "n";
        n.textContent = String(i + 1);
        const g = document.createElement("span");
        g.className = "g";
        if (line.suggestion) g.append(icon("g-s", "M3 13l1-3.5L10.5 3 13 5.5 6.5 12 3 13z"));
        if (line.comment) g.append(icon("g-c", "M3 4h10v6.5H7L4 13v-2.5H3z"));
        const t = document.createElement("span");
        t.textContent = line.text;
        if (line.heading || line.text.startsWith("#")) t.className = "md-h";
        row.append(n, g, t);
        return row;
      }));
    }

    function icon(className, d) {
      const ns = "http://www.w3.org/2000/svg";
      const svg = document.createElementNS(ns, "svg");
      svg.setAttribute("viewBox", "0 0 16 16");
      svg.setAttribute("class", className);
      svg.setAttribute("aria-hidden", "true");
      const path = document.createElementNS(ns, "path");
      path.setAttribute("d", d);
      svg.append(path);
      return svg;
    }

    // The agent's suggestion arrives over MCP once the document is in view.
    if (!reduceMotion && "IntersectionObserver" in window) {
      const row = app.querySelector("[data-agent-row]");
      app.classList.add("pending");
      const io = new IntersectionObserver((entries) => {
        if (!entries.some((e) => e.isIntersecting)) return;
        io.disconnect();
        app.classList.remove("pending");
        app.classList.add("arrive");
      }, { threshold: 1, rootMargin: "0px 0px -10% 0px" });
      io.observe(row.querySelector("p"));
    }

    wide.addEventListener("change", layout);
    window.addEventListener("resize", () => requestAnimationFrame(layout));
    document.fonts?.ready.then(layout);
    render();
  }

  function setUpCopy() {
    document.querySelectorAll("[data-code]").forEach((block) => {
      const button = block.querySelector("[data-copy]");
      if (!button || !navigator.clipboard) {
        if (button) button.hidden = true;
        return;
      }
      button.addEventListener("click", async () => {
        try {
          await navigator.clipboard.writeText(block.querySelector("code").textContent);
          button.textContent = "Copied";
        } catch {
          button.textContent = "Copy failed";
        }
        setTimeout(() => { button.textContent = "Copy"; }, 1600);
      });
    });
  }

  function setUpIndex() {
    const links = [...document.querySelectorAll(".index a")];
    const targets = links.map((a) => document.querySelector(a.getAttribute("href"))).filter(Boolean);
    if (!targets.length || !("IntersectionObserver" in window)) return;
    const visible = new Set();
    const io = new IntersectionObserver((entries) => {
      entries.forEach((e) => (e.isIntersecting ? visible.add(e.target) : visible.delete(e.target)));
      const current = targets.find((t) => visible.has(t));
      if (!current) return;
      links.forEach((a) => a.setAttribute("aria-current", String(a.getAttribute("href") === `#${current.id}`)));
    }, { rootMargin: "-20% 0px -60% 0px" });
    targets.forEach((t) => io.observe(t));
  }
})();
