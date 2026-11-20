import type { LoroDoc } from "loro-crdt";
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
): Record<string, { expand: ExpandMode }> {
  const styles: Record<string, { expand: ExpandMode }> = {
    bold: { expand: "after" },
    italic: { expand: "after" },
    strike: { expand: "after" },
    code: { expand: "none" },
    link: { expand: "none" },
    suggestionInsert: { expand: "none" },
    suggestionDelete: { expand: "none" },
    suggestionFormat: { expand: "none" },
  };

  for (const [markName, markType] of Object.entries(schema.marks)) {
    if (NON_EXPANDING_MARKS.has(markName)) {
      styles[markName] = { expand: "none" };
    } else if (!(markName in styles)) {
      styles[markName] = {
        expand: markType.spec.inclusive !== false ? "after" : "none",
      };
    }
  }

  return styles;
}

export function configLoroTextStyle(doc: LoroDoc, schema: Schema): void {
  if (LORO_TEXT_STYLE_CACHE.has(doc)) {
    return;
  }
  LORO_TEXT_STYLE_CACHE.add(doc);

  doc.configTextStyle(getLoroTextStyle(schema));
  if (typeof doc.configDefaultTextStyle === "function") {
    doc.configDefaultTextStyle({ expand: "none" });
  }
}
