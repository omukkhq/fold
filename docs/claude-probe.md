# Check what Claude Code reports about cost

fold measures supervised workers from Claude Code's `stream-json` output on stdout, not from transcripts. These observations apply to **Claude Code 2.1.352**. For everyday usage reports, see [`fld cost`](commands.md#cost-and-token-usage).

**An unknown cost is not zero.** For example, Claude Code can report an advisor's tokens without separating its cost from the caller's. You can inspect the recorded fixtures without running a paid probe.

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

### Advisor usage

`usage.iterations` distinguishes caller requests (`type: message`, no model) from consultations (`type: advisor_message`, with a model and token counts).

In `advisor_consult`, a caller request precedes and follows one consultation. The caller's `usage.input_tokens` is 4. The advisor reads 31,914 input tokens and writes 94 output tokens.

| Model | Role | Reported cost |
| --- | --- | ---: |
| `claude-haiku-5-5` | Caller | $0.00384047 |
| `claude-opus-5-5` | Advisor | $0.12953600 |
| Both | Turn total | $0.13337647 |

Two limits matter when interpreting the result:

- **Incomplete request list.** A multi-request turn can list only the final request. An interrupted turn (`error_during_execution`) lists none. fold counts consultations only for a successful turn with at least `num_turns` caller requests in the list. Otherwise advisor usage is unavailable. Disabling the advisor tool produces an empty list.
- **Shared model.** fold attributes a model's dollars to the advisor only if neither the caller nor a subagent used that model. Otherwise the row combines their costs.

In `advisor_same_model`, both roles used `claude-opus-5-5`. The consultation still ran, with 31,201 input and 311 output tokens. The turn cost $0.27198460, but both model reports combined the roles into one row. Each consultation reads the caller's entire context again. fold sets `CLAUDE_CODE_DISABLE_ADVISOR_TOOL=1` when the worker and advisor use the same model.

### Subagents

`subagent_stats` covers the session, not one turn. It reports `spawned`, `completed`, `failed`, `killed` (by `parent`, `system`, or `user`), `started_in_background`, `spawned_by_subagents`, `max_depth`, `requested`, `refused`, and `by_type`.

In `subagent_background`, one background subagent remains active across two results and finishes at the third. fold counts subagent requests for a turn only if no subagent was running at the previous result and all have finished by the current one.

Nested assistant frames have a `parent_tool_use_id`. Claude Code sends one frame per content block, so multiple frames can share a `message.id`. fold counts each message ID and model once. If a frame lacks an ID or an ID names two models, the turn's subagent request count stays unknown.

### Effort

The stream contains no measured effort level. fold passes `--effort` when the role specifies it. Otherwise Claude Code chooses its default.

The `effort` probe compares prompt cache reads for identical prompts at matching and different effort levels. It also prints stderr lines that mention effort. Only a start at the same level reads the earlier cache.

There is no checked-in fixture for this experiment. To compare precedence between `--effort`, settings-file `effortLevel`, and per-model `modelSettings` entries, rerun it. The probe does not test unsupported values.

## Inspect the fixtures

The [Claude fixtures](../crates/fold-daemon/tests/fixtures/claude/) for 2.1.352 are `advisor_off`, `advisor_consult`, `advisor_resume`, `advisor_same_model`, and `subagent_background`. Check `system/init` for the version. The probe replaces paths, accounts, process IDs, and UUIDs. Metering lines retain only names and numbers.

## Re-run the probe

**Every run uses paid subscription capacity or API credit.** Get the account owner's authorization and set a spend limit first. Never run this in a production project or save production transcripts or credentials as fixtures.

The [ignored tests](../crates/fold-daemon/tests/claude_probe.rs) start the installed `claude` with the current login in a temporary project. They clear `ANTHROPIC_API_KEY` and `CLAUDE*` variables except the host's advisor-disable setting. They stop the processes they start.

From the checkout, run the metering probe:

```sh
FOLD_PROBE_RUNS=advisor,advisor_capability,subagent,effort FOLD_PROBE_OUT=/tmp/claude-probe \
  scripts/build-gate.sh cargo nextest run -p fold-daemon --test integration \
  --run-ignored only --no-capture -E 'test(=claude_probe::advisor_usage_probe)'
```

`--no-capture` shows field names and numbers, not model text or tool inputs. The probe also prints init keys containing `advisor` or `effort` so you can spot changes between releases.

| Variable | Purpose |
| --- | --- |
| `FOLD_PROBE_RUNS` | For `advisor_usage_probe`: `advisor`, `advisor_capability` (same or weaker model), `subagent`, or `effort`. |
| `FOLD_PROBE_OUT` | Destination for redacted fixtures. Use a separate folder to inspect a run before replacing saved fixtures. |
| `FOLD_PROBE_CLAUDE` | Binary to run. Defaults to `claude` on `PATH`. |
| `FOLD_PROBE_MODEL` | Caller model. Defaults to `haiku`. |
| `FOLD_PROBE_ADVISOR_MODEL` | Advisor for the `advisor` run. Defaults to `opus`. |
| `FOLD_PROBE_EFFORT_MODEL` and `FOLD_PROBE_EFFORT_CANONICAL` | Model and canonical name for the effort comparison. |

For ordinary stream fixtures, change the filter to `test(=claude_probe::claude_probe)` and choose from `main`, `resume`, `error`, `5m`, and `question` in `FOLD_PROBE_RUNS`. This test defaults to the fixture folder if you omit `FOLD_PROBE_OUT`.

If the host sets `CLAUDE_CODE_DISABLE_ADVISOR_TOOL`, the `advisor` run does not start. A run without a consultation is inconclusive, not evidence of zero usage.
