# Commands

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
| `fld gc` | Delete objects that nothing refers to, prune old automatic checkpoints, remove the folders of closed workspaces and of finished workers that are due, and prune the checkpoints of workspaces closed for longer than `closed_workspace_days` (14 days by default, at least 1). fold removes a workspace's folder as soon as the workspace closes and its agent has no running worker and no open session, or once it has been closed longer than `closed_workspace_days`, so an agent that never stops, such as a lead, does not keep its old review checkouts; an open session that works inside the folder always keeps it. A final checkpoint of the tracked files fold had not recorded comes first; it is a record, not a restore point. A folder that is at the path of a removed workspace again is removed the same way, and fold never deletes across a mount. fold also removes `.fold/workers/<name>` of a task worker or reviewer that stopped longer than `closed_workspace_days` ago and that nothing ties to work: no claim, open session, park, waiting turn, owed resume or owed message. `fld gc` retries a removal that failed. Before the removals it runs the `[cleanup]` of `fold-checks.toml` of each closed workspace that still waits for it, and runs each failed cleanup of Needs you again, in the folder while it is there, else in fold's check folder; a passed run ends the Needs you item. The daemon also runs it every day; `fld gc` needs a running daemon. `fld gc --dry-run` changes nothing; both forms print the counts and one line for each closed workspace not recorded as removed and each such worker folder, with what the run does with it and why, then one line for each cleanup it ran, or on a dry run would run, with its folder, its result and the code and exit code of a failure. |
| `fld web` | Print a one-time link that signs you in to the web interface. It works once, for a few minutes, and starts the daemon when needed. |
| `fld notify` | Send the project's events to webhooks, Slack or Discord: `fld notify list`, `add`, `edit`, `remove`, `test`, `log`, `rotate`, `web-url` and `host-targets`. See [Get notices](notifications.md). |
| `fld token` | Manage the tokens that sign a person in to the web interface from a browser that cannot open a link from `fld web`, such as one on another machine: `fld token create <username>`, `fld token list`, and `fld token revoke`. |
| `fld --help` | See the command reference. |

A project pause stops workers; approved proposals can still integrate.
