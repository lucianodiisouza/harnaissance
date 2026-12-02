import { usePoll, totalTokens, type EvalRun } from "./api";
import { ago, duration, pct, tokens, usd } from "./format";
import { Status } from "./Status";
import { Card, Empty, Hint } from "./ui";
import "./Evals.css";

const totals = (e: EvalRun) => ({
  passed: e.cases.filter((c) => c.status === "passed").length,
  tokens: e.cases.reduce((s, c) => s + totalTokens(c.usage), 0),
  cost: e.cases.reduce((s, c) => s + c.cost_usd, 0),
  ms: e.cases.reduce((s, c) => s + c.duration_ms, 0),
});

export function Evals({ project }: { project: string }) {
  const p = encodeURIComponent(project);
  const { data, error } = usePoll<EvalRun[]>(`/api/projects/${p}/evals`, 4000);
  if (!data) return <p className="muted">{error ?? "Loading…"}</p>;
  if (data.length === 0)
    return (
      <Empty card>
        No evals for this project. Run <code>harn eval</code> in it to measure attempts, tokens and cost over a fixed suite.
      </Empty>
    );

  const oldest = data[data.length - 1];
  const base = totals(oldest);
  const chrono = [...data].reverse();
  const maxCost = Math.max(...chrono.map((e) => totals(e).cost));

  return (
    <>
      <Card>
        <h2>
          Cost per eval run <span className="muted">first run is the baseline</span>
        </h2>
        <div className="bars">
          {chrono.map((e, i) => {
            const t = totals(e);
            return (
              <Hint key={e.id} text={`${usd(t.cost)} · ${tokens(t.tokens)} tokens`}>
              <div className="bar-col">
                <span className="val">{usd(t.cost)}</span>
                <i style={{ height: `${(t.cost / maxCost) * 100}%` }} className={i === 0 ? "base" : ""} />
                <span className="lbl">#{i + 1}</span>
              </div>
              </Hint>
            );
          })}
        </div>
      </Card>

      {data.map((e, idx) => {
        const t = totals(e);
        const n = data.length - idx;
        return (
          <Card key={e.id}>
            <h2>
              Eval #{n}
              <span className="muted">{ago(e.startedAt)}</span>
              <span className="spacer" />
              <span className="sum">
                {t.passed}/{e.cases.length} passed · {tokens(t.tokens)} <em>{pct(t.tokens, base.tokens)}</em> ·{" "}
                {usd(t.cost)} <em>{pct(t.cost, base.cost)}</em> · {duration(t.ms)}
              </span>
            </h2>
            <table>
              <thead>
                <tr>
                  <th>Case</th>
                  <th>Status</th>
                  <th className="num">Attempts</th>
                  <th className="num">Tokens</th>
                  <th className="num">Cost</th>
                  <th className="num">Time</th>
                </tr>
              </thead>
              <tbody>
                {e.cases.map((c) => {
                  const run = c.log.split("/").pop()!;
                  return (
                    <tr key={c.name} onClick={() => (window.location.hash = `#/p/${p}/runs/${encodeURIComponent(run)}`)}>
                      <td>
                        <code>{c.name}</code>
                      </td>
                      <td>
                        <Status status={c.status} />
                      </td>
                      <td className="num">{c.attempts}</td>
                      <td className="num">{tokens(totalTokens(c.usage))}</td>
                      <td className="num">{usd(c.cost_usd)}</td>
                      <td className="num">{duration(c.duration_ms)}</td>
                    </tr>
                  );
                })}
              </tbody>
            </table>
          </Card>
        );
      })}
    </>
  );
}
