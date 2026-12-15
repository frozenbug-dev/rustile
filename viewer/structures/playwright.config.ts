import { defineConfig } from '@playwright/test'
export default defineConfig({
  webServer: {
    command: 'npm run build && npx vite preview --host 127.0.0.1 --port 5187 --strictPort',
    url: 'http://127.0.0.1:5187',
  },
  use: {
    baseURL: 'http://127.0.0.1:5187',
    launchOptions: { executablePath: process.env.CHROMIUM_PATH, args: ['--enable-unsafe-swiftshader'] },
  },
  testDir: 'tests',
  expect: { timeout: 12000 },
  timeout: 60000,
})
