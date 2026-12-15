import type { ReactNode } from "react";
import { usePoll, type AgentsInfo, type RouteTotal, type Task } from "./api";
import { go } from "./App";
import { LiveLine } from "./Board";
import { cardHref, cardRef, progress, queueCmp } from "./cards";
import { ago, usd } from "./format";
import { Card, Dot, List, ListEmpty, Priority, Progress, Pulse, Row, Tag } from "./ui";
import "./Team.css";

const DEFAULT = "default";
const NEXT_SHOWN = 8;

/**
 * What the team is doing: each agent and its load, what runs now and its
 * latest step, what comes next from Ready, and what waits on a person.
 */
export function Team({
  project,
  tasks,
  prefixes,
  names,
  agents,
}: {
  project: string;
  tasks: Task[];
  prefixes: Record<string, string>;
  /** Project names, on the All board; null on a project's own. */
  names: Record<string, string> | null;
  agents: AgentsInfo | null;
}) {
  const { data: routeTotals } = usePoll<RouteTotal[]>(`/api/routes?project=${encodeURIComponent(project)}`, 5000);
  const work = tasks.filter((t) => t.kind !== "epic");
  const running = work.filter((t) => t.column === "running");
  const ready = work.filter((t) => t.column === "ready").sort(queueCmp);
  const review = work.filter((t) => t.column === "review").sort((a, b) => a.updatedAt - b.updatedAt);
  const failed = work.filter((t) => t.column === "failed").sort((a, b) => b.updatedAt - a.updatedAt);
  const planning = work.filter((t) => t.planning);
  const epics = tasks.filter((t) => t.kind === "epic" && t.column !== "done").sort((a, b) => a.priority - b.priority || a.number - b.number);
  const ref = (t: Task) => cardRef(t, prefixes[t.project]);
  const who = (t: Task) => t.agent ?? DEFAULT;

  // Every role the project has, plus any a card names; the base agent too when it has work.
  const roster = [
    ...new Set([
      ...(agents?.agents.filter((a) => a.implements).map((a) => a.name) ?? []),
      ...work.filter((t) => t.column !== "done").map(who),
    ]),
  ].sort((a, b) => (a === DEFAULT ? -1 : b === DEFAULT ? 1 : a.localeCompare(b)));

  const row = (t: Task, end?: ReactNode, sub?: ReactNode) => (
    <Row key={t.id} className="team-row" icon={<Dot col={t.column} />} title={<>
      <span className="ref">{ref(t)}</span> {t.title}
    </>} sub={sub} onClick={() => go(cardHref(t))}>
      <span className="team-row-end">
        {names && <Tag tone="neutral">{names[t.project] ?? t.project}</Tag>}
        <Priority p={t.priority} quiet />
        {end}
      </span>
    </Row>
  );

  return (
    <div className="team">
      <section className="team-agents" aria-label="Agents">
        {roster.length === 0 && <p className="muted small">No agents have work yet.</p>}
        {roster.map((name) => {
          const mine = work.filter((t) => who(t) === name);
          const now = mine.filter((t) => t.column === "running");
          const next = mine.filter((t) => t.column === "ready").length;
          const waiting = mine.filter((t) => t.column === "review").length;
          const stuck = mine.filter((t) => t.column === "failed").length;
          const desc = agents?.agents.find((a) => a.name === name)?.description;
          return (
            <Card as="div" key={name} className={`agent-card ${now.length ? "busy" : ""}`}>
              <div className="agent-head">
                {now.length > 0 && <Pulse />}
                <strong>{name === DEFAULT ? "Default agent" : name}</strong>
                <span className="muted small">{now.length ? "working" : "idle"}</span>
              </div>
              {desc && <p className="muted small agent-desc">{desc}</p>}
              {now.map((t) => (
                <a key={t.id} className="agent-now ellip" href={cardHref(t)}>
                  <span className="ref">{ref(t)}</span> {t.title}
                </a>
              ))}
              <div className="agent-counts">
                <span>{next} next</span>
                <span>{waiting} in review</span>
                {stuck > 0 && <span className="bad">{stuck} failed</span>}
              </div>
            </Card>
          );
        })}
      </section>

      <div className="team-grid">
        <Card className="team-section">
          <h2>
            Running now <span className="count">{running.length}</span>
          </h2>
          {running.length === 0 && planning.length === 0 ? (
            <ListEmpty>Nobody is working. Queue a card in Ready.</ListEmpty>
          ) : (
            <div className="team-running">
              {running.map((t) => (
                <a key={t.id} className="team-live" href={cardHref(t)}>
                  <div className="team-live-head">
                    <span className="ref">{ref(t)}</span>
                    <span className="ellip">{t.title}</span>
                    <Tag className="agent-live">
                      <Pulse />
                      {who(t)}
                    </Tag>
                  </div>
                  <LiveLine t={t} />
                </a>
              ))}
              {planning.map((t) => (
                <a key={t.id} className="team-live" href={cardHref(t)}>
                  <div className="team-live-head">
                    <span className="ref">{ref(t)}</span>
                    <span className="ellip">{t.title}</span>
                    <Tag tone="neutral">planner</Tag>
                  </div>
                  <div className="status-line planning">
                    <Pulse />
                    writing the spec
                  </div>
                </a>
              ))}
            </div>
          )}
        </Card>

        <Card className="team-section">
          <h2>
            Up next <span className="count">{ready.length}</span>
          </h2>
          {ready.length === 0 ? (
            <ListEmpty>Ready is empty.</ListEmpty>
          ) : (
            <List variant="menu">
              {ready.slice(0, NEXT_SHOWN).map((t, i) => row(t, <Tag>{who(t)}</Tag>, i === 0 ? "next to start" : undefined))}
              {ready.length > NEXT_SHOWN && <p className="muted small more">and {ready.length - NEXT_SHOWN} more</p>}
            </List>
          )}
        </Card>

        <Card className="team-section">
          <h2>
            Waiting for you <span className="count">{review.length}</span>
          </h2>
          {review.length === 0 ? (
            <ListEmpty>Nothing to review.</ListEmpty>
          ) : (
            <List variant="menu">
              {review.map((t) =>
                row(
                  t,
                  <Tag>{who(t)}</Tag>,
                  t.review?.verdict === "approve"
                    ? `reviewer approved · ${ago(t.updatedAt)}`
                    : t.review?.verdict === "changes"
                      ? `reviewer has ${t.review.comments.length} comment${t.review.comments.length === 1 ? "" : "s"} · ${ago(t.updatedAt)}`
                      : `checks passed · ${ago(t.updatedAt)}`,
                ),
              )}
            </List>
          )}
        </Card>

        <Card className="team-section">
          <h2>
            Failed <span className="count">{failed.length}</span>
          </h2>
          {failed.length === 0 ? (
            <ListEmpty>No failures.</ListEmpty>
          ) : (
            <List variant="menu">{failed.map((t) => row(t, <Tag>{who(t)}</Tag>, t.error?.split("\n")[0] ?? "failed"))}</List>
          )}
        </Card>

        {routeTotals && routeTotals.length > 0 && (
          <Card className="team-section">
            <h2>
              Routes <span className="count">{routeTotals.length}</span>
            </h2>
            <List variant="divided">
              {routeTotals.map((r) => (
                <li key={r.route} className="team-epic">
                  <span className="ellip">{r.route}</span>
                  <span className="muted small">
                    {r.cards} card{r.cards === 1 ? "" : "s"}
                  </span>
                  <span>{usd(r.costUsd)}</span>
                </li>
              ))}
            </List>
          </Card>
        )}

        {epics.length > 0 && (
          <Card className="team-section team-epics">
            <h2>
              Epics <span className="count">{epics.length}</span>
            </h2>
            <List variant="divided">
              {epics.map((e) => {
                const p = progress(tasks, e.id);
                return (
                  <li key={e.id}>
                    <a className="team-epic" href={cardHref(e)}>
                      <span className="ref">{ref(e)}</span>
                      <span className="ellip">{e.title}</span>
                      <Priority p={e.priority} quiet />
                    </a>
                    <Progress done={p.done} total={p.total} />
                  </li>
                );
              })}
            </List>
          </Card>
        )}
      </div>
    </div>
  );
}
