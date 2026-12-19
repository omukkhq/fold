import type { Page } from "@playwright/test";
import { CLIENT_HEADER, SECOND_HUMAN } from "./support/fold";
import { expect, test } from "./support/fixtures";

/** Fills the draft dialog with one required criterion and one milestone, the least a goal needs before it can be submitted. */
async function fillDraft(page: Page, outcome: string) {
  const dialog = page.getByRole("dialog");
  await dialog.getByLabel("Outcome", { exact: true }).fill(outcome);
  await dialog.getByRole("button", { name: "Add criterion" }).click();
  await dialog.getByLabel("Criterion key").fill("listed");
  await dialog
    .getByLabel("Expected result")
    .fill("Every goal is listed on the Goals screen.");
  await dialog.getByRole("button", { name: "Add milestone" }).click();
  await dialog.getByLabel("Milestone key").fill("first");
  await dialog.getByLabel("Milestone outcome").fill("The list shows goals.");
  await dialog.getByRole("checkbox", { name: "listed" }).check();
}

async function submitLatest(page: Page, version: number) {
  const label = `v${String(version)}`;
  await page
    .getByRole("button", { name: `Submit ${label} for approval` })
    .click();
  const confirm = page.getByRole("dialog");
  await confirm
    .getByRole("button", { name: `Submit for approval · ${label}` })
    .click();
  await expect(confirm).toBeHidden();
  await expect(
    page.getByRole("button", { name: `Approve goal ${label}` }),
  ).toBeVisible();
}

test("a goal is drafted, submitted and approved, and a decision on a replaced version is refused", async ({
  signIn,
  fold,
}) => {
  const author = await signIn();
  await author.goto(`/p/${fold.demo}/goals`);
  await author.getByRole("button", { name: "New goal" }).click();
  await fillDraft(author, "People can find goals by outcome");
  await author.getByRole("button", { name: "Save draft" }).click();
  await expect(author).toHaveURL(new RegExp(`/p/${fold.demo}/goals/G-\\d+`));
  const goalUrl = author.url();
  await expect(
    author.getByRole("heading", {
      level: 1,
      name: "People can find goals by outcome",
    }),
  ).toBeVisible();
  await submitLatest(author, 1);

  // A second person opens the submitted version and starts to approve it.
  const reviewer = await signIn(SECOND_HUMAN);
  await reviewer.goto(goalUrl);
  await reviewer.getByRole("button", { name: "Approve goal v1" }).click();
  const approval = reviewer.getByRole("dialog");
  await expect(approval).toContainText("v1");
  await expect(approval.getByText(`Acting as`)).toContainText(SECOND_HUMAN);

  // Meanwhile the author replaces the submitted draft with version 2.
  await author.getByRole("button", { name: "Revise goal" }).click();
  await author
    .getByRole("dialog")
    .getByLabel("Outcome", { exact: true })
    .fill("People can find goals by outcome and owner");
  await author.getByRole("button", { name: "Save draft" }).click();
  await expect(author.getByRole("dialog")).toBeHidden();
  await expect(
    author.getByRole("button", { name: "Submit v2 for approval" }),
  ).toBeVisible();

  // The open approval of version 1 cannot go through: the live update turns it into a notice.
  await expect(approval.getByRole("alert")).toContainText(
    "This version is no longer waiting for this action.",
  );
  await expect(
    approval.getByRole("button", { name: "Approve goal · v1" }),
  ).toHaveCount(0);
  await approval.getByRole("button", { name: "Dismiss" }).click();

  // The daemon refuses a decision on version 1 too, whatever the page shows.
  const goal = new URL(goalUrl).pathname.split("/").pop() ?? "";
  const refused = await reviewer.request.post(
    `/api/v1/projects/${fold.demo}/goals/${goal}/versions/1/decision`,
    {
      headers: CLIENT_HEADER,
      data: {
        action: "approve",
        expected_human: SECOND_HUMAN,
        request_key: crypto.randomUUID(),
      },
    },
  );
  expect(refused.status()).toBe(409);
  const { error } = (await refused.json()) as { error: { code: string } };
  expect(["goal_version_stale", "goal_not_pending"]).toContain(error.code);

  await submitLatest(author, 2);
  await reviewer.goto(goalUrl);
  await reviewer.getByRole("button", { name: "Approve goal v2" }).click();
  await reviewer
    .getByRole("dialog")
    .getByRole("button", { name: "Approve goal · v2" })
    .click();
  await expect(reviewer.getByRole("dialog")).toBeHidden();
  await expect(reviewer.getByText("Active v2").first()).toBeVisible();
  await expect(author.getByText("Active v2").first()).toBeVisible();
});
