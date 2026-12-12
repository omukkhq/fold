import { describe, expect, it } from "vitest";
import { card, requestDraft } from "@/test/requests";
import {
  addCard,
  addEdge,
  checkDraft,
  draftBody,
  formFrom,
  freeEdge,
  moveCard,
  nextKey,
  refusalText,
  removeCard,
  removeEdge,
  renameCard,
  updateCard,
  type DraftForm,
  validKey,
} from "./draft";

const form = (
  cards = [card("c1"), card("c2"), card("c3")],
  edges: DraftForm["edges"] = [],
) => ({
  cards,
  edges,
});

describe("editing a draft", () => {
  it("copies a version, so edits never touch the stored one", () => {
    const draft = requestDraft(2);
    const copy = formFrom(draft);
    copy.cards[0] = { ...card("c9") };
    expect(draft.cards[0]?.key).toBe("c1");
    expect(copy.edges).toEqual(draft.edges);
  });

  it("adds a card under the next free key, up to 20", () => {
    expect(nextKey([card("c1"), card("c3")])).toBe("c4");
    expect(nextKey([card("c2")])).toBe("c3");
    const added = addCard(form([card("c1")]));
    expect(added.cards.map((c) => c.key)).toEqual(["c1", "c2"]);
    const full = form(
      Array.from({ length: 20 }, (_, i) => card(`c${String(i + 1)}`)),
    );
    expect(addCard(full)).toBe(full);
  });

  it("removes a card with its edges", () => {
    const f = form(undefined, [
      { dependent: "c2", prerequisite: "c1" },
      { dependent: "c3", prerequisite: "c2" },
    ]);
    expect(removeCard(f, "c1")).toEqual({
      cards: [card("c2"), card("c3")],
      edges: [{ dependent: "c3", prerequisite: "c2" }],
    });
  });

  it("changes a title or description", () => {
    const f = updateCard(form(), "c2", { title: "New" });
    expect(f.cards[1]?.title).toBe("New");
    expect(f.cards[0]?.title).toBe("Card c1");
  });

  it("moves a card inside the list only", () => {
    const keys = (f: DraftForm) => f.cards.map((c) => c.key);
    expect(keys(moveCard(form(), "c2", -1))).toEqual(["c2", "c1", "c3"]);
    expect(keys(moveCard(form(), "c2", 1))).toEqual(["c1", "c3", "c2"]);
    const f = form();
    expect(moveCard(f, "c1", -1)).toBe(f);
    expect(moveCard(f, "c3", 1)).toBe(f);
    expect(moveCard(f, "c9", 1)).toBe(f);
  });

  it("adds and removes edges, offering the first pair not taken", () => {
    const f = form([card("c1"), card("c2")]);
    expect(freeEdge(f)).toEqual({ dependent: "c1", prerequisite: "c2" });
    const one = addEdge(f, { dependent: "c1", prerequisite: "c2" });
    expect(freeEdge(one)).toEqual({ dependent: "c2", prerequisite: "c1" });
    const both = addEdge(one, { dependent: "c2", prerequisite: "c1" });
    expect(freeEdge(both)).toBeNull();
    expect(removeEdge(both, 0).edges).toEqual([
      { dependent: "c2", prerequisite: "c1" },
    ]);
  });
});

describe("renameCard", () => {
  const stored = (): DraftForm => ({
    cards: [
      {
        key: "T-5",
        title: "Title",
        description: "**Scope** work",
        kind: "no_proposal",
        label: "web",
        needs: ["T-12"],
      },
      card("c2"),
      card("c3"),
    ],
    edges: [
      { dependent: "c2", prerequisite: "T-5" },
      { dependent: "T-5", prerequisite: "c3" },
      { dependent: "c3", prerequisite: "c2" },
    ],
  });

  it("renames T-5 to c1, moves every edge that names it and keeps the rest of the card", () => {
    const before = stored();
    const result = renameCard(before, 0, "c1");
    expect(result.error).toBeNull();
    expect(result.form?.cards[0]).toEqual({
      key: "c1",
      title: "Title",
      description: "**Scope** work",
      kind: "no_proposal",
      label: "web",
      needs: ["T-12"],
    });
    expect(result.form?.cards.map((c) => c.key)).toEqual(["c1", "c2", "c3"]);
    expect(result.form?.edges).toEqual([
      { dependent: "c2", prerequisite: "c1" },
      { dependent: "c1", prerequisite: "c3" },
      { dependent: "c3", prerequisite: "c2" },
    ]);
    expect(before).toEqual(stored());
  });

  it("refuses a key another card has", () => {
    const result = renameCard(stored(), 0, "c2");
    expect(result).toEqual({
      form: null,
      error: "Two cards use the key c2.",
    });
  });

  it.each(["T-9", "", "c 1"])(
    "refuses %j with the text of the key rule",
    (key) => {
      const result = renameCard(stored(), 0, key);
      expect(result.form).toBeNull();
      expect(result.error).toBe(
        "Card 1 has a key fold does not accept. Use 1 to 32 letters, digits, - or _, and not the form of a task id such as T-5.",
      );
    },
  );

  it("changes nothing for the same key or a missing card", () => {
    const f = stored();
    expect(renameCard(f, 0, "T-5")).toEqual({ form: f, error: null });
    expect(renameCard(f, 7, "c9")).toEqual({ form: f, error: null });
  });
});

describe("checkDraft", () => {
  const refusal = (f: DraftForm) => {
    const r = checkDraft(f);
    return r && [r.reason, r.details];
  };

  it("accepts a valid draft", () => {
    expect(
      checkDraft(form(undefined, [{ dependent: "c2", prerequisite: "c1" }])),
    ).toBeNull();
  });

  it("refuses a card key in the form of a task id and says why", () => {
    const f = form([card("c1"), card("T-5")]);
    expect(refusal(f)).toEqual(["invalid_key", { position: 2 }]);
    const found = checkDraft(f);
    expect(found && refusalText(found)).toBe(
      "Card 2 has a key fold does not accept. Use 1 to 32 letters, digits, - or _, and not the form of a task id such as T-5.",
    );
  });

  it.each(["T-5", "T-4294967295", "", "c 1", "é", "a".repeat(33)])(
    "does not take %j as a card key",
    (key) => {
      expect(validKey(key)).toBe(false);
    },
  );

  it.each([
    "t5",
    "d1",
    "c-1",
    "t-5",
    "T-0",
    "T-05",
    "T-4294967296",
    "T-5-",
    "P-3",
    "a".repeat(32),
  ])("takes %j as a card key", (key) => {
    expect(validKey(key)).toBe(true);
  });

  it("refuses in the daemon's order with its reasons", () => {
    expect(refusal(form([]))).toEqual(["empty", {}]);
    expect(
      refusal(
        form(Array.from({ length: 21 }, (_, i) => card(`c${String(i + 1)}`))),
      ),
    ).toEqual(["too_many_cards", { cards: 21 }]);
    expect(refusal(form([card("c 1")]))).toEqual([
      "invalid_key",
      { position: 1 },
    ]);
    expect(refusal(form([card("c1"), card("c1")]))).toEqual([
      "duplicate_key",
      { key: "c1" },
    ]);
    expect(refusal(form([card("c1", "  ")]))).toEqual([
      "empty_title",
      { key: "c1" },
    ]);
    expect(refusal(form([card("c1", "a\nb")]))).toEqual([
      "title_not_one_line",
      { key: "c1" },
    ]);
    expect(refusal(form([card("c1", "x".repeat(201))]))).toEqual([
      "title_too_long",
      { key: "c1" },
    ]);
    expect(
      refusal(form([{ key: "c1", title: "t", description: " " }])),
    ).toEqual(["empty_description", { key: "c1" }]);
    expect(
      refusal(
        form([{ key: "c1", title: "t", description: "x".repeat(20_001) }]),
      ),
    ).toEqual(["description_too_long", { key: "c1" }]);
  });

  it("refuses edges that name no card, repeat, loop or close a cycle", () => {
    expect(
      refusal(form(undefined, [{ dependent: "c9", prerequisite: "c1" }])),
    ).toEqual(["unknown_key", { position: 1 }]);
    const e = { dependent: "c2", prerequisite: "c1" };
    expect(refusal(form(undefined, [e, { ...e }]))).toEqual([
      "duplicate_edge",
      { edge: e },
    ]);
    expect(
      refusal(form(undefined, [{ dependent: "c1", prerequisite: "c1" }])),
    ).toEqual(["self_edge", { key: "c1" }]);
    expect(
      refusal(
        form(undefined, [
          { dependent: "c2", prerequisite: "c1" },
          { dependent: "c3", prerequisite: "c2" },
          { dependent: "c1", prerequisite: "c3" },
        ]),
      ),
    ).toEqual(["cycle", { path: ["c1", "c3", "c2", "c1"] }]);
  });

  it("explains a refusal in a sentence", () => {
    const r = checkDraft(form([card("c1", "")]));
    expect(r && refusalText(r)).toBe("Card c1 needs a title.");
  });
});

describe("draftBody", () => {
  it("trims titles and leaves a blank note out", () => {
    const f = form([card("c1", "  Query ")]);
    expect(draftBody(f, "  ")).toEqual({
      cards: [
        { key: "c1", title: "Query", description: "**Scope** the work of c1" },
      ],
      edges: [],
    });
    expect(draftBody(f, " split ").note).toBe("split");
  });
});
