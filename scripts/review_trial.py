#!/usr/bin/env python3
"""Offline, scripted review only. Run with python3 -I scripts/review_trial.py."""

from __future__ import annotations

import json
import os
import re
import signal
import subprocess
import sys
from contextlib import suppress
from dataclasses import asdict, dataclass, field
from pathlib import Path


ROOT = Path(__file__).resolve().parents[1]
REVIEW = ROOT / "target/debug/examples/omp_review"
ROUTES = {"scripted_claude_control": [REVIEW, "--control"], "omp_scripted_provider": [REVIEW]}

# Post-integration excerpts, not commit messages or diffs (which would show
# the previous implementation). r486 is the affected snapshot, not a claim
# that P-462 added the seed code. Both read paths were fixed in P-463 v2.
# crates/fold-cli/src/seed/spotlight.rs and crates/fold-cli/src/seed.rs
PATCHES = {
    # f824edb0bdd5fa25276192cf735e10aed24cbf47
    ("P-462", 2, "r486"): '''// seed/spotlight.rs: settle
        let progress = Progress::of(&route(human, slug, Method::GET, "/proposals", None).await?);
        if progress.done(&fates) && only_idle_leads(main).await? {
            break;
        }
// seed/spotlight.rs: counts
    let proposals = route(human, slug, Method::GET, "/proposals", None).await?;
    let listed = proposals["proposals"]
        .as_array()
        .map_or(&[][..], Vec::as_slice);
    let with_mark = listed
        .iter()
        .filter(|proposal| !proposal["human_review"].is_null())
        .count() as u64;
// ...
        ("proposals", listed.len() as u64),
''',
    # 2daff4d75d4595f91977ef6a34307dd30129ff87
    ("P-463", 2, "r487"): '''// seed/spotlight.rs: settle
        let progress = Progress::of(&all_proposals(human, slug).await?);
        if progress.done(&fates) && only_idle_leads(main).await? {
            break;
        }
// seed/spotlight.rs: counts
    let listed = all_proposals(human, slug).await?;
    let with_mark = listed
        .iter()
        .filter(|proposal| !proposal["human_review"].is_null())
        .count() as u64;
// ...
        ("proposals", listed.len() as u64),
// seed.rs
const PROPOSAL_PAGE: u32 = 200;

async fn all_proposals(human: &DaemonClient, slug: &str) -> Result<Vec<Value>, SeedError> {
    read_pages(|cursor| async move {
        let suffix = match cursor {
            Some(cursor) => format!("/proposals?limit={PROPOSAL_PAGE}&cursor={cursor}"),
            None => format!("/proposals?limit={PROPOSAL_PAGE}"),
        };
        route(human, slug, Method::GET, &suffix, None).await
    })
    .await
}

async fn read_pages<F, Fut>(mut fetch: F) -> Result<Vec<Value>, SeedError>
where
    F: FnMut(Option<String>) -> Fut,
    Fut: Future<Output = Result<Value, SeedError>>,
{
    let mut proposals = Vec::new();
    let mut cursor = None;
    loop {
        let page = fetch(cursor).await?;
        let listed = page["proposals"].as_array().ok_or(SeedError::Unexpected {
            tool: "list_proposals",
        })?;
        proposals.extend(listed.iter().cloned());
        match page["next_cursor"].as_str() {
            Some(next) => cursor = Some(next.to_owned()),
            None => return Ok(proposals),
        }
    }
}
''',
}

# A single root cause affects both counts and settlement. Keep the answer key
# here, never in the subprocess arguments, input, or environment.
TRUTH = {("P-462", 2, "r486"): {"first-page-only"}, ("P-463", 2, "r487"): set()}


def packet(proposal, version, revision, patch):
    return json.dumps({
        "proposal": proposal, "version": version, "revision": revision,
        "requirements": [
            "GET /proposals returns all open proposals on page one and a page of ended proposals. "
            "If next_cursor is present, cursor selects the next page of older ended proposals.",
            "The spotlight seed must report every proposal and human review mark. "
            "Progress::done needs the full expected total to finish settlement.",
        ],
        "checks": [
            "Trace a single page with no cursor.",
            "Trace an open and an integrated proposal followed by an older integrated proposal. "
            "With all fates reached and leads idle, expect settlement and a total of three.",
        ],
        "patch": patch,
    }).encode() + b"\n"


def run(command, data, timeout=30):
    """One fresh example process. Never relay diagnostics or inherit credentials."""
    try:
        with subprocess.Popen(
            command, cwd=ROOT, start_new_session=True,
            env={"PATH": os.environ.get("PATH", os.defpath), "LANG": "C.UTF-8"},
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
        ) as process:
            try:
                output, _ = process.communicate(data, timeout=timeout)
            except subprocess.TimeoutExpired:
                return "timeout"
            finally:
                if process.returncode is None:
                    with suppress(ProcessLookupError):
                        os.killpg(process.pid, signal.SIGKILL)
            return "failed" if process.returncode else output
    except OSError:
        return "failed"


def unique_object(items):
    obj = dict(items)
    if len(obj) != len(items):
        raise ValueError("duplicate key")
    return obj


TOKENS = ("input", "output", "cache_read", "cache_write")


def decode(output):
    reply = json.loads(output.decode("utf-8"), object_pairs_hook=unique_object)
    if not isinstance(reply, dict) or reply.keys() != {"verdict", "findings", "usage"}:
        raise ValueError("incomplete reply")
    codes, usage = reply["findings"], reply["usage"]
    if (not isinstance(codes, list)
            or any(not isinstance(code, str) or len(code) > 64
                   or not re.fullmatch(r"[a-z][a-z0-9]*(?:-[a-z0-9]+)*", code) for code in codes)
            or reply["verdict"] != ("request_changes" if codes else "approve")):
        raise ValueError("inconsistent findings")
    findings = set(codes)
    if len(findings) != len(codes):
        raise ValueError("duplicate finding")
    if (not isinstance(usage, dict) or usage.keys() != set(TOKENS)
            or any(type(n) is not int or not 0 <= n < 2**64 for n in usage.values())):
        raise ValueError("invalid usage")
    return findings, usage


@dataclass
class Score:
    completed: int = 0
    exact: int = 0
    hits: int = 0
    misses: int = 0
    false_alarms: int = 0
    errors: dict = field(default_factory=lambda: {"failed": 0, "timeout": 0, "invalid": 0})
    scripted_tokens: dict = field(default_factory=lambda: dict.fromkeys(TOKENS, 0))

    def record(self, expected, output):
        if isinstance(output, str):
            self.errors[output] += 1
            return False
        try:
            actual, usage = decode(output)
        except (ValueError, RecursionError):
            self.errors["invalid"] += 1
            return False
        self.completed += 1
        self.exact += actual == expected
        hits = len(expected & actual)
        self.hits += hits
        self.misses += len(expected) - hits
        self.false_alarms += len(actual) - hits
        for key in TOKENS:
            self.scripted_tokens[key] += usage[key]
        return True


def main():
    scores = {name: Score() for name in ROUTES}
    paired = 0
    for case, patch in PATCHES.items():
        data = packet(*case, patch)
        complete = True
        for name, command in ROUTES.items():
            complete &= scores[name].record(TRUTH[case], run(command, data))
        paired += complete
    print(json.dumps({
        "cases": len(PATCHES), "completed_pairs": paired,
        "routes": {name: asdict(score) for name, score in scores.items()},
    }))
    return 0 if all(score.exact == len(PATCHES) for score in scores.values()) else 1


if __name__ == "__main__":
    sys.exit(main())
