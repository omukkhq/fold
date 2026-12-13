# Use several Claude subscriptions

fold's workers use Claude Code's own login, which fold calls `default` and offers while `claude login` stored one on this machine. To run projects on other subscriptions, make a token for each with `claude setup-token` and give it to fold; the token stays on this machine in a file only you can read, and fold passes it to the workers through their environment.

```bash
claude setup-token                             # prints a one-year token for the subscription you sign in with
fld account add work-b                         # paste the token; it is read from stdin and not shown
fld account list                               # default first (with a Claude Code login), then each account and the projects that use it
fld account use work-b                         # in a project folder: its workers continue on work-b
fld account update work-b                      # a new token for an expired or revoked one
fld account remove work-b
```

The project's **Settings** tab chooses its account too. After a change, each worker continues in its own session with the new account when its current turn ends, without a pause. When a subscription reaches its usage limit, Needs you offers the other accounts in one **Switch account** control next to **Pause**: choosing an account switches at once. `fld doctor` warns when `ANTHROPIC_API_KEY` or `ANTHROPIC_AUTH_TOKEN` would replace the account, and when a token is close to its one-year end.
