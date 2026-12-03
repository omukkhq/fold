import type { QueryClient } from "@tanstack/react-query";
import { keys } from "../api/keys";
import type { CheckRun } from "../api/proposals";
import type { ChecksOutput } from "./envelope";

/** The runs being read for a notice, each true once a later notice asks for one more read. */
const reading = new WeakMap<QueryClient, Map<string, boolean>>();

/** Whether the cached run already holds the output that a notice of a running command reports. The notice of a command's end never counts: the cache must take the command's result. */
function holds(run: CheckRun | undefined, frame: ChecksOutput): boolean {
  const running = run?.running;
  return (
    frame.running &&
    running?.position === frame.position &&
    running.log_bytes >= frame.log_bytes
  );
}

/**
 * Reads a check run again after a `checks_output` frame, which carries the size of the output and not its text.
 * One read of a run goes at a time. Frames that arrive meanwhile ask for one more read after it, so a slow read is neither cut off nor piled up, and the newest output is always read.
 */
export async function refreshCheckRun(
  queryClient: QueryClient,
  slug: string,
  frame: ChecksOutput,
): Promise<void> {
  const queryKey = keys.checkRun(slug, frame.run);
  if (holds(queryClient.getQueryData<CheckRun>(queryKey), frame)) return;
  const runs = reading.get(queryClient) ?? new Map<string, boolean>();
  reading.set(queryClient, runs);
  const id = JSON.stringify(queryKey);
  if (runs.has(id)) {
    runs.set(id, true);
    return;
  }
  const filters = { queryKey, exact: true };
  let again = true;
  while (again) {
    runs.set(id, false);
    // A read already on its way may be older than the frame, so it is joined and followed by one more. Only a read that a screen observes is joined: the invalidation does not wait for any other, so counting it would repeat this loop without end.
    const joined = queryClient.isFetching({ ...filters, type: "active" }) > 0;
    await queryClient.invalidateQueries(filters, { cancelRefetch: false });
    again = joined || runs.get(id) === true;
  }
  runs.delete(id);
}
