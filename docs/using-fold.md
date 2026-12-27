# Use fold

Start with `fld claude` in your project folder, or `fld omp` if you [use omp for the main role](accounts.md#omp-roles-on-any-provider). In a second terminal, run `fld web` to follow the work. If a project is already running, **Inbox → Needs you** is the quickest way to find decisions waiting for you.

- **Plan:** [Describe the work](#describe-the-work) · [Draft a goal](#draft-a-goal) · [Approve a plan](#decide-a-goal-and-its-plans)
- **Follow progress:** [Read the board](#read-the-board) · [Check a worker](#check-a-worker) · [Answer questions](#answer-questions)
- **Review:** [Review a proposal](#review-a-proposal) · [Inspect check runs](#inspect-check-runs) · [Request work](#request-work-on-specific-lines)
- **Verify:** [Test a feature](#test-a-feature) · [Reopen a task](#reopen-a-task) · [Verify a goal](#verify-a-goal)
- **Manage agents:** [Check costs](#check-costs) · [Change team settings](#change-team-settings) · [Run main without a terminal](#run-main-without-a-terminal)

## Describe the work

Tell the main agent what someone should be able to do, what to leave out, and how to check the result. For example:

> Build a small issue tracker with a web interface and an API. I want to create an issue, close it, and see it stay closed after a reload. Include tests, but leave deployment out. Ask me to review each proposal before integration.

The main agent proposes a small first plan. Check the tasks and dependencies, then ask for changes or approve it. The agent starts leads only when the documentation, plan, and checks are ready. Leads and workers can ask you directly about their work.

Each feature has a parent task for the whole user flow. The plan sets up a local preview early, typically with `docker compose up` and seed data. Ask explicitly if you also need a production server, backups, or TLS.

### Ask for a code review or security audit

Ask the main agent to review the code at one revision. It uses read-only Claude Code subagents or runs the review passes itself if its runtime lacks subagents. It checks serious findings against the code and lists decisions for you. After you decide, it groups the fixes under one audit task. Security tasks use neutral titles such as `Security fix S-3 (backend)` because [notifications](notifications.md) include titles.

## The web interface

Open the one-time link from `fld web` within a few minutes. The default address is `127.0.0.1:7420`. If the link expires or you need another browser, run the command again.

Projects with an approved goal open on **Goals**. The web app shows live changes. Background tabs load very little data and catch up when you return.

**Sign in from your own terminal.** Every browser needs a sign-in, even on the same machine. Your personal main agent session can read the project as you, but commands in that session cannot create sign-in links, issue tokens, or make decisions for you.

Browsers send cookies to other ports on the same host. A local development server at the same address can receive your fold cookie. Use a separate browser profile for servers you do not trust.

### Find decisions and updates

| Open | What to look for |
| --- | --- |
| **Inbox → Needs you** | Questions, permissions, reviews, and project problems, grouped under **Agents ask you**, **Waiting for you**, and **Project**. |
| **Inbox → Updates** | The last ten card moves, with one linked row per task. |
| **Messages** | A chat for each agent. Gold counts show unanswered question sets, not individual questions. |
| **Proposals** | Changes ready for review. The gold count shows how many need your review. |
| **Agents** | Live worker status, the number working, and **Pause**. Pausing workers does not stop approved proposals from integrating. |

**Waiting for you** can also show a draft request from a stopped agent. You or the main agent can approve it, return it, or close it. If fold could not run integration checks for an approved proposal or batch, it appears here until integration, a new version, a new run, or a change to main.

Use **New task** in the top bar to add work. Your avatar menu has theme settings and **Sign out**. Below 1440 pixels, one menu groups the tabs, agent status, pause control, theme, and sign-out action.

## Read the board

Cards move automatically across **Backlog**, **To do**, **In progress**, **Review**, and **Done**. You cannot drag a card to change its status. Point to a card or focus it for details. Open the task to read a full report or hold reason beyond the four-line preview.

- Search by text or filter by **Attention**, **Labels**, **Owner**, or **Blocked only**. Select multiple labels or owners to match any of them.
- **Human** shows human tasks. **Main agent** covers other Main tasks and tasks without an area. An area lead covers that area's tasks.
- A card lists up to three prerequisites, then counts the rest. For example, **needs T-3, T-9, T-12 +2 more** means five tasks must finish first.
- **Running checks for v2** refers to the next proposal version. **P-3 being reviewed** means a reviewer holds the proposal. Open the details to see who.

When cards move, a notice counts moves by column or names the task for a single move. To pause one line of work, put its earliest task **On hold**. Dependent tasks stay in **Backlog** until that task finishes. Agents use `set_hold` and `clear_hold` for the same purpose.

## Check a worker

A long command does not always mean a worker has stalled. Look at the card before restarting anything.

| Card or condition | What to do |
| --- | --- |
| **Running a command for 8 min** | Wait. The command is still running. fold treats a command open for 20 minutes as a stall. |
| **No activity from @worker**, a stalled command, or **@worker failed** | The agent that started the worker gets the first chance to restart it. If the item reaches **Needs you**, choose **Restart worker** for a new session. |
| **@worker stopped** | Someone deliberately stopped the worker. This is not a stall. |
| **Waits for @backend-lead's go** | The lead will send a message when the worker can continue in its session. Its claim stays current while the lead runs. |
| **Waiting for the network** | fold retries the waiting turn in the same session when the model responds. You can pause the project in **Needs you**. |
| **Waits for the usage limit reset** | Wait for the reset, pause, or choose [**Switch account**](accounts.md#check-the-result-of-a-switch). **Needs you** groups affected workers by project. |

**Disk full:** If **Agents** shows **failed: disk full**, free disk space or increase the quota. fold retries queued starts when it can write files again. After repeated failures, start or queue a worker yourself. Restart a worker that failed outside the queue. If its tasks finished or another worker took them over, fold marks it ended instead.

**Spend and context limits:** These require action from a person. After raising a spend limit, run `fld worker continue NAME` to keep the session. Use `fld worker restart NAME` for a fresh session.

A **claim** reserves an assignment for a worker. A quiet worker's claim goes to its lead first. Gold notices name the action you can take, such as **Stale claim · restart worker**.

fold flags a stall after the configured inactivity period, a command timeout, or an unexpected failure without a report. It escalates to you after one more inactivity period, or immediately if no agent can help. Timers start over when the daemon restarts.

Waiting for checks, an answer, or an available worker slot does not count as a stall. Neither does a project pause. A worker's claim remains valid while its own checks run.

## Answer questions

Open **Messages → Waits for you** or select a question in **Needs you**. Each agent has one chat containing its threads in time order. Search or filter by agent, task, or proposal. The chat filters are **All chats**, **Waits for you**, **Questions**, and **Mine**.

1. Start with the oldest question set above the reply box. A set has up to four questions. A step indicator such as **1 of 3** shows your place.
2. Click a choice, press its number, or type your own answer and press Enter. Use **Back** to change an earlier answer.
3. The last answer sends the entire set as one reply in the original thread. If the agent stopped while waiting, fold starts it again. The next set then appears.

**A chat reply does not close a question set.** Answer the set directly. If you already answered elsewhere, choose **Mark answered** when available. You cannot dismiss a set when the agent still needs your reply. A free reply can resolve a standalone question, including a single choice question or a worker's individual question.

If you tell the main agent that you fixed a problem, it can relay your answer to every affected thread. **Answered for you** marks those answers. **This set was already answered** means someone answered it elsewhere.

For an ordinary reply, choose **About** to switch threads. Enter sends the reply; Shift+Enter starts a new line. Each message shows delivery and read status.

## Review a proposal

Start with what the author intended, then compare it with the diff and the check results. The decision bar stays at the top of each tab. On a phone, look at the bottom and open **More** for **Integrate** or **Ask the author**.

| Tab | What to check |
| --- | --- |
| **Overview** | The current version's intent, the reviewer's verdict, integration status, and earlier versions with their checks and reviews. |
| **Changes** | Files grouped by the part of the intent they implement. Open a file to mark it viewed. |
| **Checks** | Each run and the full log of every step. |
| **Conversation** | Questions, replies, and discussions about the proposal. |

### Read the diff

The **intent** explains how the change works, what each part does, and which files belong to it. It can also describe contracts, decisions, and exclusions. The heading names the author and reviewer. **Kept from v2** means the version reuses an earlier explanation.

Every changed file must belong to a part. Older versions without an intent use a folder tree. When comparing versions, **Changed back to the base** lists files the author restored to their original state.

Expand 20 unchanged lines above or below a change, or choose **Show all** for the gap. **Show whole file** reveals the entire file. **Show changes only** returns to the diff. You can comment on any visible lines.

### Ask, edit, or decide

- Select lines to leave a review comment or ask the author about that code. Use **Ask the author** in the decision bar for a broader question.
- When you edit a file into a new version, it inherits the source version's intent. Without one, it starts with one part containing all changed files. Update the parts to cover every changed file.
- Check the version before approving. **Approve** and **Integrate** wait during checks for this version or the next one. The page explains the delay.
- For a batch, open **Merged changes** to inspect the combined diff against main. **Integrate the batch** integrates the approved members when ready.

## Inspect check runs

Open **Checks** for the whole project, newest first. Use **Load more** for older runs. **Waiting for a run** shows queued integrations, their position, why they are waiting, and an estimated start time.

A row identifies the change, stage, kind, status, failures, base revision, starter, start time, and duration. Use **Filter** for status, stage, or kind. Click the starter or base revision to filter by it. Remove a filter by selecting its chip.

| Search for | Result |
| --- | --- |
| A task, proposal, change, or batch ID, such as `C-824` | Runs for that item |
| A revision ID, such as `r17` | Runs that used that base |
| A run ID, such as `cr-12` | The run itself, with commands and logs |

**Following the end** keeps the latest output in view. Scroll up to stop following. Select it again to resume, or choose **Refresh** for immediate output. While the log is visible in the active tab and following is on, new output refreshes at most once every five seconds.

Agents can inspect the same runs with `list_check_runs`, for example `list_check_runs(changeset: "C-824")`.

## Request work on specific lines

Select lines in **Repository**, a comparison of two revisions, or a proposal's **Changes** tab. Choose **Make a request** and explain what you want to change. In long files, **Show more** loads the next 1,000 lines.

The request keeps the selected lines and their source under **Made on**. A mark beside the lines links back to the request. The main agent and area leads receive new requests, and agents starting later see unclaimed requests.

Agents use `get_request_attachment` to read attached text in pages and view images up to 5 MiB. For other files, they see only the name, size, and type.

## Test a feature

A feature waits for a passing flow test after its child tasks finish. The main agent tests a separate copy at a fixed revision, using a subagent when available. A headless Playwright script runs the whole flow in Chromium and captures each step in a screenshot.

If the copy lacks Playwright, the agent installs it in a scratch folder there. If Playwright or Chromium cannot install or start, the agent reports what you need to install and records no result.

To run your own test:

1. Open **Flow test** and choose **Start test** or **Retest**.
2. Check that you are testing the displayed revision. Perform the user flow and describe what you observed.
3. Choose **Record passed** or **Record failed**. The history shows who tested which revision and what happened.

If a child fix or newer result invalidates your test, choose **Start new test** and repeat the flow. You can still refer to your unsaved notes. Unrelated integrations do not invalidate a test that still covers the work. A historical result without a known revision cannot complete an open feature.

## Reopen a task

Choose **Reopen** on a **Done** task. A human task reopens immediately. For a code task, submit **Defect**, **How it was found**, **Evidence**, and a corrected **Description** together. Add a dated entry under **Decisions**.

The task gets a new proposal. The first proposal and completion stay in its history. **Reopens** lists the reasons. The main agent can reopen work only at your request.

If the children completed their parent, or the task is a linked child of a completed parent, ask the main agent to plan a new task instead.

## Draft a goal

Use **Goals → New goal** to save an outcome before planning the work. A goal says **what must be true**. A plan says **which tasks will get you there**. Saving a draft does not approve anything, create tasks, or start agents.

1. Write the outcome. You can add the reason, constraints, and exclusions later.
2. Add criteria. For each one, specify what must happen and how to prove it: a check, a flow test, or a person's confirmation. Mark required criteria.
3. Give each milestone a key and an outcome. List the criterion keys it must prove. List prerequisite milestone keys separately. Display order does not create a dependency.

For example, `recovery` might prove that offline edits survive a restart. Make `sync` depend on `recovery` if recovery must work before you start syncing.

You or the main agent can save a new version. The goal keeps its ID, such as `G-7`. Reuse a milestone key to keep its ID, such as `MS-2`. You can inspect earlier versions. If someone else saved first, compare their version with yours before revising it.

## Decide a goal and its plans

**Goal approval does not publish tasks.** Submit a goal version with at least one required criterion and one milestone. A signed-in person can review the changes and approve it or return it with a reason. The active version stays in effect until someone approves a replacement.

Unless you [delegate milestone plans](#delegate-milestone-plans), review each plan separately. Check the tasks, dependencies, holds, checklists, model choices, and human review requirements.

- **Personal session:** Approve each plan in your terminal.
- **Supervised main:** Open **Plan reviews** from **Goals**, **Messages**, or **Needs you**. **Request changes** sends your reason without creating tasks. **Approve and publish** creates the reviewed tasks and shows their IDs. A chat message does not approve a plan.

For milestone work, check the active goal version and the milestone's plan revision. A new goal version or another published plan can invalidate a pending plan. Read its receipt before trying again.

Open the board from a goal or milestone to see its tasks across all goal versions. Each card shows its goal and milestone IDs, such as **G-1 · MS-2**. A dependency on another plan's task does not transfer ownership. **Unassigned work** shows tasks without a goal. **Done** shows the latest completions within your selection.

### Delegate milestone plans

Delegation lets the main agent publish a milestone plan without asking you to approve each one. Review the permitted operations, areas, models, providers, payers, spending ceiling, and external resources. Grant those terms when you approve the goal version or later. You can withdraw them at any time.

fold checks the exact plan against the grant. A plan outside the terms or for a paused goal waits for a person. Delegating a plan does not waive the human review requirements on its proposals.

### Change the work in a goal

You can pause, resume, or cancel a goal. You can also adopt existing tasks into a milestone or move an open task to another milestone. A move changes who owns future costs, not who paid for earlier turns.

The main agent can adopt or move tasks on your instructions in a personal session. It can also act under active delegation when the affected goals are not paused. A move between goals requires delegation from both. Otherwise an adoption can wait for your approval, but a move requires you to act directly. See [Manage an active goal](commands.md#manage-an-active-goal).

## Verify a goal

Completed tasks alone do not prove a criterion. Open **Goals** to see required and optional criteria, outstanding work, and the next action.

| Proof | Who can record it | What to do |
| --- | --- | --- |
| Check or flow test | The main agent or a signed-in person | After the milestone's tasks finish, choose **Link check** or **Link flow test**. Select the exact result and explain how it proves the criterion at the stated target. |
| Human confirmation | A signed-in person only | Inspect the displayed revision, then choose **Record attestation**. |

Matching text is not proof. Other agents can recommend results in messages but cannot certify them. If work or evidence changes, refresh the criterion and review it again. A verified prerequisite lets the main agent prepare the next plan. Its publication depends on your approval or the active delegation.

To correct a link, add the right result with a reason or choose **Invalidate evidence** on the latest entry. For a regression, create a corrective request and use its ID with **Report regression**. History keeps the original evidence and achievement revision separate from current health.

For terminal instructions, see [Goal drafts](commands.md#goal-drafts), [Goal evidence](commands.md#goal-evidence), and [Plan decisions](commands.md#plan-decisions).

## Check costs

**Agents → Cost** shows costs and tokens for today, the last seven days, and all time. Group usage by role, area, model, task, or worker. Open a task for its cost or **Projects** to compare projects. fold records only supervised turns, not your own `fld claude` or `fld omp` window. See [`fld cost`](commands.md#cost-and-token-usage) for goal totals and terminal filters.

## Change team settings

### Compact team

In **Settings → Agents**, turn on **Compact team** to let the main agent start workers for small, isolated tasks in areas without leads. Standard mode is the default. Changing modes does not interrupt running workers. The setting shows who changed it and when.

A reviewer still reviews each proposal. The main agent can comment or request changes on work it assigned directly, but cannot claim the review, approve, or reject it.

Run `fld team-mode` to see the mode. Use `fld team-mode compact` or `fld team-mode standard` to change it.

### Knowledge

Turn on **Settings → Agents → Knowledge** to let agents record lessons, propose rules, and search existing entries. It is off by default. You can read and decide entries even when it is off. Use `fld knowledge` to check the setting, or `fld knowledge on` and `fld knowledge off` to change it.

Open **Requests → Knowledge → Waiting for a person**. Proposed rules appear first and also show in **Needs you**. Each entry names its author, sources, starting revision, and scope: project, area, goal, or milestone.

| Action | Meaning |
| --- | --- |
| **Make it a rule** | Agents must follow the proposed rule. A proposal alone is not binding. |
| **Verify** | You checked an observation. |
| **Reject** | The entry was never correct. |
| **Retire** | The entry used to apply but no longer does. |
| **Supersede** | Replace the entry with a newer one by ID, such as `K-7`. |
| **Correct** | Write a verified replacement with the same kind, scope, and sources. |

Agents use `record_observation`, `propose_project_rule`, and `search_knowledge`. An agent can replace only an unverified observation with its own newer one of the same scope. Entries never change or disappear. **Ended** keeps their history.

## Continue a main session

`fld claude` continues the session where you last sent a prompt. `fld new` starts a fresh session. For an omp main, use `fld omp` and `fld new omp` respectively. The main agent keeps a handoff note with `write_handoff`. fold requests an update when context grows large and before another session takes over.

The latest note appears at startup, after `/clear`, and after context compaction. `.fold/main-handoff.md` holds a local copy if the daemon is unavailable. A new session also reads `.fold/main-since-note.md` for subsequent project changes and your messages to the earlier session. Acknowledging messages does not clear the note.

## Run main without a terminal

For a server where nobody runs `fld claude`, set this in `.fold/config.toml`:

```toml
[main]
supervised = true
```

The daemon starts the main agent at startup and when a message, request, ready task, or review needs it. Plans, questions, and proposed changes to main come to the web app. While this setting is on, you cannot open a terminal main session. Use **Agents** to stop main or start a new session.

Choose **Messages → Message main** to start a conversation without a task. Replies stay in their thread. Saving a message does not answer a pending question, approve a plan, or resume work. If someone paused the project or stopped main, use the project or agent controls to resume it.

fold does not assign advisors to workers. If a role in `.fold/config.toml` contains `advisor` or `advisor_enabled`, fold ignores those settings. `fld doctor` identifies them so you can remove them.
