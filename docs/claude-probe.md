# Check what Claude Code reports about cost

fold measures the cost of a supervised Claude Code worker from the stream-json lines that Claude Code writes on stdout. It never reads transcript files for cost. This page records what **Claude Code 2.1.352** writes for the advisor, for each model and for subagents, and how fold uses each field. The recorded lines are the fixtures in `crates/fold-daemon/tests/fixtures/claude/` whose `system/init` line names `claude_code_version` 2.1.352: `advisor_off`, `advisor_consult`, `advisor_resume`, `advisor_same_model` and `subagent_background`. The probe that records them replaces every path, account, process id and UUID, and keeps only names and numbers of the metering lines.

## Observed fields

**`system/init`** names `claude_code_version` and the `model` of the session. The fixtures keep only these and the session id. The probe prints every other init key whose name contains "advisor" or "effort", so a re-run shows whether a newer Claude Code adds one.

**Result `total_cost_usd`** is the running total of the session in US dollars, at list price. A `--resume` goes on from the total that the session had, so fold charges a turn with what the total grew by, and a total of 0, such as the answer to an interrupt, changes nothing.

**Result `usage`** counts only the caller's own requests. In `advisor_consult` the caller's `input_tokens` is 4 while the advisor read 31,914 input tokens, so fold never adds the advisor's tokens to the turn's tokens again.

**Result `usage.iterations`** lists the requests of the turn: `"type": "message"` for a request of the caller, without a model, and `"type": "advisor_message"` with `model` and its own token counts for each consultation. In `advisor_consult` the list is a caller request, one `advisor_message` of `claude-opus-5-5` with 31,914 input and 94 output tokens, and a second caller request. The list is not always complete: a turn of several requests can list only the last one, and an interrupted turn (`error_during_execution`) lists none. fold therefore counts the advisor of a turn only when the turn succeeded and the list holds at least as many caller requests as `num_turns`. Otherwise the advisor of that turn is unavailable, never zero. A launch with the advisor tool turned off reports an empty list.

**Result `modelUsage`** holds each model's counts and `costUSD` for the whole session. A resumed process restores the rows of the models that the session used before, such as the advisor's model, with fewer keys (no `canonicalModel`, `costBasis` or `provider`). fold reads it only for each model's context window.

**Result `model_usage_since_last_result`** holds each model's counts and `costUSD` since the previous result of the same process: `inputTokens`, `outputTokens`, `cacheReadInputTokens`, `cacheCreationInputTokens` with its split into `cacheCreationEphemeral5mInputTokens` and `cacheCreationEphemeral1hInputTokens`, `thinkingTokens`, `webSearchRequests`, `contextWindow`, `maxOutputTokens`, `canonicalModel`, `provider` and `costBasis` (`list`). An advisor on its own model gets its own row: in `advisor_consult` the `claude-haiku-5-5` caller has $0.00384047 and the `claude-opus-5-5` advisor $0.12953600 of the turn's $0.13337647. The first result of a resumed process counts from the start of that process, not from the last result of the session. fold stores these rows with the turn only when their dollars add up to the turn's cost, and takes an advisor's own dollars from them only when the advisor's model has a row that is neither the caller's model nor a subagent's model.

**Same-model advisor.** When `advisorModel` is the caller's own model, Claude Code still runs the consultation: `advisor_same_model` shows an `advisor_message` of `claude-opus-5-5` with 31,201 input and 311 output tokens in a turn of `claude-opus-5-5` that cost $0.27198460. `modelUsage` and `model_usage_since_last_result` then merge the advisor into the caller's single row, so the advisor's tokens are known but its dollars are not separable. Each consultation reads the caller's whole context again on the same model, so fold turns the advisor tool off (`CLAUDE_CODE_DISABLE_ADVISOR_TOOL=1`) for a worker whose advisor is its own model.

**Result `subagent_stats`** counts the subagents of the session, not of the turn: `spawned`, `completed`, `failed`, `killed` by `parent`, `system` and `user`, `started_in_background`, `spawned_by_subagents`, `max_depth`, `requested`, `refused` and `by_type`. In `subagent_background` one background subagent stays counted as spawned and not ended across two results and is completed at the third. fold counts the subagent requests of a turn only when every spawned subagent has ended at the result and none was still running at the previous one.

**Nested assistant frames.** A subagent's requests arrive as assistant frames with `parent_tool_use_id`. Claude Code writes one frame for each content block, so one request can appear in several frames with the same `message.id`. fold counts one request for each message id and model, and leaves a turn's subagent requests unknown when one id names two models or a frame has no id. Their tokens are never added to the turn: the turn's tokens are the result's `usage`.

**Effort.** No fixture holds an effort level, because Claude Code writes none on the wire, so fold cannot measure the level a turn ran at. fold passes `--effort` when a role sets an effort and passes nothing otherwise, which leaves Claude Code's own default. The `effort` run of the probe starts the same prompt at the same and at different levels and compares their prompt caches, since only a start at the same level reads the cache of another, and it prints the lines of Claude Code's stderr that name an effort. No fixture of this run is checked in, so which carrier wins (`--effort`, `effortLevel` in a settings file, or a per-model `effortLevel` under `modelSettings`) is known only from a re-run. The run tries no value that Claude Code does not know, so what such a value does is not measured.

## Re-run the probe

The probes are ignored tests in `crates/fold-daemon/tests/claude_probe.rs`. They start the installed `claude` with the user's existing login in a fresh temporary project and harmless prompts, remove `CLAUDE*` variables (except the host's advisor disable) and `ANTHROPIC_API_KEY` from the child's environment, and stop every process they start.

`claude_probe` records the stream fixtures of an ordinary turn, a resume, an error, a 5-minute cache and a question. `advisor_usage_probe` records the metering of the advisor (`advisor`), an advisor on the caller's own model and on a weaker model (`advisor_capability`), subagents (`subagent`) and effort carriers (`effort`). It prints field names and numbers only, never model text or tool input.

From the checkout, run:

```sh
FOLD_PROBE_RUNS=advisor,advisor_capability,subagent,effort FOLD_PROBE_OUT=/tmp/claude-probe \
  scripts/build-gate.sh cargo nextest run -p fold-daemon --test integration \
  --run-ignored only --no-capture -E 'test(=claude_probe::advisor_usage_probe)'
```

`--no-capture` shows what the probe prints. `FOLD_PROBE_CLAUDE` names the binary (default `claude` on `PATH`), `FOLD_PROBE_MODEL` the caller (default `haiku`), `FOLD_PROBE_ADVISOR_MODEL` the advisor of the `advisor` run (default `opus`), `FOLD_PROBE_EFFORT_MODEL` and `FOLD_PROBE_EFFORT_CANONICAL` the model of the `effort` run, and `FOLD_PROBE_OUT` the folder for the redacted fixtures. For `claude_probe`, use the filter `test(=claude_probe::claude_probe)`; its `FOLD_PROBE_RUNS` chooses among `main`, `resume`, `error`, `5m` and `question`, and `FOLD_PROBE_OUT` defaults to the fixture folder.

A run without a consultation is inconclusive, not evidence of zero advisor usage. With `CLAUDE_CODE_DISABLE_ADVISOR_TOOL` set on the host, the `advisor` run does not start.

**Every probe run is paid.** It uses the signed-in account's subscription or API credit. Run a probe only with the owner's authorisation and a spend limit, never in a production project and never with production transcripts or credentials as fixtures.
