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

Tell one Claude Code session what you want to build. fold gives each task its own workspace, tracks which tasks depend on others, and brings approved changes back into your project. You can follow the work in a browser without switching between terminals.

For example, one agent can build an issue list while another adds an API. If the list needs the API before it can work, the plan records that dependency. Reviewers check the changes, and you decide which proposals also need your approval.

fold keeps project history on your machine. You can use it with or without Git. We use fold to build and maintain our own projects.

## Get started

You need **Linux** (x86_64 or ARM64) or **macOS 13 or later** (Apple silicon). Install [Claude Code](https://code.claude.com/docs/en/overview#get-started) **2.1.299 or later** and sign in. Git support requires **Git 2.36 or later**.

### Install fold

```bash
curl -fsSL https://omukk.dev/fold/install.sh | sh
```

The installer puts `fld` in `~/.local/bin`. Make sure that directory is on your `PATH`.

### Choose a project

**New project:** Create a folder and start the main agent.

```bash
fld init my-project
cd my-project
fld claude
```

**Existing Git repository:** Commit or stash pending changes and check out a branch first. Run these commands at the repository root. Setup can add a commit to that branch.

```bash
fld init --with-git
fld claude
```

### Give the main agent a task

Try this prompt:

> Build a small issue tracker with a web interface and an API. I want to create an issue, close it, and see it stay closed after a reload. Include tests and ask me to review each proposal before integration.

Read the plan. Ask for changes or approve it to start work.

In a **second terminal**, run this command from the project folder:

```bash
fld web
```

Open the one-time link it prints. The board shows progress. Open **Inbox → Needs you** for questions, permissions, and reviews. **Agents → Cost** shows usage for the workers that fold runs.

For updates, startup at login, or help with setup, see [Install and set up fold](docs/install.md).

## How it works

1. **Plan.** The main agent breaks your goal into tasks. You approve the scope, dependencies, and review requirements.
2. **Build.** Workers take independent tasks in parallel, up to your worker limit. Each worker submits a proposal: a set of changes for review.
3. **Review.** Reviewers inspect proposals and send missing work back to the author. You can comment on specific lines and approve the versions you reviewed.
4. **Integrate.** When prerequisites and checks pass, fold merges approved changes into **main**, the project's integrated history. Conflicts go back to the author. With Git enabled, each revision becomes a commit.
5. **Test the feature.** After the tasks finish, the main agent tests the whole user flow on a local preview. The feature reaches **Done** only after the test passes.

[How fold works](docs/how-it-works.md) explains review batches, project checks, and workspace isolation.

## Everyday commands

| To… | Run |
| --- | --- |
| Continue your main session | `fld claude` |
| Get a new browser sign-in link | `fld web` |
| Stop workers without losing their sessions | `fld pause` (approved work can still integrate) |
| Resume paused workers | `fld resume` |
| See how your files differ from main | `fld status` |
| Record your own edits on main | `fld record` |
| Check worker costs and token usage | `fld cost` |
| Diagnose a setup or project problem | `fld doctor` |

## Documentation

- [Use the board, answer questions, and review proposals](docs/using-fold.md)
- [Edit files yourself](docs/your-changes.md) or [work with Git remotes](docs/git.md)
- [Choose agent accounts](docs/accounts.md) or [set up notifications](docs/notifications.md)
- [Back up and restore a project](docs/backup.md)
- [Browse all guides](docs/README.md) or [look up a command](docs/commands.md)

## Help and contributions

Report bugs and request features through [GitHub Issues](https://github.com/omukkhq/fold/issues). For a bug report, include `fld --version`, your system, the full output of `fld doctor`, and the steps to reproduce it.

The GitHub repository is a read-only mirror. We accept code patches by email; [CONTRIBUTING.md](CONTRIBUTING.md) explains the process and the development setup.

Report security vulnerabilities privately through the process in [SECURITY.md](SECURITY.md).

If fold is useful to you, a star on GitHub helps other developers find it.

## License

fold is licensed under the [GNU Affero General Public License v3.0 or later](LICENSE).
