# Work with Git

`fld init --with-git` turns Git on for a project, and Git stays on after that:

- In a Git repository, the commit at `HEAD` becomes the genesis, and the repository keeps its history. init adds fold's section to the instructions file and records that change as `r1`, a commit on the checked-out branch. When Git does not track the instructions file, init does not record it: init names the file, and `fld record` records it.
- In a fold project or a new folder, fold creates the repository. If your Git configuration has no name and email, fold asks for them and keeps them in the repository's own configuration. `--git-name` and `--git-email` give them without the question.

When Git is on, every revision of main becomes a commit on the checked-out branch, with your Git identity as author and committer. Use fold's commands to connect a remote and exchange changes:

```bash
fld remote add origin <repository-url> [<branch>]
fld push
fld pull
```

Without a branch, fold uses the branch that the remote's `HEAD` names, or `main` when the remote is empty. A project that has no Git yet needs `fld init --with-git` first. When a project has more than one remote, give its name: `fld push <name>` or `fld pull <name>`. `fld remote list` shows the remotes, and `fld remote remove <name>` deletes one.

fold pushes without force. If incoming changes conflict, fold creates a sync task to resolve them through its task and review workflow.
