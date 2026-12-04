import { defineConfig } from 'vitest/config'
import path from 'path'

export default defineConfig({
  resolve: {
    alias: {
      '@': path.resolve(import.meta.dirname, './src'),
    },
  },
  test: {
    includeSource: ['src/**/*.ts'],
    exclude: ['test/browser/**', 'node_modules/**'],
  },
})
