#!/usr/bin/env python3
"""Exercise supported omp builds without a login, network, project, or fold daemon.

Linux: scripts/build-gate.sh python3 -I scripts/omp_probe.py
Requires a standalone omp binary and permission to create user namespaces.
"""

from __future__ import annotations

import base64
import json
import os
import pwd
import re
import shutil
import signal
import subprocess
import sys
import tempfile
from contextlib import contextmanager
from pathlib import Path


# A new network namespace has no routes (not even loopback). A new PID
# namespace dies with its init, including any descendants outside its group.
# Mount only runtime libraries, devices, the executable, fixture and fresh home.
# Never fall back to --offline alone: it still permits provider calls.
SANDBOX = """
root=$1; home=$2; omp=$3; fixture=$4; shift 4
mount -t tmpfs -o size=512m tmpfs "$root"
cd "$root"
mkdir lib lib64 dev proc tmp work home
touch omp fixture.js dev/null dev/zero dev/urandom
for path in lib lib64 proc dev/null dev/zero dev/urandom; do
    mount --bind /$path "$path"
done
mount --bind "$omp" omp
mount --bind "$fixture" fixture.js
for path in lib lib64 omp fixture.js; do
    mount -o remount,bind,ro "$path"
done
mount --bind "$home" home
ulimit -c 0
# Bun extracts a large embedded native addon on first launch.
ulimit -d 2097152
ulimit -f 1048576
ulimit -t 15
# Check the same read-only bind mount that will serve the RPC session.
if [ "${FOLD_REVIEW_STDIO:-}" = 1 ]; then
    version=$(chroot . /omp --version </dev/null) || exit 1
    case "$version" in
        omp/*.*.*) ;;
        *) exit 1 ;;
    esac
    numbers=${version#omp/}
    major=${numbers%%.*}
    rest=${numbers#*.}
    minor=${rest%%.*}
    patch=${rest#*.}
    for part in "$major" "$minor" "$patch"; do
        case "$part" in
            ''|*[!0-9]*) exit 1 ;;
        esac
        [ ${#part} -le 9 ] || exit 1
    done
    # The oldest supported omp is 19.8.2.
    if [ "$major" -lt 19 ] || { [ "$major" -eq 19 ] && { [ "$minor" -lt 8 ] ||
        { [ "$minor" -eq 8 ] && [ "$patch" -lt 2 ]; }; }; }; then
        exit 1
    fi
fi
exec chroot . /omp "$@"
"""
FRAME = 1 << 20
LOGICAL = 4 * FRAME  # Deliberately lower than the advertised 64 MiB ceiling.
MODEL = "fold-probe/scripted"
RPC_FLAGS = (
    "--mode", "rpc", "--cwd", "/work", "--model", MODEL,
    "--trusted-extension", "/fixture.js", "--offline", "--no-title", "--no-lsp",
    "--no-skills", "--no-rules", "--no-context-files", "--no-pty",
    "--approval-mode", "always-ask", "--config", "/home/probe.yml",
)
TOOL = {
    "name": "probe_echo", "label": "Probe", "description": "Echo the test marker",
    "loadMode": "essential",
    "parameters": {
        "type": "object", "properties": {"text": {"type": "string"}},
        "required": ["text"], "additionalProperties": False,
    },
}


class Failure(Exception):
    pass


def require(ok, reason):
    if not ok:
        raise Failure(reason)


def timeout(*_):
    raise Failure("time limit reached")


@contextmanager
def child(home, *args, review=False):
    env = {"HOME": "/home", "PATH": "/usr/bin:/bin:/usr/sbin:/sbin", "LANG": "C.UTF-8"}
    if review:
        # The supervisor may clear its environment. Never take a binary path
        # from a proposal, a project, HOME, PATH or an RPC argument.
        local = Path(pwd.getpwuid(os.getuid()).pw_dir) / ".local/bin"
        omp = shutil.which("omp", path=f"{local}:/usr/local/bin:/usr/bin")
        env["FOLD_REVIEW_STDIO"] = "1"
    else:
        omp = shutil.which("omp")
    require(omp, "standalone omp not found")
    cmd = [
        "unshare", "-Urnmpf", "--kill-child", "--mount-proc", "/bin/sh", "-ceu", SANDBOX,
        "sh", str(home.parent / "root"), str(home), os.path.abspath(omp),
        str(Path(__file__).resolve().with_suffix(".js")), *args,
    ]
    with subprocess.Popen(
        cmd, cwd=home.parent, start_new_session=not review, env=env,
        stdin=None if review else subprocess.PIPE, stdout=None if review else subprocess.PIPE,
        stderr=subprocess.DEVNULL,
    ) as proc:
        try:
            yield proc
            if not review:
                proc.stdin.close()
                require(not proc.stdout.read(1), "unexpected output on shutdown")
                require(proc.wait(timeout=3) == 0, "unclean exit")
        finally:
            if proc.poll() is None:
                if review:
                    proc.kill()  # unshare --kill-child tears down the PID namespace
                else:
                    os.killpg(proc.pid, signal.SIGKILL)


def decode(data):
    frame = json.loads(data.decode("utf-8"))
    require(isinstance(frame, dict) and isinstance(frame.get("type"), str), "invalid RPC frame")
    return frame


class Rpc:
    def __init__(self, process):
        self.process = process
        self.sequence = 0
        self.chunks = 0
        self.usage = 0
        ready = self.line()
        require(ready["type"] == "ready" and ready["protocolVersion"] == 1
                and 2 in ready["supportedProtocolVersions"] and ready["maxFrameBytes"] == FRAME
                and ready["maxReassembledFrameBytes"] == 64 * FRAME, "unexpected ready frame")
        version = self.call("negotiate_protocol", protocolVersion=2)
        require(version["protocolVersion"] == 2, "protocol v2 not selected")
        process.stdin.write(b"{broken\n")
        process.stdin.flush()
        error = self.event("response")
        require(error["command"] == "parse" and error["success"] is False, "invalid line accepted")
        self.session_id = self.check_state(True)

    def line(self):
        data = self.process.stdout.readline(FRAME + 1)
        require(data, "unexpected EOF (check Linux isolation and omp startup)")
        require(len(data) <= FRAME and data.endswith(b"\n"), "oversized or partial frame")
        return decode(data)

    def frame(self):
        frame = self.line()
        if frame["type"] != "rpc_chunk":
            return frame
        header = frame["chunkId"], frame["count"], frame["byteLength"]
        key, count, size = header
        require(isinstance(key, str) and key and 1 < count <= 32 and FRAME <= size <= LOGICAL,
                "invalid chunk header")
        data = bytearray()
        for index in range(count):
            if index:
                frame = self.line()
            require(frame["type"] == "rpc_chunk" and frame["index"] == index
                    and header == (frame["chunkId"], frame["count"], frame["byteLength"]),
                    "interrupted or disordered chunks")
            data.extend(base64.b64decode(frame["data"], validate=True))
            require(len(data) <= size, "chunk overflow")
        require(len(data) == size, "incomplete chunks")
        self.chunks += 1
        return decode(data)

    def send(self, kind, **fields):
        self.sequence += 1
        request_id = str(self.sequence)
        self.write(type=kind, id=request_id, **fields)
        return request_id

    def write(self, **frame):
        self.process.stdin.write(json.dumps(frame).encode() + b"\n")
        self.process.stdin.flush()

    def event(self, *expected):
        while True:
            frame = self.frame()
            kind = frame["type"]
            if kind == "extension_ui_request" and frame["method"] in {"setWidget", "setStatus", "notify"}:
                continue
            if kind in expected:
                return frame
            if kind == "message_end" and frame["message"]["role"] == "assistant":
                message = frame["message"]
                require(message["provider"] + "/" + message["model"] == MODEL, "unexpected provider")
                usage = message["usage"]
                if message["stopReason"] == "aborted":
                    require(usage["totalTokens"] == 0, "unexpected interruption usage")
                    continue
                require(message["stopReason"] in ("toolUse", "stop"), "scripted turn failed")
                require([usage[k] for k in ("input", "output", "cacheRead", "cacheWrite")]
                        == [11, 3, 2, 1] and usage["cost"]["total"] == 0, "incremental usage changed")
                self.usage += 1
            elif kind == "notice":
                require(frame["level"] != "error", "omp reported an error")
            elif kind not in {"message_start", "message_update", "message_end", "agent_start",
                              "agent_end", "turn_start", "turn_end", "available_commands_update",
                              "queue_update", "advisor_cost_changed", "session_info_update", "command_output"}:
                raise Failure("unexpected event while awaiting " + "/".join(expected))

    def call(self, kind, **fields):
        request_id = self.send(kind, **fields)
        reply = self.event("response")
        require(reply["command"] == kind and reply["id"] == request_id and reply["success"] is True,
                "failed or mismatched " + kind)
        return reply.get("data")

    def check_state(self, settled):
        state = self.call("get_state")
        require(state["model"]["provider"] + "/" + state["model"]["id"] == MODEL,
                "scripted model unavailable or substituted")
        require(state["isSettled"] is settled and state["hasPendingAsyncWork"] is False,
                "unexpected settlement state")
        return state["sessionId"]

    def prompt(self, message, **fields):
        reply = self.call("prompt", message=message, **fields)
        require(not reply or reply.get("agentInvoked") is not False, "unexpected local response")
        return str(self.sequence)

    def finish(self, *request_ids):
        # A follow-up can share a yield with its predecessor, and report first.
        pending = set(request_ids)
        for _ in request_ids:
            result = self.event("prompt_result")
            require(result["id"] in pending and result["status"] == "completed"
                    and result["agentInvoked"] is True and result["sessionSettled"] is True,
                    "mismatched or incomplete prompt")
            pending.remove(result["id"])
        self.event("session_settled")
        self.check_state(True)

    def start_tool(self, name, marker):
        frame = self.event("tool_execution_start")
        require(frame["toolName"] == name and frame["toolCallId"] == marker, "tool start mismatch")

    def host(self, marker):
        # In omp 19.7.0 and later the host request can arrive before tool_execution_start.
        call = self.event("host_tool_call")
        self.start_tool("probe_echo", marker)
        require(call["toolName"] == "probe_echo" and call["toolCallId"] == marker
                and call["arguments"] == {"text": marker}, "host call mismatch")
        return call["id"]

    def check_usage(self):
        stats = self.call("get_session_stats")
        tokens = stats["tokens"]
        require([tokens[k] for k in ("input", "output", "cacheRead", "cacheWrite")]
                == [n * self.usage for n in (11, 3, 2, 1)] and stats["cost"] == 0,
                "cumulative usage mismatch")


@contextmanager
def session(home, *flags):
    with child(home, *RPC_FLAGS, "--tools", "write", *flags) as process:
        rpc = Rpc(process)
        yield rpc
        process.stdin.close()
        while process.stdout.peek(1):
            frame = rpc.frame()
            require(frame["type"] == "extension_ui_request" and frame["method"] == "setWidget",
                    "unexpected event during shutdown")


def ordered(rpc):
    require(rpc.call("set_host_tools", tools=[TOOL])["toolNames"] == ["probe_echo"],
            "host tool not registered")
    first = rpc.prompt("first")
    host = rpc.host("first")
    second = rpc.prompt("second", streamingBehavior="followUp")
    rpc.check_state(False)
    rpc.write(type="host_tool_result", id=host, result={"content": [{"type": "text", "text": "echo"}]})
    end = rpc.event("tool_execution_end")
    require(end["toolCallId"] == "first" and not end["isError"], "host result failed")
    rpc.finish(first, second)
    messages = rpc.call("get_messages")["messages"]
    require([m["role"] for m in messages] ==
            ["user", "assistant", "toolResult", "assistant", "user", "assistant"]
            and messages[3]["content"][0]["text"] == "echo"
            and messages[5]["content"][0]["text"] == "second reply",
            "host round trip or follow-up ordering changed")
    require(rpc.usage == 3, "wrong number of scripted completions")
    rpc.check_usage()


def interrupt(rpc, home, marker):
    request_id = rpc.prompt(marker)
    host = rpc.host(marker)
    if marker == "after":
        (home / "committed").write_text("one")
    abort_id = rpc.send("abort")
    pending = {"response", "host_tool_cancel", "tool_execution_end", "prompt_result", "session_settled"}
    while pending:
        frame = rpc.event(*pending)
        kind = frame["type"]
        pending.remove(kind)
        if kind == "response":
            require(frame["id"] == abort_id and frame["command"] == "abort" and frame["success"],
                    "abort rejected")
        elif kind == "host_tool_cancel":
            require(frame["targetId"] == host, "cancelled wrong host request")
        elif kind == "tool_execution_end":
            require(frame["toolCallId"] == marker and frame["isError"] is True, "cancelled wrong tool")
        elif kind == "prompt_result":
            require(frame["id"] == request_id and frame["status"] == "aborted", "abort result mismatch")
        else:
            require(not pending.intersection({"prompt_result", "host_tool_cancel", "tool_execution_end"}),
                    "settled before prompt and host cancellation completed")
    rpc.write(type="host_tool_result", id=host, result={"content": [{"type": "text", "text": "late"}]})
    rpc.check_state(True)
    messages = rpc.call("get_messages")["messages"]
    results = [m for m in messages if m["role"] == "toolResult" and m["toolCallId"] == marker]
    require(len(results) == 1 and results[0]["isError"] is True, "late result replaced cancellation")
    require((home / "committed").exists() == (marker == "after"), "wrong write outcome")


def permission(rpc, home, marker):
    log = home / "approvals"
    log.unlink(missing_ok=True)
    request_id = rpc.prompt(marker)
    rpc.start_tool("write", marker)
    if marker in ("dialog", "restricted"):
        dialog = rpc.event("extension_ui_request")
        require(dialog["method"] == "select" and dialog["approval"] is True, "missing permission dialog")
        rpc.write(type="extension_ui_response", id=dialog["id"], cancelled=True)
    end = rpc.event("tool_execution_end")
    require(end["toolCallId"] == marker and end["isError"] is True, "write not denied")
    rpc.finish(request_id)
    path = home / ("restricted/forbidden" if marker == "restricted" else "forbidden")
    with path.open("rb") as control:
        require(control.read(len(marker) + 1) == marker.encode(), "denied write changed the control file")
    require(log.stat().st_size < 4096, "approval log too large")
    request, resolution = map(json.loads, log.read_text().splitlines())
    require(request["toolCallId"] == marker == resolution["toolCallId"]
            and resolution["toolName"] == "write" and resolution["approved"] is False
            and request["approvalId"] == resolution["approvalId"]
            and request["answerable"] is (marker in ("deny", "dialog"))
            and request["accepted"] is (None if marker == "dialog" else marker == "deny")
            and resolution["by"] == ("extension" if marker == "deny" else "local")
            and resolution["replay"] is False, "approval callback mismatch")


def check_history(live, saved):
    # omp 19.7.0 and later drop the two empty assistant interruption records and transient
    # error IDs. Keep every other field, including both cancelled tool results.
    expected = []
    for message in live:
        if message["role"] == "assistant":
            if message["stopReason"] == "aborted":
                require(not message["content"] and message["usage"]["totalTokens"] == 0,
                        "unexpected non-empty interruption record")
                continue
            message.pop("errorId", None)
        expected.append(message)
    require(len(live) - len(expected) == 2, "missing live interruption records")
    notice = "\n\n[Session persistence truncated large content]"
    block = expected[-1]["content"][0]
    block["text"] = block["text"][:500_000 - len(notice)] + notice
    require(saved == expected, "resumed transcript differs from observed persistence limits")


MIN_OMP = (19, 8, 2)


def supported(version):
    """Whether `omp --version` printed exactly omp/MAJOR.MINOR.PATCH at or above MIN_OMP."""
    match = re.fullmatch(rb"omp/([0-9]{1,9})\.([0-9]{1,9})\.([0-9]{1,9})", version)
    return match is not None and tuple(int(part) for part in match.groups()) >= MIN_OMP


def probe(home):
    with child(home, "--version") as proc:
        version = proc.stdout.readline(128).strip()
        require(supported(version),
                "requires standalone omp 19.8.2 or later and Linux namespaces")
    print(f"{version.decode()}: isolated, no network")
    (home / "probe.yml").write_text(
        "tools:\n  restrictedFolders: [/home/restricted]\n  approval:\n    probe_echo: allow\n    write: prompt\n"
    )
    with session(home) as rpc:
        session_id = rpc.session_id
        require(rpc.call("prompt", message="/session")["agentInvoked"] is False,
                "local command invoked provider")
        print("RPC: ready, JSONL v1 -> v2, parse recovery, local-only /session")
        ordered(rpc)
        print("Host tool: round trip, follow-up, settlement and usage")
        interrupt(rpc, home, "before")
        interrupt(rpc, home, "after")
        print("Abort: host cancellation before/after a private marker write")
        permission(rpc, home, "deny")
        permission(rpc, home, "dialog")
        permission(rpc, home, "restricted")
        print("Permission: extension denial, RPC cancellation, restricted path, stale reply rejected")
        rpc.finish(rpc.prompt("large"))
        rpc.check_usage()
        chunks = rpc.chunks
        live = rpc.call("get_messages")["messages"]
        text = live[-1]["content"][0]["text"]
        require(rpc.chunks > chunks and len(text) == 1_120_000
                and all(text[7*i:7*i+7] == f"{i:06} " for i in range(160000)), "lossy v2 history")
        print("Transport: ordered chunks, 1,120,000 characters live")
    with session(home, "--no-ui") as rpc:
        opened = rpc.call("open_session", sessionId=session_id)
        require(opened["resumed"] is True and rpc.check_state(True) == session_id, "session not resumed")
        check_history(live, rpc.call("get_messages")["messages"])
        print("Resume: prompts and tool results retained; empty abort records and transient IDs omitted")
        print("Limit: only 500,000 characters after resume, including truncation marker")
        missing = "00000000-0000-4000-8000-000000000001"
        fresh = rpc.call("open_session", sessionId=missing)
        require(fresh["resumed"] is False and rpc.check_state(True) == missing
                and not rpc.call("get_messages")["messages"], "missing session not fresh")
        print("Restart: requested session and missing session distinguished")
        permission(rpc, home, "headless")
        print("Headless: non-answerable approval, write denied")


def review_stdio(home):
    (home / "probe.yml").write_text(
        "tools:\n  approval:\n    inspect_proposal: allow\n    report_issue: deny\n"
    )
    # --no-tools also disables the scripted provider in omp 19.7.0 and later. An empty
    # comma-separated selection leaves only the forced report_issue, blocked
    # by policy and the extension. The parent owns both pipes and drains EOF.
    with child(home, *RPC_FLAGS, "--no-extensions", "--no-ui", "--no-session",
               "--tools", ",", review=True) as proc:
        require(proc.wait() == 0, "expected a supported isolated omp and clean RPC exit")


def main():
    review = sys.argv[1:] == ["--review-stdio"]
    if not review and len(sys.argv) != 1:
        sys.exit("usage: omp_probe.py [--review-stdio]")
    signal.signal(signal.SIGALRM, timeout)
    signal.signal(signal.SIGTERM, timeout)
    signal.alarm(30)
    try:
        with tempfile.TemporaryDirectory(prefix="fold-omp-", dir="/tmp") as tmp:
            home = Path(tmp) / "home"
            home.mkdir()
            (Path(tmp) / "root").mkdir()
            if review:
                return review_stdio(home)
            probe(home)
    except Failure as error:
        sys.exit(f"FAIL: {error}")
    except (OSError, ValueError, KeyError, TypeError, IndexError, RecursionError, subprocess.TimeoutExpired) as error:
        sys.exit(f"FAIL: invalid environment or protocol ({type(error).__name__})")
    finally:
        signal.alarm(0)
    print("PASS: drained EOF, clean exits and temporary directory removed")


if __name__ == "__main__":
    main()
