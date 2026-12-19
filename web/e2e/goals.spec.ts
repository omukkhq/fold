import type { Page } from "@playwright/test";
import { CLIENT_HEADER, SECOND_HUMAN } from "./support/fold";
import { expect, test } from "./support/fixtures";

/** Fills the draft dialog with one required criterion and one milestone, the least a goal needs before it can be submitted. */
async function fillDraft(page: Page, outcome: string, delegatedArea?: string) {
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
  if (delegatedArea) {
    await dialog
      .getByRole("checkbox", { name: "Propose bounded planning" })
      .check();
    await dialog.getByLabel("Areas", { exact: true }).fill(delegatedArea);
  }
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
    page.getByRole("button", { name: `Return ${label} for changes` }),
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

test("a goal approved plan by plan has its delegation granted from a second browser, and a withdrawn delegation cannot be granted again", async ({
  signIn,
  fold,
}) => {
  const author = await signIn();
  await author.goto(`/p/${fold.demo}/goals`);
  await author.getByRole("button", { name: "New goal" }).click();
  await fillDraft(author, "Main plans the goal list on its own", "api");
  await author.getByRole("button", { name: "Save draft" }).click();
  await expect(author).toHaveURL(new RegExp(`/p/${fold.demo}/goals/G-\\d+`));
  const goalUrl = author.url();
  await submitLatest(author, 1);

  // The reviewer sees the three choices a version with proposed terms takes and approves it plan by plan.
  const reviewer = await signIn(SECOND_HUMAN);
  await reviewer.goto(goalUrl);
  for (const name of [
    "Approve goal and delegation",
    "Approve goal, plan by plan",
    "Return v1 for changes",
  ]) {
    await expect(reviewer.getByRole("button", { name })).toBeVisible();
  }
  await reviewer
    .getByRole("button", { name: "Approve goal, plan by plan" })
    .click();
  await reviewer
    .getByRole("dialog")
    .getByRole("button", { name: "Approve goal, plan by plan · v1" })
    .click();
  await expect(reviewer.getByRole("dialog")).toBeHidden();

  // Both browsers now offer the grant of the terms left out of the approval, on the goal's Delegation tab.
  for (const page of [author, reviewer]) {
    await expect(page.getByText("Active v1").first()).toBeVisible();
    await page.getByRole("tab", { name: "Delegation" }).click();
    await expect(
      page.getByRole("button", { name: "Grant delegation" }),
    ).toBeVisible();
  }

  // The author reads the terms while the reviewer grants them: the author's open grant turns into a notice.
  await author.getByRole("button", { name: "Grant delegation" }).click();
  const pendingGrant = author.getByRole("dialog");
  await expect(pendingGrant).toContainText("Acting as");
  await expect(pendingGrant).toContainText(
    "Publish the first plan of a milestone",
  );
  await reviewer.getByRole("button", { name: "Grant delegation" }).click();
  const grant = reviewer.getByRole("dialog");
  await expect(grant.getByText("Acting as")).toContainText(SECOND_HUMAN);
  await grant.getByRole("button", { name: "Grant delegation · v1" }).click();
  await expect(grant).toBeHidden();
  await expect(pendingGrant.getByRole("alert")).toContainText(
    "These terms can no longer be granted.",
  );
  await expect(
    pendingGrant.getByRole("button", { name: "Grant delegation · v1" }),
  ).toHaveCount(0);
  await pendingGrant.getByRole("button", { name: "Dismiss" }).click();

  for (const page of [author, reviewer]) {
    await expect(page.getByText(/^Granted\./)).toBeVisible();
    await expect(
      page.getByRole("button", { name: "Grant delegation" }),
    ).toHaveCount(0);
  }

  // The author withdraws it; a withdrawal needs a reason.
  await author.getByRole("button", { name: "Withdraw delegation" }).click();
  const withdraw = author.getByRole("dialog");
  const confirmWithdraw = withdraw.getByRole("button", {
    name: "Withdraw delegation · v1",
  });
  await expect(confirmWithdraw).toBeDisabled();
  await withdraw
    .getByLabel("Reason for withdrawal")
    .fill("Decide each plan while the list changes.");
  await confirmWithdraw.click();
  await expect(withdraw).toBeHidden();
  for (const page of [author, reviewer]) {
    await expect(page.getByText(/^Withdrawn/)).toBeVisible();
    await expect(
      page.getByRole("button", { name: "Withdraw delegation" }),
    ).toHaveCount(0);
    await expect(
      page.getByRole("button", { name: "Grant delegation" }),
    ).toHaveCount(0);
  }

  // The daemon refuses a new grant of the withdrawn terms, whatever the page shows.
  const goal = new URL(goalUrl).pathname.split("/").pop() ?? "";
  const read = await reviewer.request.get(
    `/api/v1/projects/${fold.demo}/goals/${goal}?version=1`,
  );
  expect(read.status()).toBe(200);
  const { delegation } = (await read.json()) as {
    delegation: { digest: string; standing: string };
  };
  expect(delegation.standing).toBe("revoked");
  const refused = await reviewer.request.post(
    `/api/v1/projects/${fold.demo}/goals/${goal}/versions/1/delegation`,
    {
      headers: CLIENT_HEADER,
      data: {
        action: "grant",
        delegation_digest: delegation.digest,
        expected_human: SECOND_HUMAN,
      },
    },
  );
  expect(refused.status()).toBe(409);
  const { error } = (await refused.json()) as { error: { code: string } };
  expect(error.code).toBe("delegation_inactive");
});
