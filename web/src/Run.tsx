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
import { BackLink, Card, Chip, Comments, ErrorBlock, Hint, Metric, Metrics, Pulse } from "./ui";
import "./Run.css";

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
      <BackLink
        href={`#/p/${encodeURIComponent(project)}/board`}
        onClick={(e) => {
          if (window.history.length > 1) {
            e.preventDefault();
            window.history.back();
          }
        }}
      >
        ← Back
      </BackLink>
      <Card className="head">
        <div className="head-top">
          <Status status={s.status} />
          <code>{s.branch}</code>
          {s.model && <Chip muted>{s.model}</Chip>}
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
        {end?.error && <ErrorBlock boxed className="head-errors">{end.error}</ErrorBlock>}
      </Card>

      <Metrics>
        <Metric
          label="Attempts"
          value={s.maxAttempts ? `${s.attempts}/${s.maxAttempts}` : String(s.attempts)}
        />
        <Metric label="Turns" value={String(s.turns || "–")} />
        <Metric
          label="Tokens"
          value={tokens(totalTokens(s.usage))}
          sub={`out ${tokens(s.usage.output_tokens)} · cache write ${tokens(s.usage.cache_creation_input_tokens)}`}
        />
        <Metric label="Cost (API eq.)" value={usd(s.costUsd)} />
        <Metric label="Time" value={duration((s.endedAt ?? s.updatedAt) - s.startedAt)} />
      </Metrics>

      <div className={feed.length || s.status === "running" ? "split" : ""}>
        {(feed.length > 0 || s.status === "running") && <Feed feed={feed} live={s.status === "running"} />}
        <div className="run-col">
          {events
            .filter((e) => e.event === "attempt" || e.event === "review")
            .map((e) => (e.event === "review" ? <ReviewCard key={`r${e.round}`} r={e} /> : <Attempt key={e.n} a={e} />))}
          {attempts.length === 0 && (
            <Card as="p" className="muted">
              First attempt in progress…
            </Card>
          )}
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
    <Card className="feed-card">
      <h2>
        Feed {live && <Pulse />}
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
    </Card>
  );
}

function ReviewCard({ r }: { r: RunEvent }) {
  const comments: string[] = r.comments ?? [];
  return (
    <Card>
      <h2>
        Review {r.round}
        <span className={r.verdict === "approve" ? "ok" : "bad"}>
          {r.verdict === "approve" ? "approved" : r.verdict === "changes" ? "changes requested" : "no verdict"}
        </span>
        <Chip muted>{r.role}</Chip>
        <span className="muted">{usd(r.agent?.total_cost_usd ?? 0)}</span>
      </h2>
      {comments.length > 0 && <Comments items={comments} />}
    </Card>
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
    <Card>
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
            {c.errors && <ErrorBlock>{c.errors}</ErrorBlock>}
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
                <Chip key={name} size="md">
                  {name} <b>{n}</b>
                </Chip>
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
                <Hint key={i} text={calls.map((c) => c.detail).join("\n") || "no tool call"}>
                <div className="turn">
                  <span className="n">{i + 1}</span>
                  <span className="bar">
                    <i style={{ width: `${(ctx / maxCtx) * 100}%` }} />
                  </span>
                  <span className="calls">{calls.map((c) => c.name).join(", ") || "—"}</span>
                  <span className="num">{tokens(ctx)}</span>
                </div>
                </Hint>
              );
            })}
          </div>
        </>
      )}
    </Card>
  );
}
