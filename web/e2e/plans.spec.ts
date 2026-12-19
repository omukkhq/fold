import type { Page } from "@playwright/test";
import { CLIENT_HEADER, PLAN, SECOND_HUMAN } from "./support/fold";
import { expect, test } from "./support/fixtures";

test("a plan is reviewed in two browsers: the replaced version turns read-only and both people approve the exact latest version and it publishes once", async ({
  signIn,
  fold,
}) => {
  const first = await signIn();
  const second = await signIn(SECOND_HUMAN);
  const v1 = `/p/${fold.plans}/plan-reviews/${PLAN}/1`;

  await first.goto(`/p/${fold.plans}/plan-reviews`);
  await first.getByRole("link", { name: new RegExp(`^${PLAN} v1`) }).click();
  await expect(first).toHaveURL(new RegExp(`${v1}$`));
  await expect(
    first.getByRole("button", { name: "Approve and publish v1" }),
  ).toBeEnabled();
  await second.goto(v1);
  await expect(
    second.getByRole("button", { name: "Approve and publish v1" }),
  ).toBeEnabled();

  // The second person asks main for a change through the main thread; main prepares version 2.
  const sent = await second.request.post(
    `/api/v1/projects/${fold.plans}/main/messages`,
    {
      headers: CLIENT_HEADER,
      data: {
        body: "Please also match labels.",
        submission_id: crypto.randomUUID(),
      },
    },
  );
  expect(sent.status()).toBe(201);

  // Version 1 is replaced while both people look at it: neither can publish it.
  for (const page of [first, second]) {
    await expect(
      page
        .getByRole("status")
        .filter({ hasText: "A newer plan is available." }),
    ).toBeVisible();
    await expect(
      page.getByRole("button", { name: "Approve and publish v1" }),
    ).toHaveCount(0);
  }

  // Both people approve version 2 at the same moment; the tasks are published once.
  const v2 = `/p/${fold.plans}/plan-reviews/${PLAN}/2`;
  for (const page of [first, second]) {
    await page.goto(v2);
    await expect(
      page.getByText("Search titles and labels").first(),
    ).toBeVisible();
  }
  const approve = (page: Page) =>
    page.getByRole("button", { name: "Approve and publish v2" });
  await Promise.all([approve(first).click(), approve(second).click()]);
  for (const page of [first, second]) {
    await expect(approve(page)).toHaveCount(0);
    await expect(
      page.getByRole("status").filter({ hasText: "v2 · By" }),
    ).toBeVisible();
  }

  await first.goto(`/p/${fold.plans}/board`);
  await expect(
    first.getByRole("link", { name: "Search titles and labels" }),
  ).toHaveCount(1);
  await expect(
    first.getByRole("link", { name: "Search the board" }),
  ).toHaveCount(0);
});
