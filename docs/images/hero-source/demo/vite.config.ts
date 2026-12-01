// Vite config of the screenshot demo: serves this folder, loads the real UI from ui/src and swaps
// the two Tauri modules the UI imports for fakes. Not part of the app build (root vite.config.ts).
import { fileURLToPath } from 'node:url';
import { defineConfig } from 'vite';

const here = (p: string): string => fileURLToPath(new URL(p, import.meta.url));

export default defineConfig({
  root: here('.'),
  publicDir: here('../../../../ui/public'),
  clearScreen: false,
  logLevel: 'warn',
  resolve: {
    alias: [
      { find: /^@tauri-apps\/api\/core$/, replacement: here('./fake-core.ts') },
      { find: /^@tauri-apps\/api\/event$/, replacement: here('./fake-event.ts') },
    ],
  },
  server: {
    host: '127.0.0.1',
    // Not 1420: that is the port of the app's own dev server.
    port: 14290,
    strictPort: false,
    fs: { allow: [here('../../../../')] },
  },
});
