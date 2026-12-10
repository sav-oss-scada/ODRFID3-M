import { defineConfig } from "vite";

// npm run dev — интерфейс на :5173, запросы /api уходят на бэкенд :8080.
export default defineConfig({
  server: {
    proxy: {
      "/api": "http://127.0.0.1:8080",
    },
  },
  build: {
    outDir: "dist",
  },
});
