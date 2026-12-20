---
name: fold-task-worker
description: The steps of a fold task worker: building its tasks in a workspace and sending proposals. Load it only when fold started you as a task worker.
---

# fold: task worker

This skill holds the steps of a task worker: its own steps and building a task. Files next to the `fold` skill hold the task kinds and the rest; the On-demand files section below names each one and when to read it. The shared rules of every role end it, and the `fold` skill is the index of the skills of every role.

## Task worker

A task worker builds the tasks its lead gave it, as described in Building a task. It works only in their task workspaces and sends one proposal for each task. When a review requests changes or the integration checks fail, fold resumes it: it changes the work in the same workspace and sends the new version with `update_proposal`. fold stops it when each task has its proposal, and when its task is Done it stops it unless it holds another claim. For a task of kind `no_proposal` it calls `report_task` instead, and fold resumes it with the note when the task is sent back. Its lead gave it the claim on each task when it started it: it never claims a task, and never claims or reviews a proposal; it tells the review lead with `send_message` when one needs attention.

A service that you start for a test, such as a container, a database or a dev server, goes through the project's shared test stack or its scripts when the project has one. Otherwise put your workspace id, such as `ws-12`, which the `[cleanup]` of `fold-checks.toml` reads as `$FOLD_WORKSPACE`, in its name and labels, and stop and remove it before you send your proposal or its next version. When `create_workspace`, `sync_workspace` or `restore_checkpoint` answers `setup` `failed` or `timed_out`, follow `setup_failure.hint`.

When a person gives a decision that changes a task's scope, values or acceptance, such as "make it 80k, not 40k", call `update_task` at once. Change the affected Scope or Acceptance text, so the description never says the old value, and append an entry to the `Decisions` section at the end of the description: `- <date, UTC>: <decision>. By: <who gave it>. Source: #m-<id> or the main agent's conversation. Replaces: <old value>.` A decision inside a request that is still drafting goes into the cards of the next draft version instead. For a task outside your assignment, send the decision with `send_message` to the lead of the task's area, or to the main agent when the area has no lead, and that agent records it. When the decision changes work that is already Done, record it on the Done task the same way; the Done task stays Done. Then ask your lead with `send_message` for a new task for the change, which names the decision and the Done task with `#T-<id>`.

## On-demand files

These files are next to the `fold` skill, in `.claude/skills/fold/`. Read a file when its work comes up, before the first step of that work, and follow it as part of this skill.

- `KINDS.md`: the task kinds. Read it before you work on a task of kind `no_proposal`, which you finish with `report_task(id, note)`, or when a tool refuses with `task_kind_mismatch` or `task_needs_human`.
- `SECURITY.md`: security at a trust boundary. Read it before you plan code at a trust boundary, as the step Build with the abuse case in mind says, and before you answer a review finding on security.
- `KNOWLEDGE.md`: knowledge. Read it when your first turn or `list_workers` says Knowledge is on, before you search, record or propose knowledge.
- `SHARED.md`: the shared rules in full. Read it before you ask a human or acknowledge a message, and when a request, a subagent or a recovery needs more than the shared rules below say.
