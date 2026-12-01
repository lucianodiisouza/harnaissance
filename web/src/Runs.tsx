import { usePoll, totalTokens, type RunSummary } from "./api";
import { ago, duration, tokens, usd } from "./format";
import { Status } from "./Status";

export function Runs() {
  const { data, error } = usePoll<RunSummary[]>("/api/runs");
  if (!data) return <p className="muted">{error ?? "Loading…"}</p>;

  const done = data.filter((r) => r.status !== "running");
  const passed = done.filter((r) => r.status === "passed").length;
  const cost = data.reduce((s, r) => s + r.costUsd, 0);
  const toks = data.reduce((s, r) => s + totalTokens(r.usage), 0);
  const running = data.filter((r) => r.status === "running");

  return (
    <>
      <section className="stats">
        <Stat label="Runs" value={String(data.length)} />
        <Stat label="Passed" value={done.length ? `${passed}/${done.length}` : "–"} />
        <Stat label="Tokens" value={tokens(toks)} />
        <Stat label="Cost (API eq.)" value={usd(cost)} />
      </section>

      {running.map((r) => (
        <a key={r.id} className="live card" href={`#/runs/${encodeURIComponent(r.id)}`}>
          <div className="live-head">
            <Status status={r.status} />
            <span className="task">{r.task.split("\n")[0]}</span>
          </div>
          <code className="live-line">{r.lastLine ?? "starting…"}</code>
        </a>
      ))}

      <div className="card">
        <table className="runs">
          <thead>
            <tr>
              <th>Status</th>
              <th>Task</th>
              <th className="num">Attempts</th>
              <th className="num opt">Turns</th>
              <th className="num">Tokens</th>
              <th className="num">Cost</th>
              <th className="num">Time</th>
              <th className="num opt">Started</th>
            </tr>
          </thead>
          <tbody>
            {data.map((r) => (
              <tr key={r.id} onClick={() => (window.location.hash = `#/runs/${encodeURIComponent(r.id)}`)}>
                <td>
                  <Status status={r.status} />
                </td>
                <td className="task">
                  <span>{r.task.split("\n")[0]}</span>
                  <small>{r.branch}</small>
                </td>
                <td className="num">{r.attempts}</td>
                <td className="num opt">{r.turns || "–"}</td>
                <td className="num">{tokens(totalTokens(r.usage))}</td>
                <td className="num">{usd(r.costUsd)}</td>
                <td className="num">{duration((r.endedAt ?? r.updatedAt) - r.startedAt)}</td>
                <td className="num muted opt">{ago(r.startedAt)}</td>
              </tr>
            ))}
          </tbody>
        </table>
        {data.length === 0 && <p className="empty">No runs yet. Start one with harn run "task".</p>}
      </div>
    </>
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
