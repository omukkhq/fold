// fold's extension of the omp main window that `fld omp` starts. fld writes this file into the project's
// fold folder at each start and omp loads it with --trusted-extension, which stops omp when it fails to load.
// Every decision is fold's: each handler runs `fld hook <event> --runtime omp` and passes its answer on.
import { spawn } from "node:child_process";
import { timingSafeEqual } from "node:crypto";
import { chmodSync, unlinkSync } from "node:fs";
import { createServer } from "node:net";

const VERSION = "1";

/** How long one `fld hook` may take before the handler gives up on it. */
const HOOK_TIMEOUT_MS = 20_000;
/** The longest notice frame the inbox reads. */
const MAX_FRAME = 64 * 1024;

export default function fold(pi) {
  const env = process.env;
  if (env.FOLD_OMP_EXTENSION !== VERSION) {
    throw new Error(
      `fold's omp extension ${VERSION} does not belong to this window's fld (${env.FOLD_OMP_EXTENSION ?? "none"}); start the window again with fld omp`,
    );
  }
  if (typeof pi.on !== "function" || typeof pi.sendMessage !== "function") {
    throw new Error("this omp has no extension events or messages; install omp 19.8.6 or later");
  }
  const fld = env.FOLD_OMP_FLD;
  const inbox = env.FOLD_OMP_INBOX;
  const key = env.FOLD_OMP_INBOX_KEY;
  if (!fld || !inbox || !key) {
    throw new Error("start the omp main window with fld omp");
  }

  /** The reason the daemon gave when a newer main session took this window over; every later prompt and tool call stops with it. */
  let lost = null;
  /** The hand-off note of the running compaction, which the session's next turn gets too. */
  let compactionNote = null;

  function hook(event, body) {
    return new Promise((resolve) => {
      let child;
      try {
        child = spawn(fld, ["hook", event, "--runtime", "omp"], {
          stdio: ["pipe", "pipe", "ignore"],
          env,
        });
      } catch {
        resolve(null);
        return;
      }
      const chunks = [];
      const timer = setTimeout(() => child.kill("SIGKILL"), HOOK_TIMEOUT_MS);
      child.stdout.on("data", (chunk) => chunks.push(chunk));
      child.on("error", () => {
        clearTimeout(timer);
        resolve(null);
      });
      child.on("close", () => {
        clearTimeout(timer);
        const text = Buffer.concat(chunks).toString("utf8").trim();
        if (!text) {
          resolve(null);
          return;
        }
        try {
          resolve(JSON.parse(text));
        } catch {
          resolve(null);
        }
      });
      child.stdin.on("error", () => {});
      child.stdin.end(JSON.stringify(body));
    });
  }

  function session(ctx) {
    return { cwd: ctx?.cwd ?? process.cwd(), session_id: ctx?.sessionManager?.getSessionId?.() ?? "" };
  }

  function sameKey(given) {
    const a = Buffer.from(String(given ?? ""), "utf8");
    const b = Buffer.from(key, "utf8");
    return a.length === b.length && timingSafeEqual(a, b);
  }

  /** Posts one notice frame of the daemon: an auth line with the key, then a user line, as Claude Code's inbox takes them. */
  function deliver(frame) {
    const lines = frame.split("\n").filter((line) => line.trim());
    if (lines.length < 2) return;
    let auth;
    let notice;
    try {
      auth = JSON.parse(lines[0]);
      notice = JSON.parse(lines[1]);
    } catch {
      return;
    }
    if (auth?.type !== "auth" || !sameKey(auth.token)) return;
    const content = notice?.message?.content;
    if (notice?.type !== "user" || typeof content !== "string") return;
    pi.sendMessage(
      { customType: "fold-notice", content, display: true, attribution: "agent" },
      { deliverAs: "followUp", triggerTurn: true },
    );
  }

  const server = createServer((connection) => {
    const chunks = [];
    let size = 0;
    connection.on("data", (chunk) => {
      size += chunk.length;
      if (size > MAX_FRAME) {
        connection.destroy();
        return;
      }
      chunks.push(chunk);
    });
    connection.on("end", () => deliver(Buffer.concat(chunks).toString("utf8")));
    connection.on("error", () => {});
  });
  const listening = new Promise((resolve) => {
    server.once("error", () => resolve(false));
    server.listen(inbox, () => {
      try {
        chmodSync(inbox, 0o600);
      } catch {}
      resolve(true);
    });
  });

  async function started(ctx, source) {
    await listening;
    const answer = await hook("session-start", { ...session(ctx), source });
    if (answer?.lost) lost = answer.context;
    if (typeof answer?.context === "string" && answer.context) {
      pi.sendMessage(
        { customType: "fold-context", content: answer.context, display: false },
        { deliverAs: "nextTurn" },
      );
    }
  }

  pi.on("session_start", async (_event, ctx) => started(ctx, "startup"));
  pi.on("session_switch", async (event, ctx) => started(ctx, event?.reason ?? "switch"));

  pi.on("input", async (event, ctx) => {
    if (lost) {
      ctx.ui.notify(lost, "error");
      return { handled: true };
    }
    const answer = await hook("user-prompt-submit", { ...session(ctx), prompt: event?.text ?? "" });
    if (answer?.decision === "block") {
      lost = answer.reason;
      ctx.ui.notify(answer.reason, "error");
      return { handled: true };
    }
    return undefined;
  });

  pi.on("tool_call", async (event, ctx) => {
    if (lost) return { block: true, reason: lost };
    const input = event?.input ?? {};
    const answer = await hook("pre-tool-use", {
      ...session(ctx),
      tool_name: event?.toolName,
      path: typeof input.path === "string" ? input.path : undefined,
      paths: Array.isArray(input.paths) ? input.paths.filter((path) => typeof path === "string") : undefined,
    });
    if (answer?.block) return { block: true, reason: answer.reason };
    return undefined;
  });

  pi.on("session_stop", async (event, ctx) => {
    if (lost) return undefined;
    const answer = await hook("stop", { cwd: session(ctx).cwd, stop_hook_active: event?.stop_hook_active === true });
    if (answer?.decision === "block" && typeof answer.reason === "string") {
      return { decision: "block", reason: answer.reason };
    }
    return undefined;
  });

  pi.on("session.compacting", async (_event, ctx) => {
    const answer = await hook("pre-compact", session(ctx));
    compactionNote = typeof answer?.context === "string" ? answer.context : null;
    return compactionNote ? { context: [compactionNote] } : undefined;
  });

  pi.on("session_compact", async (_event, ctx) => {
    let note = compactionNote;
    compactionNote = null;
    if (!note) {
      const answer = await hook("pre-compact", session(ctx));
      note = typeof answer?.context === "string" ? answer.context : null;
    }
    if (note) {
      pi.sendMessage({ customType: "fold-handoff", content: note, display: false }, { deliverAs: "nextTurn" });
    }
  });

  pi.on("session_shutdown", async () => {
    server.close();
    try {
      unlinkSync(inbox);
    } catch {}
  });
}
