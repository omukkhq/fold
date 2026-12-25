# Change files yourself

Edit files in the project folder, not in a worker's workspace. Workers see your tracked changes after you record them on main. If main changes a file you also edited, fold stops updating the folder rather than overwrite your work.

## Record your edits

```bash
fld status
fld record
```

`fld status` shows what fold would record and whether anything prevents your folder from following main. `fld record` puts your edits into one revision. If your changes conflict with an agent's work, open **Inbox → Needs you**. The main agent helps you resolve the conflict.

With [Git enabled](git.md), fold records commits you make yourself immediately.

**Review the file list before confirming.** `fld record` asks first if you empty a tracked file, add at least 10 empty files, or include files a worker changed. `fld record --yes` skips that question.

## Put work aside or recover it

| What you want | Command | Result |
| --- | --- | --- |
| Save unrecorded edits for later | `fld stash` | Your folder can follow main again. |
| See saved changes | `fld stash list` | The newest entry is `stash@{0}`. |
| Bring back the newest entry | `fld unstash` | If conflicts appear, fix the markers and run `fld record`. |
| Restore specific paths from main | `fld restore <path>...` | fold makes a safety stash before replacing the files. |
| Restore the whole folder from main | `fld reset` | fold stashes unrecorded edits and drops any pending change and its merge workspace. |

If you restore every changed file, fold also withdraws the pending change and the main agent abandons its merge workspace.

In **Repository**, look for **Reset folder**, **Drop my change**, or **Restore held files**, depending on what blocks the folder. The confirmation dialog explains what fold will save and discard.

**Drop** (`fld stash drop`) permanently deletes one stash entry. **Clear all** (`fld stash clear`) deletes every entry. Neither action changes the files in your project folder.

## If a worker changed the project folder

When **Needs you** reports **@agent changed files in the project folder while it worked**, inspect the diff before you decide. `fld status` also names the worker. The main agent alerts you, and fold keeps these files separate from your own edits.

| Choose | What happens |
| --- | --- |
| **Put the agent's files aside** | Save them in `stash@{0}` and restore main's files. Use `fld unstash` to recover them. In a terminal, use `fld restore <path>...` to put them aside. |
| **Keep as mine** | Treat the files as your own unrecorded changes. |
| **Record** | Record the folder after the same confirmation as `fld record`. `fld record --yes` accepts and records the changes without asking. |

Each web action asks for confirmation. fold can only identify tool calls since the daemon started. If you edit a file during a worker's tool call, fold can attribute your edit to that worker too.

## Stop tracking a file

`.gitignore` and `.foldignore` apply to files that main does not yet track. For an existing file, add the ignore rule first, then run `fld untrack <path>`. Like `git rm --cached`, this removes the file from tracking but keeps your local copy.

**Older revisions still contain the file.** If you recorded a secret, rotate it.

## Share ignored files with workers

Ignored files such as `.env` stay out of workspaces by default. Check `fld status` or **Repository** to see which paths workers cannot see. Share only files you want every worker and reviewer to read.

For example, to share an ignored design folder:

```bash
fld share design/
fld share --list
```

fold records the path in `.fold/shared`. New workspaces and review checkouts get a symbolic link to the original. Existing ones get it at their next sync. Once linked, everyone sees your latest edits immediately. `fld unshare design/` removes the links at the next sync.

Edit the original in the project folder. The main agent can also update shared text with `change_shared_file`. fold does not report that as a worker edit.

### Protect shared files

**A shared link is not a security boundary.** fold blocks worker edits through the link and shell commands that name it as a write target. It checks command text only. A relative path with `..` can still reach the project folder, and a check command can write through a shared link unchecked.

The Claude Code sandbox does not apply to [omp workers](accounts.md#omp-roles-on-any-provider). Their shell commands run with fold's checks only, without an operating system sandbox.

To restrict Claude Code workers to their own folders, enable the sandbox in `~/.claude/settings.json`. On Linux, install `bubblewrap` and `socat` first. Merge this setting into your existing configuration:

```json
{
  "sandbox": {"enabled": true}
}
```

If **Needs you** reports **@agent changed a shared file while it worked**, open the list to inspect sizes and modification times. Check the files before choosing **Dismiss** or running `fld share --dismiss`.
