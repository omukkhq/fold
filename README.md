<h1 align="center">fold.</h1>

<p align="center"><strong>Build with parallel AI agents. Review and integrate in one place.</strong></p>

<p align="center">
  <a href="https://omukk.dev/fold">Website</a> ·
  <a href="https://www.youtube.com/watch?v=EKHyqm3N7Jo">Demo</a> ·
  <a href="#get-started">Get started</a> ·
  <a href="#how-it-works">How it works</a> ·
  <a href="https://github.com/omukkhq/fold/releases">Releases</a> ·
  <a href="https://github.com/omukkhq/fold/issues">Issues</a>
</p>

fold is a local-first development platform for individual developers and teams working with AI coding agents. Describe what you want in Claude Code, approve a plan, and let agents build and review the work in parallel. Follow progress, review changes, and make decisions from a live web interface.

We use fold to build and maintain our own projects.

## Why fold

- **Build in parallel.** Agents work in separate task workspaces. Task dependencies keep related work in order, and worker limits let you control concurrency.
- **Review the work as it happens.** Reviewers inspect proposals, run checks, fix what the task's scope settles as a new version of their own, and send back the work that the task still misses. New work outside the task becomes a request. The review lead can wait for related tasks and give them to one reviewer as a batch. Review proposals with diffs and inline comments, and ask an author about the lines you select. Select lines of a file in the repository, of a compare or of a proposal diff, and make a request about them: the main agent plans it with those lines in view. Each approval belongs to the version reviewed.
- **Bring approved changes together.** fold integrates ready proposals in dependency order. The approved proposals of a review batch integrate together, with one run of the integration checks. Changes that conflict return to their author for resolution.
- **Test whole features before they count as done.** A feature waits for a test of its whole user flow on a local preview of main before it goes Done, and a defect found later reopens the task at fault with its reason.
- **Keep decisions with people.** Approve the plan before work starts, require human review where needed, and answer questions and tool permission requests in **Needs you** in the **Inbox**.
- **See the actual state.** The live board calculates task status from the work. Inspect running agents, their output, what they cost, proposals, and activity from the same application.
- **Keep a lasting project history.** Workspaces, checkpoints, reviews, and agent messages stay on your machine. Git integration connects the result to your existing repository and remotes.

## Get started

### Install fold

fold uses your installed Claude Code. Before you start, sign in to Claude Code version **2.1.299 or newer**. To use Git with a project, also install Git **2.36 or newer**. See the [Claude Code installation guide](https://code.claude.com/docs/en/overview#get-started).

Install fold on **Linux AMD64 (x86_64)**, **Linux ARM64 (aarch64)**, or **macOS 13 or newer with Apple silicon (ARM64)**. The Linux binaries are static and run on any distribution.

```bash
curl -fsSL https://omukk.dev/fold/install.sh | sh
```

The script installs `fld` into `~/.local/bin`. Run it again to update fold, then run `fld restart` so a running daemon uses the new version. When an update changes fold's skills, each agent that still holds the older skill is told on its next turn to load it again, and the **Agents** screen marks such a worker **older fold** until then. To choose another folder or a specific release, set `FOLD_INSTALL_DIR` or `FOLD_VERSION`, for example `FOLD_VERSION=v0.11.0`.

To uninstall fold, run:

```bash
curl -fsSL https://omukk.dev/fold/install.sh | sh -s -- --uninstall
```

On a terminal, the script asks before it removes each part: `fld` with the daemon's service, fold's entries in your Claude Code configuration, and fold's settings and data. Without a terminal, it removes only `fld` and the service. Each project's `.fold` folder stays. The script looks for `fld` in `~/.local/bin`, then on your `PATH`. If you installed it into another folder, set `FOLD_INSTALL_DIR` for the uninstaller too, for example `curl -fsSL https://omukk.dev/fold/install.sh | FOLD_INSTALL_DIR=/opt/fold/bin sh -s -- --uninstall`.

Check [Releases](https://github.com/omukkhq/fold/releases) for published binaries. You can also [build fold from source](CONTRIBUTING.md#build-from-source).

The `fld` binary includes the web application.

### Open a project

Create a new project:

```bash
fld init my-project
cd my-project
fld claude
```

Run `fld init` without a name to make the current folder a project. For an existing Git repository, run these commands from its root. Commit or stash pending changes first, and check out a branch.

```bash
fld init --with-git
fld claude
```

The first time you use fld on a device, it asks for the name that fold shows for you, and keeps it for every project. Set `FOLD_HUMAN` to use another name.

`fld init` adds fold's section to the project's agent instructions and fold's skills to the project: the `fold` skill and one skill for each agent role. `fld claude` and the daemon write those skills again whenever they differ from the ones of the installed fld; `fld init --refresh` also updates the section. fold's skills stay out of main and Git: the main agent's session starts in the project folder and reads them there, each worker reads the copy fold makes in its own start folder, and an update changes them. The project's `.fold/exclude` leaves out `.claude/skills/fold/`, the skill folder of each role, such as `.claude/skills/fold-main/`, and your personal `.claude/settings.local.json`; the rest of `.claude`, such as `settings.json` and your own skills, agents and commands, is tracked as usual. In a project whose main still tracks fold's skills, the daemon's next start makes one revision, "Stop tracking fold's skill files", that removes them from main and leaves them in the folder; while the folder is not ready, such as when it holds changes that main also changed, the revision waits for a later start and `fld status` names the `fld untrack` command that does it at once. With Git sync on, the revision is one commit that removes the files from the branch and the index, and a teammate's pull of it removes them from their folder until fold writes them there again. A tracked `.claude/settings.local.json` stays tracked, and `fld status` names the `fld untrack` command that stops tracking it. fold adds its lines back to `.fold/exclude` at each start; to track one of these paths, add a `!` line for it to `.foldignore`, such as `!/.claude/skills/fold/`. The first `fld claude` or `fld setup` asks once to add the fold connection and hooks to your Claude Code user configuration. `fld claude` starts the daemon when needed and opens your main agent session. To start the daemon at login instead, run `fld setup` once: it installs a systemd user service on Linux and a launchd agent on macOS. Run `fld` alone to see the daemon's state, its version and web address, and the project of the current folder.

The **Projects** page lists the projects in fold, and a search by name, slug, or folder also finds the removed ones. **Remove** takes a project off fold while no worker of the project runs, and leaves its data in its folder; `fld claude`, `fld new`, or `fld init` in that folder, or **Add back** in the search, brings it back.

### Describe the work

Tell the main agent what you want to build, the constraints, and how you will check the result. For example:

> Build a small issue tracker with a web interface and an API. Include tests, plan independent tasks in parallel, and require my review before integration.

The main agent presents a plan for your approval, then starts the agents that build and review it. It keeps first plans small and starts the leads only when the docs, the plan and the checks are complete. Each feature gets a parent task whose acceptance is the whole user flow, and the plan sets up a local preview early: running the app means `docker compose up` with seed data on your machine, while a server, backups, TLS and other production work wait until you ask for them. The leads and workers ask you directly about their own work.

To review the code or audit its security, ask the main agent. It reads the code at one revision with read-only Claude Code subagents, checks each serious finding in the code itself, and gives you one summary with the decisions that are yours. After your decisions, it plans the fixes as tasks under one audit task. A task about an unfixed security weakness gets a neutral title, such as `Security fix S-3 (backend)`, because notices carry titles.

The main agent keeps a hand-off note in fold, so a new main session starts where the last one stopped. It writes the note with `write_handoff`, and fold asks for a new one at the end of a turn that changed the plan or a decision, when its context grows large, and before `fld claude` or `fld new` takes over a running session. Every main session start shows the newest note, also after `/clear` or a compaction, and a copy in `.fold/main-handoff.md` shows when the daemon is not reachable. Reading or acknowledging messages never removes the note.

To run a project on a server where nobody runs `fld claude`, set `supervised = true` under `[main]` in `.fold/config.toml`. fold then runs the main agent itself: it starts it with the daemon, and again for a message, a request, a ready main task, or a review that waits for it. The plan, the main agent's questions, and its changes to main come to you as messages in the web app, and fold refuses a main agent session in a terminal while the setting is on. The **Agents** screen stops it and starts it in a new session.

Run `fld web` and open the link it prints in your browser to follow the project at **127.0.0.1:7420**. The link signs you in once and works for a few minutes. Every browser needs a sign-in, also on your own machine, so a program cannot act as you by only naming you in a request. This keeps out the agents that fold starts. The main agent that you run with `fld claude` in your own terminal runs as you and can sign in as you. The browser sends the sign-in cookie to every port of the same address, so a local development server that you open in the same browser can receive it.

The top bar holds the project's tabs, the **Agents** control, the **Inbox**, **New task**, and your avatar menu. The **Proposals** and **Messages** tabs count in gold the proposals that wait for your review and the question sets that wait for your answer. The **Agents** control shows the agents' live state and how many of them work, and its panel lists every agent and has **Pause**. The **Inbox** has two tabs. **Needs you** brings together questions, permissions, reviews, and other items that need your decision, in the groups **Agents ask you**, **Waiting for you**, and **Project**. **Waiting for you** also lists the request draft of an agent that has stopped, which you or the main agent approve, send back, or close, and an approved proposal or review batch whose integration checks fold could not run, until it integrates or a newer version, a new run, or a move of main ends the item. **Updates** keeps the last ten card moves, one row for each task with a link to it. The avatar menu sets the light, dark, or system theme and has **Sign out**. Below a width of 1440 pixels, one menu holds the tabs, the agents' state with a link to the **Agents** screen and **Pause**, the theme, and **Sign out**.

The board shows tasks across **Backlog**, **To do**, **In progress**, **Review**, and **Done**. Filter the board by search, **Attention**, **Labels**, **Owner** (**Human** with the human tasks, **Main agent** with the other tasks of the area Main and the tasks in no area, or an area lead with every task of its area) and **Blocked only**; tick several labels or owners to see the cards of any of them. Each card shows one line about its work, and its details when you point at it or focus it. The details stay below the top bar and inside the window and scroll, and a long report or hold reason shows its first four lines with **Open the task to read the full report**. While a check run goes in a worker's workspace, its card says **Running checks**, for example **Running checks for v2** for the next version of its proposal. fold reads what each worker it runs does. While a worker's command runs, its card says so in a neutral chip, for example **Running a command for 8 min**. A worker is stalled when it does nothing for the stall time (**No activity from @worker for 12 min**), when a command stays open for 20 minutes, twice the limit of Claude Code's own command (**A command of @worker has run for 25 min**), or when its process fails without a report, by a crash or a failure that nobody asked for (**@worker failed**). A worker that you, an agent or fold stopped shows **@worker stopped** in the neutral tone and is not stalled. fold first tells the agent that started the worker, which can start it again with `restart_worker`; only when that does not happen within one more stall time, or when no agent can act, does the stall wait for you in **Needs you**, where **Restart worker** starts it again in a new session. A worker that waits for its checks, for your answer, or for a free worker slot, or a project that is paused, is not stalled, so a stall mark goes away as soon as you answer. A worker that its lead stopped until its turn comes says **Waits for @backend-lead's go**, and its claim stays fresh while the lead runs; the lead's message resumes it in its own session. When Claude Code cannot reach the model, the worker says **Waiting for the network**, and at a usage limit **Waits for the usage limit reset**; Needs you shows one item for the project, with **Pause** and, for a limit, **Switch account**, and fold runs each waiting turn again in its own session once the model answers. A claim whose worker went quiet goes to its lead first, and every gold mark on a card names what you can do, such as **Stale claim · restart worker**. fold keeps these times in memory, so after the daemon starts it counts from that start. Its claim does not run out while its own check run goes. While a reviewer holds a proposal, the card says **P-3 being reviewed** and its details name the reviewer. A card names at most three of the tasks it waits for and counts the rest, for example **needs T-3, T-9, T-12 +2 more**. When cards change column, a short notice counts them per column, for example "3 cards moved to Review, 1 moved to Done", and names the task of a single move. A task opens in a dialog whose main column and side panel scroll on their own. Every dialog opens above the bars that stay at the top or the bottom of a page and fits in the window: its title and its buttons stay in view, and only its content scrolls.

A feature parent does not go Done when its last child does. Its card says **Ready to test** in gold until a flow test passes, and **Flow test failed** or **Flow test passed** after a test. The main agent gets a notice, makes a copy of main at one fixed revision outside the project folder, and gives the test to a Claude Code subagent, which starts the preview stack in that copy, runs the whole flow once in a browser, and reports. Other proposals still integrate during a test. The task's **Flow test** section lists each test with its result, who ran it, when, and its evidence, and you can record your own test there with **Record passed** or **Record failed**. A pass counts only when it is later than the newest completion of a child; after a failed test, the main agent adds a fix task under the feature or reopens the child at fault, and the next test starts when the fix is Done.

A Done task has **Reopen**. A human task that was marked Done by mistake reopens at once. A Done code task reopens only with its **Defect**, **How it was found**, the **Evidence**, and a corrected **Description** with a new dated entry under Decisions, all written in one step; its first proposal and completion stay in its history, and the task gets a new proposal. The main agent reopens a task only on your word. A parent that its children completed, and a linked child of a Done parent, do not reopen: the main agent plans a new task for the missing work. The task's **Reopens** section lists each reopen with its reason.

Every agent can ask you about its own work, and your reply in the web app goes back to it in the same thread; an agent that stopped meanwhile starts again for your reply. **Messages** shows one chat for each agent, which holds all of its threads with you in time order, with a search and a filter menu, whose button names its current choice, that shows **All chats**, **Waits for you**, **Questions**, or **Mine**, and narrows the list to an agent, a task, or a proposal. An agent asks you everything it needs at one time as one question set of up to four questions, each with its choices, and you can always write your own answer. Each chat in the list counts in gold the question sets that wait for you, one for each set, and the Messages tab, the **Waits for you** choice and **Needs you** count and list the same sets. A chat shows one question of its oldest set at a time above the reply box, with the agent, the task, and a step bar such as **1 of 3**: click a choice or press its number, or write your own answer and press Enter, and the next question shows. **Back** goes to an earlier question to change its answer. After the last answer, fold sends all the answers as one reply in the thread, with each question and its answer, and the next set shows. An answered set shows each question above its answer, and **Answered for you** marks the answers that the main agent gave for you. A set that was answered somewhere else meanwhile says **This set was already answered.** A line says how many more sets wait, and their questions stay hidden until then. When you tell the main agent that something is done, such as an MCP server that is connected again, it finds every set that this answers and closes it so that the waiting agent continues: it answers a worker's own question with your words, or it replies to the agent in its thread. A free reply in the thread answers no question set, and the reply box says so while its thread holds an open set; only the set's answers or **Mark answered** close it. A free reply still ends a single question with choices, a question that its agent marked as asking you, and a worker's own question of one question. The newest message sits directly above the question or the reply box. **About** sends a reply to another thread of the chat. Enter sends a reply and Shift+Enter starts a new line, and each of your messages says whom it was delivered to and who read it. **Mark answered** closes the question set on screen that you answered somewhere else, for example to the main agent, unless the agent waits for your reply.

A proposal's page has four tabs and one decision bar that stays at the top of each tab, with the buttons for your review, **Integrate**, and **Ask the author**; on a phone, your decisions sit in a bar at the bottom of the screen, with **Integrate** and **Ask the author** under **More**. **Overview** starts with the intent of the current version: how the change works in the code, and the parts of the diff, each with what it does and its files, so you understand the change before you read the lines. Contracts, decisions, and what the change does not change show when the author wrote them. The intent, reviews, comments, messages and reports that agents write show as formatted Markdown, with code names as code and links that open in a new tab; one-line previews show the plain words. The reviewer's verdict sits beside it. Below come where its integration stands and the history of each version with its intent, check runs, and reviews. Every file that a version changes belongs to one part of its intent, and fold refuses a version that leaves a file out. The head of the intent names who wrote it, or says **kept from v2** when a version keeps the intent of the version before it, and names the reviewer who checked the version against it. **Changes** shows the diff beside a tree of the changed files grouped by part, with the part's text above each file, and marks each file that you open as viewed. In a change since an earlier version, the files that the new version changed back to the base show under **Changed back to the base**, and a version without an intent shows its files in a folder tree. Between the changes, a row counts the unchanged lines that it hides: show 20 more lines up or down, or **Show all**. **Show whole file** at the head of a file shows every line of it, and **Show changes only** goes back. You can comment on the lines that you show. **Checks** shows every check run of the proposal with the full log of each step. **Conversation** lists the proposal's threads. **Approve** and **Integrate** wait while fold runs the checks of the version or of its next version, and the page says why. Select lines in the diff to write a review comment or to ask the author about them, and use **Ask the author** in the decision bar for a question about the whole proposal. When you edit a file into a new version, its intent starts as the edited version's, or as one part with every changed file when that version has none, and its parts must hold every file that the new version changes. A review batch has its own page: **Merged changes** shows the change of all its members merged onto main, with the same unchanged lines to show, and **Integrate the batch** integrates its approved members when they are ready.

To ask for work on code that you read, select lines of a file in the **Repository** tab, of a compare of two revisions, or of a proposal's **Changes** tab, and choose **Make a request**. Your comment becomes an ordinary request that keeps the lines and where they come from. A new request wakes the main agent and the area leads, also while they wait for other events, and an agent that starts later finds the requests to claim in its first context, so no request waits unseen. The request page shows them under **Made on** with a link back to them, the lines show a mark that opens the request, and the main agent reads the same lines when it plans the work. A request can carry attached files, and the agents read them with `get_request_attachment`: text in pages, an image of at most 5 MiB as an image, and of any other file only its name, size and type. A person puts a task **On hold** when its work waits for their word, and agents do the same with `set_hold` and `clear_hold`; the hold goes on the earliest task of the waiting work, and the tasks that need it wait in **Backlog** until it is Done. The **Repository** tab shows a long file 1000 lines at a time, with **Show more** for the next lines.

The **Checks** tab lists every check run of the project, newest first, with **Load more** for older runs. Each row names what the run checked, such as **C-824 direct change** or **P-358 v1 · T-367**, its stage and kind, its state, the checks that failed and why it ended, its base revision, who started it, when, and how long it took. Above the runs, **Waiting for a run** lists the integrations that have no run yet, with their place in the queue, why they wait, and about when they start. Set the status, stage, and kind in **Filter**, or type an id in the search box: a task, proposal, change, or batch id shows only its runs, a revision id shows the runs on that base, and a run id such as `cr-12` opens that run. Click who started a run, or its base revision, to show only those runs. Each filter shows as a chip that removes it, and the list changes as runs start and end. A run's page names what it checked and shows its commands and the log of each. While a command runs, its log on the run's page and on a proposal's **Checks** tab shows the output so far, read again at most once every 5 seconds when the command writes more, and only while you see the log, the browser tab is in front, and **Following the end** is on. **Following the end** keeps the newest line in view; scroll up to stop it, and click it to follow again. **Refresh** reads the output at once. Agents read the same list with `list_check_runs`, for example `list_check_runs(changeset: "C-824")` for the integration run of a direct change.

The **Cost** tab of the **Agents** screen shows what the project's agents cost today, in the last 7 days, and of all time, with their tokens, by role, area, model, task, and worker. A task's dialog shows its own cost, and the **Projects** page shows the cost of each project. The main agent session that you run with `fld claude` is not counted.

## How it works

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
5. **Test.** When every task of a feature is Done, the main agent tests the whole user flow on a local preview stack in a separate copy of main, and the feature goes Done only after a pass. The `[preview]` section of `fold-checks.toml` names the commands and the address; fold stores them and never runs them:

   ```toml
   [preview]
   up = "docker compose up -d"
   seed = "make seed"
   down = "docker compose down"
   url = "http://localhost:8080"
   ```

fold keeps its project data in `.fold/`. Agents build in workspaces under `.fold/ws/`; the project folder holds the integrated result. Checkpoints and persistent messages help agents continue work across sessions.

fold follows the changes in each workspace in two ways. The base is a timer scan: every `rescan_seconds` (60 by default) fold scans each workspace in full, so every workspace shows its true state within that time with no watch at all. On Linux, a workspace whose worker works, or waits in an open session, also gets its own inotify watch, which ignores file opens, so its changes show within a moment. The workspaces of stopped workers use the timer scan alone. When the daemon opens a project, it adds the workspaces to the watch a few at a time, so a project with many workspaces starts without a burst of load. A workspace that loses notifications 3 times within 60 seconds, or that gets no inotify instance from the system, goes to timer mode: fold scans it every 10 seconds, and after an overflow it watches the workspace again 10 minutes later. The workspace shows its watch as `degraded`, and the event stream carries `workspace.watch_degraded` with the reason (`overflow` or `instance_limit`) and, when the watch comes back, `workspace.watch_restored`. `fld doctor` advises on the kernel limits `fs.inotify.max_queued_events` and `fs.inotify.max_user_instances` and names the workspaces in timer mode. fold works without any kernel change; a higher limit only makes changes show sooner. In `.fold/config.toml`, `rescan_seconds` sets the time of the timer scan and `debounce_ms` the wait after a change before a scan; the other times of the watch are fixed.

Each worker that fold starts, except the main agent, starts in its own folder, `.fold/workers/<name>/start`, and its shell goes back there after each command. fold refuses a worker's shell command that starts in the project folder outside the workspaces, so a stray command of a worker does not land among your files. This is a net for common mistakes, not a boundary; Claude Code's sandbox refuses every write outside a worker's folders (see [Change files yourself](#change-files-yourself)). A worker gets a server of the project's `.mcp.json` only when you approved it for the project in Claude Code; the servers that you added for the project folder alone with `claude mcp add` reach it too. It gets the `permissions.allow` rules of `.claude/settings.json` only when you trusted the project folder in Claude Code.

A project's history starts at the genesis revision `r0`: an empty tree, or the commit at `HEAD` of an existing Git repository. The files of a new project are your first change, `r1`. In a Git repository, `r1` is fold's section in the instructions file (`AGENTS.md`, or `CLAUDE.md` when the repository has one), with its own commit on the checked-out branch.

## Change files yourself

You can edit the files in the project folder. fold does not overwrite a file you changed, and agents do not see your changes until you record them. While a file you changed is also changed on main, fold does not update the project folder until you record your changes or take them back:

```bash
fld record
```

`fld record` makes your changes one revision of main. If they conflict with the agents' work, they wait in **Needs you**, and the main agent helps you resolve them. When Git is on, a commit that you make yourself is recorded at once. `fld record` asks first, and names the files, when your change empties a tracked file, adds 10 or more empty files, or holds files that a worker changed; `fld record --yes` records without the question.

When a worker that fold runs changes files in the project folder during one of its tool calls, fold does not offer them as your change. **Needs you** shows "@agent changed files in the project folder while it worked", and the main agent tells you. Open a file there to see its change against the revision that the folder holds, then choose: **Put the agent's files aside** moves them into `stash@{0}` and puts main's version back, so `fld unstash` brings them back; **Keep as mine** makes them your own unrecorded change; **Record** records the folder after the same question as `fld record`. Each choice asks first. In a terminal, `fld restore <path>...` with those files puts them aside, and `fld record --yes` keeps and records them. `fld status` marks the files with the agent that changed them. fold sees only the tool calls since the daemon started, and an edit that you make in the folder while a worker's tool call runs counts as the worker's too.

The **Repository** tab lists your stash, with **Drop** for each entry and **Clear all**, like `fld stash drop` and `fld stash clear`. While your change waits for the main agent, files that main changed hold your changes, or an unstash conflict waits, it also has **Reset folder**, or **Drop my change** when your change waits, like `fld reset`, and **Restore held files** when only held files wait, like `fld restore`. Each dialog says what goes into the safety stash, what stays, and what you lose.

`.gitignore` and `.foldignore` keep files out of fold, as in Git: they apply only to files that main does not track yet. A file that main records stays tracked when a new ignore line matches it. To stop tracking it, add the line and run `fld untrack <path>`, like `git rm --cached`. One revision removes the file from main, and the file stays in your folder. Older revisions keep the file, so change any secret that main held.

Ignored files never reach a workspace, so workers cannot see them. To let workers read one, such as a design file or a document you keep out of Git, share it: `fld share design/` adds the path to `.fold/shared`, and every task workspace and review checkout gets a symbolic link to it in the project folder at its create and its next sync. Workers read your latest edit and no copy takes disk space. They only read it: fold refuses their edits through the link and the shell commands that name it as a write target, so you change it in the project folder, or the main agent changes a shared text file with its tool `change_shared_file`, which every workspace sees at once and which fold never reports as a worker's change. That check reads the command text only, and a worker's start folder lies inside the project folder, so a path with `..` still reaches the project folder. A check command reads the shared paths through links too, and one that writes there changes the project folder unchecked. To refuse every write outside a worker's folders, turn on Claude Code's sandbox with `"sandbox": {"enabled": true}` in `~/.claude/settings.json` (on Linux it needs `bubblewrap` and `socat`). fold never shares an ignored file unless you name it, because many are secrets such as `.env`. When a shared file changes while a worker's tool call runs, Needs you shows "@agent changed a shared file while it worked" with the files; open them to see each file's size and change time, check them, then choose **Dismiss** or run `fld share --dismiss`. `fld status` and the repository screen of the web app name the ignored paths workers cannot see; `fld unshare <path>` stops sharing one.

## Work with Git

`fld init --with-git` turns Git on for a project, and Git stays on after that:

- In a Git repository, the commit at `HEAD` becomes the genesis, and the repository keeps its history. init adds fold's section to the instructions file and records that change as `r1`, a commit on the checked-out branch. When Git does not track the instructions file, init does not record it: init names the file, and `fld record` records it.
- In a fold project or a new folder, fold creates the repository. If your Git configuration has no name and email, fold asks for them and keeps them in the repository's own configuration. `--git-name` and `--git-email` give them without the question.

When Git is on, every revision of main becomes a commit on the checked-out branch, with your Git identity as author and committer. Use fold's commands to connect a remote and exchange changes:

```bash
fld remote add origin <repository-url> [<branch>]
fld push
fld pull
```

Without a branch, fold uses the branch that the remote's `HEAD` names, or `main` when the remote is empty. A project that has no Git yet needs `fld init --with-git` first. When a project has more than one remote, give its name: `fld push <name>` or `fld pull <name>`. `fld remote list` shows the remotes, and `fld remote remove <name>` deletes one.

fold pushes without force. If incoming changes conflict, fold creates a sync task to resolve them through its task and review workflow.

## Use several Claude subscriptions

fold's workers use Claude Code's own login, which fold calls `default` and offers while `claude login` stored one on this machine. To run projects on other subscriptions, make a token for each with `claude setup-token` and give it to fold; the token stays on this machine in a file only you can read, and fold passes it to the workers through their environment.

```bash
claude setup-token                             # prints a one-year token for the subscription you sign in with
fld account add work-b                         # paste the token; it is read from stdin and not shown
fld account list                               # default first (with a Claude Code login), then each account and the projects that use it
fld account use work-b                         # in a project folder: its workers continue on work-b
fld account update work-b                      # a new token for an expired or revoked one
fld account remove work-b
```

The project's **Settings** tab chooses its account too. After a change, each worker continues in its own session with the new account when its current turn ends, without a pause. When a subscription reaches its usage limit, Needs you offers the other accounts in one **Switch account** control next to **Pause**: choosing an account switches at once. `fld doctor` warns when `ANTHROPIC_API_KEY` or `ANTHROPIC_AUTH_TOKEN` would replace the account, and when a token is close to its one-year end.

## Get notices

fold can tell a webhook, a Slack channel or a Discord channel when something on a project changes: an item comes into Needs you, a card moves to Review or Done, a proposal is integrated, a check, an integration, a worker or Git fails, and more. Open the project's **Settings** tab in the web interface, or use `fld notify`:

```bash
fld notify add slack "Team Slack" --events recommended --moves-to review,done   # reads the URL from stdin
fld notify add webhook "Release bot" --events all <receiver-url>
fld notify web-url <address-people-open-fold-at>
fld notify test "Team Slack"
fld notify log "Release bot"
```

Each target selects its events and the board columns of its card moves. The notices of a target's window (15 seconds by default) go in one send. A generic webhook gets a JSON body signed with Standard Webhooks; fld prints its signing secret once. Slack and Discord get one message with a line per notice. A notice holds ids, titles, columns, names and links, never message text, review text or diffs. fold retries a failed send with the same `webhook-id` for about 8.6 hours. It turns a target off when a send fails all its tries, after 20 failed tries in a row, or at once when the receiver answers 410 Gone; a target fold turned off shows in Needs you with the reason, and a test that gets through turns it on again. Host targets (`--host`) apply to every project; `fld notify host-targets off` keeps a project to its own targets. Only a person can change targets, never an agent.

## Everyday commands

Run these commands inside your project:

| Command | Use it to |
| --- | --- |
| `fld claude` | Continue the main agent session in which you sent your last prompt, also one you opened with `/resume`, or start one if needed. |
| `fld new` | Start a fresh main agent session. fold first asks a running main session to write its hand-off note and waits up to 60 seconds. |
| `fld pause` | Stop project workers and keep their sessions. |
| `fld resume` | Resume workers stopped by a project pause. |
| `fld worker restart <name>` | Start a worker again in a new Claude Code session, for example when its session is broken. It keeps its name, claims and workers. |
| `fld account add\|list\|use\|update\|remove` | Manage the Claude subscriptions that projects run on; `default` is Claude Code's own login. |
| `fld record` | Record your own changes in the project folder on main. It asks first when the change empties a tracked file, adds 10 or more empty files, or holds a worker's files; `--yes` skips the question. |
| `fld untrack <path>...` | Stop tracking files that main records and keep them in the project folder. A directory stands for every tracked file in it. Older revisions keep the files. |
| `fld share <path>...` | Share ignored files or folders with every workspace through read-only links; `--list` shows the shared paths and the ignored paths workers cannot see. |
| `fld unshare <path>...` | Stop sharing paths; each workspace drops its link at its next sync. |
| `fld stash` | Put your unrecorded changes aside, so the project folder follows main. `fld stash list` shows the stash. |
| `fld stash drop [stash@{n}]` | Drop one stash entry, the newest when you name none. Its changes are gone for good, and no file in the project folder changes. fld shows the entry and asks first; `--yes` skips the question in a script. |
| `fld stash clear` | Drop every stash entry, after the same question. |
| `fld unstash` | Bring the newest stashed changes back into the project folder. If they conflict, fix the conflict markers, then run `fld record`. When an unstash stops part-way, the next `fld stash`, `fld unstash`, or `fld record` finishes it first. |
| `fld reset` | Put the project folder back to main: your unrecorded changes go back to fold's files after fold stashes them as `stash@{0}`, so `fld unstash` brings them back. Your change that waits for the main agent is dropped too, with the merge workspace it made. fld shows what it discards and asks first; `--yes` skips the question. |
| `fld restore <path>...` | Put only these files or folders back to main's files, after the same safety stash and question. When they held all your unrecorded changes, your change that waits for the main agent is withdrawn too; the main agent abandons the merge workspace it made. |
| `fld status` | See your project folder against main, like `git status`: the files `fld record` would record, the ones main changed too, the ones a worker changed, what keeps the folder from following main with the next step for each, how many tracked files an ignore line matches (listed when one of them changed), and the stash with the entry `fld unstash` takes next. It changes nothing; `--json` prints the daemon's answer. |
| `fld setup` | Start the daemon at login. |
| `fld restart` | Restart the daemon after an update, so the new version takes over. Workers continue in their sessions. |
| `fld` | Show fold's own state: the version, whether the daemon runs and where, the service, and the current project. `fld status` shows the project folder instead. |
| `fld log` | List main's revisions, newest first: each revision's id and title, then its proposal, task and author or what kind of revision it is, and its time in your local time zone with its Git commit. `fld log -n 50` shows more, and `fld log --oneline` shows one line each. |
| `fld cost` | See what the project's agents cost and the tokens they used: the total of all time, today, and the last 7 days, by role, by area, and the top tasks. `--since`, `--by`, and `--task` narrow it, and `--json` prints the daemon's answer. |
| `fld doctor` | Check the installation, daemon, and projects, with suggested fixes. It names the running daemon and its version, says why workers cannot sign in, and repeats every problem with its fix at the end. |
| `fld transcript` | Find an agent's Claude Code transcript: `fld transcript <agent>` prints the path of the file of its current session, and `fld transcript <agent> --tail N` prints the file's last N lines. |
| `fld gc` | Delete objects that nothing refers to, prune old automatic checkpoints, remove the folders of closed workspaces and of finished workers that are due, and prune the checkpoints of workspaces closed for longer than `closed_workspace_days` (14 days by default, at least 1). fold removes a workspace's folder as soon as the workspace closes and its agent has no running worker and no open session, or once it has been closed longer than `closed_workspace_days`, so an agent that never stops, such as a lead, does not keep its old review checkouts; an open session that works inside the folder always keeps it. A final checkpoint of the tracked files fold had not recorded comes first; it is a record, not a restore point. A folder that is at the path of a removed workspace again is removed the same way, and fold never deletes across a mount. fold also removes `.fold/workers/<name>` of a task worker or reviewer that stopped longer than `closed_workspace_days` ago and that nothing ties to work: no claim, open session, park, waiting turn, owed resume or owed message. `fld gc` retries a removal that failed. The daemon also runs it every day; `fld gc` needs a running daemon. `fld gc --dry-run` changes nothing; both forms print the counts and one line for each closed workspace not recorded as removed and each such worker folder, with what the run does with it and why. |
| `fld web` | Print a one-time link that signs you in to the web interface. It works once, for a few minutes, and starts the daemon when needed. |
| `fld notify` | Send the project's events to webhooks, Slack or Discord: `fld notify list`, `add`, `edit`, `remove`, `test`, `log`, `rotate`, `web-url` and `host-targets`. See [Get notices](#get-notices). |
| `fld token` | Manage the tokens that sign a person in to the web interface from a browser that cannot open a link from `fld web`, such as one on another machine: `fld token create <username>`, `fld token list`, and `fld token revoke`. |
| `fld --help` | See the command reference. |

A project pause stops workers; approved proposals can still integrate.

## Help and contributions

Report bugs and request features through [GitHub Issues](https://github.com/omukkhq/fold/issues). For a bug report, include `fld --version`, your system, the full output of `fld doctor`, and the steps to reproduce it.

The GitHub repository is a read-only mirror. We accept code patches by email; [CONTRIBUTING.md](CONTRIBUTING.md) explains the process and the development setup.

Report security vulnerabilities privately through the process in [SECURITY.md](SECURITY.md).

## License

fold is licensed under the [GNU Affero General Public License v3.0 or later](LICENSE).
