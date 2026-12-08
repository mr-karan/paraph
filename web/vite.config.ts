import { existsSync } from "node:fs";
import tailwindcss from "@tailwindcss/vite";
import vue from "@vitejs/plugin-vue";
import { defineConfig, type Plugin } from "vite";
import wasm from "vite-plugin-wasm";

const documentFonts = [
  "newsreader-normal.woff2",
  "plus-jakarta-sans-normal.woff2",
  "jetbrains-mono-normal.woff2",
];

const documentHtml: Plugin = {
  name: "paraph-document-html",
  apply: "build",
  generateBundle: {
    order: "post",
    handler(_options, bundle) {
      const index = bundle["index.html"];
      if (index?.type !== "asset" || typeof index.source !== "string") {
        this.error("Vite did not emit index.html for the document page.");
      }

      const outputs = Object.values(bundle);
      const editor = outputs.find((output) =>
        output.type === "chunk" && output.name === "ParaphEditor",
      );
      const core = outputs.find((output) =>
        output.type === "asset" && /\/paraph_core_bg-[^/]+\.wasm$/.test(output.fileName),
      );
      if (!editor) this.error("Vite did not emit the ParaphEditor chunk.");
      const missingFont = documentFonts.find(
        (font) => !existsSync(new URL(`public/fonts/${font}`, import.meta.url)),
      );
      if (missingFont) this.error(`The document page preloads a missing font: ${missingFont}.`);
      if (!core) this.error("Vite did not emit the Paraph Core WASM asset.");

      const modules = new Set<string>();
      const styles = new Set<string>();
      function collectImports(file: string) {
        const chunk = bundle[file];
        if (chunk?.type !== "chunk" || modules.has(file)) return;
        modules.add(file);
        chunk.imports.forEach(collectImports);
        chunk.viteMetadata?.importedCss.forEach((style) => styles.add(style));
      }
      collectImports(editor.fileName);

      const html = index.source;
      const needsPreload = (file: string) =>
        !html.includes(`href="/${file}"`) && !html.includes(`src="/${file}"`);
      const preloads = [
        `<link rel="preload" as="fetch" href="/${core.fileName}" crossorigin>`,
        ...[...modules].filter(needsPreload).map((file) =>
          `<link rel="modulepreload" href="/${file}" crossorigin>`,
        ),
        ...[...styles].filter(needsPreload).map((file) =>
          `<link rel="preload" as="style" href="/${file}" crossorigin>`,
        ),
        ...documentFonts.map((font) =>
          `<link rel="preload" as="font" type="font/woff2" href="/fonts/${font}" crossorigin>`,
        ),
      ];

      this.emitFile({
        type: "asset",
        fileName: "document.html",
        source: html.replace("</head>", `  ${preloads.join("\n    ")}\n  </head>`),
      });
    },
  },
};

export default defineConfig({
  plugins: [vue(), tailwindcss(), wasm(), documentHtml],
  build: {
    target: "es2022",
    outDir: "dist",
    emptyOutDir: true,
    rollupOptions: {
      output: {
        onlyExplicitManualChunks: true,
        manualChunks(id) {
          if (/\/node_modules\/(?:lowlight|highlight\.js)\//.test(id)) return "syntax";
          if (/\/node_modules\/(?:@tiptap\/[^/]+|prosemirror-[^/]+)\//.test(id)) return "prosemirror";
          if (/\/node_modules\/(?:@codemirror\/[^/]+|@lezer\/[^/]+)\//.test(id)) return "codemirror";
        },
      },
    },
  },
});
