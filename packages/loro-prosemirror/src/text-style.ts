import type { LoroDoc } from "./wasm";
import type { Schema } from "prosemirror-model";

const LORO_TEXT_STYLE_CACHE = new WeakSet<LoroDoc>();

type ExpandMode = "before" | "after" | "none" | "both";

const NON_EXPANDING_MARKS = new Set<string>([
  "code",
  "link",
  "suggestionInsert",
  "suggestionDelete",
  "suggestionFormat",
]);

function getLoroTextStyle(
  schema: Schema,
): Record<string, ExpandMode> {
  const styles: Record<string, ExpandMode> = {
    bold: "after",
    italic: "after",
    strike: "after",
    code: "none",
    link: "none",
    suggestionInsert: "none",
    suggestionDelete: "none",
    suggestionFormat: "none",
  };

  for (const [markName, markType] of Object.entries(schema.marks)) {
    if (NON_EXPANDING_MARKS.has(markName)) {
      styles[markName] = "none";
    } else if (!(markName in styles)) {
      styles[markName] = markType.spec.inclusive !== false ? "after" : "none";
    }
  }

  return styles;
}

export function configLoroTextStyle(doc: LoroDoc, schema: Schema): void {
  if (LORO_TEXT_STYLE_CACHE.has(doc)) {
    return;
  }
  LORO_TEXT_STYLE_CACHE.add(doc);

  doc.configTextStyles(JSON.stringify(getLoroTextStyle(schema)));
}
