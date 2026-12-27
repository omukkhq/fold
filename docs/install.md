# Install and set up fold

Already installed? [Open a project](#open-a-project), [update fold](#update-fold), or [uninstall fold](#uninstall-fold).

## Install fold

Before you start:

- Use Linux on x86_64 (AMD64) or ARM64 (aarch64), or macOS 13 or later on Apple silicon. The static Linux binaries work across distributions.
- Install [Claude Code](https://code.claude.com/docs/en/overview#get-started) 2.1.299 or later and sign in.
- For Git projects, install Git 2.36 or later.

```bash
curl -fsSL https://omukk.dev/fold/install.sh | sh
fld --version
```

The installer puts `fld` in `~/.local/bin`. If your shell cannot find `fld`, add that folder to your `PATH`. The binary includes the web app.

Set `FOLD_INSTALL_DIR` to choose a different folder or `FOLD_VERSION` to pin a release. Pass these settings to `sh`, for example:

```bash
curl -fsSL https://omukk.dev/fold/install.sh | FOLD_VERSION=v0.15.0 sh
```

You can also download a [release](https://github.com/omukkhq/fold/releases) or [build from source](../CONTRIBUTING.md#build-from-source).

## Open a project

### New project

```bash
fld init my-project
cd my-project
fld claude
```

To use the current folder, run `fld init` without a name, then `fld claude`.

### Existing Git repository

Commit or stash your changes and check out a branch. From the repository root, run:

```bash
fld init --with-git
fld claude
```

fold keeps your history and adds instructions for agents. If Git tracks the instructions file, fold commits that change to the current branch. See [Work with Git](git.md) for details.

### First session

1. Enter the name that fold should display for you. fold remembers it across projects on this device. Set `FOLD_HUMAN` to use a different name.
2. The first time you run `fld claude` or `fld setup`, review the prompt to add the fold connection and hooks to your Claude Code user configuration.
3. [Describe the work](using-fold.md#describe-the-work) in the main agent session. Run `fld web` in another terminal and open the sign-in link to follow progress.

To return later, run `fld claude` in the project folder. Use `fld new` for a fresh conversation. If you [configure the main role for omp](accounts.md#omp-roles-on-any-provider), use `fld omp` or `fld new omp` instead.

## Start the daemon at login

The daemon is the background process that manages projects and serves the web app. `fld claude` starts it when needed. To start it at login, run `fld setup` once. This installs a systemd user service on Linux or a launchd agent on macOS.

Run `fld` without arguments to see the daemon's status, version, web address, and current project. For suggested fixes, run `fld doctor`.

## What fold uses

One daemon serves all your projects. These measurements are for fold 0.15.0 on a 32-core x86_64 Linux machine. The project had 20 open proposals and no active agents.

| Process and workload | Memory |
| --- | ---: |
| Daemon with no project | About 45 MiB |
| Daemon with the project open and no requests | About 85 MiB |
| Daemon after 16 screens read the project concurrently | 160–190 MiB |
| Each `fld mcp` process, one per agent session | About 13 MiB |

Up to 45 MiB comes from the binary itself, which `fld` processes share. Allow a few hundred MiB for the daemon with several busy projects. More cores and active agents can increase memory use. Budget separately for each Claude Code or omp session and your checks. These processes can use much more memory than fold.

The binary takes about 86 MB on disk. When the browser accepts gzip, fold compresses the web app and API responses. The main script transfers about 230 KB rather than 767 KB.

## Read the daemon's log

| How you started the daemon | Where to look |
| --- | --- |
| `fld setup` on Linux | Run `journalctl --user -u fold.service`. |
| `fld setup` on macOS | Open `~/Library/Logs/fold.log`. |
| `fld serve` | Check standard error in that terminal. |
| Another command, such as `fld claude` | There is no saved log. Use `fld setup` to enable service logging. |

Each line is a JSON object. The log identifies items by ID and excludes file contents, messages, and tokens. For performance reports, include the `slow request` warnings. These record the status, duration, route, and project for requests that take at least 500 ms. Set `RUST_LOG=warn` in the daemon's environment for warnings and errors only.

## Remove or reopen a project

On **Projects**, choose **Remove** when no workers are running in that project. fold keeps the files and project data in the project folder, but deletes the project's [notification targets](notifications.md).

Search by name, slug, or folder to find removed projects and choose **Add back**. You can also run `fld claude`, `fld new`, or `fld init` in the project folder.

## Update fold

[Back up your data](backup.md) first. Run the installer again, then restart the daemon to use the new binary:

```bash
curl -fsSL https://omukk.dev/fold/install.sh | sh
fld restart
```

If you installed into a custom folder, use the same `FOLD_INSTALL_DIR`. When an update changes a skill, fold asks affected agents to reload it on their next turn. **Agents** shows **older fold** until they do.

## What setup changes in your project

`fld init` adds a section to the agent instructions and installs the `fold` skill and one skill per role. The main agent reads skills in the project folder. Workers read copies in their own start folders. `fld claude` and the daemon refresh files that differ from the installed skills. Use `fld init --refresh` to update the instructions section too.

By default, `.fold/exclude` keeps these paths out of main and Git:

- `.claude/skills/fold/` and role folders such as `.claude/skills/fold-main/`
- `.claude/settings.local.json`, your personal settings

Normal tracking rules apply to the rest of `.claude/`, including `settings.json` and your own skills, agents, and commands. fold restores its exclusion lines at startup. To override one, add a line such as `!/.claude/skills/fold/` to `.foldignore`.

### If Git already tracks these files

At startup, the daemon removes tracked fold skills from main in one revision, **Stop tracking fold's skill files**. It leaves your local files in place. With Git sync, this creates one commit. When teammates pull it, Git removes their copies until fold writes them again.

If local changes prevent the revision, fold tries again at a later startup. `fld status` shows how to use `fld untrack` yourself. An already tracked `.claude/settings.local.json` stays tracked until you [untrack it](your-changes.md#stop-tracking-a-file).

## Uninstall fold

[Back up your data](backup.md) before removing settings or host data. The uninstaller leaves each project's `.fold/` folder in place.

```bash
curl -fsSL https://omukk.dev/fold/install.sh | sh -s -- --uninstall
```

In a terminal, the script asks separately about the binary and service, Claude Code configuration entries, and fold settings and data. Without a terminal, it removes only the binary and service.

The script looks in `~/.local/bin` and then on `PATH`. For a custom install, specify the folder again:

```bash
curl -fsSL https://omukk.dev/fold/install.sh | FOLD_INSTALL_DIR=/opt/fold/bin sh -s -- --uninstall
```
