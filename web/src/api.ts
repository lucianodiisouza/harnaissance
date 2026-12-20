import { useEffect, useState } from "react";

export type Usage = {
  input_tokens: number;
  output_tokens: number;
  cache_creation_input_tokens: number;
  cache_read_input_tokens: number;
};

export type Status = "passed" | "failed" | "agent_error" | "running" | "interrupted";

export type RunSummary = {
  id: string;
  task: string;
  branch: string;
  base: string;
  model: string | null;
  status: Status;
  startedAt: number;
  endedAt: number | null;
  updatedAt: number;
  attempts: number;
  maxAttempts: number | null;
  turns: number;
  usage: Usage;
  costUsd: number;
  commits: string[];
  lastLine: string | null;
};

export type ToolCall = { turn: number; name: string; detail: string; is_error: boolean };
export type Turn = Usage & { tool_calls: number };
export type CheckResult = {
  command: string;
  ok: boolean;
  exit_code: number | null;
  duration_ms: number;
  errors: string;
};

export type RunEvent = { event: string; ts_ms: number } & Record<string, any>;

export type RunDetail = { summary: RunSummary; events: RunEvent[] };

export type EvalCase = {
  name: string;
  base: string;
  status: Status;
  attempts: number;
  usage: Usage;
  cost_usd: number;
  duration_ms: number;
  log: string;
  turns?: number;
  cards?: number;
  route?: string;
};

export type RouteStat = {
  route: string;
  kind: string;
  runs: number;
  first_attempt_pass_rate: number;
  avg_attempts: number;
  avg_review_rounds: number;
  avg_cost_usd: number;
  avg_duration_ms: number;
};

export type EvalRegression = { name: string; reasons: string[] };

export type EvalRun = {
  id: string;
  startedAt: number;
  suite: string;
  harnVersion: string;
  cases: EvalCase[];
  /** Id of the earlier run of the same suite on another harn version. */
  previous: string | null;
  regressions: EvalRegression[];
};

export type InboxCheck = { name: string; status: "pass" | "fail" | "error" | "pending" };

export type InboxRow = {
  taskId: string;
  project: string;
  projectName: string;
  title: string;
  url: string;
  checks: InboxCheck[];
  checksOk: boolean;
  mergeable: boolean | null;
};

export const totalTokens = (u: Usage) =>
  u.input_tokens + u.output_tokens + u.cache_creation_input_tokens + u.cache_read_input_tokens;

export type Column = "backlog" | "ready" | "running" | "review" | "failed" | "done";

export type Priority = 0 | 1 | 2 | 3;

/** The route a role ran on in one run, and what its calls cost. */
export type RouteRecord = { run: string; role: string; route: string; reason: string; costUsd: number };

/** One route's total: cards that ran on it and what they cost. */
export type RouteTotal = { route: string; cards: number; costUsd: number };

export type Task = {
  id: string;
  /** Short number within the project, shown as #12 or PREFIX-12. */
  number: number;
  project: string;
  title: string;
  body: string;
  column: Column;
  order: number;
  createdAt: number;
  updatedAt: number;
  source: { kind: string; externalId?: string; url?: string };
  branch: string | null;
  worktree: string | null;
  base: string | null;
  runs: string[];
  error: string | null;
  attempts: number;
  tokens: number;
  costUsd: number;
  agent: string | null;
  /** The card's agent can read web pages and run the shell: autopilot never lands it. */
  readsWeb?: boolean;
  planning: boolean;
  review: { verdict: "approve" | "changes" | "unknown"; comments: string[]; round: number } | null;
  feedback: string | null;
  /** Notes left while it ran; they send it back to Ready when the run ends. */
  pending?: string | null;
  /** Paused by a person: in Ready but skipped by the worker until resumed. */
  paused?: boolean;
  /** The agent's session id, resumed by the next run. */
  session?: string | null;
  /** The epic this card is in, or the card the planner split it from. */
  parent: string | null;
  /** Files or folders the planner expects this card to change. */
  touches: string[];
  priority: Priority;
  kind: "task" | "epic";
  /** Other cards on this board that must be Done before this one runs. */
  dependsOn: string[];
  /** 1-based position among this project's Ready cards; null off the Ready column. */
  queuePosition: number | null;
  /** Ready only: the Running card holding this one back, and the files they share. Computed by the server. */
  waitingOn?: { number: number; files: string[] } | null;
  /** The model the card ran on and why it was chosen. */
  model?: string | null;
  modelReason?: string | null;
  /** Autopilot is holding the land or pull request step for a person. */
  hold?: { rule: string; step: "land" | "pr"; since: number; state: "waiting" | "rejected" } | null;
  /** Automatic land attempts (rebase requeues and retries) since the last passing run. */
  landAttempts?: number;
  /** Epoch ms when autopilot retries landing again; absent when not waiting. */
  landRetryAt?: number | null;
  /** The GitHub pull request opened for this branch, when autopilot landed it that way (omitted by the server otherwise). */
  prUrl?: string | null;
  /** The commit the card landed as, and when (ms). */
  landedSha?: string | null;
  landedAt?: number | null;
  /** When cleanup deleted this card's build folders, and when it removed its worktree (ms). */
  buildDirsTrimmedAt?: number | null;
  worktreeTrimmedAt?: number | null;
  /** The route each role ran on, one record per run and role; absent when none was routed. */
  routes?: RouteRecord[];
  /** Present only while the card waits for the person to answer. */
  questions?: Question[];
  /** Epoch ms when the card started waiting. */
  questionsAt?: number;
  /** GitHub's cached view of the PR; absent when there is none or the lookup failed. */
  pr?: {
    title: string;
    url: string;
    state: string;
    mergeable: string;
    checks: { name: string; conclusion: string }[];
    checksOk: boolean;
  } | null;
};

/** A structured question in a chat `questions` entry (`meta.questions`). */
export type Question = {
  id: string;
  text: string;
  why?: string;
  options: string[];
  suggested?: string;
  multi: boolean;
  free_text: boolean;
};

export type AgentProfile = {
  name: string;
  description: string;
  model: string | null;
  builtin: boolean;
  implements: boolean;
};

export type AgentsInfo = {
  agents: AgentProfile[];
  review: { enabled: boolean; agent: string; maxRounds: number };
  autopilot: { queue: boolean; plan?: boolean; land: "review" | "merge" | "pr" };
  maxCostUsd: number;
};

export type Project = {
  id: string;
  name: string;
  path: string;
  /** The card prefix from harn.toml's [board]; empty for #12. */
  prefix: string;
  counts: Record<Column, number>;
  /** The group it belongs to, if any. */
  groupId?: string | null;
  /** Only in the answer to adding a project. */
  wroteToml?: boolean;
  indexed?: { files: number; symbols: number };
  /** Bytes taken by this project's card worktrees and, inside them, build folders. */
  disk?: { worktreesBytes: number; buildDirsBytes: number };
};

export type CatalogEntry = {
  kind: string;
  command: string;
  found: boolean;
  version: string | null;
  logged_in: boolean | null;
  models: string[];
  effort: { levels: string[]; flag: string } | null;
};

export type Settings = {
  maxParallel: number;
  dailyBudgetUsd: number;
  notificationsEnabled: boolean;
  digestEnabled: boolean;
  /** Hour of the day, 0-23, local time, the morning digest goes out. */
  digestHour: number;
  /** Hold new cards when free disk space drops below this many GB. 0 for never. */
  minFreeGb: number;
  /** "required": a card fails unless it is isolated (container or sandbox). */
  isolation: "best-effort" | "required";
};

/** A provider and whether its key is set. The key itself never reaches the browser. */
export type ProviderStatus = {
  id: string;
  name: string;
  set: boolean;
  /** Milliseconds since the epoch. */
  setAt: number | null;
};

export type Hold = {
  kind: "usage_limit" | "budget" | "disk" | "paused" | "restarting" | "finish_mode";
  reason: string;
  until: number | null;
};

/** This harn server: its checkout, version, the worker pause and an update in progress. */
export type ServerInfo = {
  /** The source checkout it runs from; null when it does not run from one (no updates then). */
  source: string | null;
  version: string | null;
  dirty: boolean;
  paused: boolean;
  /** Started with `--insecure-no-auth`: bound beyond loopback, no auth. */
  insecureNoAuth: boolean;
  /** This browser reaches harn from the machine it runs on. */
  local: boolean;
  /** Only cards sent back from Review (or retried) run; nothing is planned. */
  reviewOnly: boolean;
  update: {
    step: "idle" | "checking" | "pulling" | "building" | "waiting" | "restarting" | "failed";
    message: string;
    behind: number | null;
    log: string[];
  };
  /** The manual override of finish mode: forced on/off, or left to the usual detection. */
  finishOverride: "auto" | "on" | "off";
  /** Whether `[auth.github]` is set up: the login page can show the button. */
  githubLoginEnabled: boolean;
};
/** What the Claude CLI last said about the plan's usage limit (its rate_limit_event). */
export type RateLimit = {
  status: "allowed" | "allowed_warning" | "rejected" | string;
  resetsAt: number | null;
  kind: string | null;
  utilization: number | null;
  at: number;
};

export type ServerStatus = {
  hold: Hold | null;
  /** Set while finish mode holds fresh cards back (automatic near the usage limit, or forced on). */
  finishMode?: (Hold & { projects: { id: string; name: string }[] }) | null;
  /** Only while near or at the limit, and before the window resets. */
  limit?: RateLimit | null;
  spent24h: number;
  dailyBudgetUsd: number;
  running: number;
  maxParallel: number;
  reviewOnly?: boolean;
};

/** What the login page may offer: from the public `GET /api/auth/providers`. */
export type AuthProviders = {
  mode: "off" | "password" | "proxy" | "oidc";
  /** The admin password login: always on when harn itself does the login. */
  password: boolean;
  github: boolean;
  oidc: boolean;
};

/** The session's CSRF token, kept after a password login and sent on every call. */
let csrf = sessionStorage.getItem("harn.csrf") ?? "";
export function setCsrf(token: string) {
  csrf = token;
  sessionStorage.setItem("harn.csrf", token);
}

export const hasCsrf = () => csrf !== "";

/** After a redirect sign-in (SSO, GitHub) the token is not in hand: ask the server for this session's. */
export async function loadCsrf() {
  const r = await fetch("/api/auth/session");
  if (r.ok) setCsrf(((await r.json()) as { csrf: string }).csrf);
}

/** Answers a waiting card's questions; throws the server's message on 400 or 409. */
export function answerTask(id: string, answers: { id: string; text: string }[]) {
  return api("POST", `/api/tasks/${id}/answer`, { answers });
}

/** Calls the harn serve API; throws the server's error message on failure. */
export async function api<T = unknown>(method: string, url: string, body?: unknown): Promise<T> {
  const headers: Record<string, string> = {};
  if (body !== undefined) headers["content-type"] = "application/json";
  if (csrf) headers["X-CSRF-Token"] = csrf;
  const r = await fetch(url, {
    method,
    headers,
    body: body === undefined ? undefined : JSON.stringify(body),
  });
  const json = await r.json().catch(() => ({}));
  if (!r.ok) throw new Error(json.error ?? `${r.status} ${r.statusText}`);
  return json as T;
}

/** Fetches `url` now and every `ms` after, keeping the last good value.
 *  `reload()` fetches right away (after a mutation). A null url fetches nothing. */
export function usePoll<T>(
  url: string | null,
  ms = 2000,
): { data: T | null; error: string | null; reload: () => void } {
  const [data, setData] = useState<T | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [tick, setTick] = useState(0);
  useEffect(() => {
    if (!url) return;
    let alive = true;
    const load = async () => {
      try {
        const r = await fetch(url);
        if (!r.ok) throw new Error(`${r.status} ${r.statusText}`);
        const body = (await r.json()) as T;
        if (alive) {
          setData(body);
          setError(null);
        }
      } catch (e) {
        if (alive) setError(String(e));
      }
    };
    load();
    const t = setInterval(load, ms);
    return () => {
      alive = false;
      clearInterval(t);
    };
  }, [url, ms, tick]);
  return { data, error, reload: () => setTick((n) => n + 1) };
}

/** The project's agent profiles and review setup, loaded once per project. */
export function useAgents(project: string | null): AgentsInfo | null {
  const [info, setInfo] = useState<AgentsInfo | null>(null);
  useEffect(() => {
    setInfo(null);
    if (!project || project === "all") return;
    let alive = true;
    api<AgentsInfo>("GET", `/api/projects/${encodeURIComponent(project)}/agents`).then(
      (r) => alive && setInfo(r),
      () => {},
    );
    return () => {
      alive = false;
    };
  }, [project]);
  return info;
}

/** One kind of harn failure, grouped by fingerprint (see `errlog.rs`). */
export type ErrorGroup = {
  id: string;
  source: string;
  message: string;
  detail: string;
  count: number;
  firstAt: number;
  lastAt: number;
  card: string | null;
  filedAt: number | null;
  muted: boolean;
  cardState: { project: string; number: number; column: Column; title: string } | null;
};

export type ErrorCardSettings = { column: "off" | "backlog" | "ready"; project: string | null };

export type ErrorLog = {
  groups: ErrorGroup[];
  lines: { at: number; level: "info" | "error"; text: string }[];
  settings: ErrorCardSettings;
  /** Where cards go right now; null when no project matches. */
  project: string | null;
};

/** A product that spans several repos (see `projects.rs` `Group`). */
export type Group = {
  id: string;
  name: string;
  root: string | null;
  contextFiles: string[];
  projects: { id: string; name: string; path: string }[];
  spend24h: number;
};

/** How the sidebar lists projects; saved on the server (`sidebar.rs`). */
export type SidebarPrefs = { pinned: string[]; archived: string[]; order: string[]; collapsed: string[] };

export type ProjectOverview = {
  spend24h: number;
  knobs: {
    queue: boolean;
    plan: boolean;
    land: string;
    push: string;
    review: boolean;
    maxCostUsd: number;
    goal: string;
    goalEveryMinutes: number;
  } | null;
  group: { id: string; name: string; root: string | null; contextFiles: string[] } | null;
};

/** "Add as group": registers every repo under `root` and the group tying them together. */
export async function addGroup(root: string, name: string | null, repos: string[]): Promise<{ id: string; name: string; projects: Project[] }> {
  return api("POST", "/api/groups", { root, name, repos });
}

/** How the last deploy ended (`GET /api/projects/:id/deploy`). */
export type DeployLast = {
  started: number;
  ended: number;
  ok: boolean;
  reason: string | null;
  rolledBack: boolean;
  sha: string | null;
  card: string | null;
  log: string;
};

export type DeployState = {
  configured: boolean;
  when: "auto" | "manual";
  running: boolean;
  /** Set by a failed deploy; nothing deploys until Retry or Clear. */
  held: boolean;
  last: DeployLast | null;
  /** The tail of the latest log (the overview's copy omits it). */
  log?: string | null;
};

export type ApproverDecision = {
  command: string;
  verdict: "approved" | "refused_scores" | "denied_list" | "error" | string;
  scores: Record<string, number>;
  reason: string;
  at: number | null;
};

export type ApproverStatus = {
  on: boolean;
  threshold: number;
  profiles: string[];
  keyPresent: boolean;
  keySource: "env" | "file" | null;
  recent: ApproverDecision[];
};

/** A stored secret's name and when it was set. The value never reaches the browser. */
export type SecretInfo = { name: string; setAt: number };

export type SecretEnvironment = { name: string; secrets: SecretInfo[] };

/** `GET /api/projects/:id/secrets`. */
export type SecretsList = { environments: SecretEnvironment[] };

export type MemoryEntry = {
  id: string;
  text: string;
  kind: "convention" | "failure" | "command";
  /** Number or id of the card the lesson came from. */
  card: string | null;
  pinned: boolean;
  hits: number;
  /** Milliseconds since the epoch; 0 when unknown. */
  created: number;
};

export type MemoryList = { entries: MemoryEntry[] };
