# Use several Claude subscriptions

For personal use, sign in directly with `claude auth login` on the host. Select `default` in **Settings** or run `fld account use default` in the project. Claude Code manages its own login. You do not need to copy a token into fold.

Run `fld account preview` to see which projects use the native login, a named account or a missing account. The optional [host profile preview](commands.md#preview-host-routes) compares proposed connections without using them. A fold sign-in token identifies a person, not a provider account.

## Separate native logins on Linux

Run `fld account login work-a` in a terminal on the host. Use a new account name. Claude Code runs its own sign-in in a separate private configuration folder. fold checks the result with `claude auth status --json` before registering the name. This does not start a model turn or change a project's selection. Repeat with a different name for another authorized login.

Choose an account in **Settings**, use **Switch account** in **Needs you**, or run `fld account use work-a` in the project. **Agents** distinguishes the project selection from the account that launched each process. A busy worker finishes its turn first. A worker waiting for your permission keeps that question. A stopped worker stays stopped, and a project pause stays in force. An open personal terminal keeps its current login.

A change into or out of a separate login starts a new session for the same assignment. fold preserves the worker's name, workspaces, claims and messages, not the other account's private conversation. It does not import provider history. A launch binding identifies the account fold supplied, not a confirmed payer or a successful model call. Named native workers use only the fold MCP server and fold's explicit settings.

If a login stops working, sign in under a new name and select that account. To disconnect an unused name, run `fld account remove work-a`. This unlinks a native profile but does not erase its files or revoke provider access. Revoke access in the provider's account settings.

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
