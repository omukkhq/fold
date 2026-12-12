import { describe, expect, it } from "vitest";
import {
  holdSchema,
  checklistItemSchema,
  dependencySchema,
  descriptionSchema,
  feedbackSchema,
  humanReviewSchema,
  labelSchema,
  newTaskSchema,
  renameItemSchema,
  reopenSchema,
  sendBackSchema,
  titleSchema,
} from "./schemas";

function firstMessage(result: {
  success: boolean;
  error?: { issues: { message: string }[] };
}): string | undefined {
  return result.error?.issues[0]?.message;
}

describe("titleSchema", () => {
  it("trims a title and refuses an empty, multi-line or long one", () => {
    expect(titleSchema.parse({ title: "  Sign in  " })).toEqual({
      title: "Sign in",
    });
    expect(firstMessage(titleSchema.safeParse({ title: "  " }))).toBe(
      "Write a title.",
    );
    expect(firstMessage(titleSchema.safeParse({ title: "a\nb" }))).toBe(
      "A title is one line.",
    );
    expect(titleSchema.safeParse({ title: "x".repeat(201) }).success).toBe(
      false,
    );
  });
});

describe("newTaskSchema", () => {
  it("takes the kind, the area and the labels with the title and refuses an unknown kind", () => {
    const rest = { area: "web", labels: ["bug"], model: "opus" };
    expect(
      newTaskSchema.parse({
        title: " Verify it ",
        description: "",
        kind: "human",
        ...rest,
      }),
    ).toEqual({ title: "Verify it", description: "", kind: "human", ...rest });
    expect(
      newTaskSchema.safeParse({
        title: "x",
        description: "",
        kind: "design",
        ...rest,
      }).success,
    ).toBe(false);
    expect(
      newTaskSchema.parse({
        title: "x",
        description: "",
        kind: "human",
        ...rest,
        model: " sonnet ",
      }).model,
    ).toBe("sonnet");
    expect(
      newTaskSchema.safeParse({
        title: "x",
        description: "",
        kind: "human",
        ...rest,
        model: "opus 4",
      }).success,
    ).toBe(false);
  });
});

describe("holdSchema", () => {
  it("trims the reason and refuses an empty or very long one", () => {
    expect(holdSchema.parse({ reason: " Wait for the logo " })).toEqual({
      reason: "Wait for the logo",
    });
    expect(firstMessage(holdSchema.safeParse({ reason: "  " }))).toBe(
      "Say why the task waits for a person.",
    );
    expect(
      firstMessage(holdSchema.safeParse({ reason: "a".repeat(501) })),
    ).toBe("Keep the reason to 500 characters.");
    expect(holdSchema.safeParse({ reason: "a".repeat(500) }).success).toBe(
      true,
    );
  });
});

describe("sendBackSchema", () => {
  it("trims the note and refuses an empty or very long one", () => {
    expect(sendBackSchema.parse({ note: " Use the tokens. " })).toEqual({
      note: "Use the tokens.",
    });
    expect(firstMessage(sendBackSchema.safeParse({ note: "  " }))).toBe(
      "Say what the task worker must change.",
    );
    expect(sendBackSchema.safeParse({ note: "x".repeat(20_001) }).success).toBe(
      false,
    );
  });
});

describe("descriptionSchema", () => {
  it("takes an empty description and refuses a very long one", () => {
    expect(descriptionSchema.safeParse({ description: "" }).success).toBe(true);
    expect(
      descriptionSchema.safeParse({ description: "x".repeat(20_001) }).success,
    ).toBe(false);
  });
});

describe("labelSchema", () => {
  it("takes a name and one of the eight colours", () => {
    expect(labelSchema.parse({ name: " ui ", color: "sage" })).toEqual({
      name: "ui",
      color: "sage",
    });
    expect(
      firstMessage(labelSchema.safeParse({ name: "ui", color: "red" })),
    ).toBe("Choose one of the eight colours.");
    expect(
      firstMessage(labelSchema.safeParse({ name: "", color: "sage" })),
    ).toBe("Write a label name.");
  });

  it("refuses the names . and .. and keeps other dotted names", () => {
    for (const name of [".", " .. "]) {
      expect(firstMessage(labelSchema.safeParse({ name, color: "sage" }))).toBe(
        "A label name cannot be . or ..",
      );
    }
    expect(labelSchema.parse({ name: "...", color: "sage" }).name).toBe("...");
    expect(labelSchema.parse({ name: "a.b", color: "sage" }).name).toBe("a.b");
  });
});

describe("checklistItemSchema", () => {
  it("takes a plain step's text or a linked task's id", () => {
    expect(checklistItemSchema.parse({ kind: "step", text: " Copy " })).toEqual(
      { kind: "step", text: "Copy" },
    );
    expect(
      checklistItemSchema.parse({ kind: "linked", text: " T-13 " }),
    ).toEqual({ kind: "linked", text: "T-13" });
    expect(checklistItemSchema.parse({ kind: "linked", text: "#t13" })).toEqual(
      { kind: "linked", text: "T-13" },
    );
  });

  it("refuses an empty step and a linked item that is not a task id", () => {
    expect(
      firstMessage(checklistItemSchema.safeParse({ kind: "step", text: "" })),
    ).toBe("Write the step.");
    expect(
      firstMessage(
        checklistItemSchema.safeParse({ kind: "linked", text: "login" }),
      ),
    ).toBe("Write a task id such as T-12.");
    expect(renameItemSchema.safeParse({ text: "" }).success).toBe(false);
  });
});

describe("dependencySchema", () => {
  it("takes another task's id and refuses the task itself", () => {
    const schema = dependencySchema("T-2");
    expect(schema.parse({ task: "T-5" })).toEqual({ task: "T-5" });
    expect(schema.parse({ task: " #t5 " })).toEqual({ task: "T-5" });
    for (const self of ["T-2", "t2"]) {
      expect(firstMessage(schema.safeParse({ task: self }))).toBe(
        "A task cannot depend on itself.",
      );
    }
    expect(firstMessage(schema.safeParse({ task: "p5" }))).toBe(
      "Write a task id such as T-12.",
    );
    expect(firstMessage(schema.safeParse({ task: "T-0" }))).toBe(
      "Write a task id such as T-12.",
    );
  });
});

describe("humanReviewSchema", () => {
  it("makes the reviewer optional and the reason required", () => {
    expect(humanReviewSchema.parse({ reviewer: " ", reason: "auth" })).toEqual({
      reviewer: null,
      reason: "auth",
    });
    expect(
      humanReviewSchema.parse({ reviewer: "tanim", reason: "auth" }).reviewer,
    ).toBe("tanim");
    expect(
      firstMessage(humanReviewSchema.safeParse({ reviewer: "", reason: "" })),
    ).toBe("Say why the task needs a human review.");
  });
});

describe("feedbackSchema", () => {
  it("needs a reader and a body", () => {
    expect(feedbackSchema.parse({ to: "holder", body: " Hi " })).toEqual({
      to: "holder",
      body: "Hi",
    });
    expect(firstMessage(feedbackSchema.safeParse({ to: "", body: "x" }))).toBe(
      "Choose who reads the feedback.",
    );
    expect(
      firstMessage(feedbackSchema.safeParse({ to: "holder", body: " " })),
    ).toBe("Write the feedback.");
  });

  it("counts characters as the daemon does, so a surrogate pair is one", () => {
    expect(
      feedbackSchema.safeParse({ to: "holder", body: "😀".repeat(20_000) })
        .success,
    ).toBe(true);
    expect(
      firstMessage(
        feedbackSchema.safeParse({ to: "holder", body: "x".repeat(20_001) }),
      ),
    ).toBe("Keep the feedback to 20000 characters.");
  });
});

describe("reopenSchema", () => {
  const full = {
    defect: "  The sort is wrong  ",
    how_found: "In review",
    evidence: "test sort fails",
    description: "Text\n\n## Decisions\n- 2026-12-11: x. By: a. Source: b.",
  };

  it("trims the three reasons, keeps the description as written and takes four texts", () => {
    expect(reopenSchema.parse(full)).toEqual({
      ...full,
      defect: "The sort is wrong",
    });
  });

  it("names the first empty field", () => {
    expect(firstMessage(reopenSchema.safeParse({ ...full, defect: " " }))).toBe(
      "Say what was wrong with the integrated work.",
    );
    expect(
      firstMessage(reopenSchema.safeParse({ ...full, how_found: "" })),
    ).toBe("Say how the defect was found.");
    expect(
      firstMessage(reopenSchema.safeParse({ ...full, evidence: "" })),
    ).toBe("Give the evidence, such as a failing test.");
    expect(
      firstMessage(reopenSchema.safeParse({ ...full, description: "  \n" })),
    ).toBe("Write the corrected description.");
  });

  it("refuses a text over the daemon's limit", () => {
    expect(
      reopenSchema.safeParse({ ...full, description: "x".repeat(20_001) })
        .success,
    ).toBe(false);
    expect(
      reopenSchema.safeParse({ ...full, evidence: "x".repeat(20_001) }).success,
    ).toBe(false);
  });
});
