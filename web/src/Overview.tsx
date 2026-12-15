import { usePoll, type Project, type ProjectOverview, type Task } from "./api";
import { cardHref, cardRef, queueCmp } from "./cards";
import { ago, usd } from "./format";
import { Card, Chip, Empty, Metric, Metrics, Pill, type Tone } from "./ui";
import { DeployCard } from "./Deploy";
import "./Overview.css";

/**
 * A project's home: what needs a person (Review, Failed), what is running,
 * what is next, harn errors filed here, and how it is set up. The board is
 * one tab away.
 */
export function Overview({ project }: { project: Project }) {
  const id = encodeURIComponent(project.id);
  const tasks = usePoll<Task[]>(`/api/tasks?project=${id}`, 4000);
  const ov = usePoll<ProjectOverview>(`/api/projects/${id}/overview`, 15000);
  const base = `#/p/${id}`;
  const all = (tasks.data ?? []).filter((t) => t.kind !== "epic");
  const col = (c: Task["column"]) => all.filter((t) => t.column === c);
  const review = col("review");
  const failed = col("failed");
  const running = col("running");
  const ready = col("ready").sort((a, b) => (a.queuePosition ?? 1e9) - (b.queuePosition ?? 1e9) || queueCmp(a, b));
  const errors = all.filter((t) => t.source?.kind === "errlog" && t.column !== "done");
  const k = ov.data?.knobs;

  if (!tasks.data) return <p className="muted">{tasks.error ?? "Loading…"}</p>;

  return (
    <div className="overview">
      <Metrics>
        <Metric label="Running" value={String(running.length)} />
        <Metric label="In review" value={String(review.length)} />
        <Metric label="Ready" value={String(ready.length)} />
        <Metric label="Failed" value={String(failed.length)} />
        <Metric label="Spent, 24h" value={ov.data ? usd(ov.data.spend24h) : "…"} />
      </Metrics>

      <div className="overview-grid">
        <Section title="Needs you" more={`${base}/board`} empty="Nothing in Review or Failed.">
          {[...review, ...failed].map((t) => (
            <CardLine key={t.id} t={t} prefix={project.prefix} tone={t.column === "failed" ? "bad" : "warn"} />
          ))}
        </Section>
        <Section title="Working now" empty="No agent is working on this project.">
          {running.map((t) => (
            <CardLine key={t.id} t={t} prefix={project.prefix} tone="info" pulse note={t.agent ?? undefined} />
          ))}
        </Section>
        <Section title="Up next" more={`${base}/board`} empty="Ready is empty.">
          {ready.slice(0, 6).map((t) => (
            <CardLine key={t.id} t={t} prefix={project.prefix} note={t.queuePosition ? `#${t.queuePosition} in queue` : undefined} />
          ))}
        </Section>
        <Section title="harn errors filed here" more="#/logs" empty="No open error cards.">
          {errors.map((t) => (
            <CardLine key={t.id} t={t} prefix={project.prefix} tone="bad" />
          ))}
        </Section>
      </div>

      <DeployCard project={project.id} />

      <Card className="overview-setup">
        <h2>
          Setup <a className="muted small" href={`${base}/config`}>Edit in Config</a>
        </h2>
        {k ? (
          <div className="overview-chips">
            <Setting label="Planner's cards" value={k.queue ? "go to Ready" : "stay in Backlog"} />
            <Setting label="Plans Backlog" value={k.plan ? "on" : "off"} />
            <Setting label="Review" value={k.review ? "on" : "off"} />
            <Setting label="Land" value={k.land} />
            <Setting label="Push" value={k.push} />
            <Setting label="Cap per card" value={k.maxCostUsd ? usd(k.maxCostUsd) : "none"} />
            <Setting
              label="Standing goal"
              value={k.goal ? `every ${k.goalEveryMinutes || "–"} min` : "none"}
              title={k.goal || undefined}
            />
          </div>
        ) : (
          <p className="muted small">{ov.error ?? "harn.toml could not be read."}</p>
        )}
        {ov.data?.group && (
          <p className="muted small overview-group">
            In group <b>{ov.data.group.name}</b>
            {ov.data.group.root && (
              <>
                {" "}at <code>{ov.data.group.root}</code>
              </>
            )}
            {ov.data.group.contextFiles.length > 0 && <> · shared context: {ov.data.group.contextFiles.join(", ")}</>}
          </p>
        )}
        <p className="muted small">
          <code>{project.path}</code>
        </p>
      </Card>
    </div>
  );
}

function Section({ title, more, empty, children }: { title: string; more?: string; empty: string; children: React.ReactNode[] }) {
  return (
    <Card className="overview-section">
      <h2>
        {title}
        {more && (
          <a className="muted small" href={more}>
            Open
          </a>
        )}
      </h2>
      {children.length ? <ul>{children}</ul> : <Empty>{empty}</Empty>}
    </Card>
  );
}

function CardLine({ t, prefix, tone, pulse, note }: { t: Task; prefix: string; tone?: Tone; pulse?: boolean; note?: string }) {
  return (
    <li>
      <a href={cardHref(t)}>
        <span className="overview-ref">{cardRef(t, prefix)}</span>
        <span className="overview-title">{t.title}</span>
      </a>
      <span className="overview-meta">
        {note && <span className="muted small">{note}</span>}
        <Pill tone={tone ?? "neutral"} pulse={pulse} compact>
          {t.column}
        </Pill>
        <span className="muted small">{ago(t.updatedAt)}</span>
      </span>
    </li>
  );
}

function Setting({ label, value, title }: { label: string; value: string; title?: string }) {
  return (
    <span className="overview-setting" title={title}>
      <span className="muted">{label}</span> <Chip>{value}</Chip>
    </span>
  );
}
