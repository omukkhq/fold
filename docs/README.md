# fold documentation

New to fold? [Start your first project](../README.md#get-started). To return to a project, run `fld claude` or `fld omp` for your configured main agent. Run `fld web` to open the project in your browser.

## Set up a project

- [Install and set up fold](install.md) — start from an empty folder or an existing repository, run the daemon at login, update, or uninstall.
- [How fold works](how-it-works.md) — follow a change from an approved plan to a tested feature. See where agents work and what they can access.
- [Choose accounts for your agents](accounts.md) — add separate logins, [run any role on omp](accounts.md#omp-roles-on-any-provider), or switch runtimes.
- [Get notifications](notifications.md) — send project events to Slack, Discord, or a webhook.

## Work with agents

| I want to… | Start here |
| --- | --- |
| Describe a feature and agree on the result | [Describe the work](using-fold.md#describe-the-work) · [Draft a goal](using-fold.md#draft-a-goal) |
| Set limits for longer work | [Delegate milestone plans](using-fold.md#delegate-milestone-plans) · [Manage a goal from the terminal](commands.md#manage-an-active-goal) |
| Find out why work stopped | [Read the board](using-fold.md#read-the-board) · [Check a worker](using-fold.md#check-a-worker) |
| Respond to an agent | [Answer questions](using-fold.md#answer-questions) |
| Decide whether to accept a change | [Review a proposal](using-fold.md#review-a-proposal) · [Inspect check runs](using-fold.md#inspect-check-runs) |
| Test a feature or report a defect | [Test a feature](using-fold.md#test-a-feature) · [Reopen a task](using-fold.md#reopen-a-task) |
| See how much the agents used | [Check costs](using-fold.md#check-costs) |

## Manage files and history

- [Change files yourself](your-changes.md) — record edits, recover stashed work, and share ignored files with workers.
- [Work with Git](git.md) — connect a remote, push changes, and handle conflicts on pull.
- [Back up and restore](backup.md) — protect project history, accounts, and settings. Rehearse a restore without touching live projects.

## Reference and diagnostics

[Command reference](commands.md) groups `fld` commands by task. For installation or project problems, start with `fld doctor`.

For contributors: [Check Claude Code cost reporting](claude-probe.md) or [test an omp installation offline](omp-probe.md). The Claude Code probe and the live omp exercise use paid accounts.
