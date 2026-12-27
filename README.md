<h1 align="center">fold.</h1>

<p align="center"><strong>Run Claude Code and omp agents in parallel. Review and integrate their work in one place.</strong></p>

<p align="center">
  <a href="https://omukk.dev/fold">Website</a> ·
  <a href="https://www.youtube.com/watch?v=EKHyqm3N7Jo">Demo</a> ·
  <a href="#get-started">Get started</a> ·
  <a href="#how-it-works">How it works</a> ·
  <a href="#performance-and-resource-use">Metrics</a> ·
  <a href="docs/">Docs</a> ·
  <a href="https://github.com/omukkhq/fold/releases">Releases</a>
</p>

<p align="center">
  <a href="https://www.youtube.com/watch?v=EKHyqm3N7Jo"><img src="https://img.youtube.com/vi/EKHyqm3N7Jo/hqdefault.jpg" alt="Watch the fold demo" width="640"></a>
</p>

fold is a local-first development platform for people and teams working with coding agents. Describe what you want to build in one conversation. The main agent plans the work, other agents build and review it, and you follow progress in a browser.

One daemon on your machine keeps the task graph, file history, proposals, reviews, and messages together. You can use fold with or without Git. We use it to build and maintain our own projects.

## Why fold

Suppose you want an issue tracker. One worker can build the issue list while another implements the API. A task that connects the two waits for both. You can review the API changes yourself and let reviewers handle the rest.

| With separate agent sessions | With fold |
| --- | --- |
| You split the work and track dependencies. | You review a plan. Workers start when prerequisites are complete and a slot is free. |
| You create a branch or worktree for each session. | Each task gets a separate workspace. |
| You collect diffs, run checks, and merge by hand. | Reviewers inspect proposals. fold runs your checks and returns conflicts to the author. |
| You switch terminals to see who needs help. | The live board shows progress. **Inbox → Needs you** collects questions, permissions, and reviews. |
| You brief each new session on a long project. | A versioned goal keeps the milestones, constraints, and evidence. You choose how much planning to delegate. |

## Get started

Use **Linux** (x86_64 or ARM64) or **macOS 13 or later** (Apple silicon). For the default setup, sign in to [Claude Code](https://code.claude.com/docs/en/overview#get-started) **2.1.299 or later**. Git support requires **Git 2.36 or later**. You can also [configure omp for any role](#use-claude-code-omp-or-both).

### Install fold

```bash
curl -fsSL https://omukk.dev/fold/install.sh | sh
```

The installer puts `fld` in `~/.local/bin`. Make sure that directory is on your `PATH`. The binary includes the web app.

### Choose a project

**New project:** Create the folder and start the main agent.

```bash
fld init my-project
cd my-project
fld claude
```

**Existing Git repository:** Commit or stash pending changes and check out a branch first. Run these commands at the repository root. Setup can commit the agent instructions to that branch.

```bash
fld init --with-git
fld claude
```

### Describe the result you want

Try this prompt:

> Build a small issue tracker with a web interface and an API. I want to create an issue, close it, and see it stay closed after a reload. Include tests. Ask me to review API changes before integration.

Review the proposed tasks and dependencies. Ask for changes or approve the plan to start work.

In a **second terminal**, run this command from the project folder:

```bash
fld web
```

Open the one-time link within a few minutes. The web app runs at `127.0.0.1:7420` by default. Check the board for progress or open **Inbox → Needs you** for decisions.

## How it works

```mermaid
flowchart LR
    Plan[Approved plan] --> API[Build the API]
    Plan --> UI[Build the issue list]
    API --> Review[Review proposals]
    UI --> Review
    Review --> Merge[Integrate approved changes]
    Merge --> Test[Test the user flow]
```

1. **Plan.** The main agent groups tasks into areas and identifies dependencies and review requirements. You can work in a terminal or let the daemon [run the main agent](docs/using-fold.md#run-main-without-a-terminal) and use the web app.
2. **Build.** Area leads start task workers up to your configured limits. Workers edit separate copies under `.fold/ws/` and submit proposals. Each proposal version preserves the exact changes sent for review.
3. **Review.** The review lead inspects proposals or assigns reviewers. Missing work goes back to the author. New work becomes a request. You can comment on individual lines and approve the version you reviewed.
4. **Integrate.** By default, fold integrates approved changes when their prerequisites and the checks in `fold-checks.toml` pass. Your project folder follows **main**, fold's integrated history. With Git enabled, every revision also becomes a commit on your checked-out branch.
5. **Test the feature.** Once the child tasks finish, the main agent runs the whole user flow against a local preview in headless Chromium. It uses Playwright to capture each step. The feature reaches **Done** only after a pass.

The board calculates each task's position from dependencies, claims, proposals, and integrations. Cards move through **Backlog**, **To do**, **In progress**, **Review**, and **Done** without manual updates.

## Goals and milestones

For work that spans several plans, [draft a goal](docs/using-fold.md#draft-a-goal). Describe the outcome, constraints, milestones, and what would prove success. For example, before adding synchronization, require a test that shows an offline edit survives a restart.

**Approving a goal does not start work.** It sets the outcome. You can review each milestone plan yourself or [delegate planning](docs/using-fold.md#delegate-milestone-plans) within specific limits. Those limits cover operations, areas, models, providers, payers, spending, and external resources. Plans within the grant can publish automatically. Anything outside it needs a person. You can grant or withdraw permission later.

The **Goals** screen keeps each version and its evidence. Finishing tasks alone does not verify a criterion. Link a check or flow test to the exact revision, or record your own confirmation. You can [pause, resume, or cancel a goal](docs/commands.md#manage-an-active-goal), adopt existing tasks, and move open tasks between milestones.

## What you decide

- **Plans:** Approve individual plans in your terminal or use **Plan reviews** with a supervised main agent.
- **Code review:** Mark specific tasks for human review. To require it on every new proposal task, set `human_review_all = true` under `[review]` in `.fold/config.toml`.
- **Questions and permissions:** Open **Inbox → Needs you** for pending decisions, paused goals, and stalled workers. Only a person, or the main agent on your instructions, can [reopen completed work](docs/using-fold.md#reopen-a-task).
- **Team size:** Set worker limits under `[workers]`. For small tasks without an area lead, enable **Compact team**. The main agent can assign a worker directly but cannot approve that worker's proposal.
- **Project rules:** Enable **Knowledge** to let agents record observations and propose rules with sources. A proposed rule applies only after you approve it. Both [team settings](docs/using-fold.md#change-team-settings) are off by default.

## Use Claude Code, omp, or both

Claude Code is the default. In **Settings → Agents**, choose a runtime and model for each role. For example, Claude Code can plan the work while omp builds and reviews it. You can also set `runtime = "omp"` and a model from `omp models` under `[roles.<role>]` in `.fold/config.toml`.

- **Supervised roles** require omp **19.8.2 or later**. An omp reviewer can inspect one proposal, fix it in a review checkout, and run focused tests. Choose Claude Code for batch reviews.
- **Your own omp window** requires omp **19.8.9 or later**. With the main role set to omp and supervision off, use `fld omp` to continue or `fld new omp` to start fresh.

See [omp setup and role permissions](docs/accounts.md#omp-roles-on-any-provider) before switching. The Claude Code sandbox does not apply to omp shell commands.

## Accounts and limits

**Settings → Accounts** selects one account per provider. Use the runtime's own login or [register a named account](docs/accounts.md). You can verify a login, drain it to prevent new starts, or disable it immediately. After a switch, check which agents moved, then use **Retry failed** or **Switch back** if necessary.

| When a worker reaches… | What happens next |
| --- | --- |
| A provider usage limit | The worker waits for the reset. You can choose **Switch account** in **Needs you**. |
| A spending limit | Raise the limit, then run `fld worker continue NAME` to keep the session. |
| A full context that prevents another turn | Review the worker's state. Use `fld worker restart NAME` for a fresh session. |

## Cost and efficiency

**Agents → Cost** and `fld cost` show the cost and tokens reported by supervised workers. They exclude your personal `fld claude` or `fld omp` window. Missing prices appear as **unavailable**, not zero. Each turn keeps its original cost owner even if you move the task later.

- `fld cost --goal G-1` shows costs by milestone and phase, verified criteria, and elapsed time.
- `fld cost --context` shows request sizes and cache usage by role. `fld doctor context` shows what each role loads at startup.
- `fld experiment` compares effort levels or cache lifetimes on real tasks for workers or reviewers. Set model and effort under `[roles.<role>]`. The default effort is `medium` when the model supports it.

## Performance and resource use

For **fold 0.15.0**, two benchmark runs used a repository with **10,000 files (200 MB)** on an AMD Ryzen 9 7950X running Ubuntu 22.04. The ranges below show the median from each run, not best and worst individual samples.

| Operation | Median time across the two runs |
| --- | ---: |
| Create a workspace for the full repository | 28.2–34.7 s |
| Scan all workspace files for changes | 0.09–0.13 s |
| Report a file change as a live event | 0.50–0.51 s |
| Integrate a proposal with a three-way merge | 0.29–0.82 s |

Disk speed has the largest effect on workspace creation. See [benchmark setup and results](CONTRIBUTING.md#benchmarks) for the hardware, build, and commands.

In a separate [release memory test](docs/install.md#what-fold-uses) on Linux, the daemon used about **45 MiB** with no project open and **85 MiB** with one idle project and 20 open proposals. After 16 screens read that project concurrently, it used **160–190 MiB**. Agent sessions and project checks run separately and need their own memory.

## Everyday commands

| To… | Run |
| --- | --- |
| Continue or start fresh in Claude Code | `fld claude` or `fld new` |
| Continue or start fresh in omp | `fld omp` or `fld new omp` |
| Get a new browser sign-in link | `fld web` |
| List goals or plans awaiting a decision | `fld goal list` or `fld plan list --pending-only` |
| Pause or resume workers without losing sessions | `fld pause` or `fld resume` (approved work can still integrate) |
| Compare your files with main | `fld status` |
| Record your own edits on main | `fld record` |
| Check worker costs and tokens | `fld cost` |
| Diagnose a setup or project problem | `fld doctor` |
| Restart the daemon after an update | `fld restart` |

## Back up and upgrade

[Back up your data](docs/backup.md) before upgrading. Run the installer again, then `fld restart`. The daemon applies database migrations when it opens each project. To return to an older release after a migration, restore the matching backup.

The daemon runs [cleanup](docs/commands.md#cleanup) daily. Use `fld gc --dry-run` to preview which objects, closed workspaces, and old session files it would remove.

## Documentation

- [Install and set up fold](docs/install.md) · [How fold works](docs/how-it-works.md)
- [Use the board, answer questions, and review proposals](docs/using-fold.md)
- [Edit files yourself](docs/your-changes.md) · [Work with Git remotes](docs/git.md)
- [Choose agent accounts](docs/accounts.md) · [Set up notifications](docs/notifications.md)
- [Back up and restore](docs/backup.md) · [All guides](docs/README.md) · [Command reference](docs/commands.md)

## Help and contributions

Report bugs and request features through [GitHub Issues](https://github.com/omukkhq/fold/issues). For a bug report, include `fld --version`, your system, the full output of `fld doctor`, and the steps to reproduce it.

The GitHub repository is a read-only mirror. We accept code patches by email. [CONTRIBUTING.md](CONTRIBUTING.md) explains the process and development setup.

Report security vulnerabilities privately through the process in [SECURITY.md](SECURITY.md).

If fold is useful to you, a star on GitHub helps other developers find it.

## License

fold is licensed under the [GNU Affero General Public License v3.0 or later](LICENSE).
