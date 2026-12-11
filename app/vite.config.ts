/// <reference types="vitest/config" />
import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';

export default defineConfig({
  plugins: [react()],
  clearScreen: false,
  server: {
    port: 1420,
    strictPort: true,
  },
  test: {
    // Serve real CSS text to tests (tests/offlineFonts.test.ts scans it); vitest stubs CSS as empty by default.
    css: { include: /\.css(\?|$)/ },
  },
});
