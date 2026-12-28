import { svelte } from '@sveltejs/vite-plugin-svelte'
import { defineConfig } from 'vite'

// In dev, forward API calls to a locally running `hashheater serve`.
export default defineConfig({
  plugins: [svelte()],
  server: {
    proxy: {
      '/api': { target: 'http://127.0.0.1:7878', ws: true, changeOrigin: true },
      '/metrics': { target: 'http://127.0.0.1:7878', changeOrigin: true },
    },
  },
})
