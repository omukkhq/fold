import { resolve } from "node:path";
import {
  test as base,
  expect,
  type BrowserContextOptions,
  type Page,
} from "@playwright/test";
import { Fold, SEED_HUMAN } from "./fold";

export { expect };

const SEED_TIMEOUT_MS = 600_000;

function required(name: string): string {
  const value = process.env[name];
  if (!value) {
    throw new Error(
      `${name} is not set; run the cases with make browser-acceptance, which builds fld and the web application first`,
    );
  }
  return resolve(value);
}

/** Opens the sign-in screen with a one-time link, as a person does with the link `fld web` prints, and waits until the application lets them in. */
export async function signInWithLink(page: Page, secret: string) {
  await page.goto(`/sign-in#link=${secret}`);
  await expect(page).not.toHaveURL(/\/sign-in/);
}

type SignIn = (
  human?: string,
  options?: BrowserContextOptions,
) => Promise<Page>;

interface WorkerFixtures {
  fold: Fold;
}

interface TestFixtures {
  /** A page of a new browser context, signed in as `human`. Each call is a separate person's browser with its own cookies and storage. */
  signIn: SignIn;
}

export const test = base.extend<TestFixtures, WorkerFixtures>({
  // Every case of a worker shares one daemon; a worker that restarts after a failure gets a fresh daemon and fresh projects.
  fold: [
    async ({ playwright }, provide) => {
      const fold = await Fold.create(
        required("FOLD_BROWSER_FLD"),
        required("FOLD_BROWSER_WEB_DIR"),
      );
      try {
        await fold.start();
        await fold.seedDemo();
        const api = await fold.signInApi(
          (options) => playwright.request.newContext(options),
          SEED_HUMAN,
        );
        try {
          await fold.seedPlans(api);
        } finally {
          await api.dispose();
        }
        await provide(fold);
      } finally {
        await fold.remove();
      }
    },
    { scope: "worker", timeout: SEED_TIMEOUT_MS },
  ],
  baseURL: async ({ fold }, provide) => {
    await provide(fold.baseURL);
  },
  signIn: async ({ browser, fold }, provide) => {
    const pages: Page[] = [];
    await provide(async (human = SEED_HUMAN, options = {}) => {
      const context = await browser.newContext({
        ...options,
        baseURL: fold.baseURL,
      });
      const page = await context.newPage();
      pages.push(page);
      await signInWithLink(page, await fold.signInSecret(human));
      return page;
    });
    for (const page of pages) {
      await page.context().close();
    }
  },
});
