import type { QueuedStartEntry } from "@/api/workers";
import { roleName } from "./team";

export type QueueWaitReason = QueuedStartEntry["waiting_for"];

/** `person`: a human must act before the start can go on, so it is drawn in gold; every other reason is neutral. */
export type QueueReasonTone = "person" | "neutral";

export interface QueueReason {
  text: string;
  tone: QueueReasonTone;
}

/** What a waiting start waits for, in plain words. The switch has no default, so a new `QueueWaitReason` fails the type check. */
export function queueReason(entry: QueuedStartEntry): QueueReason {
  switch (entry.waiting_for) {
    case "next":
      return { text: "Starts on the next pass", tone: "neutral" };
    case "owed_resume":
      return {
        text:
          entry.owed_agent == null
            ? "Waits for a resume that fold owes a stopped worker"
            : `Waits for the resume of ${entry.owed_agent}`,
        tone: "neutral",
      };
    case "setup_of_main":
      return { text: "Waits for the setup of main", tone: "neutral" };
    case "setup_of_main_failed":
      return {
        text: "The setup of main failed. It waits until a person lets task worker starts continue",
        tone: "person",
      };
    case "role_limit":
      return {
        text: `Waits for a free place in the limit of ${roleName(entry.role).toLowerCase()}s`,
        tone: "neutral",
      };
    case "area_limit":
      return {
        text:
          entry.area == null
            ? "Waits for a free place in the limit of its area"
            : `Waits for a free place in the limit of the area ${entry.area}`,
        tone: "neutral",
      };
    case "project_paused":
      return { text: "Waits because the agents are paused", tone: "neutral" };
    case "goal_paused":
      return {
        text: "Waits until a person resumes the goal of its task",
        tone: "person",
      };
    case "drops":
      return {
        text: "The next pass drops it: its work is taken or has ended, or a refusal of its own stops it",
        tone: "neutral",
      };
    case "retry":
      return {
        text: "Tries again on a later pass: its last try failed for a cause that passes, or fold cannot read the settings that decide it",
        tone: "neutral",
      };
  }
}

export interface QueueLine {
  /** A key that stays the same while the entry keeps its place and its work. */
  key: string;
  position: number;
  /** The start, such as `Task worker for T-12`. */
  title: string;
  priority: boolean;
  queuedBy: string;
  queuedAt: number;
  reason: QueueReason;
}

function forWhat(entry: QueuedStartEntry): string {
  const work = [...entry.tasks, ...entry.proposals];
  if (entry.plan != null) {
    work.push(entry.plan);
  }
  return work.join(", ");
}

/** The entries in the order fold runs them, each with its title and reason. */
export function queueLines(
  queue: readonly QueuedStartEntry[] | null | undefined,
): QueueLine[] {
  return [...(queue ?? [])]
    .sort((a, b) => a.position - b.position)
    .map((entry) => {
      const work = forWhat(entry);
      const who =
        entry.name == null
          ? roleName(entry.role)
          : `${roleName(entry.role)} ${entry.name}`;
      return {
        key: `${String(entry.position)}:${entry.name ?? entry.role}:${work}`,
        position: entry.position,
        title: work === "" ? who : `${who} for ${work}`,
        priority: entry.priority,
        queuedBy: entry.queued_by,
        queuedAt: entry.queued_at,
        reason: queueReason(entry),
      };
    });
}
