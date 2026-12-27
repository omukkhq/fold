## When to read this file

Read this file before you build, review or plan a change at a trust boundary: a place where input or an action from a less trusted actor reaches code that acts with more authority. A diff or a task is at a trust boundary when it touches rights or roles, sessions or tokens, file paths, process or command execution, database queries, the parsing of untrusted input, secrets, uploads, exports or imports, webhooks or outgoing URLs, or text that a model or an agent reads as instructions. The method is the same for every project and every language.

## The gate for a concern

A security concern is real only when you can name all six of these:

- the lower-trust actor, such as an anonymous user, another tenant, a member without the role, or the author of a file or a message;
- the input or the action that this actor controls;
- the control that should stop it, such as an authorisation check, an escape, a path check or a limit;
- the boundary that the input crosses, from that actor to more authority or to data of somebody else;
- the affected principal or resource: another user, another tenant, the server, a secret;
- the concrete result: what that actor reads, changes or runs that they could not before.

When one of the six is missing, the concern does not block. A missing best practice with no affected party is a hardening note, and a hardening note never blocks. An actor who can only harm their own data or their own session crosses no boundary. When one layer already stops the attack, a missing second layer is a hardening note too.

## Three outcomes

Every concern ends in one of three outcomes.

- **Blocking**: you traced the input from its entry to its sink, with `file:line` for each step, and you saw the result in a test or read it in the code without a gap.
- **Not verified**: one exact fact outside the source decides it, such as a deployment setting, a provider, a proxy, a browser behaviour or an identity setting. Name that fact and how its owner can check it, then send a `create_request` to that owner or tell your lead. Give no priority, and never assume that the fact is present or that it is absent.
- **Dropped**: the source shows a control that stops it, or the claim has no affected party.

Never state a stronger effect than the one you saw. A crash is not code execution. Ordinary heavy use is not an availability attack. An action against the actor's own data is not a privilege gain.

## Priority

Give a priority from the result you proved, not from the worst result you can imagine. Keep certainty apart from priority: a Not verified concern has no priority.

- **Critical**: an actor with no authentication gets code execution, full access to the data, or control of any account.
- **High**: an actor fully defeats an explicit control with real consequences, such as an authentication bypass, a read or a write across tenants, or a stored script that runs for other users.
- **Medium**: a real violation with a small blast radius, or one that needs uncommon conditions.
- **Low**: the leak of internals that are not secret, or an effect that needs long effort for little gain.

The test: can you state the concrete damage in one sentence? If you cannot, the priority is lower.

## What to read for

**Input that reaches a sink.** Follow each untrusted value to the places where it becomes a query, a shell command, a file path, a template, a URL, a deserialised object or a log line. Follow it through keys, field names and metadata too, and through data that was stored safely and is used later in a different place. Ask: where does this value stop being data?

**Access control.** Find every path to the same effect: single and batch, bulk, import and export, retry and resume. Look for a request field that overrides the control, for authentication without authorisation, and for an actor taken from the request body and not from the session. The role must come from the store on each request, and a record the caller may not see must get the same answer as a missing one. Ask: which path to this effect has no check?

**Files and paths.** Look for traversal with `..`, symbolic and hard links, a check that is followed by a second open of the path, archive entries with paths, temporary files in shared folders, and file modes. Ask: can the name that was checked differ from the file that is opened?

**Secrets and cryptography.** Look for weak randomness for tokens, hard-coded values, secrets in logs, error text and URLs, comparisons that leak timing, and a failure path that falls back to no protection. Ask: what does an attacker learn when this step fails?

**State and logic.** Look for steps that can be skipped, replayed or reordered, partial failure between two writes, races between a check and the act, negative, zero and overflowing numbers, expiry and clock edges, and the defaults when a setting or a dependency is missing. Ask: what happens if the steps arrive in a different order?

**Data leaks.** Look at export, backup, search, preview and error text, at timing that answers a question, and at deleted or draft data in results. Ask: what can a caller learn that the main view hides?

**Processes and the supply chain.** Look for commands built from input, a child process that inherits the full environment, and dependency, build, CI and release steps that run input from outside the project. Ask: whose code runs here, and with which secrets?

**Exposed services.** Look for a container, compose file or dev server that publishes a port on every network, such as `5432:5432` or `0.0.0.0`, with a default or empty password. Bind it to `127.0.0.1:HOST:CONTAINER`. Ask: who on the network can reach this port?

**Availability.** Look for unbounded input, loops and queues. Judge them by the bound in the code, never by a load test against a live shared service. Ask: what limits this, and where is that limit enforced?

**Text that models and agents read.** For a product with models or tools, a prompt is not a boundary. Message text, tool text, file text and model output are untrusted input. An approval binds the exact action and its arguments, delegated work gets the least authority that does the job, and each memory or retrieval source has writers whose trust you must check. Ask: who wrote this text, and what can it make the model do?

## The smallest check that settles a claim

Settle a claim with the smallest check that shows the effect: an existing test, a small harness, or dummy data. Use no live endpoint, no real credential and no stress test, and stop at the minimum effect that proves the claim. Record the command, the input and the result, so somebody else can run it again.

## The fix

Name the invariant that the code must keep, such as "a member reads only the records of their own tenant". Make the narrowest change at the last trusted decision, where the effect happens, not in a caller that another path can skip. Add a test that fails on the old code. Then search the code for every other instance of the same root cause and fix or report each one.

## Writing one concern

Write each concern in one short block:

- **Where**: `file:line` of the sink, and of the entry when it is in another file.
- **Boundary**: the actor, the control and the principal it affects.
- **Result**: what you saw, and the test or the code that shows it.
- **Fix**: the invariant and the narrowest change.
- **Outcome**: Blocking with its priority, Not verified with the fact that decides it, or Dropped with its reason.

## Neutral titles

A security weakness stays hidden until its fix is in the code. Titles and names leave the project in notices, such as chat messages and webhooks, that a wider group reads. So for a security finding, no title or label names the weakness, its class or its file until the fix is integrated. A worker keeps its proposal title and its change message neutral; a lead or a planner also keeps neutral each task title, parent task title, label and request title that it sets. Write a neutral title, such as "Security fix S-3 (backend)", where the number counts the security findings of that review or audit. Put the trace, the result and the fix only in the description, the intent and the review text, which notices do not carry. A finding that is not a security weakness keeps a normal title.
