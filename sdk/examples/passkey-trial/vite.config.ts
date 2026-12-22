import { defineConfig } from "vite";
import { derPlugin } from "../../vite.config";

// OpenSecret's Local WebAuthn policy only accepts http://localhost origins
// (5173 and 5174 by default), so the page must be served on exactly that host.
export default defineConfig({
  root: __dirname,
  plugins: [derPlugin()],
  assetsInclude: ["**/*.der"],
  server: {
    host: "localhost",
    port: 5173,
    strictPort: true
  }
});
