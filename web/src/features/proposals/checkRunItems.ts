import type { CheckRun } from "@/api/proposals";
import { idHref, withQuery } from "@/routes/paths";
import type { RunItem } from "./runList";

/** The one run of the screen as the Checks view lists it. Only an integration run names its version; any other run read alone carries none. */
export function checkRunItems(run: CheckRun): RunItem[] {
  return [{ run, version: run.version }];
}

/** The address of a step of a run on its own screen. */
export function checkRunStepHref(
  slug: string,
  run: string,
  step: string,
): string {
  return withQuery(idHref(slug, "checkrun", run), { step });
}
