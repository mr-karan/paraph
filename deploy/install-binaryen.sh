#!/usr/bin/env bash
set -euo pipefail

destination=${1:?Pass the directory for wasm-opt}
version=133

case "$(uname -m)" in
    x86_64)
        arch=x86_64
        sha256=2dc9c7813f5375db93d96ead4b78222fcc3e2677bbb832297af4797782a37489
        ;;
    aarch64)
        arch=aarch64
        sha256=89c07ea56faf38d0fbecf36ca8ec0721756716185f265b568e133d427f299bf8
        ;;
    *)
        printf 'Binaryen installer requires x86_64 or aarch64 Linux\n' >&2
        exit 1
        ;;
esac

scratch=$(mktemp -d)
trap 'rm -rf "$scratch"' EXIT
release="binaryen-version_${version}"
archive="$scratch/binaryen.tar.gz"

curl -fsSL --connect-timeout 15 --max-time 180 --retry 3 \
    "https://github.com/WebAssembly/binaryen/releases/download/version_${version}/${release}-${arch}-linux.tar.gz" \
    -o "$archive"
printf '%s  %s\n' "$sha256" "$archive" | sha256sum --check
tar -xzf "$archive" -C "$scratch" "$release/bin/wasm-opt"
install -Dm755 "$scratch/$release/bin/wasm-opt" "$destination/wasm-opt"
