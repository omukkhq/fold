# Work with Git

fold has its own history, called **main**. With Git enabled, each revision of main also becomes a commit on the branch you have checked out. That branch does not have to be named `main`. Git uses your identity for both author and committer.

## Enable Git

**Git stays enabled for the project.** Choose the instructions that match your starting point.

### Existing repository

1. Commit or stash pending changes and check out the branch you want fold to use.
2. Run `fld init --with-git` at the repository root.
3. Check the output for the agent instructions file. If Git does not track it, review the changes with `fld status` and run `fld record` to include it.

fold keeps your Git history. The commit at `HEAD` becomes fold's starting revision, `r0`. If Git tracks the instructions file, fold commits its new section as `r1`.

### New folder or fold project without Git

Run `fld init --with-git` in the folder. fold creates a Git repository. If Git has no name or email for you, fold asks and saves the answers in this repository's configuration. Use `--git-name` and `--git-email` to supply them in advance.

## Connect a remote

Run `fld remote list` to see your remotes. To add one, replace the example URL with your repository URL:

```bash
fld remote add origin https://example.com/team/shop.git
```

fold uses the branch named by the remote's `HEAD`, or `main` for an empty remote. To choose a branch, append its name after the URL when you add the remote.

## Exchange changes

| Action | One remote | Several remotes |
| --- | --- | --- |
| Send local changes | `fld push` | `fld push origin` |
| Bring in remote changes | `fld pull` | `fld pull origin` |

fold never force-pushes. If incoming changes conflict, fold creates a sync task. Agents resolve and review it through the [usual proposal process](how-it-works.md#from-a-plan-to-a-working-feature).

To disconnect a remote, run `fld remote remove <name>`.
