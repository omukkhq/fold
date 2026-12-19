import { test } from "./support/fixtures";

/** A case whose screens or seed data do not exist yet. It reports as skipped with the missing behaviour until a change makes it pass. */
function waiting(title: string, missing: string) {
  test(title, () => {
    test.skip(true, missing);
  });
}

waiting(
  "from Goals, a milestone filters the board, a task opens and Back, reload and an empty filter return to the same view",
  "Goals has no goal-led home, no tabs and no View board or Cost action on a goal card",
);
waiting(
  "a previously achieved goal with stale evidence does not show as achieved",
  "the seed records no goal evidence, so no goal can become achieved and then stale",
);
waiting(
  "a revoked session cannot finish an open plan approval, and its browser drops the project data it read",
  "the web application keeps its cached project data after a request of a revoked session is refused",
);
waiting(
  "an account switch from Settings and from Needs you offers zero, one and many alternatives, an expired login, long labels, no reset time and a manual wait",
  "the limit actions have no eligibility labels, no wait for reset or manual wait, no Manage logins and no waiting and working counts",
);
waiting(
  "an interrupted account switch shows the observed account per agent after a reload and retries only the blocked agents",
  "there is no partial activation and no retry of the blocked subset",
);
waiting(
  "an omp reviewer with a missing login offers a repair action, and a valid save keeps existing work on its binding",
  "the repair of a missing omp login is text, not an action in the Agents settings",
);
waiting(
  "a blocked agent, a permission question, a failed run and a new flow test with its origin are inspected, and stale evidence keeps the goal from turning green",
  "the seed has no failed run, no flow test and no goal evidence for these steps",
);
waiting(
  "Cost opens from a goal and from a task with their filters, matches the ledger and shows missing, zero, inclusive and estimated usage after a reload",
  "Cost filters only by range, has no inclusive or estimated labels and no goal or task links into a filtered view",
);
waiting(
  "the main decision and an account switch finish with the keyboard alone at a narrow viewport in both themes",
  "the account switch of the limit actions does not exist yet",
);
