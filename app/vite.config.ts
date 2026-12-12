/// <reference types="vitest/config" />
import { fileURLToPath } from 'node:url';
import { defineConfig, searchForWorkspaceRoot } from 'vite';
import react from '@vitejs/plugin-react';

// The Auto-Detect engine imports the shared tuner core and its data from ../tools
// (one source of truth with the Node CLI), so the dev server must be allowed to serve it.
const sharedToolsDir = fileURLToPath(new URL('../tools', import.meta.url));
// The Controls list reads the shipped mouse and keyboard layout (assets/bindings.ini).
const sharedAssetsDir = fileURLToPath(new URL('../assets', import.meta.url));
// tests/controls.test.ts checks that layout against the shared Keymap crate's input names.
const runtimeInputDir = fileURLToPath(new URL('../crates/larp-hle/src/modules/gameinput', import.meta.url));
const runtimeKeymapDir = fileURLToPath(new URL('../crates/larp-keymap/src', import.meta.url));
// tests/outputSizes.test.ts checks the launcher's output sizes against the Runtime's settings.
const runtimeSettingsDir = fileURLToPath(new URL('../crates/larp-game/src', import.meta.url));

export default defineConfig({
  plugins: [react()],
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
    fs: {
      allow: [searchForWorkspaceRoot(process.cwd()), sharedToolsDir, sharedAssetsDir, runtimeInputDir, runtimeKeymapDir, runtimeSettingsDir],
    },
  },
  test: {
    // Serve real CSS text to tests (tests/offlineFonts.test.ts scans it); vitest stubs CSS as empty by default.
    css: { include: /\.css(\?|$)/ },
  },
});
