import { CLIENT_HEADER, PLAN, SECOND_HUMAN } from "./support/fold";
import { expect, test } from "./support/fixtures";

test("a plan is reviewed in two browsers: the replaced version turns read-only and the second person publishes the exact latest version once", async ({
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

  await second.goto(`/p/${fold.plans}/plan-reviews/${PLAN}/2`);
  await expect(second.getByText("Search titles and labels")).toBeVisible();
  await second.getByRole("button", { name: "Approve and publish v2" }).click();
  await expect(
    second.getByRole("button", { name: "Approve and publish v2" }),
  ).toHaveCount(0);

  // The first person sees the recorded decision and the published task, never a second publication.
  await first.goto(`/p/${fold.plans}/plan-reviews/${PLAN}/2`);
  await expect(
    first.getByRole("button", { name: "Approve and publish v2" }),
  ).toHaveCount(0);
  await expect(first.getByText(SECOND_HUMAN).first()).toBeVisible();
  await first.goto(`/p/${fold.plans}/board`);
  await expect(
    first.getByRole("link", { name: "Search titles and labels" }),
  ).toHaveCount(1);
  await expect(
    first.getByRole("link", { name: "Search the board" }),
  ).toHaveCount(0);
});
