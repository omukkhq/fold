import { describe, expect, it } from "vitest";
import {
  findIds,
  idRuns,
  parseId,
  parseTypedId,
  parseTypedTaskId,
} from "./ids";

describe("findIds", () => {
  it("finds all eight id kinds with exact spans", () => {
    const text = "T-12 P-3 C-40 r17 ws-9 ck-88 m-210 RQ-4";
    const found = findIds(text);
    expect(found.map((id) => [id.kind, id.number, id.text])).toEqual([
      ["task", 12, "T-12"],
      ["proposal", 3, "P-3"],
      ["changeset", 40, "C-40"],
      ["revision", 17, "r17"],
      ["workspace", 9, "ws-9"],
      ["checkpoint", 88, "ck-88"],
      ["message", 210, "m-210"],
      ["request", 4, "RQ-4"],
    ]);
    for (const id of found) {
      expect(text.slice(id.start, id.end)).toBe(id.text);
    }
  });

  it("ignores a prefix with no number", () => {
    expect(findIds("T- and P-x and r and ws-")).toEqual([]);
  });

  it("ignores an id inside a longer word", () => {
    expect(findIds("xT-12 T-12x a-T-12 T-12-a T-12_1 rc-3 ar17")).toEqual([]);
  });

  it("ignores numbers with a leading zero, zero and numbers past 32 bits", () => {
    expect(findIds("T-012 T-0 r00 r01 T-4294967296 T-99999999999")).toEqual([]);
    expect(findIds("T-4294967295")).toHaveLength(1);
  });

  it("finds the genesis revision r0", () => {
    const found = findIds("from r0 to r1");
    expect(found.map((id) => [id.kind, id.number])).toEqual([
      ["revision", 0],
      ["revision", 1],
    ]);
  });

  it("finds ids next to punctuation", () => {
    const found = findIds("(T-1), see P-2. Then [r3]:");
    expect(found.map((id) => id.text)).toEqual(["T-1", "P-2", "r3"]);
    expect(found[1]?.start).toBe(11);
  });

  it("finds the same id twice", () => {
    expect(findIds("T-1 T-1")).toHaveLength(2);
  });

  it("returns nothing for text without ids", () => {
    expect(findIds("")).toEqual([]);
  });
});

describe("parseId", () => {
  it("parses a whole id", () => {
    expect(parseId("ws-9")).toMatchObject({ kind: "workspace", number: 9 });
  });

  it("rejects an id with anything around it", () => {
    expect(parseId(" T-12")).toBeNull();
    expect(parseId("T-12 ")).toBeNull();
    expect(parseId("T-12 P-3")).toBeNull();
    expect(parseId("xT-12")).toBeNull();
    expect(parseId("T-")).toBeNull();
    expect(parseId("")).toBeNull();
  });
});

describe("parseTypedId", () => {
  // A lowercase `p-3` or `m-3` reads as a spacing utility to the token guard, so ids are built.
  const kinds = [
    ["T", "-", "task"],
    ["P", "-", "proposal"],
    ["C", "-", "changeset"],
    ["r", "", "revision"],
    ["ws", "-", "workspace"],
    ["ck", "-", "checkpoint"],
    ["m", "-", "message"],
    ["RQ", "-", "request"],
    ["cr", "-", "checkrun"],
    ["rb", "-", "batch"],
    ["pq", "-", "question"],
  ] as const;

  it.each(kinds)(
    "reads %s%s in any letter case, with and without the dash",
    (prefix, dash, kind) => {
      for (const letters of [prefix.toLowerCase(), prefix.toUpperCase()]) {
        for (const typed of [`${letters}-12`, `${letters}12`]) {
          expect(parseTypedId(typed)).toMatchObject({
            kind,
            number: 12,
            text: `${prefix}${dash}12`,
          });
        }
      }
    },
  );

  it("ignores spaces around the id and one # before it", () => {
    for (const typed of ["  t12 ", "#T-12", " #t-12\t"]) {
      expect(parseTypedId(typed)?.text).toBe("T-12");
    }
  });

  it("reads the revision 0 and the highest number", () => {
    expect(parseTypedId("R0")?.text).toBe("r0");
    expect(parseTypedId("t4294967295")?.text).toBe("T-4294967295");
  });

  it.each(["rc", "ci", "i", "wt", "rp"])(
    "knows no %s id, so it never reads one as a shorter kind",
    (letters) => {
      for (const prefix of [letters, letters.toUpperCase()]) {
        expect(parseTypedId(`${prefix}5`)).toBeNull();
        expect(parseTypedId(`${prefix}-5`)).toBeNull();
      }
    },
  );

  it.each([
    "",
    "   ",
    "#",
    "12",
    "t",
    "t-",
    `p-`,
    "p12x",
    "zz-1",
    "t--12",
    "t 12",
    "t_12",
    "# t12",
    "##t12",
    "t12 p3",
    "t0",
    "t012",
    "t4294967296",
    "t１２",
    "ｔ12",
  ])("reads no id in %j", (typed) => {
    expect(parseTypedId(typed)).toBeNull();
  });
});

describe("parseTypedTaskId", () => {
  it("gives a canonical task id and null for anything else", () => {
    expect(parseTypedTaskId(" #t7 ")).toBe("T-7");
    expect(parseTypedTaskId("P-7")).toBeNull();
    expect(parseTypedTaskId("login")).toBeNull();
  });
});

describe("idRuns", () => {
  it("parts a sentence into its ids and the words between them", () => {
    expect(idRuns("T-12 “Add the bell” moved to Review")).toEqual([
      { text: "T-12", id: true },
      { text: " “Add the bell” moved to Review", id: false },
    ]);
    expect(idRuns("see P-3 and ws-9")).toEqual([
      { text: "see ", id: false },
      { text: "P-3", id: true },
      { text: " and ", id: false },
      { text: "ws-9", id: true },
    ]);
    expect(idRuns("2 more")).toEqual([{ text: "2 more", id: false }]);
    expect(idRuns("")).toEqual([]);
  });
});
