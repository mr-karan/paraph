const review = document.querySelector(".suggestion");
const controls = review.querySelector(".decision");
const inserted = review.querySelector("ins");
const undo = controls.querySelector('[data-action="undo"]');
let lastChoice;

controls.hidden = false;
controls.addEventListener("click", (event) => {
  const button = event.target.closest("button");
  if (!button) return;

  const action = button.dataset.action;
  const decided = action !== "undo";
  if (decided) lastChoice = button;
  inserted.hidden = action === "reject";
  review.classList.toggle("resolved", decided);
  for (const control of controls.querySelectorAll("button")) {
    control.hidden = control === undo ? !decided : decided;
  }
  controls.querySelector('[role="status"]').textContent =
    { accept: "Accepted", reject: "Rejected", undo: "" }[action];
  (decided ? undo : lastChoice).focus({ preventScroll: true });
});

const copy = document.querySelector(".copy");
const label = copy.querySelector("span");
const commands = document.querySelector(".terminal pre");
let timer;
copy.hidden = false;
copy.addEventListener("click", async () => {
  try {
    await navigator.clipboard.writeText(commands.textContent + "\n");
    label.textContent = "Copied";
  } catch {
    window.getSelection().selectAllChildren(commands);
    label.textContent = "Selected";
  }
  clearTimeout(timer);
  timer = setTimeout(() => { label.textContent = "Copy"; }, 2200);
});
