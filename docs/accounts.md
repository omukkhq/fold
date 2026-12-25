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
| An omp reviewer on Anthropic or another provider | [omp reviewer setup](#omp-reviewers-on-any-provider) |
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

## omp reviewers on any provider

**Skip this section for a Claude Code-only project.** Only a reviewer assigned to one proposal can use omp. It can read the proposal and diffs, exchange fold messages, and submit a decision. Choose Claude Code before assignment if the reviewer must run commands, edit a checkout, or review a batch.

### Choose a model and provider

Use omp 19.8.2 or later. The **runtime** is the program that runs the agent: Claude Code or omp. The **provider** supplies the model. Claude Code always uses Anthropic. An omp model name starts with the provider, for example `anthropic/claude-sonnet-5-5` or `openai-codex/gpt-6.3-astra`.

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

- An idle worker moves immediately. A stopped or failed worker picks up the new settings at its next start. Saving does not start it.
- fold retains the human login, assignment, workspaces, decisions, and pending messages. A new provider gets fold's records, not another provider's private conversation.
- Switching accounts does not change the configured model or move sessions on another provider. Only workers whose login changes need to switch.

`fld account remove NAME --provider PROVIDER` unlinks all logins for that account. First switch every project that selects it. Add `--runtime claude` or `--runtime omp` to unlink only one login. No project using the account can still require that runtime. The underlying provider login stays in place.

### What fold passes to omp

fold creates a private home under its accounts folder with an empty `config.yml`. It links the selected login's agent folder for credentials and the model cache. It does not inherit your personal `config.yml`, `models.yml`, dotenv files, project `.omp` settings, or environment overrides.

On the first launch, fold records the API and address that omp reports for the model. If they change during the same assignment, fold refuses the launch with `omp_route_changed`. If omp has no price for the model, the cost remains unknown.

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
