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
};

export type EvalRun = { id: string; startedAt: number; cases: EvalCase[] };

export const totalTokens = (u: Usage) =>
  u.input_tokens + u.output_tokens + u.cache_creation_input_tokens + u.cache_read_input_tokens;

/** Fetches `url` now and every `ms` after, keeping the last good value. */
export function usePoll<T>(url: string, ms = 2000): { data: T | null; error: string | null } {
  const [data, setData] = useState<T | null>(null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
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
  }, [url, ms]);
  return { data, error };
}
