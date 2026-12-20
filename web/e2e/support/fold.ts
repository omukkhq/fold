import { type ChildProcess, execFile, spawn } from "node:child_process";
import { existsSync, openSync, closeSync } from "node:fs";
import {
  appendFile,
  chmod,
  mkdir,
  mkdtemp,
  rm,
  writeFile,
} from "node:fs/promises";
import { connect, createServer } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { promisify } from "node:util";
import type { APIRequestContext, APIResponse } from "@playwright/test";

const run = promisify(execFile);

/** The human `fld dev seed` acts as. */
export const SEED_HUMAN = "dev";
/** A second person, signed in from a separate browser context. */
export const SECOND_HUMAN = "bea";

/** The name of the plan the supervised main of the plans project prepares. */
export const PLAN = "search";

/** The web application refuses a write over TCP without this header. */
export const CLIENT_HEADER = { "x-fold-client": "browser-acceptance" };

const START_WAIT_MS = 30_000;
const STOP_WAIT_MS = 20_000;
const SEED_WAIT_MS = 300_000;
const POLL_MS = 100;

/** The name of the milestone plan the supervised main of the plans project prepares for the first milestone of its first goal. */
export const MILESTONE_PLAN = "goal-list";

/** The supervised main of the plans project runs as the development stub. The stub follows this script one turn per direct message: the first prepares plan version 1, the next replaces it with version 2, and the third prepares a plan for milestone MS-1 of goal G-1 v1, which a case approves before it sends that message. */
const MAIN_SCRIPT = {
  turns: [
    {
      when: "Direct message",
      steps: [
        inboxStep(),
        {
          call: {
            tool: "create_task",
            arguments: {
              title: "Search the board",
              description: "Match task titles.",
              candidate: {
                name: PLAN,
                expected_version: 0,
                request_key: `${PLAN}-0`,
                summary: "Add a search box to the board.",
              },
            },
          },
        },
        replyStep("Plan search v1 waits for your approval."),
      ],
      reply: "Prepared plan search v1.",
    },
    {
      when: "Direct message",
      steps: [
        inboxStep(),
        {
          call: {
            tool: "create_task_plan",
            arguments: {
              tasks: [
                {
                  key: "search",
                  title: "Search titles and labels",
                  description: "Match task titles and labels.",
                },
              ],
              candidate: {
                name: PLAN,
                expected_version: 1,
                request_key: `${PLAN}-1`,
                summary: "Add a search box that also matches labels.",
              },
            },
          },
        },
        replyStep("Plan search v2 matches labels too."),
      ],
      reply: "Prepared plan search v2.",
    },
    {
      when: "Direct message",
      steps: [
        inboxStep(),
        {
          call: {
            tool: "create_task_plan",
            arguments: {
              tasks: [
                {
                  key: "list",
                  title: "List every goal",
                  description: "Show every goal on the Goals screen.",
                },
              ],
              candidate: {
                name: MILESTONE_PLAN,
                expected_version: 0,
                request_key: `${MILESTONE_PLAN}-0`,
                summary: "List every goal.",
                scope: {
                  goal: "G-1",
                  goal_version: 1,
                  milestone: "MS-1",
                  expected_plan_revision: 0,
                },
                reason: "The list is what the first milestone needs.",
                criteria: ["listed"],
              },
            },
          },
        },
        replyStep(`Plan ${MILESTONE_PLAN} v1 waits for your approval.`),
      ],
      reply: `Prepared plan ${MILESTONE_PLAN} v1.`,
    },
  ],
};

const MAIN_CONFIG = `
[main]
supervised = true

[roles.main]
model = "fold-dev-stub"
advisor = "fold-dev-stub"
`;

function inboxStep() {
  return {
    call: {
      tool: "get_inbox",
      save: { message: "/messages/0/id", sender: "/messages/0/from" },
    },
  };
}

function replyStep(body: string) {
  return {
    call: {
      tool: "send_message",
      arguments: { to: ["${sender}"], reply_to: "${message}", body },
    },
  };
}

/** Waits for `ready` with a deadline instead of a fixed pause. */
export async function until<T>(
  what: string,
  ready: () => Promise<T | undefined>,
  timeoutMs: number,
): Promise<T> {
  const deadline = Date.now() + timeoutMs;
  for (;;) {
    const value = await ready();
    if (value !== undefined) return value;
    if (Date.now() > deadline) {
      throw new Error(`${what} did not happen within ${String(timeoutMs)} ms`);
    }
    await new Promise((resolve) => setTimeout(resolve, POLL_MS));
  }
}

async function freePort(): Promise<number> {
  return new Promise((resolve, reject) => {
    const server = createServer();
    server.once("error", reject);
    server.listen(0, "127.0.0.1", () => {
      const address = server.address();
      server.close(() => {
        if (address && typeof address === "object") resolve(address.port);
        else reject(new Error("no port was assigned"));
      });
    });
  });
}

async function accepts(port: number): Promise<boolean> {
  return new Promise((resolve) => {
    const socket = connect(port, "127.0.0.1");
    socket.once("connect", () => {
      socket.destroy();
      resolve(true);
    });
    socket.once("error", () => {
      resolve(false);
    });
  });
}

/** The environment of every fld process: the temporary folders only, and none of the caller's fold variables, so nothing reaches the user's own daemon or projects. */
function isolatedEnv(work: string): NodeJS.ProcessEnv {
  const env: NodeJS.ProcessEnv = {};
  for (const [key, value] of Object.entries(process.env)) {
    if (!key.startsWith("FOLD_") && !key.startsWith("XDG_")) env[key] = value;
  }
  return {
    ...env,
    HOME: join(work, "home"),
    XDG_DATA_HOME: join(work, "data"),
    XDG_CONFIG_HOME: join(work, "config"),
    XDG_RUNTIME_DIR: join(work, "runtime"),
  };
}

/** Whether `child` has not ended yet; a process that a signal ended keeps a null exit code. */
function running(child: ChildProcess): boolean {
  return child.exitCode === null && child.signalCode === null;
}

/** Sends `signal` to the process group that `leader` leads; a group that already ended is not an error. */
function signalGroup(leader: number, signal: NodeJS.Signals) {
  try {
    process.kill(-leader, signal);
  } catch {
    // The group already ended with its leader.
  }
}

async function expectOk(response: APIResponse, what: string) {
  if (!response.ok()) {
    throw new Error(
      `${what} returned ${String(response.status())}: ${await response.text()}`,
    );
  }
}

/** A disposable daemon of a development `fld` on a free port, with its own registry, data and runtime folders, and the projects it serves. */
export class Fold {
  readonly baseURL: string;
  readonly socket: string;
  readonly env: NodeJS.ProcessEnv;
  demo = "";
  plans = "";
  private child: ChildProcess | undefined;
  private exited: Promise<void> | undefined;

  private constructor(
    readonly bin: string,
    readonly webDir: string,
    readonly work: string,
    readonly port: number,
  ) {
    this.baseURL = `http://127.0.0.1:${String(port)}`;
    this.socket = join(work, "runtime", "fold", "fold.sock");
    this.env = isolatedEnv(work);
  }

  static async create(bin: string, webDir: string): Promise<Fold> {
    const work = await mkdtemp(join(tmpdir(), "fold-browser-"));
    try {
      for (const dir of ["home", "data", "config", "runtime"]) {
        await mkdir(join(work, dir), { recursive: true });
      }
      await chmod(join(work, "runtime"), 0o700);
      return new Fold(bin, webDir, work, await freePort());
    } catch (error) {
      await rm(work, { recursive: true, force: true });
      throw error;
    }
  }

  /** Starts `fld serve` as the leader of its own process group. Each stub worker leads a group of its own, so the daemon's shutdown on SIGTERM is what stops them. */
  async start(): Promise<void> {
    const log = openSync(join(this.work, "serve.log"), "a");
    const child = spawn(
      this.bin,
      [
        "serve",
        "--listen",
        `127.0.0.1:${String(this.port)}`,
        "--socket",
        this.socket,
        "--web-dir",
        this.webDir,
      ],
      {
        cwd: this.work,
        env: this.env,
        stdio: ["ignore", log, log],
        detached: true,
      },
    );
    closeSync(log);
    this.child = child;
    // A Playwright worker that exits without its teardown still ends the daemon, which is detached and would outlive it.
    const orphaned = () => {
      if (child.pid) signalGroup(child.pid, "SIGTERM");
    };
    process.once("exit", orphaned);
    this.exited = new Promise((resolve) => {
      child.once("exit", () => {
        process.removeListener("exit", orphaned);
        resolve();
      });
    });
    await until(
      "the daemon's start",
      async () => {
        if (!running(child)) {
          throw new Error(
            `the daemon exited at start; see ${join(this.work, "serve.log")}`,
          );
        }
        return existsSync(this.socket) && (await accepts(this.port))
          ? true
          : undefined;
      },
      START_WAIT_MS,
    );
  }

  /** Stops the daemon as a person does, with SIGTERM, and kills its process group when it does not end in time. */
  async stop(): Promise<void> {
    const child = this.child;
    const exited = this.exited;
    if (!child?.pid || !exited) return;
    this.child = undefined;
    this.exited = undefined;
    if (running(child)) {
      signalGroup(child.pid, "SIGTERM");
      let timeout: NodeJS.Timeout | undefined;
      const timer = new Promise<"late">((resolve) => {
        timeout = setTimeout(() => {
          resolve("late");
        }, STOP_WAIT_MS);
      });
      const outcome = await Promise.race([exited, timer]);
      clearTimeout(timeout);
      if (outcome === "late") {
        signalGroup(child.pid, "SIGKILL");
        await exited;
      }
    }
    signalGroup(child.pid, "SIGKILL");
  }

  /** A daemon restart on the same port and folders: every browser's event stream drops and has to reconnect. */
  async restart(): Promise<void> {
    await this.stop();
    await until(
      "the release of the port",
      async () => ((await accepts(this.port)) ? undefined : true),
      START_WAIT_MS,
    );
    await this.start();
  }

  async remove(): Promise<void> {
    try {
      await this.stop();
    } finally {
      if (process.env.FOLD_BROWSER_KEEP !== "1") {
        await rm(this.work, { recursive: true, force: true });
      }
    }
  }

  private async fld(args: string[], human?: string): Promise<string> {
    const env = human ? { ...this.env, FOLD_HUMAN: human } : this.env;
    const { stdout } = await run(this.bin, args, {
      cwd: this.work,
      env,
      timeout: SEED_WAIT_MS,
    });
    return stdout;
  }

  /** A one-time sign-in link secret for `human`, as `fld web` prints it. */
  async signInSecret(human: string): Promise<string> {
    const printed = await this.fld(["web", "--socket", this.socket], human);
    const link = printed.split("\n")[0] ?? "";
    const secret = link.split("#link=")[1];
    if (!secret) throw new Error(`fld web printed no sign-in link: ${link}`);
    return secret;
  }

  /** An API session of `human` through the same session route the sign-in screen uses. */
  async signInApi(
    newContext: (options: {
      baseURL: string;
      extraHTTPHeaders: Record<string, string>;
    }) => Promise<APIRequestContext>,
    human: string,
  ): Promise<APIRequestContext> {
    const api = await newContext({
      baseURL: this.baseURL,
      extraHTTPHeaders: CLIENT_HEADER,
    });
    await expectOk(
      await api.post("/api/v1/session", {
        data: { link: await this.signInSecret(human) },
      }),
      "the sign-in",
    );
    return api;
  }

  /** The demo project of `fld dev seed`: areas, tasks in every column, proposals and stub workers with their cost. */
  async seedDemo(): Promise<void> {
    const out = await this.fld(
      [
        "dev",
        "seed",
        "--dir",
        join(this.work, "demo"),
        "--socket",
        this.socket,
      ],
      SEED_HUMAN,
    );
    const slug = /^seeded project (\S+) at /m.exec(out)?.[1];
    if (!slug) throw new Error(`fld dev seed printed no project: ${out}`);
    this.demo = slug;
  }

  /** A second project, made with `fld init`, whose supervised main is the development stub; a direct message from a person has it prepare plan version 1. */
  async seedPlans(api: APIRequestContext): Promise<void> {
    const dir = join(this.work, "plans");
    const out = await this.fld(["init", dir, "--socket", this.socket]);
    const slug = /^initialised project (\S+) at /m.exec(out)?.[1];
    if (!slug) throw new Error(`fld init printed no project: ${out}`);
    this.plans = slug;
    await appendFile(join(dir, ".fold", "config.toml"), MAIN_CONFIG);
    await mkdir(join(dir, ".fold", "dev-stub"));
    await writeFile(
      join(dir, ".fold", "dev-stub", "main.json"),
      JSON.stringify(MAIN_SCRIPT),
    );
    await this.messageMain(api, "Please plan a search box for the board.");
    await this.waitForPlan(api, 1);
  }

  /** A person's direct message to the supervised main of the plans project. */
  async messageMain(api: APIRequestContext, body: string): Promise<void> {
    await expectOk(
      await api.post(`/api/v1/projects/${this.plans}/main/messages`, {
        data: { body, submission_id: crypto.randomUUID() },
      }),
      "the message to main",
    );
  }

  async waitForPlan(
    api: APIRequestContext,
    version: number,
    name = PLAN,
    timeoutMs = SEED_WAIT_MS,
  ): Promise<void> {
    await until(
      `plan ${name} v${String(version)}`,
      async () => {
        const response = await api.get(
          `/api/v1/projects/${this.plans}/main/plans/${name}/versions/${String(version)}`,
        );
        return response.ok() ? true : undefined;
      },
      timeoutMs,
    );
  }
}
