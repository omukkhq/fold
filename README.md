<h1 align="center">fold.</h1>

<p align="center"><strong>Run Claude Code agents in parallel. Review and integrate their work in one place.</strong></p>

<p align="center">
  <a href="https://omukk.dev/fold">Website</a> ·
  <a href="https://www.youtube.com/watch?v=EKHyqm3N7Jo">Demo</a> ·
  <a href="#get-started">Get started</a> ·
  <a href="#how-it-works">How it works</a> ·
  <a href="docs/">Docs</a> ·
  <a href="https://github.com/omukkhq/fold/releases">Releases</a>
</p>

<p align="center">
  <a href="https://www.youtube.com/watch?v=EKHyqm3N7Jo"><img src="https://img.youtube.com/vi/EKHyqm3N7Jo/hqdefault.jpg" alt="fold demo video" width="640"></a>
</p>

fold is a local-first development platform for individual developers and teams working with AI coding agents. Describe what you want in Claude Code, approve a plan, and let agents build and review the work in parallel. Follow progress, review changes, and make decisions from a live web interface. One daemon on your machine holds the project's version history, its task graph, the proposals and reviews, and the agents' messages.

We use fold to build and maintain our own projects.

## Why fold

- **Build in parallel.** Agents work in separate task workspaces. Task dependencies keep related work in order, and worker limits let you control concurrency.
- **Review the work as it happens.** Reviewer agents inspect and test each proposal, and you review diffs with inline comments where you want a say. Each approval belongs to the version reviewed.
- **Bring approved changes together.** fold integrates ready proposals in dependency order and runs your checks. Changes that conflict return to their author for resolution.
- **Run long work toward a goal.** A goal states the outcome, the criteria that prove it and the milestones on the way. Within terms you grant, the main agent plans each milestone without asking you for every step.
- **Keep decisions with people.** Approve goals and plans before work starts, require human review where needed, and answer the agents' questions and permission requests in one place, **Needs you**.

fold also tests each feature's whole user flow on a local preview before the feature counts as done, shows the live state and cost of every agent, and keeps the project history on your machine, connected to your Git repository and remotes.

## fold compared with Claude Code sessions run by hand

| | Several Claude Code sessions by hand | fold |
| --- | --- | --- |
| Plan | You split the work and track what depends on what | The main agent turns your goal into tasks with dependencies, and you approve the plan |
| Long work | You restart and re-brief sessions as the work grows | A goal with milestones and criteria, planned milestone by milestone within the terms you grant |
| Isolation | You set up a branch or worktree for each session | Each task gets its own workspace |
| Review | You read every diff yourself | Reviewer agents inspect and test each proposal; you review where you choose |
| Merge | You merge and resolve conflicts | fold integrates approved work in dependency order with your checks; conflicts go back to their author |
| Progress | You switch between terminals | One live board, inbox and cost view in the browser |
| Questions | Each session waits in its own terminal | Every question and permission request waits in **Needs you** |

## Get started

fold runs on **Linux (x86_64 or ARM64)** and **macOS 13 or newer on Apple silicon**. It uses your installed [Claude Code](https://code.claude.com/docs/en/overview#get-started), version **2.1.299 or newer**, signed in. To use Git with a project, also install Git **2.36 or newer**. The daemon takes about 90 MiB of memory with one large project open, and some hundreds of MiB when several busy projects run; the agents and your checks need far more. [What fold uses](docs/install.md#what-fold-uses) has the numbers.

```bash
curl -fsSL https://omukk.dev/fold/install.sh | sh   # installs fld into ~/.local/bin

fld init my-project                                 # or `fld init --with-git` at the root of an existing repository
cd my-project
fld claude                                          # opens your main agent session
```

Then tell the main agent what to build, for example:

> Build a small issue tracker with a web interface and an API. Include tests, plan independent tasks in parallel, and require my review before integration.

The main agent presents a plan for your approval, then starts the agents that build and review it. Run `fld web` and open the link it prints to follow the project in your browser at **127.0.0.1:7420**. The link signs you in once and works for a few minutes.

[Install and set up fold](docs/install.md) covers updates, uninstalling, existing repositories and the daemon service.

## How it works

You talk with the **main agent** in your Claude Code session. It plans the work as areas and tasks, and fold starts an **area lead** for each area and a **review lead**. The area leads start **task workers**, which build one task each in their own workspace and send the result as a proposal. The review lead reviews proposals or gives them to **reviewers**. fold starts and supervises every agent except your main session.

```mermaid
flowchart LR
    Plan[Plan you approve] --> A[Task workspace A]
    Plan --> B[Task workspace B]
    A --> Review[Review proposals]
    B --> Review
    Review --> Integrate[Integrate approved work]
```

1. **Plan.** Your main agent turns the goal into tasks, dependencies, and review requirements. You approve the scope before execution.
2. **Build.** Area leads coordinate task workers, each with a task and its own workspace under `.fold/ws/`. Workers submit their changes as proposals, and each proposal version is fixed once sent.
3. **Review.** Reviewer agents inspect and test the proposals. Work that a task still misses goes back to its author, new work outside the task becomes a request, and product questions come to you. Tasks marked for human review also need your approval.
4. **Integrate.** fold integrates approved proposals when their prerequisites are complete, with the checks in the project's `fold-checks.toml`. The project folder follows integrated main. When Git is on, each integration also creates a Git commit.
5. **Test.** When every task of a feature is Done, the main agent tests the whole user flow on a local preview, and the feature goes Done only after a pass.

The board shows every task in **Backlog**, **To do**, **In progress**, **Review** and **Done**. Nobody moves a card: fold calculates each task's column from its dependencies, claims, proposals and integrations, so the board always shows the real state.

[How fold works](docs/how-it-works.md) has the details.

## Goals and milestones

For work that runs longer than one plan, you or the main agent draft a **goal**: the outcome, constraints, the criteria that prove it (a check, a user flow or a person's confirmation) and the milestones toward it. fold keeps every version of a goal, and a project with an approved goal opens on the **Goals** screen.

Approving a goal sets the outcome; it publishes no tasks. Each milestone plan is reviewed as an exact version before its tasks are published. A goal version can also carry **delegation terms**: the operations, areas, models, providers, payers, spending ceiling and external resources within which the main agent may plan. When you approve the version with its delegation, fold publishes a milestone plan that fits the terms without a separate approval, and anything outside them comes to a person. You can approve plan by plan instead, and grant or withdraw the terms later.

A criterion counts as verified only with evidence on an exact revision, such as a check run, a recorded flow test or your attestation. A person can pause, resume or cancel a goal, adopt existing tasks into a milestone, and move a task between milestones. The main agent adopts and moves tasks itself on your word, or while the goal's delegation is granted and the goal is not paused; otherwise an adoption waits for a person. `fld goal`, `fld milestone` and `fld plan` do the same from a terminal; [Commands](docs/commands.md) shows each step.

## What you decide

- **Goals and plans.** Approve or return each goal version and each plan. In a personal `fld claude` session you approve plans in the terminal; with a supervised main agent you decide them on the **Plan reviews** screen.
- **Reviews.** Approve the proposals of tasks marked for human review. Set `human_review_all = true` under `[review]` in `.fold/config.toml` to review every proposal yourself.
- **Questions and permissions.** **Needs you** in the inbox collects the agents' questions, tool permissions, reviews that wait for you, goal approvals, paused goals and stalled workers.
- **Accounts and limits.** Choose the login the agents run on, and decide what happens when a limit stops them.
- **Done work.** Only a person, or the main agent on your word, reopens a Done task.

## Accounts and limits

By default the agents use Claude Code's own login. To run projects on other subscriptions, register named accounts with `fld account` and choose one for each provider in **Settings → Accounts** or with `fld account use`. A login can be verified, drained so that it takes no new starts, or disabled at once. After a switch, **Settings → Accounts** shows each agent as **Pending**, **Moved** or **Failed**, with **Retry failed** and **Switch back**.

At a usage limit, a worker waits for the reset and **Needs you** offers **Switch account**. A spend limit or a full context is different: the worker starts no turn until a person acts. After you raise a spend limit, `fld worker continue` continues the worker in its own session; `fld worker restart` starts a worker again in a new session.

[Use several Claude subscriptions](docs/accounts.md) covers named accounts, separate native logins on Linux and setup tokens.

## Cost and efficiency

fold records the cost and tokens of each supervised worker's turns from what its runtime reports, and each turn has one cost owner, fixed when fold records it. The **Cost** tab of the **Agents** screen and `fld cost` show the totals by role, area, model, task and goal, and `fld cost --goal` adds a goal's verified criteria and elapsed time. An amount that no turn reported shows as unavailable, never as $0.00. Your own `fld claude` or `fld omp` main session is not counted.

To tune a role, `fld cost --context` shows each role's context size and cache use, `fld doctor context` shows what each role reads at the start of a session, and `fld experiment` compares two values of the task workers' or reviewers' effort or cache lifetime on real tasks. Each role's model and effort are set under `[roles.<role>]` in `.fold/config.toml`, and an area can choose its own model. A role that sets no effort runs at fold's default, `medium`, when its model offers that level.

## Opt-in features

These are off by default. Turn them on in **Settings → Agents**, or as each item shows.

- **Compact team** (`fld team-mode compact`). The main agent can start the task worker of a small task whose area has no lead. A reviewer still reviews it, and the main agent cannot approve it.
- **Knowledge** (`fld knowledge on`). Agents record observations and propose project rules with their sources. A person verifies, rejects, retires, supersedes or corrects each entry, and a rule applies only after a person verifies it.
- **omp roles.** Set `runtime = "omp"` under `[roles.<role>]` to run that role with [omp](docs/accounts.md#omp-roles-on-any-provider) 19.8.2 or later, on a model of any provider omp lists. Every role can. `fld omp` needs omp 19.8.9 or later. A main role on omp runs as the supervised main that fold runs, or in your own omp window that `fld omp` starts; `fld claude` then points you to `fld omp`. The omp reviewer reviews single proposals: it reads the proposal and its diffs, can fix them in its own review checkout and run the narrow tests of its fix there, and sends its decision; it does not review a batch.

## Back up and upgrade

[Back up and restore](docs/backup.md) explains what to back up and how to restore it. To upgrade, back up first, run the install script again, then run `fld restart` so the daemon uses the new version. The daemon applies its database migrations when it opens each project. A database that a newer fld opened does not open in an older one, so restore the backup to go back.

`fld gc` removes unreferenced objects, the folders of closed workspaces and old agent session files (`session_days` in `.fold/config.toml`); the daemon also runs it every day.

## Documentation

| Guide | What it covers |
| --- | --- |
| [Install and set up fold](docs/install.md) | Install, update and uninstall, open a project, the daemon service |
| [Use fold](docs/using-fold.md) | Describe the work, goals, the board, the inbox, messages, proposals, requests, checks and cost |
| [How fold works](docs/how-it-works.md) | Plan, build, review, integrate and test; workspaces and worker folders |
| [Change files yourself](docs/your-changes.md) | Record your own edits, ignored files and shared files |
| [Work with Git](docs/git.md) | Git on a project, remotes, push and pull |
| [Use several Claude subscriptions](docs/accounts.md) | Named accounts, native logins, omp roles and account switches |
| [Get notices](docs/notifications.md) | Webhooks, Slack and Discord |
| [Back up and restore](docs/backup.md) | What to back up, a consistent backup, restore and rehearsal |
| [Commands](docs/commands.md) | Every `fld` command |

## Everyday commands

| Command | Use it to |
| --- | --- |
| `fld claude` | Continue your main agent session, or start one if needed. |
| `fld new` | Start a fresh main agent session; a running one writes its hand-off note first. |
| `fld omp` / `fld new omp` | Continue or start the main agent in your own omp window, for a project whose main role runs on omp. |
| `fld web` | Print a one-time link that signs you in to the web interface. |
| `fld pause` / `fld resume` | Stop project workers and keep their sessions, then resume them. |
| `fld goal list` / `fld plan list --pending-only` | See the project's goals and the plans that wait for a decision. |
| `fld record` | Record your own changes in the project folder on main. |
| `fld status` | See your project folder against main, like `git status`. |
| `fld cost` | See what the project's agents cost and the tokens they used. |
| `fld doctor` | Check the installation, daemon, and projects, with suggested fixes. |
| `fld restart` | Restart the daemon after an update; workers continue in their sessions. |

[Commands](docs/commands.md) has the full list.

## Help and contributions

Report bugs and request features through [GitHub Issues](https://github.com/omukkhq/fold/issues). For a bug report, include `fld --version`, your system, the full output of `fld doctor`, and the steps to reproduce it.

The GitHub repository is a read-only mirror. We accept code patches by email; [CONTRIBUTING.md](CONTRIBUTING.md) explains the process and the development setup.

Report security vulnerabilities privately through the process in [SECURITY.md](SECURITY.md).

If fold is useful to you, a star on GitHub helps other developers find it.

## License

fold is licensed under the [GNU Affero General Public License v3.0 or later](LICENSE).
