// Browser end-to-end tests against the real server binary (no mocks): see e2e/server.ts.
import { defineConfig, devices } from '@playwright/test';
import os from 'node:os';
import path from 'node:path';

const port = Number(process.env.BM_E2E_PORT ?? 18181);
process.env.BM_E2E_DIR ??= path.join(os.tmpdir(), `bm-e2e-${port}`);
const executablePath = process.env.BM_E2E_CHROMIUM || undefined;

export default defineConfig({
  testDir: 'e2e',
  // One server with shared state: tests run in order.
  workers: 1,
  fullyParallel: false,
  // No retries: tests build on each other's server state, so a retry would start wrong.
  retries: 0,
  timeout: 60_000,
  expect: { timeout: 20_000 },
  reporter: process.env.CI ? [['list'], ['html', { open: 'never' }]] : 'list',
  use: {
    baseURL: `http://127.0.0.1:${port}`,
    httpCredentials: { username: 'admin', password: 'e2e-password' },
    trace: 'retain-on-failure',
    launchOptions: { executablePath },
  },
  projects: [
    { name: 'desktop', use: { ...devices['Desktop Chrome'] }, testIgnore: /mobile/ },
    {
      name: 'mobile',
      use: { ...devices['Pixel 7'], launchOptions: { executablePath } },
      testMatch: /mobile/,
      dependencies: ['desktop'],
    },
  ],
  webServer: {
    command: `node e2e/server.ts`,
    url: `http://127.0.0.1:${port}/health/live`,
    reuseExistingServer: false,
    timeout: 60_000,
    stdout: 'pipe',
    stderr: 'pipe',
    env: { BM_E2E_PORT: String(port) },
  },
});
