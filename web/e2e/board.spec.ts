import { SECOND_HUMAN } from "./support/fold";
import { expect, signInWithLink, test } from "./support/fixtures";

test("a one-time link signs a person in once, and the link cannot be used again", async ({
  browser,
  fold,
}) => {
  const secret = await fold.signInSecret(SECOND_HUMAN);
  const first = await browser.newContext({ baseURL: fold.baseURL });
  const page = await first.newPage();
  await page.goto("/projects");
  await expect(page).toHaveURL(/\/sign-in/);
  await signInWithLink(page, secret);
  await expect(
    page
      .getByRole("link", { name: new RegExp(`^${fold.demo}\\b`, "i") })
      .first(),
  ).toBeVisible();

  const second = await browser.newContext({ baseURL: fold.baseURL });
  const other = await second.newPage();
  await other.goto(`/sign-in#link=${secret}`);
  await expect(
    other.getByText("That sign-in link was already used or has expired."),
  ).toBeVisible();
  await other.goto(`/p/${fold.demo}/board`);
  await expect(other).toHaveURL(/\/sign-in/);
  await first.close();
  await second.close();
});

test("the board shows every column, and a card opens its task by a direct link", async ({
  signIn,
  fold,
}) => {
  const page = await signIn();
  await page.goto(`/p/${fold.demo}/board`);
  for (const column of ["Backlog", "To do", "In progress", "Review", "Done"]) {
    await expect(page.getByRole("region", { name: column })).toBeVisible();
  }
  await expect(
    page.getByRole("status").filter({ hasText: "Live" }),
  ).toBeVisible();

  const done = page.getByRole("region", { name: "Done" });
  const card = done.getByRole("link", { name: "Create the database schema" });
  await card.click();
  await expect(page).toHaveURL(new RegExp(`/p/${fold.demo}/t/T-1$`));
  await expect(
    page.getByRole("heading", { name: "Create the database schema" }),
  ).toBeVisible();
  await page.goBack();
  await expect(page).toHaveURL(new RegExp(`/p/${fold.demo}/board$`));

  const direct = await signIn(SECOND_HUMAN);
  await direct.goto(`/p/${fold.demo}/t/T-1`);
  await expect(
    direct.getByRole("heading", { name: "Create the database schema" }),
  ).toBeVisible();
});

test("the project switcher moves between projects without carrying the board filter along", async ({
  signIn,
  fold,
}) => {
  const page = await signIn();
  await page.goto(`/p/${fold.demo}/board`);
  await page.getByRole("searchbox", { name: "Search tasks" }).fill("schema");
  await expect(
    page.getByRole("link", { name: "Create the database schema" }),
  ).toBeVisible();
  await expect(
    page.getByRole("link", { name: "Add the login form" }),
  ).toHaveCount(0);

  await page
    .getByRole("button", { name: `Project ${fold.demo}, switch project` })
    .click();
  await page.getByRole("menuitemradio", { name: fold.plans }).click();
  await expect(page).toHaveURL(new RegExp(`/p/${fold.plans}/`));
  await expect(
    page.getByRole("button", { name: `Project ${fold.plans}, switch project` }),
  ).toBeVisible();
  expect(new URL(page.url()).search).not.toContain("schema");
  await expect(
    page.getByRole("searchbox", { name: "Search tasks" }),
  ).toHaveValue("");
});
