import { defineConfig, devices } from "@playwright/test";

const chromium = process.env.FOLD_BROWSER_CHROMIUM;

// The browser cases run by hand and at a release through `make browser-acceptance`, never in `make check`: each worker starts its own daemon and seeds its projects.
export default defineConfig({
  testDir: "./e2e",
  testMatch: "**/*.spec.ts",
  outputDir: "./e2e-results/artifacts",
  // The cases of a worker share its daemon and change its projects in order.
  fullyParallel: false,
  workers: 1,
  forbidOnly: true,
  retries: 0,
  timeout: 90_000,
  expect: { timeout: 15_000 },
  reporter: [
    ["list"],
    ["html", { outputFolder: "./e2e-results/report", open: "never" }],
  ],
  use: {
    trace: "retain-on-failure",
    screenshot: "only-on-failure",
    video: "off",
    ...(chromium ? { launchOptions: { executablePath: chromium } } : {}),
  },
  projects: [
    {
      name: "chromium",
      use: { ...devices["Desktop Chrome"] },
    },
  ],
});
