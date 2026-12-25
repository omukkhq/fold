# Check an omp installation offline

Start with the standalone probe. It checks the installed binary without signing in, starting a fold worker, or changing the project's runtime. For project setup, see [omp roles](accounts.md#omp-roles-on-any-provider).

| Check | What it tests | Provider access |
| --- | --- | --- |
| [Standalone probe](#run-the-standalone-probe) | RPC, sessions, cancellation, and permissions | Offline |
| [Blind review](#run-a-blind-offline-review) | Transport and scoring with the same inputs | Offline |
| [Assigned reviewer](#check-an-assigned-reviewer-offline) | A development daemon's assignment checks | Offline |
| [Correction exercise](#run-an-authorized-correction-exercise) | A real author and reviewer working through a proposal | Live, potentially paid on both accounts |

## Run the standalone probe

Use Linux x86-64, Python 3, and a standalone **omp 19.8.2 or later** on `PATH`. You need permission to create user, mount, PID, and network namespaces. From the checkout, run:

```sh
scripts/build-gate.sh python3 -I scripts/omp_probe.py
```

The probe creates an empty workspace and temporary home with no network or inherited credentials. If it cannot isolate the process, it stops. A trusted extension supplies scripted replies in memory. Token counts are synthetic, not a bill.

## Run a blind offline review

On the same host, run:

```sh
scripts/build-gate.sh cargo build -p fold-daemon --example omp_review
scripts/build-gate.sh python3 -I scripts/review_trial.py
```

The trial compares a scripted Claude stream with an isolated omp process using a scripted provider. Both receive the same proposal excerpts, requirements, and checks for two historical revisions. Only the scorer knows the expected findings. Both scripts use the same pagination rule.

The omp process can call `inspect_proposal` once for its packet. It has no project checkout, daemon session, or review authority. The trial fails on unsupported tool requests, an unexpected model, missing settlement, inconsistent usage, or an unclean exit.

**The scores measure transport and scoring, not model quality.** This trial uses synthetic token counts. It cannot start a live comparison, change a proposal, or enable omp workers.

## Check an assigned reviewer offline

Use a development build, a separate development daemon, and a new disposable directory. The same Linux isolation and omp version requirements apply. You do not need a provider account.

Run `fld dev seed --omp-review --dir PATH --socket SOCKET` with the disposable directory and the development daemon's socket.

1. The seeded reviewer connects privately through `fld mcp`. The daemon checks the live process, session, proposal, exact version, and review claim.
2. The scripted omp child can request one bounded packet with `inspect_proposal`. It has no project files, daemon socket, login, or authority to submit a verdict.
3. The worker checks the assignment again before reporting completion. Any failed check fails the trial. The normal seed script supplies the demo verdict independently.

## Run an authorized correction exercise

**This is a live review. It can consume both subscriptions.** Never run it in a production project. Get an explicit usage limit and use a separate watchdog, disposable host registry, and fresh project directory.

### Prepare the host

1. Build `fold-cli` with the `dev-seed` feature. Start a private daemon with that binary and an empty registry.
2. Connect the [approved accounts](accounts.md#omp-roles-on-any-provider) on that host.
3. Run `python3 -I scripts/mixed_review.py --help` for the required arguments. Choose a pairing below. There are no default models. fold refuses a model the selected login cannot run.
4. Configure the watchdog to send `OK` followed by a newline through a pipe before launch and at intervals shorter than 25 seconds. Closing the pipe stops the exercise. The harness limits the run to 30 minutes and requests a project pause on exit.

| Builder and reviewer | Arguments |
| --- | --- |
| Claude Code builds, omp reviews (default) | Set `--author-model` for Claude Code and `--reviewer-model` for omp. |
| omp builds, Claude Code reviews | Set `--builder-runtime omp`, `--builder-model`, `--builder-account`, and the Claude Code `--reviewer-model`. |

`--max-usd` stops the exercise when the two workers' completed turns exceed the API-price limit or a completed turn has no price. It cannot count a turn in progress. Use the watchdog's time limit to bound long turns.

### Interpret the result

Scripts handle only the two dispatch leads. The task worker writes the proposal. The reviewer must inspect the proposal and each changed file before submitting its decision. A worker record can show a dated model name such as `claude-haiku-4-5-20251001` for the alias `claude-haiku-4-5`.

- `--legacy-port` gives the author an initial pagination algorithm for a regression exercise. The reviewer gets the requirements and diff without a verdict. A first-pass approval does not demonstrate a correction cycle. The reviewer can fix v1 in its own checkout. Its approval alone can then integrate the corrected v2 under its name.
- `--smoke` gives the builder a one-line task. The first approved version can integrate.
- `--probe-unknown-tool` asks only the builder to call an unavailable tool named `eval`. omp returns an error to the model and continues the turn.

After a failure, inspect the current claim and proposal before using `--resume-interrupted-review`. Never start a second exercise to replay a committed decision.

Keep the session's private directory intact. omp checks the working directory on resume even when the session ID matches. Removing the directory or switching native logins can require a new conversation. fold retains the assignment and previous decisions.

## Observed on 19.7.0 and 19.8.2

### Frames and history

RPC advertised a 1 MiB JSONL frame limit and a 64 MiB reassembly limit. Negotiation from v1 to v2 and recovery after a malformed line both worked.

**A complete live reply can become a truncated history entry.** A 1,120,000-character reply arrived intact in ordered chunks. Only 500,000 characters, including a truncation notice, returned after restart.

`open_session` restored the requested conversation across processes. User messages and tool results, including both cancellations, survived. Two empty assistant interruption records and transient error IDs did not. An unknown ID returned success with `resumed: false` and empty history.

### Ordering and cancellation

- **Match results by ID, not position.** A queued `followUp` ran in transcript order, but its `prompt_result` arrived before the first prompt's result.
- `ready` arrived before extension UI traffic. After `set_host_tools`, a host call arrived before its tool-start event.
- Both prompts finished before `session_settled`. `get_state` distinguished busy from settled. `/session` completed locally in its acknowledgement. Per-message usage matched session totals.
- `abort` cancelled an outstanding host call both before and after a private marker write. Host cancellation and tool termination preceded settlement. A late reply did not replace the error. Cancellation did not undo the write.

### Permissions and shutdown

An extension could deny an ordinary write but could not answer twice. Cancelling an RPC approval denied the write. The extension could not answer restricted-folder requests, even with UI enabled. With `--no-ui`, omp refused the write without a dialog.

Every case returned `approved: false` and left a writable control file unchanged. After closing stdin, the caller still had to drain stdout for a clean exit.

### Why fold requires 19.8.2

On 19.8.2, the reviewer disables `tools.textToolCalls`, `contextPromotion`, and `providers.anthropic.serverSideFallback`. Versions 19.7.x cannot disable recovery of tool calls from text. A quoted tool call in a diff could run on those versions.

fold ignores several extra fields in 19.8.2: `supportsBashExcludeFromContext` in `ready`, `messageUpdates` in the `set_event_filter` response, and `reasoning` and `total` in the session token totals. An empty built-in tool selection still injects `report_issue`.

## What a pass does not prove

The standalone probe does not verify fold identity, permissions, or claim renewal through host tools or private MCP. It also does not establish human approval routing, background execution after a prompt yields, cleanup of detached jobs and services outside isolation, provider authentication or billing, or supervised recovery. Do not use it to authorize production work.
