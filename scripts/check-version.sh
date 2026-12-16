#!/usr/bin/env bash
# Every release number in the site and the docs must match the workspace version.
set -euo pipefail
cd "$(dirname "$0")/.."
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
stale=$(grep -nEo 'v0\.[0-9]+\.[0-9]+|"(softwareVersion|version)": ?"[0-9.]+"' \
  site/index.html docs/self-hosting.md web/package.json | grep -vF "$version" || true)
if [ -n "$stale" ]; then
  printf 'These do not match version %s:\n%s\n' "$version" "$stale" >&2
  exit 1
fi
