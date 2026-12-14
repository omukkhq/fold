import type { AgentView } from "@/api/agents";
import type { WorkerProcess } from "@/api/workers";

/** How many agents and workers whose process stopped the daemon still lists, the ones that stopped last. */
export const RECENT_STOPPED = 5;

function stoppedAgents(agents: readonly AgentView[]): number {
  return agents.filter((agent) => agent.process?.state === "stopped").length;
}

function stoppedWorkers(workers: readonly WorkerProcess[]): number {
  return workers.filter((worker) => worker.state === "stopped").length;
}

/**
 * What the team leaves out. The daemon lists every agent and process that is not stopped, and only the last stopped ones, so a count of the rows is never the number of all agents or workers. A list with fewer stopped rows than the daemon's limit holds every one of them and needs no note.
 */
export function teamScopeNote(
  agents: readonly AgentView[],
  workers: readonly WorkerProcess[],
): string | null {
  const olderAgents = stoppedAgents(agents) >= RECENT_STOPPED;
  const olderWorkers = stoppedWorkers(workers) >= RECENT_STOPPED;
  if (olderAgents && olderWorkers) {
    return "Older ended agents and stopped workers are not listed.";
  }
  if (olderAgents) return "Older ended agents are not listed.";
  if (olderWorkers) return "Older stopped workers are not listed.";
  return null;
}

/** The phone menu's agents row: how many of the listed agents work and how many are listed. */
export function agentsSummary(working: number, listed: number): string {
  return `${String(working)} working · ${String(listed)} listed`;
}
