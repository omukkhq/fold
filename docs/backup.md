# Back up and restore fold

Before an upgrade, [stop the daemon and copy the files](#back-up-with-the-daemon-stopped). If the daemon must stay online, use the [live backup procedure](#back-up-while-the-daemon-runs). Schedule backups according to how much work you can afford to lose.

[Rehearse a restore](#rehearse-a-restore) before you need it. A Git remote alone cannot restore your tasks, messages, accounts, or workspaces.

## What to back up

Keep these three locations together as one backup set:

| Location | Default path | Contents |
| --- | --- | --- |
| Host data | `$XDG_DATA_HOME/fold` or `~/.local/share/fold` | `registry.db` with projects, people, web tokens, and sessions; `accounts/` with managed Claude and omp credentials; notification targets and secrets. |
| Host settings | `$XDG_CONFIG_HOME/fold` or `~/.config/fold` | `daemon.toml`, `routes.toml`, and your display name. |
| Each project | The folder where you ran `fld init` | Your files, Git repository, and `.fold/`, including `fold.db`, `objects/`, `config.toml`, `ws/`, and `workers/`. |

If workers must continue existing Claude Code sessions after a restore, include Claude Code's transcript folder too. The default is `~/.claude/projects`.

**Keep backups private.** Restrict access to your own account and encrypt backups before moving them off the host.

**Do not copy a database file by itself.** SQLite can keep committed changes in the adjacent `-wal` file. Copying `fold.db` or `registry.db` alone can lose recent work.

## Back up with the daemon stopped

Use this method for a consistent copy of the databases, project files, and workspaces at the same point in time.

1. Run `fld pause` in each project. This stops workers and keeps their sessions. Approved proposals can still integrate until you stop the daemon.
2. Close all main agent sessions and stop editing project files.
3. Run `fld restart --stop`, then run `fld` to confirm the daemon stopped. The service installed by `fld setup` will leave it stopped.
4. Copy the host data, host settings, and every project folder. Include hidden files and keep any `-wal` and `-shm` files with their databases. Use an archive tool such as `tar` that preserves permissions and links.
5. After the copy succeeds, run `fld restart`. Run `fld resume` in each project you paused for the backup.

## Back up while the daemon runs

Use SQLite 3.27 or later and `rsync`. `VACUUM INTO` creates a consistent copy of **one database**, including committed WAL changes. It does not freeze the entire host. A file someone edits during the backup may differ from its recorded version.

**Use a new, private destination.** The database targets must not exist. Complete both object copies within one hour of starting the first. If a step fails or the copies take longer, start again with a fresh destination or stop the daemon.

1. Copy `.fold/objects/` for every project.
2. Use `VACUUM INTO` for the registry and each project database.
3. Copy each object store again into the same destination. Keep the first copy's files. Do not use `--delete`.
4. Copy the remaining files, excluding the databases, their sidecar files, and the object stores you already copied.

### Example: one project

This example uses `~/work/shop`, the default host folders, and a new private directory at `~/shop-backup`. Adjust the paths for your project. The subshell stops on the first error, including an existing destination.

```bash
(
  set -e
  umask 077
  mkdir "$HOME/shop-backup"
  cd "$HOME/shop-backup"
  mkdir -p shop/.fold fold-data

  rsync -a ~/work/shop/.fold/objects/ shop/.fold/objects/
  sqlite3 ~/.local/share/fold/registry.db "VACUUM INTO 'fold-data/registry.db'"
  sqlite3 ~/work/shop/.fold/fold.db "VACUUM INTO 'shop/.fold/fold.db'"
  rsync -a ~/work/shop/.fold/objects/ shop/.fold/objects/

  rsync -a --exclude '/registry.db*' ~/.local/share/fold/ fold-data/
  rsync -a ~/.config/fold/ fold-config/
  rsync -a --exclude '/.fold/fold.db*' --exclude '/.fold/objects/' ~/work/shop/ shop/
)
```

**Why copy objects twice?** fold writes an object before a database row refers to it. It deletes unreferenced objects only after their files are more than an hour old. The second copy picks up objects created during the first pass. Keeping both passes protects objects referenced by the copied database.

## Restore

**Use the same `fld` version that made the backup or a newer one.** A newer version can migrate databases on first open. Migrations are irreversible, and an older version refuses a database from a newer one.

Before replacing live data, list integrations, messages, and decisions made since the backup. The restored copy will not contain them. If you only want to test the backup, [rehearse separately](#rehearse-a-restore).

1. Close main sessions, stop editing, and run `fld restart --stop`.
2. Move the current host data, settings, and project folders aside. Keep them until you verify the restore.
3. Copy the backup to the original paths. Always pair each project database with `objects/` from the same backup.
4. Run `fld restart` to open the restored projects.
5. Run `fld doctor`. Check each database for WAL mode and a clean quick check. Inspect the object store and Git status.
6. Run `fld gc --dry-run` in each project. **Stop if it reports any missing objects.** A missing object means the database refers to data that the store does not contain.
7. Check the board, messages, and latest revisions in `fld log`. When the results match your backup, run `fld resume` in each project you paused.

## Rehearse a restore

Use another machine, a container, a separate user account, or an isolated daemon. A restored daemon can push to Git remotes, send notifications, and restart workers that were active or idle at backup time.

Before you start the rehearsal:

- Use a backup of paused projects. Pause them before taking the backup and resume the live projects afterward.
- Remove remote settings from the **copy's** `.fold/config.toml`. If you restored host data, remove `notices/` from that copy only.
- **Never copy the live `registry.db` into a same-host rehearsal.** Its paths point to your live projects.

### Rehearse one project on the same machine

Restore the project into a new private directory, for example `~/fold-rehearsal/shop`. Keep the rehearsal's host data and settings empty. Use a different port from the live daemon.

**In both terminals**, set the same environment. Use new terminals so the settings do not affect your usual shell.

```bash
export XDG_DATA_HOME="$HOME/fold-rehearsal/data"
export XDG_CONFIG_HOME="$HOME/fold-rehearsal/config"
export XDG_RUNTIME_DIR="$HOME/fold-rehearsal/run"
export FOLD_HUMAN=dev
```

**Terminal 1:** Start a foreground daemon, separate from the login service.

```bash
mkdir -p "$XDG_RUNTIME_DIR" && chmod 700 "$XDG_RUNTIME_DIR"
fld serve --listen 127.0.0.1:7421
```

**Terminal 2:** Register the restored copy and inspect it.

```bash
cd "$HOME/fold-rehearsal/shop" && fld init
fld doctor
fld gc --dry-run
```

With a complete `.fold/`, `fld init` checks main's revision and its objects before registering the project. It reports that it used the existing data. It records no files and leaves main at the restored revision. A paused copy stays paused. Check for a clean database and zero missing objects, then stop the rehearsal daemon with Ctrl+C in terminal 1.
