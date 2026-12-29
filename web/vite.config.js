import { defineConfig } from 'vite';
import solid from 'vite-plugin-solid';

// Dev proxy target: defaults to the local Puck platform; set PUCK_API_TARGET
// (e.g. http://127.0.0.1:8001) to point at another backend.
const apiTarget = process.env.PUCK_API_TARGET || 'http://127.0.0.1:8000';

// Dev: `npm run dev` serves the workbench on 127.0.0.1:4318 and proxies /api
// to the Rust platform (PORT=8000 by default).
export default defineConfig({
  plugins: [solid()],
  base: './',
  server: {
    host: '127.0.0.1',
    port: 4318,
    strictPort: true,
    proxy: {
      '/api': { target: apiTarget, changeOrigin: false },
      '/healthz': { target: apiTarget, changeOrigin: false },
    },
  },
  build: {
    outDir: 'dist', emptyOutDir: true, target: 'es2020',
    rollupOptions: {
      output: {
        // Lazy viewer chunks keep stable URLs so an already-open tab can fetch
        // them after a deploy. The Rust static handler serves non-hashed
        // assets with `no-cache`; the entry/CSS/fonts stay hashed + immutable.
        chunkFileNames: 'assets/[name].js',
      },
    },
  },
});
