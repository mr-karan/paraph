// Paraph landing page: copy buttons on the MCP and self-host code boxes.
(() => {
  "use strict";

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
