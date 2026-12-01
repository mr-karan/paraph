import tailwindcss from "@tailwindcss/vite";
import vue from "@vitejs/plugin-vue";
import { defineConfig } from "vite";
import wasm from "vite-plugin-wasm";

export default defineConfig({
  plugins: [vue(), tailwindcss(), wasm()],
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
