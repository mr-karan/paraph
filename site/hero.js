// Replays the three edits in the hero editor. The markup already shows the finished document,
// so without this script, or with reduced motion, the page keeps that frame.
(() => {
  const mock = document.querySelector(".mock");
  if (!mock || !window.IntersectionObserver || matchMedia("(prefers-reduced-motion: reduce)").matches) return;

  // A range is a span of the document that one person selects or types, with their caret.
  const ranges = {};
  for (const el of mock.querySelectorAll("[data-r]")) {
    const range = { el, text: el.textContent, rest: new Text(), caret: el.parentNode.querySelector(".m-caret") };
    ranges[el.dataset.r] = range;
    el.after(range.rest);
  }
  const { cut, typed, word, quote } = ranges;
  const cards = Object.fromEntries([...mock.querySelectorAll("[data-card]")].map((el) => [el.dataset.card, el]));
  const count = mock.querySelector("[data-count]");

  // Puts the caret after the first `length` characters. Typed text has nothing after the caret.
  function place(range, length) {
    range.el.textContent = range.text.slice(0, length);
    range.rest.data = range === typed ? "" : range.text.slice(length);
    if (range.caret.previousSibling !== range.el) range.el.after(range.caret);
  }

  function reset() {
    for (const range of [typed, cut, word, quote]) {
      range.el.classList.remove("picked", "done");
      range.caret.classList.remove("on");
      place(range, 0);
    }
    for (const card of Object.values(cards)) card.classList.remove("on");
    count.textContent = 0;
  }

  const steps = [];
  const at = (time, run) => steps.push([time, run]);
  // Moves the caret through the range one character at a time and returns when it ends.
  function sweep(start, range, pace) {
    for (let n = 1; n <= range.text.length; n++) at(start + n * pace, () => place(range, n));
    return start + range.text.length * pace;
  }
  function select(start, range, pace) {
    at(start, () => range.el.classList.add("picked"));
    const end = sweep(start, range, pace) + 320;
    at(end, () => range.el.classList.replace("picked", "done"));
    return end;
  }
  const arrive = (time, range) => at(time, () => range.caret.classList.add("on"));
  const show = (time, name) => at(time, () => {
    // The new card jumps to its place while hidden, then fades in there.
    const card = cards[name];
    card.style.transition = "none";
    align(name);
    card.offsetWidth;
    card.style.transition = "";
    card.classList.add("on");
  });

  // Lines the card up with its text and moves the cards above it up to make room.
  const rail = mock.querySelector(".m-rail");
  const anchors = { priya: cut, jonas: word, maya: quote };
  function align(active) {
    const top = rail.getBoundingClientRect().top;
    const u = rail.getBoundingClientRect().width / 316;
    const shown = Object.keys(cards).filter((name) => name === active || cards[name].classList.contains("on"));
    let next = (anchors[active].el.getClientRects()[0]?.top - top) / u - 6;
    for (const name of shown.slice(0, shown.indexOf(active) + 1).reverse()) {
      const height = cards[name].getBoundingClientRect().height / u;
      const want = (anchors[name].el.getClientRects()[0]?.top - top) / u - 6;
      next = name === active ? next : Math.min(want, next - height - 10);
      cards[name].style.setProperty("--top", Math.max(0, next).toFixed(1));
    }
  }

  at(0, () => mock.classList.remove("fading"));

  // Priya replaces a sentence.
  arrive(500, cut);
  let time = select(1300, cut, 24) + 350;
  at(time, () => typed.el.classList.add("done"));
  time = sweep(time, typed, 58);
  show(time + 250, "priya");

  // Jonas crosses out a word.
  arrive(3000, word);
  show(select(time + 700, word, 50) + 250, "jonas");

  // Maya selects a clause and comments on it.
  arrive(5400, quote);
  time = select(time + 2100, quote, 22);
  show(time + 150, "maya");
  at(time + 150, () => { count.textContent = 1; });

  at(time + 4600, () => mock.classList.add("fading"));
  at(time + 5100, reset);
  const length = time + 5300;
  steps.sort((a, b) => a[0] - b[0]);

  // The clock only advances while the hero is on screen and the tab is visible.
  let next = 0;
  let clock = 0;
  let since;
  let timer;
  let onScreen = false;

  function run() {
    clock += performance.now() - since;
    since = performance.now();
    while (next < steps.length && steps[next][0] <= clock) steps[next++][1]();
    if (next === steps.length && clock >= length) next = clock = 0;
    timer = setTimeout(run, (next < steps.length ? steps[next][0] : length) - clock);
  }

  function update() {
    clearTimeout(timer);
    const playing = onScreen && !document.hidden;
    if (playing && since === undefined) {
      since = performance.now();
      run();
    } else if (!playing && since !== undefined) {
      clock += performance.now() - since;
      since = undefined;
    } else if (playing) {
      run();
    }
  }

  mock.classList.add("live");
  reset();
  new IntersectionObserver(([entry]) => {
    onScreen = entry.isIntersecting;
    update();
  }, { threshold: 0.2 }).observe(mock);
  document.addEventListener("visibilitychange", update);
})();
