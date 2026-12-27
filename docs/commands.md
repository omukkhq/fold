# Commands

Run project commands from the project folder. Use `fld --help` for the full list or add `--help` to a command, for example `fld record --help`. Replace names such as `NAME` and IDs such as `G-1` with your own values. Square brackets indicate optional arguments.

- [Start a project or session](#start-a-project-or-session) · [Daemon and sign-in](#daemon-and-sign-in)
- [Files and history](#files-and-history) · [Stash and recovery](#stash-and-recovery) · [Git remotes](#git-remotes)
- [Workers and settings](#workers-and-settings) · [Accounts](#accounts) · [Cost and token usage](#cost-and-token-usage)
- [Diagnostics](#diagnostics) · [Cleanup](#cleanup) · [Preview host routes](#preview-host-routes)
- [Goals](#goal-drafts) · [Evidence](#goal-evidence) · [Plans](#plan-decisions)

## Start a project or session

| Command | What it does |
| --- | --- |
| `fld init [DIR]` | Create a project in the named folder or the current one. See [setup](install.md#open-a-project). |
| `fld init --with-git` | Enable Git. In an existing repository this can add a commit to the current branch. |
| `fld claude` | Continue the main session where you last sent a prompt, including one opened with `/resume`. Start a session if needed. |
| `fld new` | Start a fresh main session. fold gives a running session up to 60 seconds to write a handoff note. |
| `fld omp` | Continue the main agent in your own omp window or start a session. The current main session writes a handoff note before takeover. Requires [main configured for omp](accounts.md#omp-roles-on-any-provider) and omp 19.8.9 or later. |
| `fld new omp` | Start a fresh main session in omp. |
| `fld web` | Start the daemon if needed and print a one-time browser sign-in link. It expires in a few minutes. |
| `fld pause` | Stop project workers and keep their sessions. **Approved changes can still integrate.** |
| `fld resume` | Resume the workers that the project pause stopped. |

## Daemon and sign-in

| Command | What it does |
| --- | --- |
| `fld` | Show the version, daemon status and address, service, and current project. For file changes, use `fld status`. |
| `fld setup` | Start the daemon at login. |
| `fld serve` | Run the daemon in the foreground. |
| `fld mcp` | Connect an agent session to the daemon over standard input and output. Start the daemon if needed. |
| `fld restart` | Start or restart the daemon, for example after an update. Workers continue in their sessions. |
| `fld restart --stop` | Stop the daemon and workers for a [backup](backup.md). Sessions remain available. The login service leaves the daemon stopped until `fld restart`. |
| `fld token create USERNAME` | Create a web sign-in token for a browser that cannot open a local `fld web` link. Use `fld token list` and `fld token revoke` to manage tokens. |
| `fld notify list` | List [notification targets](notifications.md). Use `add`, `edit`, `remove`, `test`, `log`, `rotate`, `web-url`, or `host-targets` to manage them. |
| `fld subscribe` | Subscribe an email address to fold release news. |

## Files and history

| Command | What it does |
| --- | --- |
| `fld status` | Compare the folder with main without changing files. See pending edits, worker changes, conflicts, ignored tracked files, the stash, and next steps. Use `--json` for the daemon response. |
| `fld record --dry-run` | Preview the change before recording it. |
| `fld record` | Record your edits in one revision. Check the file list before confirming, especially new files, emptied files, or worker changes. `--yes` skips confirmation. |
| `fld untrack PATH...` | Remove files from tracking, not from disk. A folder includes all tracked files below it. Add an ignore rule first. Earlier revisions keep the files. |
| `fld exclude PATH...` | Add local paths or patterns to `.fold/exclude`. Use `--list` to see the rules or `--remove` to remove one. |
| `fld share PATH...` | Give workspaces links to [ignored files](your-changes.md#share-ignored-files-with-workers). `--list` shows shared paths and ignored paths workers cannot see. |
| `fld unshare PATH...` | Remove links at each workspace's next sync. |
| `fld log` | List revisions newest first, with IDs, titles, origin, local time, and Git commits. Use `-n 50` for more revisions or `--oneline` for a shorter view. |

## Stash and recovery

`fld stash list` shows entries newest first. `stash@{0}` is the newest.

| Command | What happens to your changes |
| --- | --- |
| `fld stash` | Save unrecorded edits so your folder can follow main. |
| `fld unstash` | Bring back the newest entry. Resolve any conflict markers and run `fld record`. |
| `fld restore PATH...` | Make a safety stash, then restore selected paths from main. Restoring all changed paths also withdraws a pending change and abandons its merge workspace. |
| `fld reset` | Make a safety stash, restore the whole folder from main, and drop a pending change and its merge workspace. |

If an unstash stops partway through, the next `fld stash`, `fld unstash`, or `fld record` finishes it first. After a reset or restore, use `fld unstash` to recover the edits.

**Dropping a stash is permanent.** `fld stash drop [stash@{n}]` deletes one entry, the newest by default. `fld stash clear` deletes them all. Neither command edits project files. Both ask first, as do reset and restore. Use `--yes` only if you intend to skip confirmation.

## Git remotes

Enable [Git](git.md) first. When you have more than one remote, specify its name on push and pull.

| Command | What it does |
| --- | --- |
| `fld remote list` | Show configured remotes. |
| `fld remote add NAME URL [BRANCH]` | Connect a remote. The default is the remote's `HEAD` branch or `main` for an empty remote. |
| `fld push [NAME]` | Push without force. |
| `fld pull [NAME]` | Bring in remote commits. A conflict creates a sync task. |
| `fld remote remove NAME` | Disconnect the remote. |
| `fld git branch NAME` | Rename the local branch that receives fold commits. |

## Workers and settings

| Command | What it does |
| --- | --- |
| `fld worker restart NAME` | Start a fresh session for a worker. It keeps its name, claims, and workers. |
| `fld worker continue NAME` | After raising a spend limit, resume the stopped worker in its existing session. Its first turn includes waiting messages. |
| `fld checks cancel --help` | See how to stop one run, a task's runs with `--task`, or all project runs with `--all`. |
| `fld team-mode` | Show who can start task workers. Choose `compact` or `standard` to [change team settings](using-fold.md#change-team-settings). |
| `fld knowledge` | Show whether agents can search and record knowledge. Append `on` or `off` to change it. |
| `fld area show [NAME]` | Show leads, models, MCP servers, and the start of each area's instructions. Use `--json` for the daemon response. Agents use `list_workers`. |
| `fld experiment --help` | Compare two effort levels or cache lifetimes on real tasks for task workers or reviewers. Use `fld experiment show` for results and `fld experiment decide` to record a decision. |

To change an area, run `fld area set NAME --model M --mcp a,b` with the options you need. Use `--clear-model` or `--clear-mcp` to inherit the role setting again. Workers pick up changes on their next start, restart, or resume.

Only a person can run `fld area set`, not a worker or a check. While an active goal has open tasks in an area, adding a server or choosing an omp provider outside the goal's delegation requires a person.

## Accounts

See [Choose accounts](accounts.md) for the difference between a project selection and a worker's current login.

| Command | What it does |
| --- | --- |
| `fld account preview` | Inspect project selections and role models without signing in. Add `--plan routes.toml` to [preview host routes](#preview-host-routes) or `--json` for a report. |
| `fld account login NAME` | Register a [separate Claude Code login on Linux](accounts.md#separate-native-logins-on-linux) without a model turn. |
| `fld account login NAME --provider PROVIDER --runtime omp` | Sign in to a new [omp profile](accounts.md#omp-roles-on-any-provider). |
| `fld account verify NAME` | [Check a login](accounts.md#verify-or-suspend-a-login). A Claude Code check uses a paid turn. Use `drain`, `disable`, or `enable` to control availability. |
| `fld account link NAME --provider PROVIDER --profile PROFILE` | Register an existing omp profile. An Anthropic account can have both Claude Code and omp logins. |
| `fld account list` | List accounts and the projects that use them. |
| `fld account use NAME` | Select an account for this project. Use `default` for the runtime's own login. Without `--provider`, this changes Anthropic. |
| `fld account add NAME` / `fld account update NAME` | Add or replace a [setup token](accounts.md#named-setup-tokens). Validation can use paid inference. |
| `fld account remove NAME` | Unlink an account. Add `--runtime claude` or `--runtime omp` to remove only that login. |

## Cost and token usage

`fld cost` shows supervised worker costs and tokens for today, the last seven days, and all time, with breakdowns by role, area, and top tasks. A missing cost is **unavailable**, not zero. `--json` prints the daemon response.

| Option | What it shows |
| --- | --- |
| `--since` / `--task` | A time range or one task |
| `--by model` | The model requested at launch and the model reported by each turn |
| `--advisors` or `--by advisor` | Historical advisor calls. fold does not assign advisors to workers or record new advisor calls. |
| `--goal` | Goal costs, verified criteria, and time from the first turn to achievement or the latest turn |
| `--projects` | Costs for all projects you can read on this host |
| `--context` | First-request context by role, plus the median, 90th percentile, and peak of each turn's largest request. Includes cache reads and writes, split by cache lifetime when available. |

## Diagnostics

- `fld doctor` checks installation, daemon, projects, and worker sign-in. It lists problems and suggested fixes at the end.
- `fld doctor context` estimates the tokens each supervised role loads at startup. It shows the prompt, skill, immediate and deferred tools, model, effort, and cache settings.
- `fld transcript AGENT` prints the path to the current Claude Code transcript. Add `--tail N` for the last N lines.
- `fld conflicts` reports conflicts across the latest 500 proposals and shows active tasks that touch the same paths. It compares conflicted integrations with non-conflicting edits by file, identifies versions that only brought reviewed work onto newer main, and reports median time from claim to integration. It changes nothing and never blocks work.

## Cleanup

**Preview removals with `fld gc --dry-run`.** It changes nothing. `fld gc` requires a running daemon and retries failed removals. The daemon also runs cleanup daily.

Both forms report counts and explain what happens to each eligible workspace, worker folder, and set of session files. The report lists cleanup commands, folders, results, and failure codes. A dry run shows what would run.

### What fold removes

- **Objects and checkpoints:** Unreferenced objects, old automatic checkpoints, and checkpoints for workspaces closed longer than `closed_workspace_days` (default 14, minimum 1).
- **Closed workspace folders:** As soon as their agent has no running worker or open session, or after `closed_workspace_days`. A session working inside a folder always protects it. fold never deletes across a mount.
- **Worker folders:** `.fold/workers/<name>` for task workers and reviewers stopped longer than `closed_workspace_days` with no claim, open session, parked work, waiting turn, pending resume, or pending message.
- **Session files:** After `session_days` without use (default 3, minimum 1), fold removes this project's named Claude Code transcripts and omp sessions in fold's accounts folder. For workers on the default Claude Code login or a setup token, it can also remove worker transcripts and their companion folders in your Claude Code directory.

In your Claude Code directory, cleanup only touches session IDs recorded for this project under a worker's `.fold/workers/<name>/start` path. It skips your personal sessions, main agent sessions there, and unrelated files. It never follows symlinks or cleans your own omp folder.

fold keeps the newest main session and sessions with waiting or parked work, a pending resume or message, or a queued start. After session cleanup, the agent starts a new conversation next time.

### Before a workspace disappears

fold takes a final checkpoint of tracked task files it has not recorded. **This is a record, not a restore point.** If a folder reappears at a removed workspace's path, the same removal rules apply.

fold runs any pending `[cleanup]` from the workspace's `fold-checks.toml` before removal. A failed cleanup does not prevent removal. `fld gc` retries failures from **Needs you** in the workspace if it exists, otherwise in fold's check folder. A successful retry clears the item.

fold also runs the `[preview]` `down` command from `fold-checks.toml` in each copy of main older than a day before it removes that copy.

## Preview host routes

`fld account preview` compares settings offline. It does not start the daemon, read credentials, sign in, switch accounts, or run a model. A missing account is unavailable. An unverified account does not prove sign-in or remaining quota.

1. Run `fld account preview` on the host. Copy the full `project_…` fingerprint for the project. A name alone cannot grant access.
2. Create `routes.toml` in `$XDG_CONFIG_HOME/fold` (default `~/.config/fold`), outside any project. You must own the file and folder. Do not use links or grant anyone else write access.
3. Replace `PROJECT_FINGERPRINT` below with the copied value. Use labels for `auth_source`, never tokens or paths.

```toml
[connections.primary]
owner = "team:engineering"
provider = "anthropic"
auth_source = "native-primary"
billing_scope = "build"

[connections.secondary]
owner = "team:engineering"
provider = "anthropic"
auth_source = "native-secondary"
billing_scope = "build"

[account_groups.build]
connections = ["primary", "secondary"]
initial = "primary"
switch = "manual"

[profiles.builder]
runtime = "claude"
model = "claude-opus-5-5"
effort = "medium"
account_group = "build"

[connections.review]
owner = "team:engineering"
provider = "openai"
auth_source = "review-native"
billing_scope = "review"

[profiles.inspector]
runtime = "omp"
model = "openai/gpt-6.3-astra"
effort = "high"
connection = "review"

[grants.PROJECT_FINGERPRINT]
task_worker = ["builder"]
reviewer = ["inspector"]
```

Run `fld account preview --plan routes.toml`. Each role needs its own grant. A profile names one connection or a manual group with a common owner, provider, and billing scope.

The preview compares role defaults before task and area overrides. It does not activate routes, verify model access, or enable omp workers. Removing the plan does not affect running sessions.

## Goal drafts

Run `fld goal`, `fld milestone` and `fld plan` as the project owner. Use `--project DIR` to select a project, `--socket PATH` to select the daemon and `--json` to print its answer. Saving a draft starts no work.

Save a request like this as `goal.json` and run `fld goal new --file goal.json`, or pipe the same JSON into `fld goal new`:

```json
{
  "request_key": "offline-first-draft",
  "expected_goal_version": 0,
  "draft": {
    "outcome": "Recover an offline edit after a restart.",
    "rationale": "A lost connection should not cost anyone their work.",
    "constraints": ["Keep pending edits on this device."],
    "exclusions": ["Sync between devices"],
    "criteria": [
      {"key": "C1", "required": true, "proof": "flow", "expect": "The edit reappears after a restart.", "target": "Editor"}
    ],
    "milestones": [
      {"key": "recover", "outcome": "Restore pending edits.", "criteria": ["C1"], "needs": []}
    ]
  }
}
```

Include every field. Use `[]` for empty lists. A criterion's `proof` is `check`, `flow` or `human`. A milestone names criterion keys in `criteria` and prerequisite milestone keys in `needs`. Keep the same key for the same milestone across versions so it keeps its `MS-` ID.

### Find or revise a draft

- `fld goal list` shows the latest version of each goal in number order. Use `--after G-1` for the next page. `--limit` defaults to 25 and accepts up to 100.
- `fld goal show G-1` shows the latest version, its decision, and the active version. Add `--version 1` to inspect an earlier draft.
- `fld milestone show MS-1` shows the milestone, prerequisites, and criteria from the last version that included it.

To revise a draft, set `expected_goal_version` to the version you inspected. Choose a new `request_key`, edit the full draft, and run `fld goal revise G-1 --file goal.json`.

If someone else revised the goal first, compare their changes with yours before trying again. If you lost the reply, retry with the same key and content to retrieve the saved version without creating a duplicate.

## Goal decisions

1. Check that the latest draft has a required criterion and a milestone.
2. Submit it with `fld goal submit G-1 --version 1`.
3. Read the exact version with `fld goal show G-1 --version 1`.
4. Approve it with `fld goal approve G-1 --version 1` or return it with a reason: `fld goal return G-1 --version 1 --reason "Add a recovery check"`.

If the version includes delegation terms, inspect the digest in `fld goal show`. Add `--with-delegation DIGEST` to grant those exact terms or `--without-delegation` to review plans individually. Goal approval publishes no tasks. An approved version stays active until you approve a replacement.

Use `--request-key KEY` on submit, approve, or return to retry with the same key and content. To change submitted work, revise the goal and submit the new version.

## Manage an active goal

Run these commands yourself. Replace the example IDs, revision, reasons, and digest with the values you inspected.

| Command | Effect |
| --- | --- |
| `fld goal delegation grant G-1 --version 1 --digest DIGEST` | Let main publish plans that fit the active version's [delegation terms](using-fold.md#delegate-milestone-plans). |
| `fld goal delegation revoke G-1 --version 1 --reason "Review plans individually"` | Withdraw that permission. |
| `fld goal pause G-1 --reason "Wait for design review"` | Block new starts, restarts, and claims for the goal. Keep workers' claims and files. Delegated plans wait for a person. |
| `fld goal resume G-1 --reason "Design approved"` | Queue the stopped workers to resume in their own sessions. |
| `fld goal cancel G-1 --reason "Scope changed"` | Show the impact and ask for confirmation. Open tasks become ordinary tasks. |
| `fld goal adopt MS-2 --tasks T-4,T-9 --revision 3 --reason "Include recovery" --preview` | Preview adding existing tasks to a milestone. Remove `--preview` to review and confirm in your terminal. |
| `fld goal transfer T-4 --to MS-3 --reason "Move to sync"` | Move an open task to another milestone, even in another active goal. Earlier charges keep their original owner. |
| `fld goal history G-1` / `fld milestone replans MS-1` | Inspect goal decisions and changes or the milestone's published plan revisions. |

## Goal evidence

Read `fld goal show G-1` to find the active version, then `fld goal progress G-1 --version 1` to check its work and outstanding proof. The latest draft may not be active. A completed task alone does not verify a criterion.

Copy the criterion's `scope` from the progress report you inspected. It identifies the work and latest evidence for that criterion, even when the head revision has not changed. For example, set `scope` to the value for C1 and `origin` to the exact origin of the recorded offline editor test:

```sh
fld goal evidence G-1 --version 1 --criterion C1 --expected-scope "$scope" \
  --request-key recovery-1 \
  --task T-1 --origin "$origin" --note "After a restart offline, the pending edit reappeared."
```

Use one source per command:

- `--task T-1 --check cr-3`: link a successful integration check that covered this task.
- `--task T-1 --origin "$origin"`: link the recorded feature test.
- `--revision r7 --passed true` (or `false`): personally attest to a **human** criterion on the exact head you inspected.
- `--revision r7 --regression RQ-2`: report a regression against a passing criterion and link the corrective request.
- `--invalidate 2`: withdraw the latest association, numbered `#2` for this criterion in the progress report. Explain the mistake in the note.

Explain why the result proves the stated target in `--note` (1–1,000 characters after trimming). Add `--expected-human ana` to refuse a changed sign-in.

- **Lost reply:** Retry with the original scope, key, and arguments.
- **Stale scope, version, revision, or proof:** Inspect progress again and retest if necessary. Never substitute a newer revision for the one you tested.
- **Correction:** Use the newly inspected scope and a new key. History retains earlier evidence and achievements even if current health changes.

## Plan decisions

With supervised main, a message saying yes does not publish a plan. Run `fld plan list --pending-only` to find the plan name and version. The list shows 25 plans at a time; `--limit` sets the page size up to 100. Follow the printed command or pass `--after NAME` with the same project and filter to continue after that name.

Run `fld plan show offline --version 1` to check the exact tasks, their dependencies, holds, models and review requirements. For a milestone plan, check the goal version and the milestone's starting plan revision too. Then choose **one** action:

- `fld plan approve offline --version 1` publishes the graph and shows which task ID each plan key received.
- `fld plan return offline --version 1 --reason "Split storage from sync"` records what needs to change. The replacement needs its own review.

If the plan has changed, read the new version before deciding. If the reply was lost, show the same version again to recover the decision and task IDs. Retrying the same decision does not publish the tasks twice.

With a personal main session, approve individual plans in the terminal. A milestone plan published this way records terminal consent. A plan within an active delegation can publish without a separate decision.
