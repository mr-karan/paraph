set shell := ["bash", "-euo", "pipefail", "-c"]

default: check

wasm:
    cargo build -p paraph-core --target wasm32-unknown-unknown --profile wasm-release
    wasm-bindgen --target web --out-dir packages/loro-prosemirror/src/wasm/paraph-core target/wasm32-unknown-unknown/wasm-release/paraph_core.wasm
    wasm-opt -Oz --enable-bulk-memory --enable-nontrapping-float-to-int --enable-sign-ext --enable-mutable-globals --enable-reference-types -o packages/loro-prosemirror/src/wasm/paraph-core/paraph_core_bg.opt.wasm packages/loro-prosemirror/src/wasm/paraph-core/paraph_core_bg.wasm
    mv packages/loro-prosemirror/src/wasm/paraph-core/paraph_core_bg.opt.wasm packages/loro-prosemirror/src/wasm/paraph-core/paraph_core_bg.wasm

web-install:
    bun install --frozen-lockfile

web-typecheck: wasm
    cd packages/loro-prosemirror && bun run typecheck
    cd web && bun run typecheck

web-build: wasm
    cd packages/loro-prosemirror && bun run typecheck
    cd web && bun run build

build: web-build
    cargo build --workspace

release: web-build
    cargo build --release --locked --bin paraph

version-check:
    scripts/check-version.sh

fmt-check:
    cargo fmt --all -- --check

clippy: web-build
    cargo clippy --workspace --all-targets -- -D warnings
    cargo clippy -p paraph-core --target wasm32-unknown-unknown --profile wasm-release -- -D warnings

web-test:
    bun test scripts packages

test: web-build web-test
    cargo test --workspace

verify-spike-a: build
    timeout --kill-after=10 180 bun scripts/verify-spike-a.mjs

verify-spike-b: build
    timeout --kill-after=10 180 bun scripts/verify-spike-b.mjs

verify-milestone-2: build
    timeout --kill-after=10 240 bun scripts/verify-milestone-2.mjs

verify-milestone-3: build
    timeout --kill-after=10 240 bun scripts/verify-milestone-3.mjs

verify-milestone-4: build
    timeout --kill-after=10 240 bun scripts/verify-milestone-4.mjs

verify-milestone-5: build
    timeout --kill-after=10 240 bun scripts/verify-milestone-5.mjs

verify-milestone-6: build
    timeout --kill-after=10 240 bun scripts/verify-milestone-6.mjs

verify-milestone-7: build
    timeout --kill-after=10 240 bun scripts/verify-milestone-7.mjs

verify-milestone-8: build
    timeout --kill-after=10 240 bun scripts/verify-milestone-8.mjs

verify-milestone-9: build
    timeout --kill-after=10 240 bun scripts/verify-milestone-9.mjs

verify-milestone-10: build
    timeout --kill-after=10 240 bun scripts/verify-milestone-10.mjs

verify-milestone-12: build
    timeout --kill-after=10 240 bun scripts/verify-milestone-12.mjs

verify-milestone-13: build
    timeout --kill-after=10 240 bun scripts/verify-milestone-13.mjs

verify-milestone-14: build
    timeout --kill-after=10 240 bun scripts/verify-milestone-14.mjs

verify-demo: build
    timeout --kill-after=10 240 bun scripts/verify-demo.mjs

verify-recovery: web-build
    timeout --kill-after=10 120 bun scripts/verify-recovery.mjs

check: version-check fmt-check clippy test verify-spike-a verify-spike-b verify-milestone-2 verify-milestone-3 verify-milestone-4 verify-milestone-5 verify-milestone-6 verify-milestone-7 verify-milestone-8 verify-milestone-9 verify-milestone-10 verify-milestone-12 verify-milestone-13 verify-milestone-14 verify-demo verify-recovery
