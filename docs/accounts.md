# Use several Claude subscriptions

For personal use, sign in directly with `claude auth login` on the host. Select `default` in **Settings** or run `fld account use default` in the project. Claude Code manages its own login. You do not need to copy a token into fold.

Run `fld account preview` to see which projects use the native login, a named account or a missing account. The optional [host profile preview](commands.md#preview-host-routes) compares proposed connections without using them. A fold sign-in token identifies a person, not a provider account.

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

The project's **Settings** tab chooses its account too. After a change, each worker continues in its own session with the new account when its current turn ends, without a pause. When a subscription reaches its usage limit, Needs you offers the other accounts in one **Switch account** control next to **Pause**: choosing an account switches at once. `fld doctor` warns when `ANTHROPIC_API_KEY` or `ANTHROPIC_AUTH_TOKEN` would replace the account, and when a token is close to its one-year end.
