import { writeFileSync } from "node:fs";
import { fileURLToPath, URL } from "node:url";
import { svelte } from "@sveltejs/vite-plugin-svelte";
import { preferencesScript } from "@ui-sdk/core";
import laravel from "laravel-vite-plugin";
import { defineConfig } from "vite";
import { colorScheme } from "./resources/js/lib/color-scheme.ts";

export default defineConfig({
  plugins: [
    laravel({
      input: "resources/js/app.ts",
      refresh: ["resources/views/**"],
      // The Rust server uses HTTP by default.
      detectTls: false,
    }),
    svelte(),
    {
      // The root view includes this before anything else, so a saved color scheme never flashes
      // the default. It is a view, not a public file, so it is never served on its own.
      name: "preferences-script",
      buildStart() {
        writeFileSync(
          fileURLToPath(new URL("./resources/views/preferences.html", import.meta.url)),
          `<script>${preferencesScript([colorScheme])}</script>\n`,
        );
      },
    },
  ],
  resolve: {
    alias: { $lib: fileURLToPath(new URL("./resources/js/lib", import.meta.url)) },
  },
  server: {
    host: "localhost",
    // The app writes to storage/ and Cargo to target/, and a local vault is notes, not code: none
    // of them is a change to the frontend.
    watch: { ignored: ["**/storage/**", "**/target/**", "**/vaults/**"] },
  },
});
