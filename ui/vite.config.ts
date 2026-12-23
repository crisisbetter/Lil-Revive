import react from "@vitejs/plugin-react";
import { defineConfig } from "vite";

export default defineConfig({ plugins: [react()], clearScreen: false, build: { target: "chrome110", assetsInlineLimit: 0 } });
