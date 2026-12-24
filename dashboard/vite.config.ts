import { readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import tailwindcss from "@tailwindcss/vite";
import react from "@vitejs/plugin-react";
import license from "rollup-plugin-license";
import { defineConfig } from "vite";
import { viteSingleFile } from "vite-plugin-singlefile";

const here = (path: string) => fileURLToPath(new URL(path, import.meta.url));

// Code copied into src/, and packages that only add styles or fonts, which the license
// plugin doesn't see.
const copied = [
  { name: "Evil Charts, https://evilcharts.com (MIT)", file: "./src/registry/LICENSE" },
  { name: "Board UI, https://www.boardui.com (MIT)", file: "./src/components/LICENSE" },
  { name: "Inter typeface (OFL-1.1)", file: "./node_modules/@fontsource-variable/inter/LICENSE" },
  { name: "tailwindcss (MIT)", file: "./node_modules/tailwindcss/LICENSE" },
].map(({ name, file }) => `${name}\n\n${readFileSync(here(file), "utf8").trim()}`);

// Everything (scripts, styles, font) is built into one file, ../src/dashboard.html, which
// the Rust program embeds. The admin page never loads anything from the internet.
export default defineConfig({
  plugins: [
    react(),
    tailwindcss(),
    viteSingleFile(),
    license({
      thirdParty: {
        output: {
          file: here("./THIRD-PARTY-LICENSES.txt"),
          template: (dependencies) =>
            [
              "The lancache-rs admin page contains the following software.",
              ...copied,
              ...dependencies
                .map((d) => `${d.name} (${d.license})\n${d.homepage ?? ""}\n\n${d.licenseText ?? ""}`.trim())
                .sort(),
            ]
              .join(`\n\n${"-".repeat(80)}\n\n`) + "\n",
        },
      },
    }),
  ],
  resolve: { alias: { "@": here("./src") } },
  server: { open: "/dashboard.html", proxy: { "/api": "http://127.0.0.1:9581" } },
  build: {
    outDir: here("../src"),
    emptyOutDir: false,
    copyPublicDir: false,
    chunkSizeWarningLimit: 2000,
    rollupOptions: { input: here("./dashboard.html") },
  },
});
