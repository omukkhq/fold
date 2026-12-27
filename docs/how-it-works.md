# How fold works

The project folder shows **main**, the integrated version of your files. Agents work in separate copies called **workspaces**. A **proposal** is a worker's request to bring changes from a workspace into main.

```mermaid
flowchart LR
    Plan[You approve the plan] --> A[Build the API]
    Plan --> B[Build the issue list]
    A --> Review[Review proposals]
    B --> Review
    Review --> Integrate[Integrate approved work]
    Integrate --> Test[Test the user flow]
```

## From a plan to a working feature

### 1. Agree on the plan

The main agent turns your request into tasks. Review the scope, dependencies, and review requirements before work starts. For a longer goal, you can [delegate milestone plans](using-fold.md#delegate-milestone-plans) within limits you approve. Independent tasks can run together. If one task needs another's result, the plan makes it wait.

### 2. Build in separate workspaces

Area leads assign tasks to workers. Each worker edits its own workspace and submits a proposal. Checkpoints and saved messages let agents continue across sessions.

### 3. Review each proposal

The review lead assigns a reviewer. For related changes, the lead can wait and assign several proposals to one reviewer as a **batch**.

Reviewers inspect changes and run tests where their tools permit. They can fix issues when the task already specifies the correct behavior. Missing work goes back to the author, work outside the task becomes a request, and product decisions come to you.

A task marked for human review also needs your approval. To require it for every new proposal task, add this to `.fold/config.toml`:

```toml
[review]
human_review_all = true
```

This includes tasks that the plan lets the main agent approve. It does not change open tasks. `fld doctor` reports when the setting is on. See [Review a proposal](using-fold.md#review-a-proposal).

### 4. Integrate approved work

By default, fold integrates approved proposals when their prerequisites are complete. `fold-checks.toml` specifies which checks run on a proposal, at integration, or at both stages.

For a batch, fold runs the integration checks once on the approved changes together. If those checks fail, fold tries the proposals individually. If a change conflicts with main, its author resolves the conflict.

The project folder follows main. With [Git enabled](git.md), each integration also creates a commit. The commit body includes the proposal's summary and the parts of its intent.

### 5. Test the whole feature

Finishing the tasks does not finish the feature. The main agent runs a headless Playwright script against a local preview in a separate copy of main. For an issue tracker, that might mean creating an issue, closing it, and reloading the list. The feature reaches **Done** only after a pass.

The `[preview]` section of `fold-checks.toml` tells the agent how to start, seed, and stop the preview. fold runs only `down`, in a copy of main older than a day, before it removes that copy.

```toml
[preview]
up = "docker compose up -d"
seed = "make seed"
down = "docker compose down -v --remove-orphans"
url = "http://localhost:8080"
```

You can also [record a flow test yourself](using-fold.md#test-a-feature).

## Where files and history live

| Location | Purpose |
| --- | --- |
| Project folder | Integrated files and [your own edits](your-changes.md) |
| `.fold/` | Project database, objects, configuration, and working data |
| `.fold/ws/` | Task workspaces and review checkouts |
| `.fold/workers/<name>/start` | Each worker's starting folder, except for the main agent |

History starts at revision `r0`. In a new project, `r0` is empty and `r1` records the initial files. In an existing Git repository, `r0` corresponds to `HEAD`. When Git tracks the instructions file (`AGENTS.md` or an existing `CLAUDE.md`), `r1` records fold's section on the checked-out branch.

## What workers can access

Task workers and reviewers start shell commands in their own workspaces or start folders, not in the project root. Each command returns to the start folder. These checks prevent common mistakes but do not isolate the filesystem. Claude Code offers an optional [sandbox](your-changes.md#protect-shared-files). [omp roles](accounts.md#omp-roles-on-any-provider) run shell commands with fold's checks only.

For Claude Code workers:

- A server from `.mcp.json` is available only if you approved it for the project in Claude Code.
- Workers also receive servers you added for the project folder with `claude mcp add`.
- Workers inherit `permissions.allow` from `.claude/settings.json` only if you trust the project folder in Claude Code.

## When workspace changes appear

fold scans each workspace every 60 seconds by default, even without filesystem notifications. In `.fold/config.toml`, `rescan_seconds` controls the interval and `debounce_ms` controls the delay after a change.

The daemon runs at most two scheduled scans at once across all projects. A change, read, sync, or stop triggers an immediate scan of that workspace without waiting for other scheduled scans.

On Linux, fold also uses inotify for workers that are active or waiting in an open session. It ignores file opens and adds watches gradually at startup. Stopped workers rely on scans alone.

### If a watch shows `degraded`

If a workspace loses notifications three times in 60 seconds or cannot get an inotify instance, fold scans it every 10 seconds. After an overflow, fold tries the watch again 10 minutes later. These intervals are fixed.

Run `fld doctor` to see affected workspaces and advice about `fs.inotify.max_queued_events` and `fs.inotify.max_user_instances`. You do not need to change kernel limits for fold to work.

The event stream reports `workspace.watch_degraded` with the reason `overflow` or `instance_limit`, then `workspace.watch_restored` when the watch returns.
