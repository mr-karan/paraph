#!/usr/bin/env bash
# Alternate the frozen startup harness between two server binaries (A, B, A, B...)
# so warmup and machine drift favour neither, then print each side's medians.
#   scripts/perf-ab.sh <binary-A> <binary-B> [rounds] [runs-per-round]
set -euo pipefail
A=$1 B=$2 ROUNDS=${3:-2} RUNS=${4:-4}
DIR=$(cd "$(dirname "$0")" && pwd)
OUT=$(mktemp -d)
for r in $(seq 1 "$ROUNDS"); do
  for side in A B; do
    bin=$A; [ "$side" = B ] && bin=$B
    bun "$DIR/perf-startup.mjs" --bin "$bin" --runs "$RUNS" ${CASES:+--cases "$CASES"} 2>/dev/null | grep '"case"' | sed "s/^/$side /" >> "$OUT/samples"
  done
done
[ -s "$OUT/samples" ] || { echo "no samples; run perf-startup.mjs directly to see its error" >&2; exit 1; }
python3 - "$OUT/samples" <<'PY'
import json, sys, statistics as st
rows = {}
errors = {"A": 0, "B": 0}
for line in open(sys.argv[1]):
    side, js = line.split(" ", 1)
    d = json.loads(js)
    if d["ms"] is None: errors[side] += 1; continue
    errors[side] += d["failed"]
    rows.setdefault((d["case"], side), []).append(d["ms"])
for case in sorted({c for c, _ in rows}):
    a, b = rows.get((case, "A"), []), rows.get((case, "B"), [])
    ma, mb = st.median(a), st.median(b)
    print(f"{case:10} A {ma:7.0f} ({min(a)}-{max(a)}, n={len(a)})  B {mb:7.0f} ({min(b)}-{max(b)}, n={len(b)})  delta {100*(mb-ma)/ma:+.1f}%")
print("errors", errors)
PY
