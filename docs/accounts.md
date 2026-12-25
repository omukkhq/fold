# Choose accounts for your agents

For a personal project, use your existing Claude Code login. You do not need to copy a token into fold. Sign in on the host, then select the default account in the project folder:

```bash
claude auth login
fld account use default
fld account preview
```

`fld account preview` shows which projects use the default login, a named account, or a missing account. To compare proposed connections without using them, [preview host routes](commands.md#preview-host-routes).

A **fold sign-in token** identifies a person in the web app. A **provider login** lets an agent use a model. Changing one does not change the other.

| If you need… | Use |
| --- | --- |
| Separate Claude Code logins on one Linux host | [Named native logins](#separate-native-logins-on-linux) |
| Any role on an omp model, including your main session | [omp role setup](#omp-roles-on-any-provider) |
| To see whether workers changed accounts | [Switch status and recovery](#check-the-result-of-a-switch) |
| A deployment that accepts Claude setup tokens | [Named setup tokens](#named-setup-tokens) |

## Separate native logins on Linux

### Register a login

In a terminal on the host, choose a new name and run:

```bash
fld account login work-a
```

Claude Code opens its own sign-in flow in a private configuration folder. fold checks `claude auth status --json` before registering the name. Registration does not start a model turn or change a project's selection. Repeat with a different name for another authorized login.

### Select the login for a project

Choose the account in **Settings → Accounts**, use **Switch account** in **Needs you**, or run this in the project folder:

```bash
fld account use work-a
```

**Agents** shows both the project selection and the login that launched each process. A launch record tells you which account fold supplied. It does not confirm who paid or whether a model call succeeded.

| Current state | What happens after a switch |
| --- | --- |
| Busy worker | Finishes the current turn first. |
| Waiting for permission | Keeps the pending question. |
| Stopped worker or paused project | Stays stopped or paused. |
| Open personal terminal | Keeps its login until you start a new session. |

Switching into or out of a separate native login starts a fresh conversation for the same assignment. fold keeps the worker's name, workspaces, claims, and messages. It does not copy private conversations between accounts. Named native workers use only the fold MCP server and fold's explicit settings.

### Replace or disconnect a login

If a login stops working, register a new name and select it. To unlink an unused account, run `fld account remove work-a`. This leaves the native profile files in place. To revoke access, use the provider's account settings.

## omp roles on any provider

**Skip this section for a Claude Code-only project.** You can mix Claude Code and omp in one project. For example, use Claude Code to plan the work and omp to build it, or run the whole team on omp.

Set the runtime and model for each role in **Settings → Agents** or `.fold/config.toml`. For example, to run the main agent on omp, choose a model from `omp models` and edit the `[roles.main]` section:

```toml
[roles.main]
runtime = "omp"
model = "openai-codex/gpt-6.3-astra"
```

### Open your own omp window

Install **omp 19.8.9 or later** for `fld omp`. Leave `supervised` off under `[main]`. Run `fld omp` to continue a session or `fld new omp` for a fresh one. With this configuration, `fld claude` and `fld new` direct you to the omp commands. To run main without a terminal, [enable supervision](using-fold.md#run-main-without-a-terminal) instead.

The window uses the project's login for the model's provider. fold copies your theme and keybindings on each start, but not your personal extensions, MCP servers, or other omp settings. The shell gets your `HOME`, XDG paths, and environment back for each command, so tools such as Git and SSH use your usual configuration.

The window has omp's file and shell tools. fold refuses edits to project files outside the main workspace. When omp compacts the conversation, it keeps the latest handoff note.

### What supervised omp agents can do

All supervised roles need **omp 19.8.2 or later**. Each gets its role's fold tools. Shell checks help prevent mistakes; they are **not an operating system sandbox**.

| Role | Files and commands |
| --- | --- |
| Task worker | File tools write only in its own workspaces. Commands run there or in its start folder. |
| Reviewer | Reviews one proposal, reads the project and checkout, and can edit only its own review checkout. It can run focused tests there or in its start folder. Use Claude Code for batch reviews. |
| Area lead or review lead | File tools can read and search, not write. Leads normally have no workspace and run commands in their start folder. |
| Supervised main | File tools write only in the main workspace, from `open_main_workspace` to `submit_main_change`. It has no start folder. Its shell runs in the project folder or below it, subject to `deny_commands`. |

For workers, reviewers, and leads, fold also refuses commands that match `deny_commands` or write to shared paths. A reviewer sends fixes with `submit_review_fix`, then reviews the fixed version in a new turn. It cannot write into a batch checkout.

Only a person can approve a goal, grant delegation, approve a plan as a human, or issue a web token. Supervised agents cannot make these decisions through subprocesses.

Unlike your own omp window, supervised omp sessions do not compact. At `handoff_at`, fold asks a lead or supervised main for a handoff note and starts a fresh session. If a turn cannot fit the model's context window, the new session gets only fold's summary.

### Choose a model and provider

The **runtime** is the program that runs the agent: Claude Code or omp. The **provider** supplies the model. Claude Code always uses Anthropic. An omp model name starts with the provider, for example `anthropic/claude-sonnet-5-5` or `openai-codex/gpt-6.3-astra`.

Run `omp models` to see models available to the host's logins. **Settings → Agents** offers the same list. fold refuses models outside it. Registration checks the login without running a model, so it cannot guarantee model access or remaining quota.

### Connect an omp login

Each project selects one account per provider. Every role on that provider uses the same account, but each runtime needs its own login. `default` means Claude Code's own login for Claude Code and omp's login for that provider for omp.

For example, if your Claude Code workers and omp reviewer all use Anthropic, the selected account needs **both** logins. For another provider, only the omp login applies.

Choose one way to connect omp. Replace `PROVIDER`, `NAME`, and `PROFILE` with your values.

| To use… | Run on the host |
| --- | --- |
| omp's default login | `omp login PROVIDER` |
| A new private profile named `fold-NAME` | `fld account login NAME --provider PROVIDER --runtime omp` |
| An existing omp profile | `fld account link NAME --provider PROVIDER --profile PROFILE` |

For Anthropic, either named option can add omp to an existing Claude Code account. Conversely, `fld account login NAME` adds Claude Code to an omp-only account. A second login for the same runtime fails with `account_exists`. Remove the old login first.

Use a separate profile if one login contains several credentials for the same provider. fold cannot use credentials held only by an omp authentication broker. It reads credentials from the login's own folder.

### Select and inspect the account

```bash
fld account list --provider PROVIDER
fld account use NAME --provider PROVIDER
```

Run the second command in the project folder. It changes only that provider. Omitting `--provider` selects Anthropic. A usage limit never authorizes a provider change.

**Settings → Accounts** shows the login for each role, for example **work (Claude Code)** or **work (omp)**. **Agents** shows the actual launch login. Settings, Agents, and Needs you offer only accounts with all required logins. Use `fld doctor` or `fld account preview` to inspect them.

If you see `account_runtime_mismatch`, add the missing runtime login or select `default`. For example, a Claude Code-only account cannot launch an omp reviewer on Anthropic. An omp-only Anthropic account cannot launch a Claude Code role or `fld claude`.

### Change a role or remove a login

Role changes apply to new assignments. To move an eligible existing worker, select **Continue with current role settings**. Compare the old and new provider, model, and runtime in the dialog.

- An idle worker with a running process moves immediately. A busy worker finishes its turn and resolves pending questions and permissions first. **Agents** shows the wait.
- When a lead or supervised main changes runtime, fold requests a handoff note first. After that turn ends, the new session receives the note, fold's summary, and pending work.
- For a stopped, failed, or idle worker without a process, fold saves the settings for its next start. It does not start a process. An idle worker without a process cannot switch while the project is paused.

Changing runtime always starts a new session. fold keeps the human login, assignment, claims, workspaces, decisions, proposals, and messages. A new provider receives fold's records, not another provider's private conversation. Switching accounts does not change models or affect other providers.

If the new runtime fails to start, fold does not switch back automatically. In **Needs you**, choose **Switch back** to restore the role's previous runtime and model and restart the worker in a new session.

`fld account remove NAME --provider PROVIDER` unlinks all logins for that account. First switch every project that selects it. Add `--runtime claude` or `--runtime omp` to unlink only one login. No project using the account can still require that runtime. The underlying provider login stays in place.

### What fold passes to omp

fold creates a private home under its accounts folder with an empty `config.yml`. It links the selected login's agent folder for credentials and the model cache. It does not inherit your personal `config.yml`, `models.yml`, dotenv files, project `.omp` settings, or environment overrides.

On the first launch, fold records the API and address that omp reports for the model. If they change during the same assignment, fold refuses the launch with `omp_route_changed`. If omp has no price for the model, the cost remains unknown.

## Verify or suspend a login

**Verification can cost money.** `fld account verify NAME` asks before running a small paid Claude Code turn. An omp check sends no prompt. Use `--runtime claude` or `--runtime omp` to select one login.

| Command | Effect |
| --- | --- |
| `fld account drain NAME` | Block new starts. Existing agents finish their work on the login. |
| `fld account disable NAME` | Stop processes on the login immediately. Agents wait for a login rather than switching automatically. Revoke leaked credentials at the provider too. |
| `fld account enable NAME` | Check the login again and reactivate it if verification succeeds. |

## Check the result of a switch

Open **Settings → Accounts**. For each provider, the latest selection shows the state of each managed agent.

| Status | Meaning |
| --- | --- |
| **Pending** | The agent still uses the previous login. It will switch when safe. |
| **Moved** | The agent's latest launch used the selected login. |
| **Failed** | The agent failed before it could move, for example because the provider refused the login. |
| **Partially applied** | Some agents moved and others failed. The new selection remains active. Agents that moved keep running. |

fold saves selections and launch records, so the result survives a daemon restart. Editing `.fold/config.toml` by hand does not save a selection record. In that case, Settings has no result to show.

### Retry or switch back

- **Retry failed** after fixing the login. This restarts only agents still failing on the current selection, each in its own session. Sending the same retry after a lost response does not start duplicates.
- **Switch back to NAME** if the previous login is still available. This makes a new selection. It does not undo turns, messages, checks, or other work.
- **`stale_version`** means someone changed the selection while you were deciding. Refresh Settings and inspect the current result. `fld account use NAME` also checks for concurrent changes. Selecting the current account again has no effect.

## Named setup tokens

**Adding or updating a token can run a paid model turn.** Use this method only where your deployment permits setup tokens. For an offline inspection, use `fld account preview` instead.

1. Run `claude setup-token` and sign in to the subscription. Claude Code prints a one-year token.
2. Run `fld account add work-b`. Paste the token into standard input. The command does not display it.
3. Run `fld account list` to check the account and see which projects use it.
4. In the project folder, run `fld account use work-b`.

fold stores each token in a private host file and passes it to workers through their environment. Switching between setup tokens keeps the session in the same Claude configuration folder.

Use `fld account update work-b` to replace an expired or revoked token. Switch projects away from the account before running `fld account remove work-b`. `fld doctor` warns about approaching expiry and about `ANTHROPIC_API_KEY` or `ANTHROPIC_AUTH_TOKEN` overriding a setup token.
