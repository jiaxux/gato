import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";

const host = process.env.TAURI_DEV_HOST;

export default defineConfig({
  plugins: [react(), tailwindcss()],
  clearScreen: false,
  build: {
    rollupOptions: {
      output: {
        manualChunks(id) {
          if (id.includes("node_modules")) {
            if (
              id.includes("/react/") ||
              id.includes("/react-dom/") ||
              id.includes("/scheduler/")
            ) {
              return "vendor-react";
            }
            // Keep @xterm/addon-webgl in its own dynamic lazy chunk
            if (id.includes("/@xterm/") && !id.includes("@xterm/addon-webgl")) {
              return "vendor-xterm";
            }
            // Keep dynamically imported math & PDF engines in dedicated lazy chunks
            if (id.includes("/katex/")) {
              return "vendor-katex";
            }
            if (id.includes("/pdfjs-dist/")) {
              return "vendor-pdfjs";
            }
          }
          return undefined;
        },
      },
    },
  },
  server: {
    port: 1420,
    strictPort: true,
    host: host || false,
    hmr: host
      ? {
          protocol: "ws",
          host,
          port: 1421,
        }
      : undefined,
    watch: {
      ignored: ["**/src-tauri/**"],
    },
  },
  test: {
    environment: "jsdom",
    globals: true,
  },
});
