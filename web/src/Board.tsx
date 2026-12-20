import { useState } from "react";
import { api, useAgents, usePoll, type Column, type Group, type Priority, type Project, type ProjectOverview, type RunDetail, type ServerStatus, type Task } from "./api";
import { ordinal, tokens, usd } from "./format";
import { go } from "./App";
import { NewTask } from "./Dialogs";
import { TaskPanel } from "./TaskPanel";
import { Team } from "./Team";
import { cardHref, cardRef, epicOf, findCard, landNote, matches, PRIORITIES, progress, QUEUED, queueCmp, waitingText } from "./cards";
import { Button, ChoicePill, Dot, EmptyState, Hint, Input, Picker, Pill, Priority as PriorityTag, Progress, Pulse, Tabs, Tag, Toast } from "./ui";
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

type View = "board" | "team";
type Sort = "board" | "priority" | "created" | "updated";

const SORTS: { value: Sort; label: string; hint: string }[] = [
  { value: "board", label: "Board order", hint: "The queue: priority, then where you dragged it." },
  { value: "priority", label: "Priority", hint: "P0 first in every column." },
  { value: "created", label: "Newest", hint: "Most recently created first." },
  { value: "updated", label: "Recently updated", hint: "Most recently changed first." },
];

/** A per-browser preference; the board works the same without storage. */
function useStored<T extends string>(key: string, initial: T, valid: readonly T[]): [T, (v: T) => void] {
  const [v, setV] = useState<T>(() => {
    try {
      const s = localStorage.getItem(`harn.board.${key}`) as T | null;
      return s && valid.includes(s) ? s : initial;
    } catch {
      return initial;
    }
  });
  const set = (x: T) => {
    setV(x);
    try {
      localStorage.setItem(`harn.board.${key}`, x);
    } catch {
      // storage off: the choice lasts until reload
    }
  };
  return [v, set];
}

export function Board({
  project,
  group,
  projects,
  openTask,
  onAddProject,
  onChange,
}: {
  project: string;
  /** Set on a group's combined board: shows only the group's projects. */
  group?: Group;
  projects: Project[];
  openTask?: string;
  onAddProject: () => void;
  onChange: () => void;
}) {
  const { data: raw, error, reload } = usePoll<Task[]>(`/api/tasks?project=${encodeURIComponent(project)}`, 1500);
  const [fProject, setFProject] = useState<string>("any");
  const data =
    raw && group
      ? raw.filter((t) => group.projects.some((p) => p.id === t.project) && (fProject === "any" || t.project === fProject))
      : raw;
  const { data: status } = usePoll<ServerStatus>("/api/status", 3000);
  const finishProjects = new Set((status?.finishMode?.projects ?? []).map((p) => p.id));
  const [creating, setCreating] = useState(false);
  const [dragging, setDragging] = useState<Task | null>(null);
  const [over, setOver] = useState<{ col: Column; before: string | null } | null>(null);
  const [toast, setToast] = useState<string | null>(null);
  const [phoneCol, setPhoneCol] = useState<Column | null>(null);
  const [query, setQuery] = useState("");
  const [fPriority, setFPriority] = useState<string>("any");
  const [fAgent, setFAgent] = useState<string>("any");
  const [fEpic, setFEpic] = useState<string>("any");
  const [view, setView] = useStored<View>("view", "board", ["board", "team"]);
  const [sort, setSort] = useStored<Sort>("sort", "board", ["board", "priority", "created", "updated"]);
  const [groupBy, setGroupBy] = useStored<"on" | "off">("group", "off", ["on", "off"]);
  const agents = useAgents(project === "all" ? null : project);
  const all = project === "all";
  const names = Object.fromEntries(projects.map((p) => [p.id, p.name]));
  const prefixes: Record<string, string> = Object.fromEntries(projects.map((p) => [p.id, p.prefix ?? ""]));
  const base = group ? `#/g/${encodeURIComponent(group.id)}` : all ? "#/" : `#/p/${encodeURIComponent(project)}/board`;

  const refresh = () => {
    reload();
    onChange();
  };
  const say = (msg: string) => {
    setToast(msg);
    setTimeout(() => setToast(null), 4000);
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

  const byId = new Map(data.map((t) => [t.id, t]));
  const epics = data.filter((t) => t.kind === "epic").sort((a, b) => a.number - b.number);
  const epicKey = (t: Task) => (t.kind === "epic" ? t.id : (epicOf(t, byId)?.id ?? null));
  // Agents a card can have: the project's roles, and any a card already names.
  const agentNames = [
    ...new Set([...(agents?.agents.filter((a) => a.implements).map((a) => a.name) ?? []), ...data.flatMap((t) => (t.agent ? [t.agent] : []))]),
  ].sort();

  const filtered = fProject !== "any" || query.trim() !== "" || fPriority !== "any" || fAgent !== "any" || fEpic !== "any";
  const visible = data.filter(
    (t) =>
      matches(t, query, prefixes[t.project] ?? "") &&
      (fPriority === "any" || String(t.priority) === fPriority) &&
      (fAgent === "any" || (fAgent === "" ? !t.agent && t.kind !== "epic" : t.agent === fAgent)) &&
      (fEpic === "any" || (fEpic === "none" ? epicKey(t) === null : epicKey(t) === fEpic)),
  );
  const cmp = (c: Column) =>
    sort === "priority"
      ? (a: Task, b: Task) => a.priority - b.priority || a.order - b.order
      : sort === "created"
        ? (a: Task, b: Task) => b.createdAt - a.createdAt
        : sort === "updated"
          ? (a: Task, b: Task) => b.updatedAt - a.updatedAt
          : QUEUED.includes(c)
            ? queueCmp
            : (a: Task, b: Task) => a.order - b.order;
  const byCol = (c: Column) => visible.filter((t) => t.column === c).sort(cmp(c));
  // Dragging sets the queue's order, so it works only while the board shows that order.
  const canReorder = sort === "board" && groupBy === "off";

  async function drop(col: Column, before: string | null) {
    const t = dragging;
    setDragging(null);
    setOver(null);
    if (!t || !DROPPABLE.includes(col)) return;
    const list = byCol(col).filter((x) => x.id !== t.id);
    const i = before ? list.findIndex((x) => x.id === before) : list.length;
    const prev = list[i - 1];
    const next = list[i];
    // The queue sorts by priority first: a card dropped among other
    // priorities takes theirs, so it stays where it was put.
    const priority = Math.min(Math.max(t.priority, prev?.priority ?? 0), next?.priority ?? 3) as Priority;
    const p = prev?.priority === priority ? prev.order : undefined;
    const n = next?.priority === priority ? next.order : undefined;
    const order =
      p === undefined && n === undefined
        ? t.column === col
          ? t.order
          : Math.max(0, ...list.map((x) => x.order)) + 1
        : p === undefined
          ? n! - 1
          : n === undefined
            ? p + 1
            : (p + n) / 2;
    if (t.column === col && t.order === order && t.priority === priority) return;
    try {
      await api("PATCH", `/api/tasks/${t.id}`, { column: col, order, priority });
      if (priority !== t.priority) say(`${cardRef(t, prefixes[t.project])} is now P${priority}, like the cards around it.`);
    } catch (e) {
      say(String((e as Error).message));
    }
    refresh();
  }

  const open = findCard(data, openTask, project);
  // On a phone the board shows one column at a time; start on the one that needs you.
  const shownCol: Column =
    phoneCol ?? (["review", "running", "failed", "ready", "backlog"] as Column[]).find((c) => byCol(c).length > 0) ?? "backlog";

  const renderCard = (t: Task, c: Column, cards: Task[]) => {
    const canDrop = dragging && DROPPABLE.includes(c);
    return (
      <div key={t.id}>
        {over?.col === c && over.before === t.id && dragging?.id !== t.id && <div className="drop-line" />}
        <Card
          t={t}
          prefix={prefixes[t.project] ?? ""}
          project={all ? (names[t.project] ?? t.project) : null}
          epic={groupBy === "on" || t.kind === "epic" ? null : epicOf(t, byId)}
          epicProgress={t.kind === "epic" ? progress(data, t.id) : null}
          waitingOn={t.dependsOn
            .map((id) => byId.get(id))
            .filter((d): d is Task => !!d && d.column !== "done")
            .map((d) => ({ ref: cardRef(d, prefixes[d.project] ?? ""), title: d.title, failed: d.column === "failed" }))}
          held={finishProjects.has(t.project) && t.column === "ready" && !t.branch}
          draggable={canReorder && DRAGGABLE.includes(t.column) && t.kind !== "epic"}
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
            const before = after ? (cards[idx + 1]?.id ?? null) : t.id;
            if (over?.col !== c || over.before !== before) setOver({ col: c, before });
          }}
          onOpen={() => go(cardHref(t))}
        />
      </div>
    );
  };

  /** A column's cards under their epics: epics by number, then the cards in none. */
  const grouped = (cards: Task[]) => {
    const keys = [...new Set(cards.map(epicKey))].sort((a, b) =>
      a === null ? 1 : b === null ? -1 : (byId.get(a)?.number ?? 0) - (byId.get(b)?.number ?? 0),
    );
    return keys.map((k) => ({ epic: k ? (byId.get(k) ?? null) : null, cards: cards.filter((t) => epicKey(t) === k) }));
  };

  const clear = () => {
    setQuery("");
    setFPriority("any");
    setFAgent("any");
    setFEpic("any");
    setFProject("any");
  };

  return (
    <>
      {group && <GroupSpend group={group} />}
      <div className="board-bar">
        <Tabs
          variant="line"
          className="view-switch"
          label="View"
          value={view}
          onChange={setView}
          items={[
            { id: "board", label: "Board" },
            {
              id: "team",
              label: (
                <>
                  Team
                  {data.some((t) => t.column === "running") && <Pulse />}
                </>
              ),
            },
          ]}
        />
        <span className="muted small">
          {data.filter((t) => t.kind !== "epic").length} tasks · {data.filter((t) => t.column === "ready").length} queued
        </span>
        <WorkerStatus project={project} shown={group ? group.projects.map((p) => p.id) : all ? null : [project]} names={names} />
        {!all && <PushStatus project={project} />}
        <span className="spacer" />
        <Button variant="primary" onClick={() => setCreating(true)}>
          + New task
        </Button>
      </div>

      {view === "team" ? (
        <Team project={project} tasks={data} prefixes={prefixes} names={all ? names : null} agents={agents} />
      ) : (
        <>
          <div className="filter-bar">
            <Input
              className="board-search"
              type="search"
              value={query}
              placeholder={`Search, or ${cardRef({ number: 12 }, all ? "" : prefixes[project])}`}
              aria-label="Search cards"
              onChange={(e) => setQuery(e.target.value)}
            />
            <Picker
              label="Priority"
              value={fPriority}
              onChange={setFPriority}
              active={fPriority !== "any"}
              options={[{ value: "any", label: "Any" }, ...PRIORITIES.map((p) => ({ value: String(p.value), label: `${p.label} ${p.name}` }))]}
            />
            <Picker
              label="Agent"
              value={fAgent}
              onChange={setFAgent}
              active={fAgent !== "any"}
              options={[
                { value: "any", label: "Any" },
                { value: "", label: "Default", hint: "The base [agent]" },
                ...agentNames.map((a) => ({ value: a, label: a })),
              ]}
            />
            {epics.length > 0 && (
              <Picker
                label="Epic"
                value={fEpic}
                onChange={setFEpic}
                active={fEpic !== "any"}
                options={[
                  { value: "any", label: "Any" },
                  { value: "none", label: "No epic" },
                  ...epics.map((e) => ({ value: e.id, label: `${cardRef(e, prefixes[e.project])} ${e.title}` })),
                ]}
              />
            )}
            {group && (
              <Picker
                label="Project"
                value={fProject}
                onChange={setFProject}
                active={fProject !== "any"}
                options={[{ value: "any", label: "All" }, ...group.projects.map((p) => ({ value: p.id, label: p.name }))]}
              />
            )}
            <Picker label="Sort" value={sort} onChange={setSort} active={sort !== "board"} options={SORTS} />
            {epics.length > 0 && (
              <Hint text="Show each column's cards under their epic">
                <ChoicePill className="group-toggle" aria-pressed={groupBy === "on"} on={groupBy === "on"} onClick={() => setGroupBy(groupBy === "on" ? "off" : "on")}>
                  Group by epic
                </ChoicePill>
              </Hint>
            )}
            {filtered && (
              <Button variant="ghost" size="sm" onClick={clear}>
                Clear · {visible.length} shown
              </Button>
            )}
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
                    {groupBy === "on"
                      ? grouped(cards).map((g) => (
                          <div key={g.epic?.id ?? "none"} className="epic-group">
                            <div className="epic-head">
                              {g.epic ? (
                                <>
                                  <span className="ref">{cardRef(g.epic, prefixes[g.epic.project])}</span>
                                  <span className="ellip">{g.epic.title}</span>
                                </>
                              ) : (
                                <span className="muted">No epic</span>
                              )}
                            </div>
                            {g.cards.map((t) => renderCard(t, c.id, cards))}
                          </div>
                        ))
                      : cards.map((t) => renderCard(t, c.id, cards))}
                    {over?.col === c.id && over.before === null && canDrop && <div className="drop-line" />}
                    {cards.length === 0 && !dragging && <p className="col-empty">{filtered ? "Nothing matches." : c.hint}</p>}
                  </div>
                </section>
              );
            })}
          </div>
        </>
      )}

      {creating && (
        <NewTask
          projects={projects}
          project={all ? null : project}
          epics={epics}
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
          tasks={data}
          prefix={open ? (prefixes[open.project] ?? "") : ""}
          projectName={open ? names[open.project] : undefined}
          onClose={() => go(base)}
          onChange={refresh}
        />
      )}
      {toast && <Toast>{toast}</Toast>}
    </>
  );
}

/** A group's spend over 24 hours: the total, then each member's own. */
function GroupSpend({ group }: { group: Group }) {
  return (
    <div className="board-bar group-spend">
      <span className="muted small">Spent, 24h</span>
      <strong>{usd(group.spend24h)}</strong>
      {group.projects.map((p) => (
        <MemberSpend key={p.id} id={p.id} name={p.name} />
      ))}
    </div>
  );
}

function MemberSpend({ id, name }: { id: string; name: string }) {
  const ov = usePoll<ProjectOverview>(`/api/projects/${encodeURIComponent(id)}/overview`, 15000);
  return (
    <Tag tone="neutral" sans>
      {name} {ov.data ? usd(ov.data.spend24h) : "…"}
    </Tag>
  );
}

function Card({
  t,
  prefix,
  project,
  epic,
  epicProgress,
  waitingOn,
  held,
  draggable,
  dragging,
  onDragStart,
  onDragEnd,
  onDragOver,
  onOpen,
}: {
  t: Task;
  prefix: string;
  project: string | null;
  epic: Task | null;
  epicProgress: { done: number; total: number } | null;
  waitingOn: { ref: string; title: string; failed: boolean }[];
  /** Ready and held back by finish mode: nothing new starts until it lifts. */
  held: boolean;
  draggable: boolean;
  dragging: boolean;
  onDragStart: () => void;
  onDragEnd: () => void;
  onDragOver: (e: React.DragEvent<HTMLElement>) => void;
  onOpen: () => void;
}) {
  const running = t.column === "running";
  return (
    <article
      className={`task ${t.kind === "epic" ? "epic" : ""} ${dragging ? "dragging" : ""} ${draggable ? "grab" : ""}`}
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
      <div className="chips-row">
        <span className="ref">{cardRef(t, prefix)}</span>
        {t.kind === "epic" ? (
          <Tag tone="neutral" sans>
            Epic
          </Tag>
        ) : (
          <PriorityTag p={t.priority} quiet={t.column === "done"} />
        )}
        {project && (
          <Tag tone="neutral" className="proj">
            {project}
          </Tag>
        )}
        {t.agent && (
          <Hint text={running ? `${t.agent} is working on it` : `Runs as ${t.agent}`}>
            <Tag className={running ? "agent-live" : undefined}>
              {running && <Pulse />}
              {t.agent}
            </Tag>
          </Hint>
        )}
        {t.readsWeb && (
          <Hint text="Can read web pages: a person merges it, never autopilot">
            <Pill tone="warn" outline compact>
              reads web
            </Pill>
          </Hint>
        )}
        {t.routes && t.routes.length > 0 && (
          <Hint text={`Ran on route ${t.routes[t.routes.length - 1].route}`}>
            <Tag tone="neutral">{t.routes[t.routes.length - 1].route}</Tag>
          </Hint>
        )}
        {t.source.kind !== "local" &&
          (t.source.url ? (
            <a href={t.source.url} target="_blank" rel="noreferrer" onClick={(e) => e.stopPropagation()}>
              <Tag tone="neutral" sans>
                {t.source.kind}
              </Tag>
            </a>
          ) : (
            <Tag tone="neutral" sans>
              {t.source.kind}
            </Tag>
          ))}
      </div>
      <h3>{t.title}</h3>
      {epic && <div className="epic-line ellip">{epic.title}</div>}
      {epicProgress && <Progress done={epicProgress.done} total={epicProgress.total} />}
      {t.planning && (
        <div className="status-line planning">
          <Pulse />
          planner is writing the spec
        </div>
      )}
      {waitingOn.length > 0 && (
        <div className={`status-line ${waitingOn[0].failed ? "changes" : "waiting"}`}>
          Waiting on {waitingOn[0].ref} {waitingOn[0].failed ? "failed" : waitingOn[0].title}
          {waitingOn.length > 1 ? ` +${waitingOn.length - 1}` : ""}
        </div>
      )}
      {waitingOn.length === 0 && held && <div className="status-line waiting">Waiting: finish mode</div>}
      {waitingText(t, prefix) && <div className="status-line waiting">{waitingText(t, prefix)}</div>}
      {t.column === "ready" && t.queuePosition !== null && t.queuePosition > 2 && (
        <div className="status-line">{ordinal(t.queuePosition)} in queue</div>
      )}
      {t.feedback && t.column === "ready" && <div className="status-line feedback">change request: {t.feedback}</div>}
      {t.pending && t.column === "running" && <div className="status-line feedback">after this run: {t.pending}</div>}
      {t.column === "review" && t.review && (
        <div className={`status-line ${t.review.verdict === "approve" ? "approved" : "changes"}`}>
          {t.review.verdict === "approve"
            ? `reviewer approved`
            : t.review.verdict === "changes"
              ? `reviewer still has ${t.review.comments.length} comment${t.review.comments.length === 1 ? "" : "s"}`
              : "reviewer gave no verdict"}
        </div>
      )}
      {t.column === "review" && landNote(t) && (
        <Pill tone="warn" outline compact className="hold-chip">
          {landNote(t)?.retry ?? landNote(t)?.label}
        </Pill>
      )}
      {t.questions && t.questions.length > 0 && (
        <Pill tone="warn" outline compact className="waiting-badge">
          Waiting for you
        </Pill>
      )}
      {running && <LiveLine t={t} />}
      {t.column === "review" && t.hold?.state === "waiting" && <p className="small">Waiting for approval</p>}
      {t.column === "failed" && t.error && <p className="card-err">{t.error}</p>}
      {(t.attempts > 0 || t.branch || t.prUrl) && (
        <footer>
          {t.attempts > 0 && <span>{t.attempts} att</span>}
          {t.tokens > 0 && <span>{tokens(t.tokens)}</span>}
          {t.costUsd > 0 && <span>{usd(t.costUsd)}</span>}
          {t.column === "review" && t.prUrl && (
            <a href={t.prUrl} target="_blank" rel="noreferrer" onClick={(e) => e.stopPropagation()}>
              Pull request
            </a>
          )}
          {t.column === "review" && !t.prUrl && t.branch && <code>{t.branch.replace(/^harn\//, "")}</code>}
        </footer>
      )}
    </article>
  );
}

/** The latest feed line of a running task's current run. */
export function LiveLine({ t }: { t: Task }) {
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
type PushInfo = {
  mode: "auto" | "manual" | "off";
  state: { remote: string; branch: string; ahead: number; behind: number } | null;
  run: { pushing: boolean; error: string | null; message: string | null; at: number | null };
};

/** Merged commits the remote does not have yet, and a Push for them. Never forced. */
function PushStatus({ project }: { project: string }) {
  const { data, reload } = usePoll<PushInfo>(`/api/projects/${encodeURIComponent(project)}/push`, 5000);
  const [err, setErr] = useState<string | null>(null);
  if (!data?.state) return null;
  const { remote, branch, ahead } = data.state;
  const { pushing, error } = data.run;
  if (pushing) {
    return (
      <Pill tone="info" outline compact className="hold-chip" role="status">
        <Pulse />
        Pushing {branch} to {remote}…
      </Pill>
    );
  }
  if (ahead === 0) return null;
  const n = `${ahead} ${ahead === 1 ? "commit" : "commits"} not pushed`;
  const push = async () => {
    setErr(null);
    try {
      await api("POST", `/api/projects/${encodeURIComponent(project)}/push`);
    } catch (e) {
      setErr((e as Error).message);
    }
    reload();
  };
  const failed = err ?? error;
  const why =
    failed ??
    (data.mode === "manual"
      ? `Merged into ${branch}, not on ${remote} yet. Push sends them; [autopilot] push = "auto" pushes after every merge.`
      : `Merged into ${branch}, not on ${remote} yet.`);
  return (
    <Hint text={why}>
      <Pill tone={failed ? "bad" : "neutral"} outline compact className="hold-chip">
        {failed ? `Push failed · ${n}` : n}
        <Button className="hold-act" onClick={push}>
          Push
        </Button>
      </Pill>
    </Hint>
  );
}

function WorkerStatus({ project, shown, names }: { project: string; shown: string[] | null; names: Record<string, string> }) {
  const { data: st, reload } = usePoll<ServerStatus>("/api/status", 3000);
  const agents = useAgents(project === "all" ? null : project);
  const ap = agents?.autopilot;
  const finishHere = (st?.finishMode?.projects ?? []).filter((p) => shown === null || shown.includes(p.id));
  const money = (n: number) => `$${n.toFixed(n < 10 ? 2 : 0)}`;
  const does = ap
    ? [
        ap.plan && "plans the backlog",
        ap.queue && "queues planned cards",
        ap.land === "merge" && "merges approved ones",
        ap.land === "pr" && "opens pull requests for approved ones",
      ].filter(Boolean)
    : [];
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
      {finishHere.length > 0 && (
        <Hint text={st?.finishMode?.reason ?? ""}>
        <Pill tone="info" outline compact className="hold-chip">
          Finish mode: no new cards{shown === null || shown.length > 1 ? ` (${finishHere.map((p) => names[p.id] ?? p.name).join(", ")})` : ""}
          <Button
            className="hold-act"
            onClick={async () => {
              await api("POST", "/api/worker/finish-mode", { on: false });
              reload();
            }}
          >
            Turn off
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
      {st?.hold?.kind === "disk" && (
        <Hint text="Clean up now or change the limit in Settings">
        <Pill tone="warn" outline compact className="hold-chip">
          Low disk space · {st.hold.reason}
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
