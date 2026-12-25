# Check what Claude Code reports about cost

fold measures supervised workers from Claude Code's `stream-json` output on stdout, not from transcripts. These observations apply to **Claude Code 2.1.352**. For everyday usage reports, see [`fld cost`](commands.md#cost-and-token-usage).

**An unknown cost is not zero.** If two participants use the same model, Claude Code can combine their costs in a single row. You can inspect the recorded fixtures without running a paid probe.

## Observed fields

### Session totals and individual turns

| Field | What Claude Code reports | How fold uses it |
| --- | --- | --- |
| `system/init` | `claude_code_version` and the session's `model` | Identifies the version and model. The fixtures also keep the session ID. |
| `total_cost_usd` | Cumulative session cost in US dollars at list price, including earlier turns after `--resume` | Charge the increase since the previous total. A zero total, such as an interrupt response, changes nothing. |
| `usage` | Only the caller's requests | Use these token counts for the turn. Do not add advisor or subagent tokens. |
| `modelUsage` | Counts and `costUSD` per model across the session | Read each model's context window. On resume, earlier rows can lack `canonicalModel`, `costBasis`, and `provider`. |
| `model_usage_since_last_result` | Counts and `costUSD` per model since the previous result in this process | Save the rows only if their costs add up to the turn's cost. After resume, the first result covers only the new process. |

The per-result rows contain `inputTokens`, `outputTokens`, `cacheReadInputTokens`, `cacheCreationInputTokens`, `thinkingTokens`, and `webSearchRequests`. Cache writes split into `cacheCreationEphemeral5mInputTokens` and `cacheCreationEphemeral1hInputTokens`. Model details include `contextWindow`, `maxOutputTokens`, `canonicalModel`, `provider`, and `costBasis` (`list`).

### Costs across models

The historical `advisor_consult` fixture shows how Claude Code accounts for two models in one turn. The caller's `usage.input_tokens` is 4. The advisor reads 31,914 input tokens and writes 94 output tokens.

| Model | Role | Reported cost |
| --- | --- | ---: |
| `claude-haiku-5-5` | Caller | $0.00384047 |
| `claude-opus-5-5` | Advisor | $0.12953600 |
| Both | Turn total | $0.13337647 |

fold attributes costs to a helper only when its model row is separate from the caller's and any other helper's. fold does not read `usage.iterations`. Historical advisor counts from that list remain visible in cost reports.

fold assigns no worker an advisor. It sets `CLAUDE_CODE_DISABLE_ADVISOR_TOOL=1` for Claude Code workers except supervised main.

### Messages that arrive during a turn

The `queued_before_init` fixture records Claude Code 2.1.355 with `claude-haiku-5-5`:

- Two user lines sent before the first `system/init` produced two turns, each with its own `system/init` and result. The first answer addressed only the first line.
- In a turn without a tool call, a line sent between `system/init` and the result started a separate turn after that result.
- In a turn with a tool call, the tool result arrived as a user frame, not a new `system/init`.

fold treats only the opening line as visible to the model at the start of a turn. If no subsequent request showed a joined line to the model, fold keeps the worker's turn open until Claude Code starts a turn for that line.

### Subagents

`subagent_stats` covers the session, not one turn. It reports `spawned`, `completed`, `failed`, `killed` (by `parent`, `system`, or `user`), `started_in_background`, `spawned_by_subagents`, `max_depth`, `requested`, `refused`, and `by_type`.

In `subagent_background`, one background subagent remains active across two results and finishes at the third. fold counts subagent requests for a turn only if no subagent was running at the previous result and all have finished by the current one.

Nested assistant frames have a `parent_tool_use_id`. Claude Code sends one frame per content block, so multiple frames can share a `message.id`. fold counts each message ID and model once. If a frame lacks an ID or an ID names two models, the turn's subagent request count stays unknown.

### Effort

The stream contains no measured effort level. At launch, fold passes `--effort` from the role or experiment arm. If neither sets it, fold passes `medium`. Claude Code versions too old for `--effort` use their own default.

The `effort` probe compares prompt cache reads for identical prompts at matching and different effort levels. It also prints stderr lines that mention effort. Only a start at the same level reads the earlier cache.

There is no checked-in fixture for this experiment. To compare precedence between `--effort`, settings-file `effortLevel`, and per-model `modelSettings` entries, rerun it. The probe does not test unsupported values.

## Inspect the fixtures

The [Claude fixtures](../crates/fold-daemon/tests/fixtures/claude/) for 2.1.352 are `advisor_consult`, `advisor_resume`, and `subagent_background`. The first two preserve a two-model turn and its resume. Check `system/init` for the version. The probe replaces paths, accounts, process IDs, and UUIDs. Metering lines retain only names and numbers.

## Re-run the probe

**Every run uses paid subscription capacity or API credit.** Get the account owner's authorization and set a spend limit first. Never run this in a production project or save production transcripts or credentials as fixtures.

The [ignored tests](../crates/fold-daemon/tests/claude_probe.rs) start the installed `claude` with the current login in a temporary project. They clear `ANTHROPIC_API_KEY` and `CLAUDE*` variables from the child environment. They stop the processes they start.

From the checkout, run the metering probe:

```sh
FOLD_PROBE_RUNS=subagent,effort FOLD_PROBE_OUT=/tmp/claude-probe \
  scripts/build-gate.sh cargo nextest run -p fold-daemon --test integration \
  --run-ignored only --no-capture -E 'test(=claude_probe::metering_probe)'
```

`--no-capture` shows field names and numbers, not model text or tool inputs. The probe also prints init keys containing `effort` so you can spot changes between releases.

| Variable | Purpose |
| --- | --- |
| `FOLD_PROBE_RUNS` | For `metering_probe`: `subagent`, `effort`, or both, separated by a comma. |
| `FOLD_PROBE_OUT` | Destination for redacted fixtures. Use a separate folder to inspect a run before replacing saved fixtures. |
| `FOLD_PROBE_CLAUDE` | Binary to run. Defaults to `claude` on `PATH`. |
| `FOLD_PROBE_MODEL` | Caller model. Defaults to `haiku`. |
| `FOLD_PROBE_EFFORT_MODEL` and `FOLD_PROBE_EFFORT_CANONICAL` | Model and canonical name for the effort comparison. |

For ordinary stream fixtures, change the filter to `test(=claude_probe::claude_probe)` and choose from `main`, `resume`, `error`, `5m`, and `question` in `FOLD_PROBE_RUNS`. This test defaults to the fixture folder if you omit `FOLD_PROBE_OUT`.
