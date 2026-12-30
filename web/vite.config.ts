import react from '@vitejs/plugin-react'
import { defineConfig } from 'vite'

const server = 'http://127.0.0.1:47900'

export default defineConfig({
  plugins: [react()],
  // The server allows no `data:` addresses.
  build: { assetsInlineLimit: 0 },
  server: { proxy: { '/api': server, '/blobs': server } },
})
