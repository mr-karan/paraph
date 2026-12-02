// Progressive enhancement only. The page reads fully without this file.
(() => {
  const reduceMotion = window.matchMedia("(prefers-reduced-motion: reduce)").matches;
  const example = document.querySelector("[data-example]");

  if (example) setUpExample(example);
  setUpCopy();

  function setUpExample(root) {
    const doc = root.querySelector("[data-doc]");
    const source = root.querySelector("[data-source]");
    const badge = root.querySelector("[data-badge]");
    const badgeText = root.querySelector("[data-badge-text]");
    const diffButton = root.querySelector("[data-diff]");
    const count = root.querySelector("[data-count]");
    const bulkButtons = root.querySelectorAll("[data-all]");
    const reset = root.querySelector("[data-reset]");
    const pristine = doc.innerHTML;
    let edits = 0;

    // Any accepted or rejected suggestion changes the version the approval
    // recorded, so the approval goes outdated and the count goes up.
    function resolve(id, accept) {
      const span = doc.querySelector(`.s[data-s="${id}"]`);
      if (!span) return;
      const del = span.querySelector("del");
      const ins = span.querySelector("ins");
      const kept = [];
      if (accept) {
        if (del) kept.push(el("del", "gone", del.textContent));
        if (ins) kept.push(el("span", "added", ins.textContent));
      } else {
        if (del) kept.push(document.createTextNode(del.textContent));
        if (ins) kept.push(el("ins", "gone", ins.textContent));
      }
      span.replaceWith(...kept);

      const card = doc.querySelector(`[data-card="${id}"]`);
      if (card) {
        card.classList.add("leaving");
        setTimeout(() => card.remove(), reduceMotion ? 0 : 200);
      }
      edits += 1;
      render();
    }

    function render() {
      const open = doc.querySelectorAll(".s").length;
      count.textContent = open === 0 ? "No suggestions" : open === 1 ? "1 suggestion" : `${open} suggestions`;
      bulkButtons.forEach((button) => { button.hidden = open === 0; });
      reset.hidden = edits === 0;
      diffButton.hidden = edits === 0;
      badge.classList.toggle("badge-ok", edits === 0);
      badge.classList.toggle("badge-warn", edits > 0);
      badgeText.textContent = edits === 0
        ? "Approved by Priya Nair"
        : `Approved by Priya Nair, now outdated (${edits} ${edits === 1 ? "edit" : "edits"})`;
      if (edits === 0) {
        diffButton.setAttribute("aria-pressed", "false");
        doc.classList.remove("show-diff");
      }
      if (!source.hidden) renderSource();
    }

    function focusNext() {
      const next = doc.querySelector(".card:not(.leaving) [data-act]");
      const fallback = reset.hidden ? count : reset;
      (next || fallback).focus();
    }

    doc.addEventListener("click", (event) => {
      const button = event.target.closest("[data-act]");
      if (!button) return;
      const card = button.closest("[data-card]");
      resolve(card.dataset.card, button.dataset.act === "accept");
      focusNext();
    });

    bulkButtons.forEach((button) => {
      button.addEventListener("click", () => {
        const accept = button.dataset.all === "accept";
        doc.querySelectorAll(".s").forEach((span) => resolve(span.dataset.s, accept));
        count.focus();
      });
    });

    reset.addEventListener("click", () => {
      doc.innerHTML = pristine;
      edits = 0;
      render();
      count.focus();
    });

    diffButton.addEventListener("click", () => {
      const on = doc.classList.toggle("show-diff");
      diffButton.setAttribute("aria-pressed", String(on));
    });

    // Hovering a card or its passage highlights both.
    const pair = (event, on) => {
      const target = event.target.closest("[data-card], .s");
      if (!target || !doc.contains(target)) return;
      const id = target.dataset.card || target.dataset.s;
      doc.querySelectorAll(`[data-card="${id}"], .s[data-s="${id}"]`).forEach((node) => node.classList.toggle("hot", on));
    };
    doc.addEventListener("mouseover", (event) => pair(event, true));
    doc.addEventListener("mouseout", (event) => pair(event, false));

    root.querySelectorAll("[data-mode]").forEach((button) => {
      button.addEventListener("click", () => {
        root.classList.toggle("is-viewing", button.dataset.mode === "viewing");
        setPressed(root.querySelectorAll("[data-mode]"), button);
      });
    });

    root.querySelectorAll("[data-surface]").forEach((button) => {
      button.addEventListener("click", () => {
        const markdown = button.dataset.surface === "markdown";
        setPressed(root.querySelectorAll("[data-surface]"), button);
        doc.hidden = markdown;
        source.hidden = !markdown;
        if (markdown) renderSource();
      });
    });

    // Markdown view: the accepted text, with gutter marks for open suggestions
    // and comments. Removed text and pending insertions are left out.
    function renderSource() {
      const lines = [];
      doc.querySelectorAll(".doc-title, .doc-h2, .row > p").forEach((block) => {
        if (lines.length) lines.push({ text: "" });
        if (block.matches(".doc-title")) {
          lines.push({ text: `# ${block.textContent}`, heading: true });
        } else if (block.matches(".doc-h2")) {
          lines.push({ text: `## ${block.textContent}`, heading: true });
        } else {
          const clone = block.cloneNode(true);
          clone.querySelectorAll("ins, .gone").forEach((node) => node.remove());
          clone.querySelectorAll("code").forEach((node) => { node.textContent = `\`${node.textContent}\``; });
          lines.push({
            text: clone.textContent,
            suggestion: Boolean(block.querySelector(".s")),
            comment: Boolean(block.querySelector("mark.c")),
          });
        }
      });

      source.replaceChildren(...lines.map((line, i) => {
        const row = el("span", "ln");
        const n = el("span", "n", String(i + 1));
        const gutter = el("span", "g");
        if (line.suggestion) gutter.append(icon("M3 13l1-3.5L10.5 3 13 5.5 6.5 12 3 13z"));
        if (line.comment) gutter.append(icon("M3 4h10v6.5H7L4 13v-2.5H3z"));
        const body = el("span", line.heading ? "md-h" : "", line.text);
        row.append(n, gutter, body);
        return row;
      }));
    }

    function icon(d) {
      const ns = "http://www.w3.org/2000/svg";
      const svg = document.createElementNS(ns, "svg");
      svg.setAttribute("viewBox", "0 0 16 16");
      svg.setAttribute("aria-hidden", "true");
      const path = document.createElementNS(ns, "path");
      path.setAttribute("d", d);
      svg.append(path);
      return svg;
    }

    render();
  }

  function setPressed(buttons, active) {
    buttons.forEach((button) => button.setAttribute("aria-pressed", String(button === active)));
  }

  function el(tag, className, textContent) {
    const node = document.createElement(tag);
    if (className) node.className = className;
    if (textContent !== undefined) node.textContent = textContent;
    return node;
  }

  function setUpCopy() {
    document.querySelectorAll(".code").forEach((block) => {
      const button = block.querySelector("[data-copy]");
      if (!button) return;
      if (!navigator.clipboard) {
        button.closest(".code-head").hidden = true;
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
})();
