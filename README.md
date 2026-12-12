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

fold is a local-first development platform for individual developers and teams working with AI coding agents. Describe what you want in Claude Code, approve a plan, and let agents build and review the work in parallel. Follow progress, review changes, and make decisions from a live web interface.

We use fold to build and maintain our own projects.

## Why fold

- **Build in parallel.** Agents work in separate task workspaces. Task dependencies keep related work in order, and worker limits let you control concurrency.
- **Review the work as it happens.** Reviewer agents inspect and test each proposal, and you review diffs with inline comments where you want a say. Each approval belongs to the version reviewed.
- **Bring approved changes together.** fold integrates ready proposals in dependency order and runs your checks. Changes that conflict return to their author for resolution.
- **Keep decisions with people.** Approve the plan before work starts, require human review where needed, and answer the agents' questions and permission requests in one **Inbox**.

fold also tests each feature's whole user flow on a local preview before the feature counts as done, shows the live state and cost of every agent, and keeps the project history on your machine, connected to your Git repository and remotes.

## fold compared with Claude Code sessions run by hand

| | Several Claude Code sessions by hand | fold |
| --- | --- | --- |
| Plan | You split the work and track what depends on what | The main agent turns your goal into tasks with dependencies, and you approve the plan |
| Isolation | You set up a branch or worktree for each session | Each task gets its own workspace |
| Review | You read every diff yourself | Reviewer agents inspect and test each proposal; you review where you choose |
| Merge | You merge and resolve conflicts | fold integrates approved work in dependency order with your checks; conflicts go back to their author |
| Progress | You switch between terminals | One live board, inbox and cost view in the browser |
| Questions | Each session waits in its own terminal | Every question and permission request waits in **Needs you** |

## Get started

fold runs on **Linux (x86_64 or ARM64)** and **macOS 13 or newer on Apple silicon**. It uses your installed [Claude Code](https://code.claude.com/docs/en/overview#get-started), version **2.1.299 or newer**, signed in. To use Git with a project, also install Git **2.36 or newer**.

```bash
curl -fsSL https://omukk.dev/fold/install.sh | sh   # installs fld into ~/.local/bin

fld init my-project                                 # or `fld init --with-git` at the root of an existing repository
cd my-project
fld claude                                          # opens your main agent session
```

Then tell the main agent what to build, for example:

> Build a small issue tracker with a web interface and an API. Include tests, plan independent tasks in parallel, and require my review before integration.

The main agent presents a plan for your approval, then starts the agents that build and review it. Run `fld web` and open the link it prints to follow the project in your browser at **127.0.0.1:7420**.

[Install and set up fold](docs/install.md) covers updates, uninstalling, existing repositories and the daemon service.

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
3. **Review.** Reviewer agents inspect and test the proposals. Work that a task still misses goes back to its author, and product questions come to you. Tasks marked for human review also need your approval.
4. **Integrate.** fold integrates approved proposals when their prerequisites are complete, with the checks in the project's `fold-checks.toml`. When Git is on, each integration also creates a Git commit.
5. **Test.** When every task of a feature is Done, the main agent tests the whole user flow on a local preview, and the feature goes Done only after a pass.

[How fold works](docs/how-it-works.md) has the details.

## Documentation

| Guide | What it covers |
| --- | --- |
| [Install and set up fold](docs/install.md) | Install, update and uninstall, open a project, the daemon service |
| [Use fold](docs/using-fold.md) | Describe the work, the board, the inbox, messages, proposals, requests, checks and cost |
| [How fold works](docs/how-it-works.md) | Plan, build, review, integrate and test; workspaces and worker folders |
| [Change files yourself](docs/your-changes.md) | Record your own edits, ignored files and shared files |
| [Work with Git](docs/git.md) | Git on a project, remotes, push and pull |
| [Use several Claude subscriptions](docs/accounts.md) | Run projects on other Claude accounts |
| [Get notices](docs/notifications.md) | Webhooks, Slack and Discord |
| [Commands](docs/commands.md) | Every `fld` command |

## Everyday commands

| Command | Use it to |
| --- | --- |
| `fld claude` | Continue your main agent session, or start one if needed. |
| `fld web` | Print a one-time link that signs you in to the web interface. |
| `fld pause` / `fld resume` | Stop project workers and keep their sessions, then resume them. |
| `fld record` | Record your own changes in the project folder on main. |
| `fld status` | See your project folder against main, like `git status`. |
| `fld cost` | See what the project's agents cost and the tokens they used. |
| `fld doctor` | Check the installation, daemon, and projects, with suggested fixes. |

[Commands](docs/commands.md) has the full list.

## Help and contributions

Report bugs and request features through [GitHub Issues](https://github.com/omukkhq/fold/issues). For a bug report, include `fld --version`, your system, the full output of `fld doctor`, and the steps to reproduce it.

The GitHub repository is a read-only mirror. We accept code patches by email; [CONTRIBUTING.md](CONTRIBUTING.md) explains the process and the development setup.

Report security vulnerabilities privately through the process in [SECURITY.md](SECURITY.md).

If fold is useful to you, a star on GitHub helps other developers find it.

## License

fold is licensed under the [GNU Affero General Public License v3.0 or later](LICENSE).
