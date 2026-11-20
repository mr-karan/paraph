set shell := ["bash", "-euo", "pipefail", "-c"]

default: check

wasm:
    cargo build -p paraph-core --target wasm32-unknown-unknown --release
    wasm-bindgen --target web --out-dir web/src/wasm/paraph-core target/wasm32-unknown-unknown/release/paraph_core.wasm
    wasm-opt -Oz --enable-bulk-memory --enable-nontrapping-float-to-int --enable-sign-ext --enable-mutable-globals --enable-reference-types -o web/src/wasm/paraph-core/paraph_core_bg.opt.wasm web/src/wasm/paraph-core/paraph_core_bg.wasm
    mv web/src/wasm/paraph-core/paraph_core_bg.opt.wasm web/src/wasm/paraph-core/paraph_core_bg.wasm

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

fmt-check:
    cargo fmt --all -- --check

clippy: web-build
    cargo clippy --workspace --all-targets -- -D warnings

test: web-build
    cargo test --workspace

verify-spike-a: build
    bun scripts/verify-spike-a.mjs

verify-spike-b: build
    bun scripts/verify-spike-b.mjs

check: fmt-check clippy test verify-spike-a verify-spike-b
