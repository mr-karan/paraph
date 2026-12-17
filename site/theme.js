// Runs before the page draws. Without a saved choice, the site follows the device.
(() => {
  const root = document.documentElement;
  const device = matchMedia("(prefers-color-scheme: dark)");
  const scheme = /\(prefers-color-scheme: (light|dark)\)/;
  let saved;
  try {
    saved = localStorage.getItem("theme");
  } catch {
    // Storage is blocked. The choice lasts until the page closes.
  }

  // <source> and <meta> see only the device setting, so a saved choice replaces that part of
  // their media query with one that always or never matches.
  function point(element) {
    const media = (element.dataset.media ??= element.getAttribute("media"));
    element.setAttribute("media", !saved ? media :
      media.replace(scheme, (_, name) => name === saved ? "(min-width: 0)" : "(max-width: 0)"));
  }

  function apply() {
    const dark = saved ? saved === "dark" : device.matches;
    root.dataset.theme = dark ? "dark" : "light";
    document.querySelectorAll("source[media], meta[media]").forEach(point);
    document.querySelector(".theme")?.setAttribute("aria-pressed", dark);
  }

  apply();
  // Pictures must be right before their first download starts.
  const parsing = new MutationObserver((changes) => {
    for (const { addedNodes } of changes) {
      for (const node of addedNodes) if (node.matches?.("source[media], meta[media]")) point(node);
    }
  });
  if (saved) parsing.observe(root, { childList: true, subtree: true });
  document.addEventListener("DOMContentLoaded", () => {
    parsing.disconnect();
    apply();
  });
  device.addEventListener("change", apply);

  document.addEventListener("click", (event) => {
    if (!event.target.closest(".theme")) return;
    const next = root.dataset.theme === "dark" ? "light" : "dark";
    // Choosing what the device already uses goes back to following it.
    saved = next === (device.matches ? "dark" : "light") ? null : next;
    try {
      if (saved) localStorage.setItem("theme", saved);
      else localStorage.removeItem("theme");
    } catch {
      // See above.
    }
    apply();
  });
})();
