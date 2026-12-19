import type { Page } from "@playwright/test";
import {
  CLIENT_HEADER,
  MILESTONE_PLAN,
  PLAN,
  SECOND_HUMAN,
} from "./support/fold";
import { expect, test } from "./support/fixtures";

// The stub main takes its turns strictly in order, one per direct message, so the milestone case needs the turns the first case used: a failure skips the cases after it.
test.describe.configure({ mode: "serial" });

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

async function post(page: Page, path: string, data: object) {
  const response = await page.request.post(path, {
    headers: CLIENT_HEADER,
    data,
  });
  expect(response.ok(), await response.text()).toBe(true);
  return response;
}

test("a milestone plan shows its revision, route, reason and served criteria, and its approval publishes it as decided by a person", async ({
  signIn,
  fold,
}) => {
  const author = await signIn();
  const reviewer = await signIn(SECOND_HUMAN);
  const goals = `/api/v1/projects/${fold.plans}/goals`;

  // The plans project gets an approved goal G-1 with milestone MS-1, planned plan by plan.
  await post(author, goals, {
    draft: {
      outcome: "People can see every goal.",
      rationale: "",
      constraints: [],
      exclusions: [],
      criteria: [
        {
          key: "listed",
          proof: "human",
          expect: "Every goal is listed on the Goals screen.",
          target: "",
          required: true,
        },
      ],
      milestones: [
        {
          key: "list",
          outcome: "The list shows goals.",
          criteria: ["listed"],
          needs: [],
        },
      ],
    },
    expected_goal_version: 0,
    request_key: crypto.randomUUID(),
  });
  await post(author, `${goals}/G-1/versions/1/submit`, {
    request_key: crypto.randomUUID(),
  });
  await post(reviewer, `${goals}/G-1/versions/1/decision`, {
    action: "approve",
    expected_human: SECOND_HUMAN,
    request_key: crypto.randomUUID(),
  });

  // A person asks main for the milestone's plan; main prepares it for a person's approval.
  await post(author, `/api/v1/projects/${fold.plans}/main/messages`, {
    body: "Please plan the goal list.",
    submission_id: crypto.randomUUID(),
  });
  await fold.waitForPlan(author.request, 1, MILESTONE_PLAN, 30_000);

  const v1 = `/p/${fold.plans}/plan-reviews/${MILESTONE_PLAN}/1`;
  await author.goto(v1);
  const revision = author.getByRole("region", { name: "Revision" });
  await expect(revision).toContainText("Plan");
  await expect(revision).toContainText("Waits for a person");
  await expect(revision).toContainText(
    "The list is what the first milestone needs.",
  );
  await expect(revision).toContainText("Serves listed");
  await expect(author.getByText("List every goal").first()).toBeVisible();

  await author.getByRole("button", { name: "Approve and publish v1" }).click();
  await expect(
    author.getByRole("button", { name: "Approve and publish v1" }),
  ).toHaveCount(0);
  await expect(revision).toContainText("Decided by a person");
  await expect(revision).not.toContainText("Waits for a person");

  await author.goto(`/p/${fold.plans}/board`);
  await expect(
    author.getByRole("link", { name: "List every goal" }),
  ).toHaveCount(1);
});
