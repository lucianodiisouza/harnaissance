// A tiny read-only API over a repo's `.harn/` folder, served by Vite's dev
// server. Run logs and eval results are JSONL files written by `harn`.
import fs from "node:fs";
import path from "node:path";
import { fileURLToPath } from "node:url";
import type { Plugin } from "vite";

const here = path.dirname(fileURLToPath(import.meta.url));
const root = path.resolve(process.env.HARN_ROOT ?? path.join(here, "..", ".."));
const harnDir = path.join(root, ".harn");

/** A run with no `run_end` whose log changed this recently is still running. */
const RUNNING_WINDOW_MS = 5 * 60 * 1000;

type Event = Record<string, any> & { event: string; ts_ms: number };

function readJsonl(file: string): Event[] {
  const out: Event[] = [];
  for (const line of fs.readFileSync(file, "utf8").split("\n")) {
    if (!line.trim()) continue;
    try {
      out.push(JSON.parse(line));
    } catch {
      // A line being written right now; skip it.
    }
  }
  return out;
}

function listJsonl(dir: string): string[] {
  if (!fs.existsSync(dir)) return [];
  return fs
    .readdirSync(dir)
    .filter((f) => f.endsWith(".jsonl"))
    .sort()
    .reverse();
}

function runSummary(id: string) {
  const file = path.join(harnDir, "runs", id);
  const events = readJsonl(file);
  const start = events.find((e) => e.event === "run_start");
  const end = events.find((e) => e.event === "run_end");
  const attempts = events.filter((e) => e.event === "attempt");
  const mtime = fs.statSync(file).mtimeMs;
  const usage = { input_tokens: 0, output_tokens: 0, cache_creation_input_tokens: 0, cache_read_input_tokens: 0 };
  let cost = 0;
  let turns = 0;
  for (const a of attempts) {
    for (const k of Object.keys(usage) as (keyof typeof usage)[]) usage[k] += a.agent?.usage?.[k] ?? 0;
    cost += a.agent?.total_cost_usd ?? 0;
    turns += a.agent?.num_turns ?? 0;
  }
  const status = end
    ? end.status
    : Date.now() - mtime < RUNNING_WINDOW_MS
      ? "running"
      : "interrupted";
  const lastFeed = [...events].reverse().find((e) => e.event === "feed");
  return {
    id,
    task: start?.task ?? "",
    branch: start?.branch ?? "",
    base: start?.base ?? "",
    model: start?.agent?.model ?? null,
    status,
    startedAt: start?.ts_ms ?? 0,
    endedAt: end?.ts_ms ?? null,
    updatedAt: mtime,
    attempts: end?.attempts ?? attempts.length,
    maxAttempts: start?.max_attempts ?? null,
    turns,
    usage,
    costUsd: cost,
    commits: end?.commits ?? [],
    lastLine: lastFeed?.line ?? null,
  };
}

function evals() {
  return listJsonl(path.join(harnDir, "evals")).map((f) => {
    const cases = readJsonl(path.join(harnDir, "evals", f)).filter((e) => e.event === "case");
    return { id: f, startedAt: Number(f.split(".")[0]), cases };
  });
}

function send(res: any, body: unknown, status = 200) {
  res.statusCode = status;
  res.setHeader("content-type", "application/json");
  res.setHeader("cache-control", "no-store");
  res.end(JSON.stringify(body));
}

export function harnApi(): Plugin {
  return {
    name: "harn-api",
    configureServer(server) {
      server.middlewares.use((req, res, next) => {
        const url = new URL(req.url ?? "/", "http://x");
        if (!url.pathname.startsWith("/api/")) return next();
        try {
          if (url.pathname === "/api/info") return send(res, { root });
          if (url.pathname === "/api/runs") {
            return send(res, listJsonl(path.join(harnDir, "runs")).map(runSummary));
          }
          const m = url.pathname.match(/^\/api\/runs\/([^/]+\.jsonl)$/);
          if (m) {
            const id = path.basename(decodeURIComponent(m[1]));
            const file = path.join(harnDir, "runs", id);
            if (!fs.existsSync(file)) return send(res, { error: "not found" }, 404);
            return send(res, { summary: runSummary(id), events: readJsonl(file) });
          }
          if (url.pathname === "/api/evals") return send(res, evals());
          return send(res, { error: "not found" }, 404);
        } catch (e) {
          return send(res, { error: String(e) }, 500);
        }
      });
    },
  };
}
