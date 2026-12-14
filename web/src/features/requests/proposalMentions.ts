import type { ProposalDetail } from "@/api/proposals";
import { codeRanges, findMentions, inCode } from "@/mentions/parse";

/** The proposals that the texts mention with `#P-n` outside code spans, each once, in the order they appear. */
export function mentionedProposals(texts: readonly string[]): string[] {
  const ids = new Set<string>();
  for (const text of texts) {
    const code = codeRanges(text);
    for (const mention of findMentions(text)) {
      if (
        mention.mark === "#" &&
        mention.kind === "proposal" &&
        !inCode(code, mention.start)
      ) {
        ids.add(mention.id);
      }
    }
  }
  return [...ids];
}

/** The mentioned proposals that the loaded pages do not hold: each is read on its own. */
export function proposalsToRead(
  mentioned: readonly string[],
  loaded: readonly string[],
): string[] {
  return mentioned.filter((id) => !loaded.includes(id));
}

/**
 * The proposals a mention may link: those in the loaded pages, those a direct read found, and those whose read has not answered. A mention is unknown only when its read answered that the project has no such proposal (`null`); `reads` holds no entry for an id that is still being read or whose read failed, and a failed read decides nothing either.
 */
export function knownProposalIds(
  mentioned: readonly string[],
  loaded: readonly string[],
  reads: ReadonlyMap<string, ProposalDetail | null>,
): string[] {
  return [
    ...loaded,
    ...mentioned.filter((id) => !loaded.includes(id) && reads.get(id) !== null),
  ];
}
