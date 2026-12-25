# Install and set up fold

## Install fold

fold uses your installed Claude Code. Before you start, sign in to Claude Code version **2.1.299 or newer**. To use Git with a project, also install Git **2.36 or newer**. See the [Claude Code installation guide](https://code.claude.com/docs/en/overview#get-started).

Install fold on **Linux AMD64 (x86_64)**, **Linux ARM64 (aarch64)**, or **macOS 13 or newer with Apple silicon (ARM64)**. The Linux binaries are static and run on any distribution.

```bash
curl -fsSL https://omukk.dev/fold/install.sh | sh
```

The script installs `fld` into `~/.local/bin`. Run it again to update fold, then run `fld restart` so a running daemon uses the new version. When an update changes fold's skills, each agent that still holds the older skill is told on its next turn to load it again, and the **Agents** screen marks such a worker **older fold** until then. To choose another folder or a specific release, set `FOLD_INSTALL_DIR` or `FOLD_VERSION`, for example `FOLD_VERSION=v0.15.0`.

To uninstall fold, run:

```bash
curl -fsSL https://omukk.dev/fold/install.sh | sh -s -- --uninstall
```

On a terminal, the script asks before it removes each part: `fld` with the daemon's service, fold's entries in your Claude Code configuration, and fold's settings and data. Without a terminal, it removes only `fld` and the service. Each project's `.fold` folder stays. The script looks for `fld` in `~/.local/bin`, then on your `PATH`. If you installed it into another folder, set `FOLD_INSTALL_DIR` for the uninstaller too, for example `curl -fsSL https://omukk.dev/fold/install.sh | FOLD_INSTALL_DIR=/opt/fold/bin sh -s -- --uninstall`.

Check [Releases](https://github.com/omukkhq/fold/releases) for published binaries. You can also [build fold from source](../CONTRIBUTING.md#build-from-source).

The `fld` binary includes the web application.

## What fold uses

One daemon serves all your projects. These are the values of fold 0.15.0 for x86_64 Linux on a 32-core computer, with a copy of a real project that has 20 open proposals and no agent at work:

| Part | Memory |
| --- | --- |
| Daemon with no project | about 45 MiB |
| Daemon with that project open and no requests | about 85 MiB |
| Daemon after 16 screens at a time read the project | 160 to 190 MiB |
| Each `fld mcp`, one for each agent session | about 13 MiB |

Up to about 45 MiB of the daemon's memory is the `fld` file itself, which every fld process on the computer shares. More projects, agents at work and more processor cores add to the daemon's memory: plan some hundreds of MiB for a daemon that runs several busy projects. Claude Code, omp and your project's checks are separate processes and use much more than fold does, and each worker that runs is one more agent session.

The `fld` file takes about 86 MB on disk. Over HTTP, fold sends the web interface and its data compressed when the browser accepts gzip; the main script is then about 230 KB instead of 767 KB.

## Read the daemon's log

Where the log is depends on how the daemon started:

- **As a service on Linux** (`fld setup`): `journalctl --user -u fold.service`.
- **As a service on macOS** (`fld setup`): `~/Library/Logs/fold.log`.
- **In a terminal** (`fld serve`): on its standard error.
- **By another fld command**, such as `fld claude`: there is no log. Run `fld setup` to get one.

Each line is one JSON object. The log names ids and never holds file content, messages or tokens. A request that takes 500 ms or longer is one warning, `slow request`, with its status, its duration, the route and the project; send those lines with a report that fold is slow. `RUST_LOG=warn` in the daemon's environment keeps only warnings and errors.

## Open a project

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
