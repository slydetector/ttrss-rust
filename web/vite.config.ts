import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

// The app is served from <base>/web/ inside the classic tt-rss docroot,
// next to the frozen Dojo UI (see docs/22, decision 5). Asset URLs are
// RELATIVE (base "./"): the app must work under any TTRSS_SELF_URL_PATH
// (the classic docroot is served byte-for-byte from a frozen build, so the
// base path cannot be baked in at build time). The app's own XHRs are
// relative too (../backend.php, csrf.json).
export default defineConfig({
  plugins: [react()],
  base: "./",
  build: {
    outDir: "dist",
    emptyOutDir: true,
  },
});
