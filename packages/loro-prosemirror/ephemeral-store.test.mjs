import { test } from "bun:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { CursorEphemeralStore } from "./src/index.ts";
import { initSync } from "./src/wasm/paraph-core/paraph_core.js";

initSync({ module: readFileSync(new URL("./src/wasm/paraph-core/paraph_core_bg.wasm", import.meta.url)) });

const user = (name) => ({ id: `user:${name}`, name, colorIndex: 0, avatarUrl: null });
const sleep = (ms) => new Promise((resolve) => setTimeout(resolve, ms));

test("an idle local user stays in their own presence list", async () => {
  const local = new CursorEphemeralStore("local", user("Maya"), "edit", "editing", 1_500);
  const remote = new CursorEphemeralStore("remote", user("Priya"), "edit", "editing", 1_500);
  try {
    local.apply(remote.encodeLocal());
    assert.deepEqual(Object.keys(local.getAll()).sort(), ["local", "remote"]);

    await sleep(4_000);

    assert.equal(local.getLocal()?.user.name, "Maya");
    assert.deepEqual(Object.keys(local.getAll()), ["local"], "a silent remote peer still expires");
  } finally {
    local.destroy();
    remote.destroy();
  }
}, 10_000);
