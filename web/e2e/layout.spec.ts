import type { Page } from "@playwright/test";
import { expect, test } from "./support/fixtures";

const PHONE = {
  viewport: { width: 390, height: 844 },
  isMobile: true,
  hasTouch: true,
};

/** The colour behind the page: the body's, or the root's when the body has none. */
function backgroundOf(page: Page) {
  return page.evaluate(() => {
    const body = getComputedStyle(document.body).backgroundColor;
    return body === "rgba(0, 0, 0, 0)"
      ? getComputedStyle(document.documentElement).backgroundColor
      : body;
  });
}

function overflowsSideways(page: Page) {
  return page.evaluate(
    () =>
      document.documentElement.scrollWidth >
      document.documentElement.clientWidth,
  );
}

test("at a narrow viewport the board shows one column at a time and the menu reaches every screen", async ({
  signIn,
  fold,
}) => {
  const page = await signIn(undefined, PHONE);
  await page.goto(`/p/${fold.demo}/board`);
  const columns = page.getByRole("tablist", { name: "Column" });
  await expect(columns).toBeVisible();
  await columns.getByRole("tab", { name: /^Done/ }).click();
  await expect(
    page
      .getByRole("tabpanel", { name: /^Done/ })
      .getByRole("link", { name: "Create the database schema" }),
  ).toBeVisible();
  expect(await overflowsSideways(page)).toBe(false);

  await page.getByRole("button", { name: "Menu" }).click();
  const menu = page.getByRole("dialog", { name: "Menu" });
  await menu
    .getByRole("navigation", { name: "Project tabs" })
    .getByRole("link", { name: "Goals" })
    .click();
  await expect(page).toHaveURL(new RegExp(`/p/${fold.demo}/goals$`));
  await expect(menu).toBeHidden();
  await expect(page.getByRole("button", { name: "New goal" })).toBeVisible();
  expect(await overflowsSideways(page)).toBe(false);

  await page.goto(`/p/${fold.demo}/settings`);
  await expect(
    page.getByRole("region", { name: "Accounts" }).getByRole("combobox", {
      name: "Anthropic account",
    }),
  ).toBeVisible();
  expect(await overflowsSideways(page)).toBe(false);
});

test("the theme choice switches between light and dark, survives a reload, and System follows the operating system", async ({
  signIn,
  fold,
}) => {
  const page = await signIn(undefined, { colorScheme: "light" });
  await page.goto(`/p/${fold.demo}/board`);
  const root = page.locator("html");
  const light = await backgroundOf(page);

  const choose = async (theme: "Light" | "Dark" | "System") => {
    await page.getByRole("button", { name: "Menu" }).click();
    const group = page
      .getByRole("dialog", { name: "Menu" })
      .getByRole("group", { name: "Theme" });
    await group.getByRole("button", { name: theme }).click();
    await expect(group.getByRole("button", { name: theme })).toHaveAttribute(
      "aria-pressed",
      "true",
    );
    await page.keyboard.press("Escape");
  };

  await choose("Dark");
  await expect(root).toHaveAttribute("data-theme", "dark");
  const dark = await backgroundOf(page);
  expect(dark).not.toBe(light);
  await expect(
    page.getByRole("region", { name: "Done" }).getByRole("link", {
      name: "Create the database schema",
    }),
  ).toBeVisible();

  await page.reload();
  await expect(root).toHaveAttribute("data-theme", "dark");
  expect(await backgroundOf(page)).toBe(dark);

  await choose("Light");
  await expect(root).toHaveAttribute("data-theme", "light");
  expect(await backgroundOf(page)).toBe(light);

  await choose("System");
  await expect(root).not.toHaveAttribute("data-theme", /.+/);
  expect(await backgroundOf(page)).toBe(light);
  await page.emulateMedia({ colorScheme: "dark" });
  await expect.poll(() => backgroundOf(page)).toBe(dark);
});
