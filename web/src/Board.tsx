import { useState } from "react";
import { api, useAgents, usePoll, type Column, type Project, type RunDetail, type ServerStatus, type Task } from "./api";
import { tokens, usd } from "./format";
import { go } from "./App";
import { NewTask } from "./Dialogs";
import { TaskPanel } from "./TaskPanel";
import { Button, Dot, EmptyState, Hint, Pill, Pulse, Tabs, Tag, Toast } from "./ui";
import "./Board.css";

export const COLUMNS: { id: Column; label: string; hint: string }[] = [
  { id: "backlog", label: "Backlog", hint: "Drafts. Nothing runs from here." },
  { id: "ready", label: "Ready", hint: "The queue. Agents take these from the top." },
  { id: "running", label: "Running", hint: "An agent is working on it." },
  { id: "review", label: "Review", hint: "Checks passed. Merge or discard." },
  { id: "failed", label: "Failed", hint: "Out of attempts or the agent errored." },
  { id: "done", label: "Done", hint: "Merged." },
];

const DRAGGABLE: Column[] = ["backlog", "ready", "failed"];
const DROPPABLE: Column[] = ["backlog", "ready"];

export function Board({
  project,
  projects,
  openTask,
  onAddProject,
  onChange,
}: {
  project: string;
  projects: Project[];
  openTask?: string;
  onAddProject: () => void;
  onChange: () => void;
}) {
  const { data, error, reload } = usePoll<Task[]>(`/api/tasks?project=${encodeURIComponent(project)}`, 1500);
  const [creating, setCreating] = useState(false);
  const [dragging, setDragging] = useState<Task | null>(null);
  const [over, setOver] = useState<{ col: Column; before: string | null } | null>(null);
  const [toast, setToast] = useState<string | null>(null);
  const [phoneCol, setPhoneCol] = useState<Column | null>(null);
  const all = project === "all";
  const names = Object.fromEntries(projects.map((p) => [p.id, p.name]));
  const base = all ? "#/" : `#/p/${encodeURIComponent(project)}`;

  const refresh = () => {
    reload();
    onChange();
  };

  if (projects.length === 0 && data) {
    return (
      <EmptyState
        title="No projects yet"
        action={
          <Button variant="primary" onClick={onAddProject}>
            Add a project
          </Button>
        }
      >
        <p className="muted">A project is a git repository harn works on. Each one gets its own board.</p>
      </EmptyState>
    );
  }
  if (!data) return <p className="muted">{error ?? "Loading…"}</p>;

  const byCol = (c: Column) => data.filter((t) => t.column === c).sort((a, b) => a.order - b.order);

  async function drop(col: Column, before: string | null) {
    const t = dragging;
    setDragging(null);
    setOver(null);
    if (!t || !DROPPABLE.includes(col)) return;
    const list = byCol(col).filter((x) => x.id !== t.id);
    const i = before ? list.findIndex((x) => x.id === before) : list.length;
    const prev = list[i - 1]?.order;
    const next = list[i]?.order;
    const order =
      prev === undefined && next === undefined
        ? 1
        : prev === undefined
          ? next! - 1
          : next === undefined
            ? prev + 1
            : (prev + next) / 2;
    if (t.column === col && t.order === order) return;
    try {
      await api("PATCH", `/api/tasks/${t.id}`, { column: col, order });
    } catch (e) {
      setToast(String((e as Error).message));
      setTimeout(() => setToast(null), 4000);
    }
    refresh();
  }

  const open = data.find((t) => t.id === openTask);
  // On a phone the board shows one column at a time; start on the one that needs you.
  const shownCol: Column =
    phoneCol ?? (["review", "running", "failed", "ready", "backlog"] as Column[]).find((c) => byCol(c).length > 0) ?? "backlog";

  return (
    <>
      <div className="board-bar">
        <span className="muted small">
          {data.length} tasks · {data.filter((t) => t.column === "ready").length} queued
        </span>
        <WorkerStatus project={project} />
        <span className="spacer" />
        <Button variant="primary" onClick={() => setCreating(true)}>
          + New task
        </Button>
      </div>
      <Tabs
        variant="chips"
        className="col-switch"
        label="Columns"
        value={shownCol}
        onChange={setPhoneCol}
        items={COLUMNS.map((c) => ({
          id: c.id,
          label: (
            <>
              <Dot col={c.id} />
              {c.label}
              <span className="count">{byCol(c.id).length}</span>
            </>
          ),
        }))}
      />
      <div className="board">
        {COLUMNS.map((c) => {
          const cards = byCol(c.id);
          const canDrop = dragging && DROPPABLE.includes(c.id);
          return (
            <section
              key={c.id}
              className={`col col-${c.id} ${shownCol === c.id ? "shown" : ""} ${canDrop ? "can-drop" : ""} ${dragging && !canDrop ? "no-drop" : ""} ${over?.col === c.id && canDrop ? "over" : ""}`}
              onDragOver={(e) => {
                if (!canDrop) return;
                e.preventDefault();
                if (over?.col !== c.id || over.before !== null) {
                  if (!(e.target as HTMLElement).closest(".task")) setOver({ col: c.id, before: null });
                }
              }}
              onDrop={(e) => {
                e.preventDefault();
                drop(c.id, over?.col === c.id ? over.before : null);
              }}
            >
              <Hint text={c.hint}>
              <header>
                <Dot col={c.id} />
                <h2>{c.label}</h2>
                <span className="count">{cards.length}</span>
              </header>
              </Hint>
              <div className="cards">
                {cards.map((t) => (
                  <div key={t.id}>
                    {over?.col === c.id && over.before === t.id && dragging?.id !== t.id && <div className="drop-line" />}
                    <Card
                      t={t}
                      project={all ? names[t.project] ?? t.project : null}
                      draggable={DRAGGABLE.includes(t.column)}
                      dragging={dragging?.id === t.id}
                      onDragStart={() => setDragging(t)}
                      onDragEnd={() => {
                        setDragging(null);
                        setOver(null);
                      }}
                      onDragOver={(e) => {
                        if (!canDrop) return;
                        e.preventDefault();
                        e.stopPropagation();
                        const r = e.currentTarget.getBoundingClientRect();
                        const after = e.clientY > r.top + r.height / 2;
                        const idx = cards.findIndex((x) => x.id === t.id);
                        const before = after ? cards[idx + 1]?.id ?? null : t.id;
                        if (over?.col !== c.id || over.before !== before) setOver({ col: c.id, before });
                      }}
                      onOpen={() => go(`#/p/${encodeURIComponent(t.project)}/t/${t.id}`)}
                    />
                  </div>
                ))}
                {over?.col === c.id && over.before === null && canDrop && <div className="drop-line" />}
                {cards.length === 0 && !dragging && <p className="col-empty">{c.hint}</p>}
              </div>
            </section>
          );
        })}
      </div>

      {creating && (
        <NewTask
          projects={projects}
          project={all ? null : project}
          onClose={() => setCreating(false)}
          onCreated={() => {
            setCreating(false);
            refresh();
          }}
        />
      )}
      {openTask && (
        <TaskPanel
          task={open ?? null}
          projectName={open ? names[open.project] : undefined}
          onClose={() => go(base)}
          onChange={refresh}
        />
      )}
      {toast && <Toast>{toast}</Toast>}
    </>
  );
}

function Card({
  t,
  project,
  draggable,
  dragging,
  onDragStart,
  onDragEnd,
  onDragOver,
  onOpen,
}: {
  t: Task;
  project: string | null;
  draggable: boolean;
  dragging: boolean;
  onDragStart: () => void;
  onDragEnd: () => void;
  onDragOver: (e: React.DragEvent<HTMLElement>) => void;
  onOpen: () => void;
}) {
  return (
    <article
      className={`task ${dragging ? "dragging" : ""} ${draggable ? "grab" : ""}`}
      draggable={draggable}
      onDragStart={(e) => {
        e.dataTransfer.effectAllowed = "move";
        e.dataTransfer.setData("text/plain", t.id);
        onDragStart();
      }}
      onDragEnd={onDragEnd}
      onDragOver={onDragOver}
      onClick={onOpen}
    >
      {(project || t.agent) && (
        <div className="chips-row">
          {project && (
            <Tag tone="neutral" className="proj">
              {project}
            </Tag>
          )}
          {t.agent && <Tag>{t.agent}</Tag>}
        </div>
      )}
      <h3>{t.title}</h3>
      {t.planning && (
        <div className="status-line planning">
          <Pulse />
          planner is writing the spec
        </div>
      )}
      {t.feedback && t.column === "ready" && <div className="status-line feedback">change request: {t.feedback}</div>}
      {t.column === "review" && t.review && (
        <div className={`status-line ${t.review.verdict === "approve" ? "approved" : "changes"}`}>
          {t.review.verdict === "approve"
            ? `reviewer approved`
            : t.review.verdict === "changes"
              ? `reviewer still has ${t.review.comments.length} comment${t.review.comments.length === 1 ? "" : "s"}`
              : "reviewer gave no verdict"}
        </div>
      )}
      {t.column === "running" && <LiveLine t={t} />}
      {t.column === "failed" && t.error && <p className="card-err">{t.error}</p>}
      {(t.attempts > 0 || t.branch) && (
        <footer>
          {t.attempts > 0 && <span>{t.attempts} att</span>}
          {t.tokens > 0 && <span>{tokens(t.tokens)}</span>}
          {t.costUsd > 0 && <span>{usd(t.costUsd)}</span>}
          {t.column === "review" && t.branch && <code>{t.branch.replace(/^harn\//, "")}</code>}
        </footer>
      )}
    </article>
  );
}

/** The latest feed line of a running task's current run. */
function LiveLine({ t }: { t: Task }) {
  const log = t.runs[t.runs.length - 1];
  const { data } = usePoll<RunDetail>(
    log ? `/api/projects/${encodeURIComponent(t.project)}/runs/${encodeURIComponent(log)}` : null,
    1500,
  );
  const line = data?.summary.lastLine ?? "starting…";
  const attempt = data?.summary.attempts;
  const last = [...(data?.events ?? [])].reverse().find((e) => e.event === "feed");
  const who = last?.round ? `reviewer · round ${last.round}` : data ? `attempt ${(attempt ?? 0) + 1}` : null;
  return (
    <div className="live-line">
      <Pulse />
      <code>{line.replace(/^[→✗│]\s?/, "")}</code>
      {who ? <small>{who}</small> : null}
    </div>
  );
}

const hhmm = (ts: number) => new Date(ts).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });

/** Autopilot for this project, and whatever holds the worker back. */
function WorkerStatus({ project }: { project: string }) {
  const { data: st, reload } = usePoll<ServerStatus>("/api/status", 3000);
  const agents = useAgents(project === "all" ? null : project);
  const ap = agents?.autopilot;
  const money = (n: number) => `$${n.toFixed(n < 10 ? 2 : 0)}`;
  const does = ap ? [ap.plan && "plans the backlog", ap.queue && "queues planned cards", ap.land === "merge" && "merges approved ones"].filter(Boolean) : [];
  return (
    <>
      {does.length > 0 && (
        <Hint text={`Autopilot ${does.join(" and ")}. Set in harn.toml under [autopilot].`}>
        <Pill tone="accent" outline compact className="ap-chip">
          <Pulse />
          Autopilot
        </Pill>
        </Hint>
      )}
      {st?.hold?.kind === "usage_limit" && (
        <Hint text={st.hold.reason}>
        <Pill tone="warn" outline compact className="hold-chip">
          Paused by the usage limit{st.hold.until ? ` · resumes ${hhmm(st.hold.until)}` : ""}
          <Button
            className="hold-act"
            onClick={async () => {
              await api("POST", "/api/status/resume");
              reload();
            }}
          >
            Resume now
          </Button>
        </Pill>
        </Hint>
      )}
      {st?.hold?.kind === "paused" && (
        <Hint text={st.hold.reason}>
        <Pill tone="warn" outline compact className="hold-chip">
          Worker paused
          <Button
            className="hold-act"
            onClick={async () => {
              await api("POST", "/api/worker/run");
              reload();
            }}
          >
            Run
          </Button>
        </Pill>
        </Hint>
      )}
      {st?.hold?.kind === "restarting" && (
        <Hint text={st.hold.reason}>
        <Pill tone="info" outline compact className="hold-chip">
          <Pulse />
          Restarting after the running agents finish
        </Pill>
        </Hint>
      )}
      {st && st.hold?.kind !== "paused" && st.hold?.kind !== "restarting" && (
        <Hint text="Stop taking new cards. Running cards finish.">
        <Button
          variant="ghost"
          size="sm"
          className="pause-btn"
          onClick={async () => {
            await api("POST", "/api/worker/pause");
            reload();
          }}
        >
          Pause
        </Button>
        </Hint>
      )}
      {st?.hold?.kind === "budget" && (
        <Hint text="Change it in Settings">
        <Pill tone="warn" outline compact className="hold-chip">
          Budget reached · {money(st.spent24h)} of {money(st.dailyBudgetUsd)} in 24 h
        </Pill>
        </Hint>
      )}
      {st && !st.hold && st.dailyBudgetUsd > 0 && (
        <Hint text="Agent spending in the last 24 hours, against the budget in Settings">
        <span className="muted small num">
          {money(st.spent24h)} of {money(st.dailyBudgetUsd)} in 24 h
        </span>
        </Hint>
      )}
    </>
  );
}
