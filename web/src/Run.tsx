import { useEffect, useRef, useState } from "react";
import {
  usePoll,
  totalTokens,
  type CheckResult,
  type RunDetail,
  type RunEvent,
  type ToolCall,
  type Turn,
} from "./api";
import { clock, duration, tokens, usd } from "./format";
import { Status } from "./Status";

export function Run({ project, log }: { project: string; log: string }) {
  const { data, error } = usePoll<RunDetail>(
    `/api/projects/${encodeURIComponent(project)}/runs/${encodeURIComponent(log)}`,
    1500,
  );
  if (!data) return <p className="muted">{error ?? "Loading…"}</p>;
  const { summary: s, events } = data;
  const feed = events.filter((e) => e.event === "feed");
  const attempts = events.filter((e) => e.event === "attempt");
  const start = events.find((e) => e.event === "run_start");
  const end = events.find((e) => e.event === "run_end");

  return (
    <>
      <a className="back" href={`#/p/${encodeURIComponent(project)}`} onClick={(e) => {
        if (window.history.length > 1) {
          e.preventDefault();
          window.history.back();
        }
      }}>
        ← Back
      </a>
      <section className="head card">
        <div className="head-top">
          <Status status={s.status} />
          <code>{s.branch}</code>
          {s.model && <span className="tag">{s.model}</span>}
        </div>
        <p className="task-full">{s.task}</p>
        {start?.context_files && (
          <p className="ctx">
            context:{" "}
            {(start.context_files as string[]).map((f) => (
              <code key={f}>{f}</code>
            ))}
          </p>
        )}
        {end?.error && <pre className="errors">{end.error}</pre>}
      </section>

      <section className="stats">
        <Stat
          label="Attempts"
          value={s.maxAttempts ? `${s.attempts}/${s.maxAttempts}` : String(s.attempts)}
        />
        <Stat label="Turns" value={String(s.turns || "–")} />
        <Stat
          label="Tokens"
          value={tokens(totalTokens(s.usage))}
          sub={`out ${tokens(s.usage.output_tokens)} · cache write ${tokens(s.usage.cache_creation_input_tokens)}`}
        />
        <Stat label="Cost (API eq.)" value={usd(s.costUsd)} />
        <Stat label="Time" value={duration((s.endedAt ?? s.updatedAt) - s.startedAt)} />
      </section>

      <div className={feed.length || s.status === "running" ? "split" : ""}>
        {(feed.length > 0 || s.status === "running") && <Feed feed={feed} live={s.status === "running"} />}
        <div className="col">
          {events
            .filter((e) => e.event === "attempt" || e.event === "review")
            .map((e) => (e.event === "review" ? <ReviewCard key={`r${e.round}`} r={e} /> : <Attempt key={e.n} a={e} />))}
          {attempts.length === 0 && <p className="muted card">First attempt in progress…</p>}
        </div>
      </div>
    </>
  );
}

export function Feed({ feed, live }: { feed: RunEvent[]; live: boolean }) {
  const box = useRef<HTMLDivElement>(null);
  const [follow, setFollow] = useState(true);
  useEffect(() => {
    if (follow && box.current) box.current.scrollTop = box.current.scrollHeight;
  }, [feed.length, follow]);
  return (
    <section className="card feed-card">
      <h2>
        Feed {live && <i className="pulse" />}
        <span className="muted">{feed.length} lines</span>
      </h2>
      <div
        className="feed"
        ref={box}
        onScroll={(e) => {
          const el = e.currentTarget;
          setFollow(el.scrollHeight - el.scrollTop - el.clientHeight < 40);
        }}
      >
        {feed.length === 0 && <p className="muted">Feed lines show up here while the agent works.</p>}
        {feed.map((e, i) => {
          const line = String(e.line);
          const kind = line.startsWith("→") ? "tool" : line.startsWith("✗") ? "err" : "say";
          const prev = feed[i - 1];
          const mark = (x: RunEvent) =>
            `${x.role ?? "agent"} · ${x.round ? `review ${x.round}` : `attempt ${x.attempt}`}`;
          return (
            <div key={i} className={`line ${kind}`}>
              {(!prev || mark(prev) !== mark(e)) && (
                <div className={`attempt-mark ${e.round ? "reviewer" : ""}`}>{mark(e)}</div>
              )}
              <time>{clock(e.ts_ms)}</time>
              <span>{line.replace(/^[→✗│]\s?/, "")}</span>
            </div>
          );
        })}
      </div>
    </section>
  );
}

function ReviewCard({ r }: { r: RunEvent }) {
  const comments: string[] = r.comments ?? [];
  return (
    <section className="card">
      <h2>
        Review {r.round}
        <span className={r.verdict === "approve" ? "ok" : "bad"}>
          {r.verdict === "approve" ? "approved" : r.verdict === "changes" ? "changes requested" : "no verdict"}
        </span>
        <span className="tag">{r.role}</span>
        <span className="muted">{usd(r.agent?.total_cost_usd ?? 0)}</span>
      </h2>
      {comments.length > 0 && (
        <ul className="comments">
          {comments.map((c, i) => (
            <li key={i}>{c}</li>
          ))}
        </ul>
      )}
    </section>
  );
}

function Attempt({ a }: { a: RunEvent }) {
  const tools: ToolCall[] = a.agent?.tools ?? [];
  const turns: Turn[] = a.agent?.turns ?? [];
  const checks: CheckResult[] = a.checks ?? [];
  const counts = new Map<string, number>();
  for (const t of tools) counts.set(t.name, (counts.get(t.name) ?? 0) + 1);
  const maxCtx = Math.max(1, ...turns.map((t) => t.input_tokens + t.cache_read_input_tokens + t.cache_creation_input_tokens));

  return (
    <section className="card">
      <h2>
        Attempt {a.n}
        <span className={a.passed ? "ok" : "bad"}>{a.passed ? "checks passed" : a.agent?.is_error ? "agent error" : "checks failed"}</span>
        {a.commit && <code className="muted">{String(a.commit).slice(0, 10)}</code>}
      </h2>

      <div className="checks">
        {checks.map((c, i) => (
          <details key={i} className={c.ok ? "ok" : "bad"} open={!c.ok}>
            <summary>
              <b>{c.ok ? "✓" : "✗"}</b>
              <code>{c.command}</code>
              <small>{duration(c.duration_ms)}</small>
            </summary>
            {c.errors && <pre className="errors">{c.errors}</pre>}
          </details>
        ))}
      </div>

      {tools.length > 0 && (
        <>
          <h3>Tools</h3>
          <div className="chips">
            {[...counts.entries()]
              .sort((x, y) => y[1] - x[1])
              .map(([name, n]) => (
                <span key={name} className="chip">
                  {name} <b>{n}</b>
                </span>
              ))}
          </div>
        </>
      )}

      {turns.length > 0 && (
        <>
          <h3>Context per turn</h3>
          <div className="turns">
            {turns.map((t, i) => {
              const ctx = t.input_tokens + t.cache_read_input_tokens + t.cache_creation_input_tokens;
              const calls = tools.filter((c) => c.turn === i);
              return (
                <div key={i} className="turn" title={calls.map((c) => c.detail).join("\n") || "no tool call"}>
                  <span className="n">{i + 1}</span>
                  <span className="bar">
                    <i style={{ width: `${(ctx / maxCtx) * 100}%` }} />
                  </span>
                  <span className="calls">{calls.map((c) => c.name).join(", ") || "—"}</span>
                  <span className="num">{tokens(ctx)}</span>
                </div>
              );
            })}
          </div>
        </>
      )}
    </section>
  );
}

export function Stat({ label, value, sub }: { label: string; value: string; sub?: string }) {
  return (
    <div className="stat">
      <span>{label}</span>
      <strong>{value}</strong>
      {sub && <small>{sub}</small>}
    </div>
  );
}
