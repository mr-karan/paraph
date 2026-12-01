const CONTEXT_LINES = 3;
const MAX_LCS_CELLS = 1_000_000;

function splitLines(markdown: string): string[] {
  return markdown.match(/[^\n]*\n|[^\n]+$/g) ?? [];
}

function patchLine(prefix: " " | "-" | "+", line: string): string {
  return prefix + (line.endsWith("\n") ? line : line + "\n\\ No newline at end of file\n");
}

function changedLines(before: string[], after: string[]): string[] {
  const width = after.length + 1;
  const cells = (before.length + 1) * width;
  if (!before.length || !after.length || cells > MAX_LCS_CELLS) {
    // A single replacement is a valid patch when matching every line would cost too much.
    return [...before.map(line => patchLine("-", line)), ...after.map(line => patchLine("+", line))];
  }

  const lengths = new Uint32Array(cells);
  for (let i = before.length - 1; i >= 0; i -= 1) {
    for (let j = after.length - 1; j >= 0; j -= 1) {
      const cell = i * width + j;
      lengths[cell] = before[i] === after[j]
        ? 1 + (lengths[cell + width + 1] ?? 0)
        : Math.max(lengths[cell + 1] ?? 0, lengths[cell + width] ?? 0);
    }
  }

  const patch: string[] = [];
  let i = 0;
  let j = 0;
  while (i < before.length || j < after.length) {
    const oldLine = before[i];
    const newLine = after[j];
    const cell = i * width + j;
    if (oldLine !== undefined && oldLine === newLine) {
      patch.push(patchLine(" ", oldLine));
      i += 1;
      j += 1;
    } else if (oldLine !== undefined && (newLine === undefined || (lengths[cell + width] ?? 0) >= (lengths[cell + 1] ?? 0))) {
      patch.push(patchLine("-", oldLine));
      i += 1;
    } else if (newLine !== undefined) {
      patch.push(patchLine("+", newLine));
      j += 1;
    }
  }
  return patch;
}

export function unifiedMarkdownDiff(server: string, local: string): string {
  if (server === local) return "";

  const before = splitLines(server);
  const after = splitLines(local);
  const shorter = Math.min(before.length, after.length);
  let prefix = 0;
  while (prefix < shorter && before[prefix] === after[prefix]) prefix += 1;
  let suffix = 0;
  while (suffix < shorter - prefix && before.at(-1 - suffix) === after.at(-1 - suffix)) suffix += 1;

  const start = Math.max(0, prefix - CONTEXT_LINES);
  const oldEnd = before.length - suffix;
  const newEnd = after.length - suffix;
  const trailingContext = Math.min(CONTEXT_LINES, suffix);
  const oldCount = oldEnd + trailingContext - start;
  const newCount = newEnd + trailingContext - start;
  const oldStart = oldCount ? start + 1 : start;
  const newStart = newCount ? start + 1 : start;

  return [
    "--- server\n+++ local\n",
    `@@ -${oldStart},${oldCount} +${newStart},${newCount} @@\n`,
    ...before.slice(start, prefix).map(line => patchLine(" ", line)),
    ...changedLines(before.slice(prefix, oldEnd), after.slice(prefix, newEnd)),
    ...before.slice(oldEnd, oldEnd + trailingContext).map(line => patchLine(" ", line)),
  ].join("");
}
