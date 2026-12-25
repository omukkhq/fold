# Commands

Run these commands inside your project:

| Command | Use it to |
| --- | --- |
| `fld claude` | Continue the main agent session in which you sent your last prompt, also one you opened with `/resume`, or start one if needed. |
| `fld new` | Start a fresh main agent session. fold first asks a running main session to write its hand-off note and waits up to 60 seconds. |
| `fld omp` | For a project whose main role runs on omp, continue the main agent in your own omp window, or start one if needed. The window takes over the running main session, of Claude Code or omp, after that session writes its hand-off note. It needs omp 19.8.9 or later. |
| `fld new omp` | Start a fresh main agent session in your own omp window. |
| `fld pause` | Stop project workers and keep their sessions. |
| `fld resume` | Resume workers stopped by a project pause. |
| `fld goal new` | Save a [goal draft](#goal-drafts) from a JSON file or standard input. It starts no work. |
| `fld goal revise G-1` | Save a complete new draft version without changing the earlier ones. |
| `fld goal show G-1` | Read the latest version, or an earlier one with `--version 1`, including its decision and the currently active version. |
| `fld goal progress G-1` | Inspect milestones, current verification, evidence history and any earlier achievement. Use `--version 1` for an exact version. |
| `fld goal evidence G-1` | [Link evidence](#goal-evidence), record a personal attestation, correct a link or report a regression on the active version. |
| `fld goal list` | List the latest version of each goal in goal number order. `--limit` sets the page size (default 25, capped at 100); `--after G-1` continues after a goal. |
| `fld goal submit G-1 --version 1` | Submit this version for a [goal decision](#goal-decisions). |
| `fld goal approve G-1 --version 1` | Activate this goal version. No tasks are published. |
| `fld goal return G-1 --version 1 --reason "Add a recovery check"` | Ask for a replacement goal version. |
| `fld milestone show MS-1` | Read the milestone, its prerequisites and its criteria in the most recent goal version that included it. |
| `fld plan list` | List the latest version of each [plan](#plan-decisions) by name. Add `--pending-only` to see just the plans awaiting a decision. |
| `fld plan show offline --version 1` | Inspect the frozen tasks, scope and decision for this exact version. |
| `fld plan approve offline --version 1` | Approve the reviewed version and publish its tasks together. |
| `fld plan return offline --version 1 --reason "Split storage from sync"` | Ask the main agent for changes without publishing any tasks. |
| `fld area show [NAME]` | See each area, or one: its lead, model, MCP servers and the start of its instructions. `--json` prints the daemon's answer. Agents read the same areas with `list_workers`. |
| `fld area set NAME --model M --mcp a,b` | Change an area's model or MCP servers; `--clear-model` and `--clear-mcp` let the role's setting apply again. A running worker gets the change at its next start, restart or resume. While an active goal has open tasks in the area, only a person sets an omp model of a provider the goal's delegation does not list, or gives the area a new server. Only a person runs it: a worker or a check command that runs it is refused. |
| `fld worker restart <name>` | Start a worker again in a new Claude Code session, for example when its session is broken. It keeps its name, claims and workers. |
| `fld worker continue <name>` | Continue a worker that stopped at a spend limit in its own session, after you raised the limit. Its first turn tells it the messages that waited while it was stopped. |
| `fld account login NAME` | Register a [separate native Claude login](accounts.md#separate-native-logins-on-linux) from a Linux host terminal. This starts no model turn. |
| `fld account link NAME --provider PROVIDER --profile PROFILE` | Register the login that an existing [omp profile](accounts.md#omp-roles-on-any-provider) holds for one provider as the omp login of `NAME`. An Anthropic account can hold a Claude Code login and an omp login. `fld account login NAME --provider PROVIDER --runtime omp` signs in to a new profile instead. |
| `fld account add\|list\|use\|update\|remove` | Manage the Claude subscriptions that projects run on; `default` is Claude Code's own login. `remove --runtime claude\|omp` removes only that login of an account. |
| `fld account preview` | Inspect each registered project's account choice and role models. Add `--plan routes.toml` to [preview host routes](#preview-host-routes) or `--json` for a report. |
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
| `fld restart --stop` | Stop the daemon and start none, such as for a backup. Workers stop and keep their sessions. A service that `fld setup` installed does not start it again; `fld restart` starts it. |
| `fld` | Show fold's own state: the version, whether the daemon runs and where, the service, and the current project. `fld status` shows the project folder instead. |
| `fld log` | List main's revisions, newest first: each revision's id and title, then its proposal, task and author or what kind of revision it is, and its time in your local time zone with its Git commit. `fld log -n 50` shows more, and `fld log --oneline` shows one line each. |
| `fld conflicts` | Print the project's conflict report from stored ids and paths, whose history counts read the newest 500 proposals: how many integrations conflicted in how many proposals, each conflicted file with how often it changed without a conflict, the versions that only moved a reviewed change onto a newer main, the median time from claim to integration, and the live tasks whose expected paths, newest proposal version or workspace conflicts touch the same paths. It changes nothing and never blocks work. |
| `fld cost` | See what the project's agents cost and the tokens they used: the total of all time, today, and the last 7 days, by role, by area, and the top tasks. `--since`, `--by`, `--task`, and `--goal` narrow it, and `--json` prints the daemon's answer. An amount that no turn reported a cost for shows as unavailable, not $0.00. `--by model` also pairs the model each launch asked for with the model its turns reported, and `--goal` shows the goal's verified criteria and the time from its first turn to its achievement or latest turn. `--by advisor`, or `--advisors`, shows the advisor calls that stored turns hold; fold gives no worker an advisor, so a new turn records none. `--context` shows, by role, the context of each turn's first request and the median, 90th percentile and peak of each turn's largest request, with the cache reads and writes of its turns and the writes split by cache lifetime; a turn that reported no request or no split stays unknown. `--projects` shows the cost of each project on this host that you may read. |
| `fld doctor` | Check the installation, daemon, and projects, with suggested fixes. It names the running daemon and its version, says why workers cannot sign in, and repeats every problem with its fix at the end. `fld doctor context` shows what each supervised role reads at the start of a session: the sizes of its prompt, its skill and the fold tools it loads at once or defers, with estimated tokens, and its model, effort and cache settings. |
| `fld transcript` | Find an agent's Claude Code transcript: `fld transcript <agent>` prints the path of the file of its current session, and `fld transcript <agent> --tail N` prints the file's last N lines. |
| `fld gc` | Delete objects that nothing refers to, prune old automatic checkpoints, remove the folders of closed workspaces and of finished workers that are due, and prune the checkpoints of workspaces closed for longer than `closed_workspace_days` (14 days by default, at least 1). fold removes a workspace's folder as soon as the workspace closes and its agent has no running worker and no open session, or once it has been closed longer than `closed_workspace_days`, so an agent that never stops, such as a lead, does not keep its old review checkouts; an open session that works inside the folder always keeps it. A final checkpoint of the tracked files fold had not recorded comes first; it is a record, not a restore point. A folder that is at the path of a removed workspace again is removed the same way, and fold never deletes across a mount. fold also removes `.fold/workers/<name>` of a task worker or reviewer that stopped longer than `closed_workspace_days` ago and that nothing ties to work: no claim, open session, park, waiting turn, owed resume or owed message. fold also removes the files of each session of this project's agents that its agent last used longer than `session_days` ago (3 days by default, at least 1): in fold's accounts folder, transcripts of a named native Claude Code login and omp session files; in your own Claude Code folder, the one the workers' environment names, only the transcript, with the folder beside it, of a worker on Claude Code's own login or an account token, in the folder Claude Code names after that worker's `.fold/workers/<name>/start` folder. It touches only the session ids this project's rows name, never the main agent's sessions, your own sessions or other files there, never your own omp folder, and follows no symlink. It keeps the sessions of an agent that waits, is parked or is owed a resume, a message or a queued start, and the newest main session; a later start of that agent begins a new session. `fld gc` retries a removal that failed. Before the removals it runs the `[cleanup]` of `fold-checks.toml` of each closed workspace that still waits for it, and the `[preview]` `down` of each copy of main older than a day, and runs each failed cleanup of Needs you again, in the folder while it is there, else in fold's check folder; a passed run ends the Needs you item. The daemon also runs it every day; `fld gc` needs a running daemon. `fld gc --dry-run` changes nothing; both forms print the counts and one line for each closed workspace not recorded as removed, each such worker folder and each agent's session files, with what the run does with it and why, then one line for each cleanup it ran, or on a dry run would run, with its folder, its result and the code and exit code of a failure. |
| `fld web` | Print a one-time link that signs you in to the web interface. It works once, for a few minutes, and starts the daemon when needed. |
| `fld notify` | Send the project's events to webhooks, Slack or Discord: `fld notify list`, `add`, `edit`, `remove`, `test`, `log`, `rotate`, `web-url` and `host-targets`. See [Get notices](notifications.md). |
| `fld token` | Manage the tokens that sign a person in to the web interface from a browser that cannot open a link from `fld web`, such as one on another machine: `fld token create <username>`, `fld token list`, and `fld token revoke`. |
| `fld --help` | See the command reference. |

A project pause stops workers; approved proposals can still integrate.

## Preview host routes

For personal use, sign in directly with `claude auth login`. The account `default` means Claude Code's native login. `fld account preview` does not sign in, read provider credentials, start a daemon, switch accounts or run a model. A missing named account is unavailable. An unverified account is not proof of sign-in or available quota.

To compare a proposed team configuration, run `fld account preview` on the host. Copy the full `project_…` fingerprint of the intended registration. A project name is not a grant. Put `routes.toml` in `$XDG_CONFIG_HOME/fold` (by default `~/.config/fold`), outside projects. Own the folder and file, allow no other user to write either, and do not use links. In this example replace `PROJECT_FINGERPRINT` with the copied value.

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

Run `fld account preview --plan routes.toml`. Use labels, never tokens or file paths, for `auth_source`. Each role has its own grant. A profile names one connection or a manual group whose members share an owner, provider and billing scope. A candidate is not an active route: the preview compares role defaults before task and area overrides, does not verify model access and does not enable omp workers. Removing the plan has no effect on running sessions.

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

For a revision, read `fld goal show G-1`, set `expected_goal_version` to the version you read, choose a new `request_key` and edit the full draft. Run `fld goal revise G-1 --file goal.json`. If someone else revised the goal first, read their version and reconcile the changes before trying again. If a reply was lost, retry the same command with the same key and content to get the saved version without creating another one.

## Goal decisions

Submit the latest draft with `fld goal submit G-1 --version 1`. It needs at least one required criterion and one milestone. Read the submitted version with `fld goal show G-1 --version 1` before you decide. Either approve it with `fld goal approve G-1 --version 1` or explain what to change with `fld goal return G-1 --version 1 --reason "Add a recovery check"`.

Use `--request-key KEY` on submit, approve or return to make a retry with the same key and content. To change submitted work, revise the goal and submit the new version. An approved version stays active until its replacement is approved. Approval sets the outcome; it does not approve any plan or publish any tasks.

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

The target describes what to verify. You certify that the result applies; explain why in `--note` (1–1000 characters after trimming). Add `--expected-human ana` to refuse a changed sign-in. Retry an uncertain write with the original scope, key and arguments. If the scope, version, revision or proof is stale, inspect progress again and retest as needed. Do not substitute a newer revision for the one tested. For a correction, use the newly inspected scope and a new key. Earlier evidence and past achievement remain visible even if current health changes.

## Plan decisions

With supervised main, a message saying yes does not publish a plan. Run `fld plan list --pending-only` to find the plan name and version. The list shows 25 plans at a time; `--limit` sets the page size up to 100. Follow the printed command or pass `--after NAME` with the same project and filter to continue after that name.

Run `fld plan show offline --version 1` to check the exact tasks, their dependencies, holds, models and review requirements. For a milestone plan, check the goal version and the milestone's starting plan revision too. Then choose **one** action:

- `fld plan approve offline --version 1` publishes the graph and shows which task ID each plan key received.
- `fld plan return offline --version 1 --reason "Split storage from sync"` records what needs to change. The replacement needs its own review.

If the plan has changed, read the new version before deciding. If the reply was lost, show the same version again to recover the decision and task IDs. Retrying the same decision does not publish the tasks twice.

With personal main, continue to approve individual plans in the terminal. A milestone plan published that way records terminal consent, not a signed-in person's decision. Each plan is separate from the goal's approval.
