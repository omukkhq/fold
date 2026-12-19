import type { Page } from "@playwright/test";
import { CLIENT_HEADER, SECOND_HUMAN } from "./support/fold";
import { expect, test } from "./support/fixtures";

/** Another person adds a task through the same route the New task screen uses. */
async function addTask(page: Page, slug: string, title: string) {
  const created = await page.request.post(`/api/v1/projects/${slug}/tasks`, {
    headers: CLIENT_HEADER,
    data: { title, description: "Added from a second browser." },
  });
  expect(created.status()).toBe(201);
}

function liveStatus(page: Page) {
  return page.getByRole("banner").getByRole("status");
}

test("a reload keeps the screen of a deep link", async ({ signIn, fold }) => {
  const page = await signIn();
  await page.goto(`/p/${fold.demo}/t/T-1`);
  const heading = page.getByRole("heading", {
    name: "Create the database schema",
  });
  await expect(heading).toBeVisible();
  await page.reload();
  await expect(page).toHaveURL(new RegExp(`/p/${fold.demo}/t/T-1$`));
  await expect(heading).toBeVisible();
});

test("an open board shows another person's change without a reload, also after the daemon restarts and the event stream reconnects", async ({
  signIn,
  fold,
}) => {
  const watcher = await signIn();
  const other = await signIn(SECOND_HUMAN);
  await watcher.goto(`/p/${fold.demo}/board`);
  await expect(liveStatus(watcher)).toHaveText("Live");
  // The page must not load again: a reload would hide a broken stream.
  await watcher.evaluate(() => {
    (window as Window & { foldNoReload?: boolean }).foldNoReload = true;
  });

  await addTask(other, fold.demo, "Show the release notes");
  await expect(
    watcher.getByRole("link", { name: "Show the release notes" }),
  ).toBeVisible();

  await fold.stop();
  await expect(liveStatus(watcher)).not.toHaveText("Live");
  await fold.restart();
  await expect(liveStatus(watcher)).toHaveText("Live", { timeout: 60_000 });
  await addTask(other, fold.demo, "Link the release notes from the menu");
  await expect(
    watcher.getByRole("link", { name: "Link the release notes from the menu" }),
  ).toBeVisible();
  expect(
    await watcher.evaluate(
      () => (window as Window & { foldNoReload?: boolean }).foldNoReload,
    ),
  ).toBe(true);
});
