// Paraph landing page. Three small behaviours, no dependencies:
// 1. the live review scene in the hero, 2. the multi-agent MCP step-through, 3. the copy buttons.
(() => {
  "use strict";

  const scene = document.querySelector("[data-scene]");
  if (scene) {
    const ids = ["1", "2", "3"];
    const fresh = () => Object.fromEntries(ids.map((id) => [id, "open"]));
    let state = fresh();
    let previous = null;
    let toastTimer;

    const one = (selector) => scene.querySelector(selector);
    const strip = one("[data-strip]");
    const count = one("[data-count]");
    const pill = one("[data-pill]");
    const pillLabel = one("[data-pill-label]");
    const empty = one("[data-empty]");
    const toast = one("[data-toast]");
    const toastText = one("[data-toast-text]");
    const undo = one("[data-undo]");
    const live = one("[data-live]");
    const card = (id) => one(`[data-card="${id}"]`);
    const marks = (id) => scene.querySelectorAll(`[data-s="${id}"]`);

    const render = () => {
      for (const id of ids) {
        const value = state[id];
        card(id).hidden = value !== "open";
        for (const mark of marks(id)) {
          mark.classList.remove("suggestion-highlighted");
          if (value === "open") mark.removeAttribute("data-state");
          else mark.dataset.state = value;
        }
      }
      const open = ids.filter((id) => state[id] === "open").length;
      const edits = ids.filter((id) => state[id] === "accepted").length;
      // The strip stays mounted so that the document does not jump.
      strip.toggleAttribute("data-done", open === 0);
      count.textContent =
        open === 0 ? "All suggestions resolved" : `${open} ${open === 1 ? "suggestion" : "suggestions"}`;
      empty.hidden = open !== 0;
      const nextPillText = edits
        ? `Approved (outdated · +${edits} ${edits === 1 ? "edit" : "edits"})`
        : "Approved 1/1";
      const pillChanged = pillLabel.textContent !== nextPillText;
      pillLabel.textContent = nextPillText;
      pill.classList.toggle("badge-ok", edits === 0);
      pill.classList.toggle("badge-review", edits > 0);
      if (pillChanged && previous) {
        pill.classList.remove("is-changed");
        void pill.offsetWidth;
        pill.classList.add("is-changed");
      }
    };

    const hideToast = () => {
      clearTimeout(toastTimer);
      const hadFocus = toast.contains(document.activeElement);
      toast.hidden = true;
      if (hadFocus) firstControl().focus({ preventScroll: true });
    };

    const firstControl = () => one("[data-card]:not([hidden]) [data-act]") || one("[data-reset]");

    const say = (message) => {
      live.textContent = "";
      requestAnimationFrame(() => (live.textContent = message));
    };

    const decide = (targets, action, message, byKeyboard) => {
      if (!targets.length) return;
      previous = { ...state };
      for (const id of targets) state[id] = action === "accept" ? "accepted" : "rejected";
      render();
      toastText.textContent = message;
      toast.hidden = false;
      say(action === "accept" ? `${message}. The approval is now outdated.` : `${message}.`);
      // A keyboard user loses the button they pressed, so focus goes to Undo.
      // A pointer user keeps their place.
      if (byKeyboard) undo.focus({ preventScroll: true });
      clearTimeout(toastTimer);
      // Same 5 seconds as the app. It waits while the toast has focus.
      toastTimer = setTimeout(function tick() {
        if (toast.contains(document.activeElement)) toastTimer = setTimeout(tick, 2000);
        else hideToast();
      }, 5000);
    };

    scene.addEventListener("click", (event) => {
      const button = event.target.closest("button");
      if (!button) {
        const mark = event.target.closest("[data-s]");
        if (mark && state[mark.dataset.s] === "open") {
          const targetCard = card(mark.dataset.s);
          const acceptBtn = targetCard?.querySelector('[data-act="accept"]');
          if (acceptBtn) acceptBtn.focus({ preventScroll: true });
        }
        return;
      }
      const byKeyboard = event.detail === 0;
      const verb = (action) => (action === "accept" ? "Accepted" : "Rejected");

      if (button.dataset.act) {
        const id = button.closest("[data-card]").dataset.card;
        decide([id], button.dataset.act, `${verb(button.dataset.act)} suggestion`, byKeyboard);
      } else if (button.dataset.all) {
        const open = ids.filter((id) => state[id] === "open");
        const noun = open.length === 1 ? "1 suggestion" : `${open.length} suggestions`;
        decide(open, button.dataset.all, `${verb(button.dataset.all)} ${noun}`, byKeyboard);
      } else if (button === undo && previous) {
        state = previous;
        previous = null;
        render();
        hideToast();
        say("Decision undone.");
        if (byKeyboard) firstControl().focus({ preventScroll: true });
      } else if ("dismiss" in button.dataset) {
        hideToast();
      } else if ("reset" in button.dataset) {
        state = fresh();
        previous = null;
        render();
        hideToast();
        say("Example reset. 3 suggestions.");
        if (byKeyboard) firstControl().focus({ preventScroll: true });
      }
    });

    // Escape closes the toast. Listen on the document: after a pointer click hides
    // the clicked card, focus falls back to <body>, outside the scene.
    document.addEventListener("keydown", (event) => {
      if (event.key === "Escape" && !toast.hidden) hideToast();
    });

    // A card highlights its marks in the text, and a mark highlights its card,
    // as SuggestionCard.vue does with hoveredId.
    const link = (id, on) => {
      if (!id || state[id] !== "open") on = false;
      if (!id) return;
      card(id).classList.toggle("suggestion-focused", on);
      for (const mark of marks(id)) mark.classList.toggle("suggestion-highlighted", on);
    };
    const idOf = (target) => {
      const el = target instanceof Element ? target.closest("[data-card], [data-s]") : null;
      return el ? el.dataset.card || el.dataset.s : null;
    };
    for (const [type, on] of [
      ["pointerover", true],
      ["pointerout", false],
      ["focusin", true],
      ["focusout", false],
    ]) {
      scene.addEventListener(type, (event) => link(idOf(event.target), on));
    }

    render();
  }

  const flow = document.querySelector("[data-agent-flow]");
  if (flow) {
    const items = [...flow.querySelectorAll("[data-flow-item]")];
    const buttons = [...flow.querySelectorAll("[data-flow-step]")];
    const prevBtn = flow.querySelector("[data-flow-prev]");
    const nextBtn = flow.querySelector("[data-flow-next]");
    const pos = flow.querySelector("[data-flow-pos]");
    const pill = flow.querySelector("[data-flow-pill]");
    const pillLabel = flow.querySelector("[data-flow-pill-label]");
    const live = flow.querySelector("[data-flow-live]");
    const total = buttons.length;
    let current = total;

    const setStep = (step, announce = false) => {
      current = Math.max(1, Math.min(total, step));
      flow.dataset.step = String(current);
      items.forEach((item) => item.classList.toggle("is-active", Number(item.dataset.flowItem) === current));
      buttons.forEach((btn) => btn.setAttribute("aria-pressed", String(Number(btn.dataset.flowStep) === current)));
      if (pos) pos.textContent = `${current} / ${total}`;
      if (prevBtn) prevBtn.disabled = current === 1;
      if (nextBtn) nextBtn.disabled = current === total;
      const accepted = current === total;
      if (pill && pillLabel) {
        pillLabel.textContent = accepted ? "Approved (outdated · +1 edit)" : "Approved 1/1";
        pill.classList.toggle("badge-review", accepted);
        pill.classList.toggle("badge-ok", !accepted);
      }
      if (announce && live) {
        const who = buttons[current - 1]?.querySelector(".flow-who")?.textContent || "";
        const fn =
          buttons[current - 1]?.querySelector(".flow-fn, .flow-human")?.textContent || "";
        live.textContent = `Step ${current} of ${total}: ${who}, ${fn}.`;
      }
    };

    flow.addEventListener("click", (event) => {
      const btn = event.target.closest("button");
      if (!btn) return;
      if (btn.dataset.flowStep) setStep(Number(btn.dataset.flowStep), true);
      else if (btn === prevBtn) setStep(current - 1, true);
      else if (btn === nextBtn) setStep(current + 1, true);
    });

    flow.querySelector(".flow-steps")?.addEventListener("keydown", (event) => {
      if (event.key !== "ArrowDown" && event.key !== "ArrowUp") return;
      const idx = buttons.indexOf(document.activeElement);
      if (idx === -1) return;
      event.preventDefault();
      const nextIdx = (idx + (event.key === "ArrowDown" ? 1 : -1) + total) % total;
      buttons[nextIdx].focus();
      setStep(nextIdx + 1, true);
    });

    setStep(total, false);
  }

  for (const box of document.querySelectorAll("[data-codebox]")) {
    const button = box.querySelector("[data-copy]");
    const label = box.querySelector("[data-copy-label]");
    const status = box.querySelector("[data-copy-status]");
    let timer;
    button.addEventListener("click", async () => {
      const panel = [...box.querySelectorAll("pre")].find((pre) => getComputedStyle(pre).visibility === "visible");
      let done = "Copied";
      try {
        await navigator.clipboard.writeText(panel.textContent.trim() + "\n");
      } catch {
        done = "Copy failed";
      }
      label.textContent = done;
      status.textContent = done === "Copied" ? "Copied to the clipboard" : "Could not copy. Select the text instead.";
      clearTimeout(timer);
      timer = setTimeout(() => {
        label.textContent = "Copy";
        status.textContent = "";
      }, 1800);
    });
  }
})();
