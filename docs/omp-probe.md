# Check an omp installation offline

This diagnostic tests a standalone **omp 19.8.2 or later** binary, not a fold worker. It neither enables omp in fold nor changes the default runtime. From the checkout on Linux x86-64, run:

```sh
scripts/build-gate.sh python3 -I scripts/omp_probe.py
```

The probe needs Python 3, `omp` on `PATH` and permission to create user, mount, PID and network namespaces. It fails rather than falling back to an ordinary session. It runs in an empty workspace with a temporary home, no network and no inherited credentials. Its trusted test extension supplies scripted replies in memory. The token figures are synthetic, not a price or a bill.

## Run a blind offline review

From the checkout on the same host, run:

```sh
scripts/build-gate.sh cargo build -p fold-daemon --example omp_review
scripts/build-gate.sh python3 -I scripts/review_trial.py
```

The trial compares a scripted Claude stream control and an isolated omp process with a scripted provider. Each receives the same frozen proposal excerpts, requirements and checks for two historical revisions. Only the scorer receives the expected findings. The omp process can ask for its packet once through `inspect_proposal`. It has no project checkout, daemon session or review authority. An unsupported tool request, wrong model, missing settlement, inconsistent usage or unclean exit prevents a successful result.

The scores check transport and scoring behavior, not model quality. Both scripts use the same pagination rule. The token counts are synthetic. This command cannot start a live comparison, change a proposal or enable omp workers.

## Check an assigned reviewer offline

With a development build and a separate development daemon, run `fld dev seed --omp-review --dir PATH --socket SOCKET`. Use a new disposable directory. This option requires the same Linux isolation and omp version as the probe. It does not require a provider account.

The seeded reviewer uses its own private `fld mcp` connection. The daemon checks the live process, session, proposal, exact version and review claim. The scripted omp child can request one bounded packet through `inspect_proposal`. It has no project files, daemon socket, login or authority to send a verdict. The worker checks its assignment again before reporting completion. A failed check fails the trial. The normal seed script supplies the demo verdict independently of the assessment.

## Run an authorized correction exercise

A live review uses the [project's selected accounts](accounts.md#omp-roles-on-any-provider). It can consume both subscriptions. Use a disposable host registry, a fresh project directory, an explicitly authorized usage limit and a separate watchdog. Never run this exercise in a production project.

Build `fold-cli` with the `dev-seed` feature. Run a private daemon with the same executable and an empty registry. Connect the approved accounts on that host. `python3 -I scripts/mixed_review.py --help` lists the required arguments. By default Claude Code builds and omp reviews: name the reviewer's omp model with `--reviewer-model` and the author's Claude Code model with `--author-model`. With `--builder-runtime omp` the task worker runs omp on `--builder-model` with `--builder-account`, and the reviewer runs Claude Code on `--reviewer-model`. The harness has no default model, and fold refuses a model that the selected login cannot run. The watchdog supplies `OK` plus a newline on a pipe before launch and at intervals shorter than 25 seconds. Closing the pipe stops the exercise. The harness limits execution to 30 minutes and requests a project pause on exit. `--max-usd` stops the exercise once the API-price equivalent that fold recorded for the two workers' finished turns passes the limit, or once a finished turn has no price. A turn in progress is not counted, so the watchdog's own time limit is the bound for a long turn.

Only the two dispatch leads use scripts to assign the work. The task worker writes the proposal: Claude Code by default, omp with `--builder-runtime omp`. The reviewer must read the proposal and each changed file before submitting its own decision. With `--legacy-port`, the author gets an initial pagination algorithm for a regression exercise. The reviewer gets the requirements and diff without a verdict. A first-pass approval is not a correction cycle. A reviewer may instead fix v1 in its own review checkout, as fold lets it: the fixed v2 under the reviewer's name then integrates on the reviewer's approval alone. A worker row may name the dated release of a Claude Code alias, such as `claude-haiku-4-5-20251001` for `claude-haiku-4-5`. `--smoke` gives the builder a one-line task instead, whose first approved version may integrate. `--probe-unknown-tool` asks only the builder to call a tool named `eval` that it is not offered; omp answers such a call itself with an error result, which goes back to the model, and the turn goes on. After a failure, inspect the current claim and proposal before using `--resume-interrupted-review`. Never run a second exercise to replay a committed decision.

A review session has a stable private directory. omp checks the working directory when it reopens the session, even when the session ID matches. Removing the directory or changing the native login can require a new conversation. fold retains the assignment and earlier decisions.

## Observed on 19.7.0 and 19.8.2

- RPC advertised a 1 MiB JSONL frame limit and a 64 MiB reassembly limit. Negotiation from v1 to v2 and recovery after a malformed line worked. **Live history is not durable history:** a 1,120,000-character reply arrived intact in ordered chunks, but only 500,000 characters, including a truncation notice, returned after restarting.
- `ready` preceded extension UI traffic. After `set_host_tools`, an actual host call arrived before its tool-start event. A queued `followUp` ran in transcript order, but its `prompt_result` arrived **before** the first prompt's result. Match by ID, not position. Both completed before `session_settled`; `get_state` distinguished busy from settled. `/session` completed locally in its acknowledgement. Per-message usage added up to the session totals.
- `abort` cancelled an outstanding host call before and after a private marker write. Both host cancellation and tool termination preceded settlement. A late reply did not replace the error, and cancellation did not undo the write.
- `open_session` resumed the requested conversation across processes. User messages and tool results, including both cancellations, survived. Two empty assistant interruption records and transient error IDs did not. An unknown ID succeeded with `resumed: false` and empty history.
- An extension could deny an ordinary write and could not answer again. Cancelling an RPC approval denied the write. Restricted-folder requests were not answerable by the extension even with UI enabled. With `--no-ui`, the write was refused without a dialog. In every case the decision was `approved: false` and a writable control file stayed unchanged. Closing stdin still required draining stdout before clean exit.
- On 19.8.2 an omp reviewer turns off the settings `tools.textToolCalls`, `contextPromotion` and `providers.anthropic.serverSideFallback`. 19.7.x cannot turn off its recovery of tool calls written as text, so a tool call quoted in a diff could run there; fold therefore requires 19.8.2.
- 19.8.2 adds fields that fold ignores: `supportsBashExcludeFromContext` in `ready`, `messageUpdates` in the `set_event_filter` reply, and `reasoning` and `total` in the session token totals. An empty built-in tool selection still injects `report_issue`.

A pass does **not** establish fold identity, permissions or claim renewal through host tools or private MCP. Human approval routing, background work after a prompt yields, detached job and service cleanup outside isolation, provider authentication and billing, and supervised recovery still need separate evidence. Do not use this probe to authorize production work.
