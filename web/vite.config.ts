import { defineConfig } from "vite";
import react from "@vitejs/plugin-react";

// The app is served from <base>/web/ inside the classic tt-rss docroot,
// next to the frozen Dojo UI (see docs/22, decision 5). Asset URLs are
// therefore absolute under that base.
export default defineConfig({
  plugins: [react()],
  base: "/tt-rss/web/",
  build: {
    outDir: "dist",
    emptyOutDir: true,
  },
});
