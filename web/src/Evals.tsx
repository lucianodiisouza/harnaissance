import { usePoll, totalTokens, type EvalRun, type RouteStat } from "./api";
import { ago, duration, tokens, usd } from "./format";
import { Status } from "./Status";
import { Card, Empty, Pill } from "./ui";
import "./Evals.css";

const totals = (e: EvalRun) => ({
  passed: e.cases.filter((c) => c.status === "passed").length,
  tokens: e.cases.reduce((s, c) => s + totalTokens(c.usage), 0),
  cost: e.cases.reduce((s, c) => s + c.cost_usd, 0),
  ms: e.cases.reduce((s, c) => s + c.duration_ms, 0),
  turns: e.cases.reduce((s, c) => s + (c.turns ?? 0), 0),
});

function Routes({ project }: { project: string }) {
  const { data, error } = usePoll<RouteStat[]>(`/api/projects/${project}/routes`, 4000);
  return (
    <Card>
      <h2>Routes</h2>
      {!data ? (
        <p className="muted">{error ?? "Loading…"}</p>
      ) : data.length === 0 ? (
        <p className="muted">No runs with a recorded route yet.</p>
      ) : (
        <table>
          <thead>
            <tr>
              <th>Kind</th>
              <th>Route</th>
              <th className="num">Runs</th>
              <th className="num">First-attempt pass</th>
              <th className="num">Attempts</th>
              <th className="num">Review rounds</th>
              <th className="num">Cost</th>
              <th className="num">Time</th>
            </tr>
          </thead>
          <tbody>
            {data.map((r) => (
              <tr key={`${r.kind}/${r.route}`}>
                <td>{r.kind}</td>
                <td>
                  <code>{r.route}</code>
                </td>
                <td className="num">{r.runs}</td>
                <td className="num">{Math.round(r.first_attempt_pass_rate * 100)}%</td>
                <td className="num">{r.avg_attempts.toFixed(1)}</td>
                <td className="num">{r.avg_review_rounds.toFixed(1)}</td>
                <td className="num">{usd(r.avg_cost_usd)}</td>
                <td className="num">{duration(r.avg_duration_ms)}</td>
              </tr>
            ))}
          </tbody>
        </table>
      )}
    </Card>
  );
}

export function Evals({ project }: { project: string }) {
  const p = encodeURIComponent(project);
  const { data, error } = usePoll<EvalRun[]>(`/api/projects/${p}/evals`, 4000);
  if (!data)
    return (
      <>
        <Routes project={p} />
        <p className="muted">{error ?? "Loading…"}</p>
      </>
    );
  if (data.length === 0)
    return (
      <>
        <Routes project={p} />
        <Empty card>
          No evals for this project. Run <code>harn eval</code> in it to measure attempts, tokens and cost over a fixed suite.
        </Empty>
      </>
    );

  const suites = new Map<string, EvalRun[]>();
  for (const e of data) suites.set(e.suite, [...(suites.get(e.suite) ?? []), e]);

  return (
    <>
      <Routes project={p} />
      {[...suites].map(([suite, runs]) => (
        <Card key={suite}>
          <h2>
            {suite || "Eval runs"} <span className="muted">per harn version</span>
          </h2>
          <table>
            <thead>
              <tr>
                <th>Version</th>
                <th>Run</th>
                <th className="num">Pass rate</th>
                <th className="num">Turns</th>
                <th className="num">Tokens</th>
                <th className="num">Cost</th>
                <th className="num">Time</th>
                <th />
              </tr>
            </thead>
            <tbody>
              {runs.map((e) => {
                const t = totals(e);
                return (
                  <tr key={e.id}>
                    <td>
                      <code>{e.harnVersion || "unknown"}</code>
                    </td>
                    <td>{ago(e.startedAt)}</td>
                    <td className="num">{e.cases.length ? `${Math.round((t.passed / e.cases.length) * 100)}%` : "–"} ({t.passed}/{e.cases.length})</td>
                    <td className="num">{t.turns}</td>
                    <td className="num">{tokens(t.tokens)}</td>
                    <td className="num">{usd(t.cost)}</td>
                    <td className="num">{duration(t.ms)}</td>
                    <td>{e.regressions.length > 0 && <Pill tone="bad">{e.regressions.length} regression{e.regressions.length > 1 ? "s" : ""}</Pill>}</td>
                  </tr>
                );
              })}
            </tbody>
          </table>
        </Card>
      ))}

      {data.map((e) => {
        const t = totals(e);
        const bad = new Map(e.regressions.map((r) => [r.name, r.reasons]));
        return (
          <Card key={e.id}>
            <h2>
              {e.suite || "Eval"} {e.harnVersion && <code>{e.harnVersion}</code>}
              <span className="muted">{ago(e.startedAt)}</span>
              <span className="spacer" />
              <span className="sum">
                {t.passed}/{e.cases.length} passed · {tokens(t.tokens)} · {usd(t.cost)} · {duration(t.ms)}
              </span>
            </h2>
            <table>
              <thead>
                <tr>
                  <th>Case</th>
                  <th>Status</th>
                  <th className="num">Attempts</th>
                  <th className="num">Turns</th>
                  <th className="num">Tokens</th>
                  <th className="num">Cost</th>
                  <th className="num">Time</th>
                </tr>
              </thead>
              <tbody>
                {e.cases.map((c) => {
                  const run = c.log.split("/").pop()!;
                  const reasons = bad.get(c.name);
                  return (
                    <tr
                      key={c.name}
                      className={reasons ? "regressed" : undefined}
                      onClick={() => (window.location.hash = `#/p/${p}/runs/${encodeURIComponent(run)}`)}
                    >
                      <td>
                        <code>{c.name}</code>{" "}
                        {c.route && <span className="muted">{c.route}</span>}{" "}
                        {reasons && (
                          <Pill tone="bad" title={reasons.join(", ")}>
                            Regression
                          </Pill>
                        )}
                      </td>
                      <td>
                        <Status status={c.status} />
                      </td>
                      <td className="num">{c.attempts}</td>
                      <td className="num">{c.turns ?? "–"}</td>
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
