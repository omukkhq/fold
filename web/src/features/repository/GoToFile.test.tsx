// @vitest-environment jsdom
import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { cleanup, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { afterEach, describe, expect, it, vi } from "vitest";
import { errorReply, stubFetch } from "../../test/stubFetch";
import { GoToFile } from "./GoToFile";

// jsdom draws no layout, so it has no scrollIntoView.
Element.prototype.scrollIntoView = () => {};

afterEach(() => {
  cleanup();
  vi.unstubAllGlobals();
});

const PATHS = {
  paths: [
    { path: "README.md", kind: "file" },
    { path: "docs/main.md", kind: "file" },
    { path: "link", kind: "symlink" },
    { path: "src/main.rs", kind: "file" },
    { path: "src/mod/main_test.rs", kind: "file" },
  ],
};
const ROUTE = "GET /api/v1/projects/demo/revisions/r5/paths";

function show(onOpenFile: (path: string) => void = () => undefined) {
  const client = new QueryClient({
    defaultOptions: { queries: { retry: false } },
  });
  render(
    <QueryClientProvider client={client}>
      <GoToFile slug="demo" revision="r5" onOpenFile={onOpenFile}>
        <p>the tree</p>
      </GoToFile>
    </QueryClientProvider>,
  );
  return screen.getByRole("combobox", { name: "Go to file" });
}

describe("GoToFile", () => {
  it("shows the tree and asks for no path list until the field is used", () => {
    const calls = stubFetch({ [ROUTE]: { body: PATHS } });
    show();
    expect(screen.getByText("the tree")).toBeTruthy();
    expect(calls).toHaveLength(0);
  });

  it("lists the best matches first with the matched characters marked, from one request", async () => {
    const calls = stubFetch({ [ROUTE]: { body: PATHS } });
    const user = userEvent.setup();
    const field = show();
    await user.type(field, "main");
    const options = await screen.findAllByRole("option");
    expect(field.getAttribute("aria-expanded")).toBe("true");
    expect(options.map((o) => o.textContent)).toEqual([
      "src/main.rs",
      "docs/main.md",
      "src/mod/main_test.rs",
    ]);
    expect(
      [...(options[0]?.querySelectorAll("mark") ?? [])].map(
        (m) => m.textContent,
      ),
    ).toEqual(["main"]);
    expect(screen.queryByText("the tree")).toBeNull();
    await user.type(field, ".");
    expect(calls).toHaveLength(1);
  });

  it("moves the selection with the arrows and opens the selected path with Enter", async () => {
    stubFetch({ [ROUTE]: { body: PATHS } });
    const opened: string[] = [];
    const user = userEvent.setup();
    const field = show((path) => opened.push(path));
    await user.type(field, "main");
    await screen.findAllByRole("option");
    expect(field.getAttribute("aria-activedescendant")).toBe(
      screen.getAllByRole("option")[0]?.id,
    );
    await user.keyboard("{ArrowDown}");
    expect(
      screen.getAllByRole("option")[1]?.getAttribute("aria-selected"),
    ).toBe("true");
    await user.keyboard("{ArrowUp}{ArrowUp}");
    expect(
      screen.getAllByRole("option")[2]?.getAttribute("aria-selected"),
    ).toBe("true");
    await user.keyboard("{Enter}");
    expect(opened).toEqual(["src/mod/main_test.rs"]);
    expect((field as HTMLInputElement).value).toBe("");
    expect(screen.getByText("the tree")).toBeTruthy();
  });

  it("opens a path picked with the pointer", async () => {
    stubFetch({ [ROUTE]: { body: PATHS } });
    const opened: string[] = [];
    const user = userEvent.setup();
    const field = show((path) => opened.push(path));
    await user.type(field, "link");
    await user.click(await screen.findByRole("option", { name: /link/ }));
    expect(opened).toEqual(["link"]);
  });

  it("clears the field and closes the list with Escape", async () => {
    stubFetch({ [ROUTE]: { body: PATHS } });
    const user = userEvent.setup();
    const field = show();
    await user.type(field, "main");
    await screen.findAllByRole("option");
    await user.keyboard("{Escape}");
    expect((field as HTMLInputElement).value).toBe("");
    expect(screen.queryAllByRole("option")).toHaveLength(0);
    expect(screen.getByText("the tree")).toBeTruthy();
  });

  it("says so when no path matches and opens nothing on Enter", async () => {
    stubFetch({ [ROUTE]: { body: PATHS } });
    const opened: string[] = [];
    const user = userEvent.setup();
    const field = show((path) => opened.push(path));
    await user.type(field, "zzz");
    expect(await screen.findByText("No file matches")).toBeTruthy();
    await user.keyboard("{Enter}");
    expect(opened).toEqual([]);
  });

  it("shows a loading state while the list is on its way", async () => {
    stubFetch({ [ROUTE]: () => new Promise(() => undefined) });
    const user = userEvent.setup();
    const field = show();
    await user.type(field, "a");
    expect(screen.getByRole("status", { name: "Loading" })).toBeTruthy();
    expect(field.getAttribute("aria-expanded")).toBe("false");
    expect(field.getAttribute("aria-controls")).toBeNull();
  });

  it("shows an error with Retry, and a retry reads the list again", async () => {
    let fail = true;
    const calls = stubFetch({
      [ROUTE]: () => (fail ? errorReply(500, "internal") : { body: PATHS }),
    });
    const user = userEvent.setup();
    const field = show();
    await user.type(field, "readme");
    expect(
      await screen.findByText("The file list could not load."),
    ).toBeTruthy();
    fail = false;
    await user.click(screen.getByRole("button", { name: "Retry" }));
    await waitFor(() => {
      expect(screen.getAllByRole("option")).toHaveLength(1);
    });
    expect(calls).toHaveLength(2);
  });

  it("says how many matches the list left out", async () => {
    const many = Array.from({ length: 60 }, (_, i) => ({
      path: `f${String(i)}.ts`,
      kind: "file",
    }));
    stubFetch({ [ROUTE]: { body: { paths: many } } });
    const user = userEvent.setup();
    const field = show();
    await user.type(field, "f");
    expect(
      await screen.findByText(/Showing the first 50 of 60 matches/),
    ).toBeTruthy();
  });
});
