import { defineConfig } from 'vite';
import react from '@vitejs/plugin-react';

const backendUrl = process.env.ESPHOME_UI_BACKEND_URL ?? 'http://127.0.0.1:6053';

export default defineConfig({
  plugins: [react()],
  server: {
    proxy: {
      '/api': {
        target: backendUrl,
        changeOrigin: true,
        ws: true,
      },
    },
  },
});
