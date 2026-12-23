import react from "@vitejs/plugin-react";
import { defineConfig } from "vitest/config";

export default defineConfig({
  base: "/-/ui/",
  plugins: [react()],
  server: {
    // The development server takes data from a proxy started with the default address.
    proxy: { "/-/api": "http://127.0.0.1:4873" },
  },
  test: {
    environment: "jsdom",
    // Testing Library cleans up after each test only when `afterEach` is global.
    globals: true,
    unstubGlobals: true,
  },
});
