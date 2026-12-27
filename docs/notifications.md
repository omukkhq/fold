# Get notifications

Use notifications to find out when an agent needs an answer, a task moves to **Review** or **Done**, or a check fails. You can also follow integrations, worker failures, and Git problems.

Open the project's **Settings** tab or use `fld notify` in the project folder. Only people can change notification targets.

## Connect Slack, Discord, or a webhook

1. Get a webhook URL from the receiving service. Use HTTPS, except for local testing on a loopback address.
2. Run one of the commands below. When `fld` waits for input, paste the URL and press Enter. This keeps the URL out of your shell history.
3. For a generic webhook, save the signing secret immediately. `fld` shows it only once.

**Slack:**

```bash
fld notify add slack "Team Slack" --events recommended --moves-to review,done
```

**Discord:**

```bash
fld notify add discord "Team Discord" --events needs-you-only
```

**Generic webhook:**

```bash
fld notify add webhook "Release bot" --events all
```

To include links in notifications, set `fld notify web-url` to the address recipients use to open fold. For example, run `fld notify web-url https://fold.example.com` with your own address. Without this setting, notifications omit links.

## Test delivery

Replace `Team Slack` with the name you chose:

```bash
fld notify list
fld notify test "Team Slack"
fld notify log "Team Slack"
```

The test waits for the receiver's response. The log shows recent deliveries, attempt counts, and errors.

## Choose what to send

| Option | Effect |
| --- | --- |
| `--events` | Choose `recommended` (default), `needs-you-only`, `all`, or comma-separated event names. |
| `--moves-to` | Select which board moves to report. The default is `review,done`. |
| `--window` | Group notices into one delivery. The default is 15 seconds. Use `0` to send each separately. |
| `--host` | Add a target for all projects on the host. Run `fld notify host-targets off` in a project to use only its own targets. |

Slack and Discord receive one message with a line per notice. Generic webhooks receive JSON signed with Standard Webhooks. Verify the `webhook-id`, `webhook-timestamp`, and `webhook-signature` headers with the signing secret.

**Titles are visible to recipients.** Notifications can include IDs, titles, columns, names, and links. They do not include message bodies, review text, file contents, or diffs.

## If notifications stop

Check **Inbox → Needs you** for the reason, then inspect `fld notify log` for the target. fold retries a failed delivery with the same `webhook-id` for about 8.6 hours. It disables a target if a delivery exhausts its attempts, after 20 consecutive failed attempts, or immediately on `410 Gone`.

Fix the receiver or update its URL. A successful `fld notify test "Team Slack"` reactivates a target that fold disabled.
