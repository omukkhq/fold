# How fold works

```mermaid
flowchart LR
    Plan[Plan you approve] --> A[Task workspace A]
    Plan --> B[Task workspace B]
    A --> Review[Review proposals]
    B --> Review
    Review --> Integrate[Integrate approved work]
```

1. **Plan.** Your main agent turns the goal into tasks, dependencies, and review requirements. You approve the scope before execution.
2. **Build.** Lead agents coordinate workers, each with a task and its own workspace. Workers submit their changes as proposals.
3. **Review.** The review lead gives each proposal to a reviewer agent, and can wait for related tasks so that one reviewer reviews them together as a batch. Reviewers inspect and test the proposals and fix what the task's scope settles themselves. Work that the task still misses goes back to the author, new work outside the task becomes a request, and product questions come to you. Tasks marked for human review also need your approval. To review every proposal yourself, set `human_review_all = true` under `[review]` in `.fold/config.toml`: fold then marks each new proposal task for human review, also a task of the main agent that the plan let it approve, while open tasks keep what they have. `fld doctor` names the setting while it is on.
4. **Integrate.** By default, fold integrates approved proposals when their prerequisites are complete. The checks in the project's `fold-checks.toml` run on each proposal, at integration, or in both stages. The approved members of a review batch integrate together, with one run of the integration checks; when that run fails, fold integrates them one at a time. The project folder follows integrated main. When Git is on, each integration also creates a Git commit, whose body is the summary and the parts of the proposal's intent.
5. **Test.** When every task of a feature is Done, the main agent tests the whole user flow with a headless Playwright script on a local preview stack in a separate copy of main, and the feature goes Done only after a pass. The `[preview]` section of `fold-checks.toml` names the commands and the address. fold runs only `down`, in a copy of main older than a day, before it removes that copy:

   ```toml
   [preview]
   up = "docker compose up -d"
   seed = "make seed"
   down = "docker compose down -v --remove-orphans"
   url = "http://localhost:8080"
   ```

fold keeps its project data in `.fold/`. Agents build in workspaces under `.fold/ws/`; the project folder holds the integrated result. Checkpoints and persistent messages help agents continue work across sessions.

fold follows the changes in each workspace in two ways. The base is a timer scan: every `rescan_seconds` (60 by default) fold scans each workspace in full, so every workspace shows its true state within that time with no watch at all. On Linux, a workspace whose worker works, or waits in an open session, also gets its own inotify watch, which ignores file opens, so its changes show within a moment. The workspaces of stopped workers use the timer scan alone. The daemon runs at most two timer scans at a time over all its projects, so many workspaces cause no burst of load. A change, a read, a sync or a stop scans its workspace at once and never waits for the timer scans of others. When the daemon opens a project, it adds the workspaces to the watch a few at a time. A workspace that loses notifications 3 times within 60 seconds, or that gets no inotify instance from the system, goes to timer mode: fold scans it every 10 seconds, and after an overflow it watches the workspace again 10 minutes later. The workspace shows its watch as `degraded`, and the event stream carries `workspace.watch_degraded` with the reason (`overflow` or `instance_limit`) and, when the watch comes back, `workspace.watch_restored`. `fld doctor` advises on the kernel limits `fs.inotify.max_queued_events` and `fs.inotify.max_user_instances` and names the workspaces in timer mode. fold works without any kernel change; a higher limit only makes changes show sooner. In `.fold/config.toml`, `rescan_seconds` sets the time of the timer scan and `debounce_ms` the wait after a change before a scan; the other times of the watch are fixed.

Each worker that fold starts, except the main agent, starts in its own folder, `.fold/workers/<name>/start`, and its shell goes back there after each command. fold refuses a worker's shell command that starts in the project folder outside the workspaces, so a stray command of a worker does not land among your files. This is a net for common mistakes, not a boundary. For a worker on Claude Code, Claude Code's sandbox refuses every write outside the worker's folders (see [Change files yourself](your-changes.md)). A worker on omp gets the same checks from fold, and its shell commands run with fold's checks only, without an operating system sandbox. A worker gets a server of the project's `.mcp.json` only when you approved it for the project in Claude Code; the servers that you added for the project folder alone with `claude mcp add` reach it too. It gets the `permissions.allow` rules of `.claude/settings.json` only when you trusted the project folder in Claude Code.

A project's history starts at the genesis revision `r0`: an empty tree, or the commit at `HEAD` of an existing Git repository. The files of a new project are your first change, `r1`. In a Git repository, `r1` is fold's section in the instructions file (`AGENTS.md`, or `CLAUDE.md` when the repository has one), with its own commit on the checked-out branch.
