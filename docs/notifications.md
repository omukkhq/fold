# Get notices

fold can tell a webhook, a Slack channel or a Discord channel when something on a project changes: an item comes into Needs you, a card moves to Review or Done, a proposal is integrated, a check, an integration, a worker or Git fails, and more. Open the project's **Settings** tab in the web interface, or use `fld notify`:

```bash
fld notify add slack "Team Slack" --events recommended --moves-to review,done   # reads the URL from stdin
fld notify add webhook "Release bot" --events all <receiver-url>
fld notify web-url <address-people-open-fold-at>
fld notify test "Team Slack"
fld notify log "Release bot"
```

Each target selects its events and the board columns of its card moves. The notices of a target's window (15 seconds by default) go in one send. A generic webhook gets a JSON body signed with Standard Webhooks; fld prints its signing secret once. Slack and Discord get one message with a line per notice. A notice holds ids, titles, columns, names and links, never message text, review text or diffs. fold retries a failed send with the same `webhook-id` for about 8.6 hours. It turns a target off when a send fails all its tries, after 20 failed tries in a row, or at once when the receiver answers 410 Gone; a target fold turned off shows in Needs you with the reason, and a test that gets through turns it on again. Host targets (`--host`) apply to every project; `fld notify host-targets off` keeps a project to its own targets. Only a person can change targets, never an agent.
