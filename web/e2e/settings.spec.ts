import { expect, test } from "./support/fixtures";

test("Settings shows the project's accounts and the runtime, model and effort of each role", async ({
  signIn,
  fold,
}) => {
  const page = await signIn();
  await page.goto(`/p/${fold.demo}/settings`);
  await expect(
    page.getByRole("heading", { level: 1, name: "Settings" }),
  ).toBeVisible();

  const accounts = page.getByRole("region", { name: "Accounts" });
  await expect(
    accounts.getByRole("heading", { name: "Anthropic · Claude Code" }),
  ).toBeVisible();
  await expect(
    accounts.getByRole("combobox", { name: "Anthropic account" }),
  ).toBeVisible();
  await expect(
    accounts.getByRole("button", { name: "Refresh accounts" }),
  ).toBeVisible();

  const agents = page.getByRole("region", { name: "Agents" });
  for (const role of ["Area lead", "Review lead", "Task worker", "Reviewer"]) {
    await expect(
      agents.getByRole("combobox", { name: `${role} runtime` }),
    ).toBeVisible();
    const model = agents.getByRole("combobox", { name: `${role} model` });
    await expect(model).toHaveValue("fold-dev-stub");
    // The seeded daemon has no Anthropic login, so the model and the effort of a role stay locked until a person picks one in Accounts.
    const effort = agents.getByRole("combobox", { name: `${role} effort` });
    await expect(effort).toHaveValue("");
    await expect(effort.getByRole("option")).toHaveText([
      "Runtime default",
      "low",
      "medium",
      "high",
      "xhigh",
      "max",
    ]);
    await expect(model).toBeDisabled();
    await expect(effort).toBeDisabled();
  }
  await expect(
    agents.getByText("Choose an available Anthropic login in Accounts."),
  ).toHaveCount(4);
  await agents
    .getByRole("link", { name: "View assignments in Agents" })
    .click();
  await expect(page).toHaveURL(new RegExp(`/p/${fold.demo}/agents`));
  await expect(page.getByRole("tab", { name: "Team" })).toHaveAttribute(
    "aria-selected",
    "true",
  );
});

test("the Cost tab shows what the workers cost and an empty Experiments section, keeps its range over a reload and links each task", async ({
  signIn,
  fold,
}) => {
  const page = await signIn();
  await page.goto(`/p/${fold.demo}/agents`);
  await page.getByRole("tab", { name: "Cost" }).click();
  await expect(page).toHaveURL(/[?&]tab=cost/);
  const panel = page.getByRole("tabpanel", { name: "Cost" });
  const totals = panel.getByRole("list", { name: "Totals" });
  await expect(totals.getByRole("listitem").first()).toContainText(
    /Total\s*\$\d/,
  );
  await expect(
    panel.getByRole("region", { name: "Usage breakdown" }),
  ).toContainText("not invoices");
  await expect(
    panel.getByRole("region", { name: "By role", exact: true }),
  ).toContainText("Task workers");
  // The seed starts no experiment, so the section shows its empty state and the command that starts one.
  const experiments = panel.getByRole("region", {
    name: "Experiments",
    exact: true,
  });
  await expect(
    experiments.getByRole("heading", { name: "No experiments" }),
  ).toBeVisible();
  await expect(experiments).toContainText("fld experiment start");

  const range = page.getByRole("group", { name: "Range" });
  await range.getByRole("button", { name: "Last 7 days" }).click();
  await expect(
    range.getByRole("button", { name: "Last 7 days" }),
  ).toHaveAttribute("aria-pressed", "true");
  await page.reload();
  await expect(page.getByRole("tab", { name: "Cost" })).toHaveAttribute(
    "aria-selected",
    "true",
  );
  await expect(
    page
      .getByRole("group", { name: "Range" })
      .getByRole("button", { name: "Last 7 days" }),
  ).toHaveAttribute("aria-pressed", "true");

  const tasks = page
    .getByRole("tabpanel", { name: "Cost" })
    .getByRole("region", { name: "Tasks" });
  await tasks
    .getByRole("link", { name: "T-1 Create the database schema" })
    .click();
  await expect(page).toHaveURL(new RegExp(`/p/${fold.demo}/t/T-1`));
});
