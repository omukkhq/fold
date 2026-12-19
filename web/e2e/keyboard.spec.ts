import type { Locator, Page } from "@playwright/test";
import { expect, test } from "./support/fixtures";

/** Presses Tab until `target` has the focus, as a keyboard user moves through the page. */
async function tabTo(page: Page, target: Locator, limit = 60) {
  for (let step = 0; step < limit; step += 1) {
    if (await target.evaluate((node) => node === document.activeElement)) {
      return;
    }
    await page.keyboard.press("Tab");
  }
  await expect(target).toBeFocused();
}

test("the menu, the inbox and the goal editor open from the keyboard and give the focus back when they close", async ({
  signIn,
  fold,
}) => {
  const page = await signIn();
  await page.goto(`/p/${fold.demo}/goals`);
  await expect(
    page.getByRole("heading", { level: 1, name: "Goals" }),
  ).toBeVisible();

  const menu = page.getByRole("button", { name: "Menu" });
  await tabTo(page, menu);
  await page.keyboard.press("Enter");
  const menuDialog = page.getByRole("dialog", { name: "Menu" });
  await expect(menuDialog).toBeVisible();
  await expect(menuDialog.locator(":focus")).toHaveCount(1);
  await page.keyboard.press("Escape");
  await expect(menuDialog).toBeHidden();
  await expect(menu).toBeFocused();

  const inbox = page.getByRole("button", { name: /^Inbox/ });
  await tabTo(page, inbox);
  await page.keyboard.press("Enter");
  const inboxDialog = page.getByRole("dialog", { name: "Inbox" });
  await expect(inboxDialog).toBeVisible();
  await expect(
    inboxDialog.getByRole("tab", { name: /^Needs you/ }),
  ).toHaveAttribute("aria-selected", "true");
  await page.keyboard.press("Escape");
  await expect(inboxDialog).toBeHidden();
  await expect(inbox).toBeFocused();

  const newGoal = page.getByRole("button", { name: "New goal" });
  await tabTo(page, newGoal);
  await page.keyboard.press("Enter");
  const editor = page.getByRole("dialog", { name: "New goal" });
  await expect(editor).toBeVisible();
  await expect(editor.getByLabel("Outcome")).toBeVisible();
  await expect(editor.locator(":focus")).toHaveCount(1);
  await page.keyboard.press("Escape");
  await expect(editor).toBeHidden();
  await expect(newGoal).toBeFocused();
});

test("a board card opens with the keyboard alone, and Back returns to the board", async ({
  signIn,
  fold,
}) => {
  const page = await signIn();
  await page.goto(`/p/${fold.demo}/board`);
  const card = page
    .getByRole("region", { name: "To do" })
    .getByRole("link", { name: "Write the deployment guide" });
  await tabTo(page, card);
  await page.keyboard.press("Enter");
  await expect(page).toHaveURL(new RegExp(`/p/${fold.demo}/t/T-10$`));
  await expect(
    page.getByRole("heading", { name: "Write the deployment guide" }),
  ).toBeVisible();
  await page.goBack();
  await expect(page).toHaveURL(new RegExp(`/p/${fold.demo}/board$`));
});

test("Tab moves past a card that waits for a person's answer, and its details panel opens from its button and gives the focus back", async ({
  signIn,
  fold,
}) => {
  const page = await signIn();
  await page.goto(`/p/${fold.demo}/board`);
  const card = page.locator('[data-task="T-8"]');
  const title = card.getByRole("link", { name: "Limit requests per client" });
  const details = card.getByRole("button", { name: "T-8 details" });
  const panel = page.getByRole("dialog", { name: "T-8 details" });
  await expect(card.getByText("Question for you")).toBeVisible();

  await tabTo(page, title);
  await page.keyboard.press("Tab");
  await expect(details).toBeFocused();
  await expect(details).toHaveAttribute("aria-expanded", "false");
  await page.keyboard.press("Tab");
  expect(
    await card.evaluate((node) => node.contains(document.activeElement)),
  ).toBe(false);
  await expect(panel).toHaveCount(0);

  await details.focus();
  await page.keyboard.press("Enter");
  await expect(panel).toBeVisible();
  await expect(
    panel.getByRole("button", { name: "Mark answered" }),
  ).toBeFocused();
  await page.keyboard.press("Escape");
  await expect(panel).toHaveCount(0);
  await expect(details).toBeFocused();
});
