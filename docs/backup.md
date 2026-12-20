# Back up and restore fold

Back up fold before you install a new version, and on a schedule that matches how much work you can lose. A backup is only useful after a restore from it has worked, so rehearse the restore in a separate place before you need it.

## What to back up

fold keeps its data in three places. Back up all of them together, from the same moment.

| Place | Default path | What it holds |
| --- | --- | --- |
| The host data folder | `$XDG_DATA_HOME/fold`, by default `~/.local/share/fold` | `registry.db`, the list of projects, people, web tokens and web sessions; `accounts/`, the tokens of the Claude and omp logins that fold manages; and the other host state of the daemon. |
| The host settings folder | `$XDG_CONFIG_HOME/fold`, by default `~/.config/fold` | `daemon.toml`, `routes.toml` and the name fold shows for you. |
| Each project folder | the folder you ran `fld init` in | The project's files and its Git repository, and `.fold/`: the project database `fold.db`, the object store `objects/` that holds every recorded version of every file, `config.toml`, the workspaces in `ws/`, and the files of the workers in `workers/`. |

`registry.db` and each `fold.db` are SQLite databases in WAL mode. A committed change can be in the `-wal` file beside the database and not yet in the database file, so a copy of `fold.db` alone can miss recent work. Copy a database only with one of the two methods below.

The host data folder holds login tokens, web sessions, and the notice targets with their secrets. Protect a backup like the source data: keep it readable by you alone, and encrypt it when it leaves the host. The Claude Code transcripts of the workers are in Claude Code's own folder, by default `~/.claude/projects`. Back it up too if a worker must continue its session after a restore.

## Back up with the daemon stopped

This method copies every file at one moment, so it is the method to use before an upgrade.

1. In each project, run `fld pause`. It stops the project's workers, keeps their sessions and starts none until `fld resume`.
2. Close every main agent session (`fld claude`), and finish or stop your own edits in the project folders.
3. Run `fld restart --stop`. It stops the daemon the same clean way `fld restart` does and starts none; under the service that `fld setup` installed, the daemon stays stopped. Run `fld` to see that no daemon runs.
4. Copy the host data folder, the host settings folder and each project folder, for example with `tar`. Keep every `-wal` and `-shm` file with its database.
5. Run `fld restart` to start the daemon, and `fld resume` in each project.

## Back up while the daemon runs

Use this method when the daemon must keep running. It needs the `sqlite3` command-line program, version 3.27 or newer. `VACUUM INTO` writes a consistent copy of a database, committed WAL content included, while fold keeps writing to it.

1. Copy the `.fold/objects/` folder of each project into the backup.
2. Copy the registry and each project database with `VACUUM INTO`. The target file must not exist.
3. Copy `.fold/objects/` of each project again into the same backup folder, and keep the files of the first copy: `rsync -a` without `--delete` does this.
4. Copy the rest: the host data folder and the host settings folder without `registry.db` and its `-wal` and `-shm` files, and each project folder without `.fold/fold.db`, its `-wal` and `-shm` files and `.fold/objects/`.

For a project in `~/work/shop` and the default host folders, in a shell whose `umask 077` keeps the copies readable by you alone:

```bash
umask 077
mkdir -p /backup/shop/.fold /backup/fold-data
rsync -a ~/work/shop/.fold/objects/ /backup/shop/.fold/objects/
sqlite3 ~/.local/share/fold/registry.db "VACUUM INTO '/backup/fold-data/registry.db'"
sqlite3 ~/work/shop/.fold/fold.db "VACUUM INTO '/backup/shop/.fold/fold.db'"
rsync -a ~/work/shop/.fold/objects/ /backup/shop/.fold/objects/
rsync -a --exclude '/registry.db*' ~/.local/share/fold/ /backup/fold-data/
rsync -a ~/.config/fold/ /backup/fold-config/
rsync -a --exclude '/.fold/fold.db*' --exclude '/.fold/objects/' ~/work/shop/ /backup/shop/
```

fold writes an object before any row refers to it, and it deletes an object that nothing refers to only when the object's file is more than one hour old. So every object that the copied database refers to is in the first or the second copy of `objects/`, if the second copy ends within one hour of the start of the first. If it takes longer, run the method again, or use the method with the daemon stopped. The workspaces and the project folder are copied while workers and people can change them. Their recorded state is in the database and the objects; a file that changed during the copy can differ from the database's record of it.

## Restore

1. Stop the daemon with `fld restart --stop`.
2. Move the current host data folder, host settings folder and project folders aside. Do not delete them until the restore works.
3. Copy the backup to the same paths. A project database must come back with the objects of the same backup.
4. Run `fld restart`. The daemon opens each project, and a newer fld applies its own database migrations on this first open.
5. Run `fld doctor`. Each project must show its database in WAL mode with a clean quick check, its object store, and its Git state.
6. Run `fld gc --dry-run` in each project. It must report 0 missing objects; a missing object is one that a database row refers to and the backup does not hold.
7. Check the board, the newest revisions with `fld log`, and the messages, then run `fld resume` in each project that you paused.

Never open a backup with an older fld than the one that wrote it: fold refuses a database that a newer fld migrated, and the migrations are never undone. Work done after the backup is not in it. Before you restore over live data, note what changed since the backup, such as integrations, messages and decisions, so the people concerned can make those changes again.

## Rehearse a restore

Rehearse where the restored copy cannot reach your live projects: another machine, a container, another user account, or a daemon with its own host folders as below. A daemon that opens a restored copy can push to the project's Git remotes and send notices. Before you start it, remove the remotes from the copy's `.fold/config.toml`, and the `notices/` folder from a restored host data folder. The daemon also resumes every worker that was working or idle when the backup was taken, which starts Claude Code sessions, so rehearse with a backup of paused projects: run `fld pause` in each project before the backup and `fld resume` after it.

To rehearse one project on the same machine, restore its project folder to a new folder and run a separate daemon with its own host folders. Never put the backed-up `registry.db` in the rehearsal's host data folder: its rows name the folders of the live projects, which that daemon would then open. In one terminal, start that daemon in the foreground with `fld serve`; it does not use the service that `fld setup` installed. Stop it with Ctrl-C when the rehearsal ends.

```bash
export XDG_DATA_HOME=/tmp/rehearsal/data XDG_CONFIG_HOME=/tmp/rehearsal/config XDG_RUNTIME_DIR=/tmp/rehearsal/run FOLD_HUMAN=dev
mkdir -p /tmp/rehearsal/run && chmod 700 /tmp/rehearsal/run
fld serve
```

In a second terminal with the same environment:

```bash
cd /tmp/rehearsal/shop && fld init
fld doctor
fld gc --dry-run
```

`fld init` in a folder that already holds a complete `.fold/` registers that project, after it checks that main's revision and every object below it are in the object store. It records no files: it reports that it registered the project with the data its `.fold/` holds, and that main stays at the revision of the copy. A copy of a paused project stays paused, so no worker starts.
