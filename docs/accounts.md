# Use several Claude subscriptions

For personal use, sign in directly with `claude auth login` on the host. Select `default` in **Settings** or run `fld account use default` in the project. Claude Code manages its own login. You do not need to copy a token into fold.

Run `fld account preview` to see which projects use the native login, a named account or a missing account. The optional [host profile preview](commands.md#preview-host-routes) compares proposed connections without using them. A fold sign-in token identifies a person, not a provider account.

## Separate native logins on Linux

Run `fld account login work-a` in a terminal on the host. Use a new account name. Claude Code runs its own sign-in in a separate private configuration folder. fold checks the result with `claude auth status --json` before registering the name. This does not start a model turn or change a project's selection. Repeat with a different name for another authorized login.

Choose an account in **Settings**, use **Switch account** in **Needs you**, or run `fld account use work-a` in the project. **Agents** distinguishes the project selection from the account that launched each process. A busy worker finishes its turn first. A worker waiting for your permission keeps that question. A stopped worker stays stopped, and a project pause stays in force. An open personal terminal keeps its current login.

A change into or out of a separate login starts a new session for the same assignment. fold preserves the worker's name, workspaces, claims and messages, not the other account's private conversation. It does not import provider history. A launch binding identifies the account fold supplied, not a confirmed payer or a successful model call. Named native workers use only the fold MCP server and fold's explicit settings.

If a login stops working, sign in under a new name and select that account. To disconnect an unused name, run `fld account remove work-a`. This unlinks a native profile but does not erase its files or revoke provider access. Revoke access in the provider's account settings.

## omp reviewers on any provider

A role's harness and its model are separate choices. Claude Code always reaches Anthropic. An omp role names its model as `provider/id`, such as `anthropic/claude-sonnet-5-5` or `openai-codex/gpt-6.3-astra`, and the provider is the part before the first `/`. **Settings → Agents** offers the models that omp lists for the host's logins (`omp models`), and fold refuses a model that omp does not list. Use omp 19.8.2 or later.

Each provider has one selected account in a project. The account `default` is the harness's own login: Claude Code's own login for a Claude Code role, and omp's own login for that provider for an omp role. Sign omp in with `omp login PROVIDER` to use its own login. A named Anthropic account can hold one Claude Code login (a folder from `fld account login NAME` or a setup token) and one omp login (a private omp profile). An account of another provider holds only an omp login. To add an omp login to a name, run `fld account login NAME --provider PROVIDER --runtime omp` on the host, which signs in to the profile `fold-NAME`. To register a login that an existing omp profile holds, run `fld account link NAME --provider PROVIDER --profile PROFILE`. Both commands add the omp login to an existing Claude Code account of that name, and `fld account login NAME` adds a Claude Code login to an account that has only an omp login. A second login of the same harness is refused (`account_exists`): remove that login first. `fld account list --provider PROVIDER` lists the names. Registration checks the login without requesting inference. It does not confirm access to a model or remaining quota.

Every omp process that fold runs uses fold's settings and the selected login only. Your own omp settings (`config.yml`, `models.yml` and dotenv files in your home, in `~/.omp` and in the login's folder, a project's `.omp` folder and your environment variables) do not apply to it. fold gives omp its own home below its accounts folder, with an empty `config.yml`, and links the login's agent folder in as omp's data folder. omp reads the login's credentials and its model cache there, but no settings.

In **Settings → Accounts**, choose one account for each provider. The selected account serves every role on that provider, and each role uses the login of its own harness. Each provider shows the login every role uses, such as "omp's own login", "work (Claude Code)" or "work (omp)". **Agents** shows the login of each launch the same way. From the project folder, `fld account use NAME --provider PROVIDER` changes only that provider; without `--provider` it changes Anthropic. A role never runs on a login of another harness: when the Anthropic account has no omp login and a reviewer runs omp on an Anthropic model, fold refuses the selection, the start and the launch (`account_runtime_mismatch`) and names the fix, which is to add an omp login to that account or to select `default`. In the same way fold refuses a Claude Code role, and `fld claude`, on an Anthropic account that has only an omp login. `fld doctor` and `fld account preview` show which logins the project's account holds. Settings, Agents and Needs you offer only accounts that hold a login for every harness the provider's roles use. A switch of account starts a fresh session only for a worker whose own login changed. A limit never authorizes switching providers. If a login holds several credentials for the provider, use a separate login. A login kept by an omp auth broker cannot be used, because fold reads only the credentials in the login's own folder.

`fld account remove NAME --provider PROVIDER` removes every login of the account and is refused while a project selects it. `--runtime claude` or `--runtime omp` removes only that login, and is refused only while a project that selects the account has a role on that harness. Removal leaves the native login with Claude Code or omp.

A single-proposal reviewer, a task worker and an area lead can use omp. A reviewer on omp can inspect the assigned proposal, read its diffs, exchange fold messages and submit its decision. It cannot run commands, edit a checkout or review a batch. For those reviews select Claude Code before assignment. A task worker on omp has the fold tools of its role, file tools that write only into its own workspaces, and a shell. fold checks its shell commands as it checks those of a Claude Code worker: a command runs only in its own workspaces or its start folder, and fold refuses a command that the role's `deny_commands` name or that writes to a shared path. fold runs its commands with no operating system sandbox, so these checks are a net for common mistakes, not a boundary. An area lead on omp has the fold tools of its role, file tools that read and search but never write, and a shell with the checks of a task worker's shell. It holds no workspace in its usual work, so it reads the project folder and its shell runs in its start folder. omp compacts nothing, so fold starts an omp lead in a fresh session at its role's `handoff_at`, after a hand-off note as for a Claude Code lead, and with the fold summary alone when a turn no longer fits the model. The first launch of an assignment records the wire API and address that omp reports for the model; a later launch of the same assignment that reports another one does not run (`omp_route_changed`). When omp knows no price for the model, the cost of its turns stays unknown. A Claude-only project needs no omp setup.

A role change affects new assignments. Use **Continue with current role settings** on an eligible idle, stopped or failed worker to move it explicitly. Review the old and the new route in the dialog first. An idle worker moves at once. A stopped or failed worker keeps no process: fold records the new route for its next start and starts nothing. The same human login, assignment, workspaces, decisions and pending messages remain with fold. A new provider starts with fold's current records, not another provider's conversation. Switching an account does not change the configured model or move sessions on the other provider.

## Check the result of a switch

**Settings → Accounts** shows, for the latest selection a person saved for each provider, where each managed agent on that provider stands. **Pending** means that the agent still runs on another login and moves at its next safe boundary. **Moved** means that its latest launch bound the selected login. **Failed** means that it failed after the selection before it moved, for example because the provider refused the new login before a turn ran. When some agents moved and some failed, the result is **Partially applied**: the new selection holds for the provider, and the agents that moved keep their processes. fold reads this result from the saved selection and the launch records, so a daemon restart shows the same result. A hand edit of `.fold/config.toml` saves no selection, and Settings then shows no result.

After you repair the login, use **Retry failed**. It starts again, each in its own session, only the agents that are still failed on the current selection. A retry that you send again after a lost answer starts nothing twice. If the selection changed after you saw it, fold refuses the retry (`stale_version`). Refresh Settings and look at the result again.

**Switch back to NAME** selects the login that the latest selection replaced, while that login is still a usable choice. It is a new selection: agents move at safe boundaries, and fold does not undo the turns, messages, checks or other effects of the time on the other login.

A selection of the account that is already selected changes nothing, so a client that lost the answer to its selection can send it again. `fld account use NAME` sends the selection that it read first, so fold refuses it as stale when another person changed the selection in the meantime.

## Named setup tokens

For a deployment that permits setup tokens, fold keeps each named token in a private file on the host and passes it to workers through their environment. Adding or updating a token can run a small model turn to check it. Do not use these commands for an offline preview.

```bash
claude setup-token                             # prints a one-year token for the subscription you sign in with
fld account add work-b                         # paste the token; it is read from stdin and not shown
fld account list                               # default first (with a Claude Code login), then each account and the projects that use it
fld account use work-b                         # in a project folder: its workers continue on work-b
fld account update work-b                      # a new token for an expired or revoked one
fld account remove work-b
```

A switch between setup tokens keeps the session in the same Claude configuration folder. `fld doctor` warns when `ANTHROPIC_API_KEY` or `ANTHROPIC_AUTH_TOKEN` would override a setup token, and when a token is close to its one-year end.
