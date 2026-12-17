for (const pre of document.querySelectorAll("article pre")) {
  const box = document.createElement("div");
  box.className = "code";
  pre.replaceWith(box);
  const button = document.createElement("button");
  button.type = "button";
  button.textContent = "Copy";
  box.append(pre, button);
  let timer;
  button.addEventListener("click", async () => {
    try {
      await navigator.clipboard.writeText(pre.textContent.trimEnd());
      button.textContent = "Copied";
    } catch {
      getSelection().selectAllChildren(pre);
      button.textContent = "Selected";
    }
    clearTimeout(timer);
    timer = setTimeout(() => { button.textContent = "Copy"; }, 2200);
  });
}

// On phones the page list scrolls sideways. Show the current page in it.
document.querySelector(".docs-nav [aria-current]").scrollIntoView({ block: "nearest", inline: "center" });
