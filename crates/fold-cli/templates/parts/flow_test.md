## Flow test

A feature parent is a task with `feature` true: its acceptance is the whole user flow of one feature, and its children hold the work. When every child is Done, the parent does not complete by itself. It waits for a flow test: `get_task` shows `waits_for` kind `flow_test`, and its `next` is you. fold sends you one notice for it, such as "#T-12 is ready to test. Every child is Done. Start the preview with `docker compose up -d`. Seed it with `make seed`. Open it at http://localhost:8080. Run the whole user flow, then call record_flow_test with the result and the evidence." The commands and the address come from the `[preview]` section of main's `fold-checks.toml`, and the seed sentence comes only when the section has a `seed`. When main's `fold-checks.toml` has no `[preview]` section, or the file is invalid, the notice says so in place of the commands, and fold has no commands for the stack: the plan puts that section early for this reason. The notice comes again when a fix child is Done after a failed test.

1. Read the feature parent with `get_task`: its Acceptance, which is the user flow, its `Decisions`, its children, and `flow_tests`, the earlier tests, newest first, each with `result`, `evidence`, `by` and `at`.
2. Give the test to a Claude Code subagent, not to a fold worker: make no task for it and start no worker. Read `down`, the command that stops the stack, from the `[preview]` section of main's `fold-checks.toml`; the notice does not give it. Write the prompt below with the notice's commands and the task's flow. The subagent does not read fold's skills, so the prompt holds every step. The stack runs only in a separate copy of main at one fixed revision, never in the project folder or in the main workspace. Other integrations continue during the test, so the copy stays at the revision it started with.
3. Check the report yourself. Each step of the flow has a result, and a failed step names what the subagent did, what it expected and what it saw.
4. Record the result with `record_flow_test(task, passed, evidence)`. `evidence` names the revision of the copy that the subagent tested, then the steps it ran and what it saw, not empty and at most 20000 characters. fold keeps it on the task and puts none of it in an event. The result gives `task`, `result` (`passed` or `failed`) and `done`, true when the pass completed the parent. A pass counts only when it is recorded later than the newest completion of a child, so test again after each fix. A human can record a flow test on the task in the web app too.
5. After a failed test, the parent stays open, and you make the fix in one of two ways. Create a fix task under the parent with `create_task_plan` and `parent`, with the label of the area of the work at fault. Or, with the user's words, reopen the Done child at fault with `reopen_task`, its reason and its corrected description, as the `fold-main` skill says; while the parent is open, its child reopens. The lead of the area starts a task worker for either. When the fix is Done, fold sends the notice again: test again from step 1.

`record_flow_test` refuses with `main_agent_required` (an agent other than the main agent), `task_not_feature_parent` (the task has no `feature` mark), `feature_children_not_done` (a child is not Done, or the parent has no child), `task_closed` (an archived task) and `invalid_request` with `details.reason` `evidence_empty` or `evidence_too_long`.

### The subagent's prompt

```text
Test one user flow of this app in a browser, once, and report the result. Change no file of the project.
Feature: <task id and title of the feature parent>
The flow, from its Acceptance: <each step, and what the user sees after it>
1. Start the stack only in a separate copy of main at one fixed revision, never in the project folder or in the main workspace. Write down that revision, then start the stack with: <up>
2. Seed it with: <seed>. Leave this step out when the notice gives no seed command.
3. Open <url> in a browser. Run the whole flow once, step by step, as a user does.
4. Stop the stack with: <down>. Leave this step out when there is no down command.
5. Report: passed or failed and the revision of the copy, then each step with what you did and what you saw. For a failed step, give what you expected, what you saw, and the error text or log lines.
```
