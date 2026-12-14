import react from '@vitejs/plugin-react';
import { defineConfig } from 'vite';

export default defineConfig({
  plugins: [react()],
  clearScreen: false,
  build: {
    // Tauri loads fonts from the bundle under its same-origin policy.
    assetsInlineLimit: (path) => path.endsWith('.woff2') ? false : undefined,
  },
});
