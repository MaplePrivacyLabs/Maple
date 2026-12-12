import { defineConfig } from "vite";
import path from "node:path";
import derPlugin from "./vite-der-plugin";
import { assertAuthBundleIsolation } from "./auth-build-boundary";
import { parseAuthEnvironment } from "./src/config/authEnvironment";

export default defineConfig({
  envDir: process.env.MAPLE_IGNORE_VITE_ENV_FILES === "1" ? false : undefined,
  esbuild: {
    jsx: "automatic"
  },
  plugins: [
    derPlugin(),
    {
      name: "auth-bundle-boundary",
      configResolved(config) {
        parseAuthEnvironment(config.env.VITE_AUTH_ENVIRONMENT);
      },
      generateBundle() {
        assertAuthBundleIsolation(this.getModuleIds(), __dirname);
      }
    }
  ],
  resolve: {
    alias: { "@": path.resolve(__dirname, "src") },
    dedupe: ["react", "react-dom"]
  },
  build: { outDir: "dist", emptyOutDir: true },
  server: { host: "127.0.0.1", port: 5174, strictPort: true }
});
