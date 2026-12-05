import { defineConfig } from 'vitest/config';
import { svelte } from '@sveltejs/vite-plugin-svelte';

// Development: run the backend separately (see docs/development.md) and proxy to it.
const backend = process.env.BM_BACKEND ?? 'http://127.0.0.1:8080';

export default defineConfig({
  plugins: [svelte()],
  build: {
    // Inline nothing: the server's CSP only allows same-origin scripts, styles and images.
    assetsInlineLimit: 0,
    target: 'es2022',
    sourcemap: false,
  },
  server: {
    proxy: {
      '/api': { target: backend, changeOrigin: false },
      '/health': { target: backend },
      '/metrics': { target: backend },
    },
  },
  test: {
    include: ['src/**/*.test.ts'],
  },
});
