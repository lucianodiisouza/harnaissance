import { useEffect, useRef, useState } from "react";
import { useReveal } from "./reveal";
import { answerTask, api, useAgents, usePoll, type Question, type RunDetail, type ServerInfo, type Task } from "./api";
import { Questions } from "./Chat";
import { AgentPicker, EpicPicker, PriorityChoice } from "./Dialogs";
import { cardHref, cardRef, descendants, epicOf, landNote, progress, waitingText } from "./cards";
import { ago, clock, tokens, usd } from "./format";
import { COLUMNS } from "./Board";
import { Markdown } from "./Markdown";
import { CardDeploy } from "./Deploy";
import {
  Actions,
  BoardActions,
  Bubble,
  Choice,
  ChoicePill,
  Button,
  CloseButton,
  Comments,
  Composer,
  ComposerClosed,
  ConfirmButton,
  Dot,
  Drawer,
  ErrorBlock,
  Field,
  FieldError,
  Hint,
  Form,
  Input,
  Kind,
  LinkRow,
  Message,
  MessageHead,
  Picker,
  Pill,
  Priority,
  Progress,
  Pulse,
  SystemNote,
  Tabs,
  Tag,
  Textarea,
  Thread,
  Typing,
  Verdict,
  who as tone,
} from "./ui";
import "./TaskPanel.css";

type Diff = { stat: string; patch: string };

export type ChatEntry = {
  ts: number;
  author: string;
  kind: "message" | "spec" | "summary" | "review" | "status" | "error" | "questions";
  text: string;
  meta?: {
    /** Raw `questions` of a questions entry; read with `parseQuestions`. */
    questions?: unknown;
    run?: string | null;
    verdict?: string;
    comments?: string[];
    round?: number;
    subtasks?: { id: string; title: string }[];
    cards?: { id: string; title: string }[];
    /** Epoch ms when a message sent mid-run reached the agent. */
    deliveredAt?: number;
  };
};

type Tab = "conversation" | "details" | "changes";

export function TaskPanel({
  task,
  tasks,
  prefix,
  projectName,
  onClose,
  onChange,
}: {
  task: Task | null;
  /** The board's cards, for the card's epic and the cards under it. */
  tasks: Task[];
  prefix: string;
  projectName?: string;
  onClose: () => void;
  onChange: () => void;
}) {
  return (
    <Drawer title={task?.title ?? "Card"} onClose={onClose}>
      {task ? (
        <Body
          key={task.id}
          t={task}
          tasks={tasks}
          prefix={prefix}
          projectName={projectName}
          onClose={onClose}
          onChange={onChange}
        />
      ) : (
        <p className="muted pad">Task not found.</p>
      )}
    </Drawer>
  );
}

function Body({
  t,
  tasks,
  prefix,
  projectName,
  onClose,
  onChange,
}: {
  t: Task;
  tasks: Task[];
  prefix: string;
  projectName?: string;
  onClose: () => void;
  onChange: () => void;
}) {
  const [tab, setTab] = useState<Tab>("conversation");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const agents = useAgents(t.project);
  const chat = usePoll<ChatEntry[]>(`/api/tasks/${t.id}/chat`, 1500);
  const server = usePoll<ServerInfo>("/api/server", 30000);
  const col = COLUMNS.find((c) => c.id === t.column)!;
  const hasBranch = !!t.branch && t.column !== "done";
  const shown: Tab = tab === "changes" && !hasBranch ? "conversation" : tab;

  const act = async (method: string, path: string, payload?: unknown, close = false) => {
    setBusy(true);
    setError(null);
    try {
      await api(method, `/api/tasks/${t.id}${path}`, payload);
      onChange();
      chat.reload();
      if (close) onClose();
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(false);
    }
  };

  const tabs: { id: Tab; label: string }[] = [
    { id: "conversation", label: "Conversation" },
    { id: "details", label: "Details" },
    ...(hasBranch ? [{ id: "changes" as Tab, label: "Changes" }] : []),
  ];

  return (
    <>
      <header className="drawer-head">
        <span className="ref">{cardRef(t, prefix)}</span>
        <Pill tone="neutral" outline className="col-pill">
          <Dot col={t.column} />
          {col.label}
        </Pill>
        {projectName && <span className="muted small ellip">{projectName}</span>}
        {t.kind === "epic" ? (
          <Tag size="sm" tone="neutral" sans>
            Epic
          </Tag>
        ) : (
          <Priority p={t.priority} />
        )}
        {t.agent && (
          <Tag size="sm" className={`role-chip ${t.column === "running" ? "agent-live" : ""}`}>
            {t.column === "running" && <Pulse />}
            {t.agent}
          </Tag>
        )}
        {agents?.review.enabled && (
          <Hint
            text={`After the checks pass, the ${agents.review.agent} agent reads the diff (up to ${agents.review.maxRounds} rounds).`}
          >
            <Pill tone="ghost" outline compact className="meta-chip">
              review on
            </Pill>
          </Hint>
        )}
        {t.source.kind === "linear" && t.source.url && (
          <a className="small" href={t.source.url} target="_blank" rel="noreferrer">
            Linear ↗
          </a>
        )}
        <span className="spacer" />
        <CloseButton onClick={onClose} />
      </header>

      <div className="drawer-top">
        <h2 className="title">{t.title}</h2>
        <Actions start>
          {t.column === "backlog" && t.kind !== "epic" && (
            <Button
              variant="primary"
              disabled={busy || t.planning}
              onClick={() => act("PATCH", "", { column: "ready" })}
            >
              Queue it
            </Button>
          )}
          {t.column === "backlog" && t.kind !== "epic" && (
            <Hint text="The planner reads the repo and rewrites this card as a spec; big requests become several cards.">
              <Button disabled={busy || t.planning} onClick={() => act("POST", "/plan")}>
                {t.planning ? "Planning…" : "Plan with planner"}
              </Button>
            </Hint>
          )}
          {t.column === "ready" && (
            <Button disabled={busy} onClick={() => act("PATCH", "", { column: "backlog" })}>
              Back to backlog
            </Button>
          )}
          {t.column === "failed" && (
            <Button variant="primary" disabled={busy} onClick={() => act("PATCH", "", { column: "ready" })}>
              Retry
            </Button>
          )}
          {t.column === "review" && (
            <Button variant="primary" disabled={busy} onClick={() => act("POST", "/merge", undefined, true)}>
              Merge
            </Button>
          )}
          {(t.column === "review" || t.column === "failed") && (
            <Button disabled={busy} onClick={() => act("POST", "/discard")}>
              Discard to backlog
            </Button>
          )}
          {t.column === "ready" && t.paused && (
            <Button variant="primary" disabled={busy} onClick={() => act("POST", "/resume")}>
              Resume
            </Button>
          )}
          {(t.column === "review" || t.column === "failed" || (t.column === "ready" && t.paused)) &&
            t.worktree && (
              <>
                {server.data?.local && (
                  <>
                    <Button disabled={busy} onClick={() => act("POST", "/open", { target: "editor" })}>
                      Open in editor
                    </Button>
                    <Button disabled={busy} onClick={() => act("POST", "/open", { target: "terminal" })}>
                      Open terminal here
                    </Button>
                  </>
                )}
                <Hint text="Commits what you changed by hand and queues the card, so the agent continues from it.">
                  <Button disabled={busy} onClick={() => act("POST", "/handback", undefined, true)}>
                    Hand back
                  </Button>
                </Hint>
              </>
            )}
          <span className="spacer" />
          {t.column === "running" && !t.paused && (
            <Button disabled={busy} onClick={() => act("POST", "/pause", undefined, true)}>
              Pause
            </Button>
          )}
          {t.column === "running" && (
            <ConfirmButton
              label="Stop"
              question="Stop the agent now? The work so far is kept."
              disabled={busy}
              onConfirm={() => act("POST", "/stop", undefined, true)}
            />
          )}
          {t.column !== "running" && (
            <ConfirmButton
              label="Delete"
              question="Delete the card, its branch and worktree?"
              disabled={busy}
              onConfirm={() => act("DELETE", "", undefined, true)}
            />
          )}
        </Actions>
        {error && <FieldError>{error}</FieldError>}
        <Tabs variant="line" items={tabs} value={shown} onChange={setTab} />
      </div>

      {t.questions && t.questions.length > 0 && <AnswerForm t={t} onAnswered={onChange} />}
      {t.column === "done" && <CardDeploy project={t.project} card={t.id} />}
      {shown === "conversation" && (
        <Conversation
          t={t}
          entries={chat.data}
          onSent={() => {
            chat.reload();
            onChange();
          }}
        />
      )}
      {shown === "details" && <Details t={t} tasks={tasks} prefix={prefix} agents={agents} busy={busy} act={act} />}
      {shown === "changes" && (
        <div className="drawer-body">
          <DiffView id={t.id} />
        </div>
      )}
    </>
  );
}

/** The questions a waiting card asks, and a form that answers them. */
function AnswerForm({ t, onAnswered }: { t: Task; onAnswered: () => void }) {
  const qs = t.questions ?? [];
  const [picked, setPicked] = useState<Record<string, string[]>>(() =>
    Object.fromEntries(qs.map((q) => [q.id, q.suggested ? [q.suggested] : []])),
  );
  const [free, setFree] = useState<Record<string, string>>({});
  const [sending, setSending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const textOf = (q: Question) => [...(picked[q.id] ?? []), (free[q.id] ?? "").trim()].filter(Boolean).join(", ");
  const ready = qs.every((q) => textOf(q) !== "");
  const toggle = (q: Question, o: string) => {
    const cur = picked[q.id] ?? [];
    const has = cur.includes(o);
    setPicked({ ...picked, [q.id]: q.multi ? (has ? cur.filter((p) => p !== o) : [...cur, o]) : has ? [] : [o] });
  };
  const submit = async () => {
    setSending(true);
    setError(null);
    try {
      await answerTask(
        t.id,
        qs.map((q) => ({ id: q.id, text: textOf(q) })),
      );
      onAnswered();
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setSending(false);
    }
  };
  return (
    <div className="drawer-body answer-form">
      <h3>Waiting for you</h3>
      <Questions qs={qs} live={false} busy={false} onSend={async () => {}} />
      {qs.map((q) => (
        <Field key={q.id} label={q.text}>
          {q.options.length > 0 && (
            <div className="choice" role={q.multi ? "group" : "radiogroup"} aria-label={q.text}>
              {q.options.map((o) => (
                <ChoicePill
                  key={o}
                  role={q.multi ? "checkbox" : "radio"}
                  aria-checked={(picked[q.id] ?? []).includes(o)}
                  on={(picked[q.id] ?? []).includes(o)}
                  disabled={sending}
                  onClick={() => toggle(q, o)}
                >
                  {o}
                </ChoicePill>
              ))}
            </div>
          )}
          {(q.free_text || q.options.length === 0) && (
            <Input
              type="text"
              placeholder={q.options.length > 0 ? "Or write your own…" : "Your answer…"}
              value={free[q.id] ?? ""}
              disabled={sending}
              onChange={(e) => setFree({ ...free, [q.id]: e.target.value })}
            />
          )}
        </Field>
      ))}
      {error && <FieldError>{error}</FieldError>}
      <Actions start>
        <Button variant="primary" disabled={!ready || sending} onClick={submit}>
          Send answers
        </Button>
      </Actions>
    </div>
  );
}

const COMPOSER: Record<Task["column"], { placeholder: string; send: string; hint: string } | null> = {
  backlog: {
    placeholder: "Tell the planner what you want…",
    send: "Send to planner",
    hint: "The planner reads the repo and rewrites the card.",
  },
  ready: {
    placeholder: "Add something before it runs…",
    send: "Add",
    hint: "Goes into the task details.",
  },
  running: {
    placeholder: "Ask for changes…",
    send: "Save for the agent",
    hint: "Saved for when this run ends: then the card goes back to Ready, first in line, with your notes.",
  },
  review: {
    placeholder: "Ask for changes…",
    send: "Send back",
    hint: "The agent continues on the same branch.",
  },
  failed: {
    placeholder: "Tell the agent what to fix…",
    send: "Send to agent",
    hint: "The agent continues on the same branch.",
  },
  done: null,
};

function Conversation({ t, entries, onSent }: { t: Task; entries: ChatEntry[] | null; onSent: () => void }) {
  const [text, setText] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const box = useRef<HTMLDivElement>(null);
  const count = entries?.length ?? 0;
  useEffect(() => {
    const el = box.current;
    if (el) el.scrollTop = el.scrollHeight;
  }, [count, t.planning, t.column]);
  // An epic is never planned or run: a message is a note on it.
  const composer =
    t.kind === "epic" && t.column !== "done"
      ? {
          placeholder: "Add a note to this epic…",
          send: "Add note",
          hint: "Notes stay on the epic; no agent reads them.",
        }
      : COMPOSER[t.column];
  const proj = encodeURIComponent(t.project);

  const send = async () => {
    if (!text.trim() || busy) return;
    setBusy(true);
    setError(null);
    try {
      await api("POST", `/api/tasks/${t.id}/chat`, { text });
      setText("");
      onSent();
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(false);
    }
  };

  return (
    <>
      <Thread ref={box}>
        {entries === null && <p className="muted small">Loading…</p>}
        {entries?.length === 0 && (
          <p className="muted small thread-empty">
            No conversation yet. Cards made before conversations existed start empty.
          </p>
        )}
        {entries?.map((e, i) => (
          <Entry key={i} e={e} proj={proj} prev={entries[i - 1]} />
        ))}
        {t.planning && <PlannerWorking id={t.id} />}
        {t.column === "running" && <LiveWorking t={t} />}
        {t.hold && t.column === "review" && <ApprovalHold t={t} onChange={onSent} />}
        {t.runs.length > 0 && <Blocked t={t} />}
      </Thread>
      {composer ? (
        <Composer
          text={text}
          setText={setText}
          onSend={send}
          placeholder={composer.placeholder}
          hint={composer.hint}
          error={error}
          send={composer.send}
          canSend={!busy && !!text.trim() && !t.planning}
        />
      ) : (
        <ComposerClosed>Merged. The conversation is closed.</ComposerClosed>
      )}
    </>
  );
}

export function Entry({
  e,
  proj,
  prev,
  reveal,
  streaming,
}: {
  e: ChatEntry;
  proj: string;
  prev?: ChatEntry;
  /** Type the text out from this many characters on (a reply that just arrived). */
  reveal?: number;
  /** A reply still being written: no time, a caret at the end. */
  streaming?: boolean;
}) {
  const text = useReveal(e.text, reveal);
  if (e.kind === "status" && e.meta?.cards) {
    return (
      <BoardActions
        time={clock(e.ts)}
        lines={e.text.split("\n")}
        cards={e.meta.cards.map((c) => ({ title: c.title, href: `#/p/${proj}/t/${c.id}` }))}
      />
    );
  }
  if (e.kind === "status" || e.kind === "error") {
    return (
      <SystemNote error={e.kind === "error"} time={clock(e.ts)}>
        {e.text}
      </SystemNote>
    );
  }
  const w = tone(e.author);
  const mine = w === "you";
  const grouped =
    prev && prev.author === e.author && prev.kind !== "status" && prev.kind !== "error" && e.ts - prev.ts < 5 * 60_000;
  const label = e.kind === "spec" ? "spec" : e.kind === "summary" ? "summary" : e.kind === "review" ? "review" : "";
  const approved = e.kind === "review" && e.meta?.verdict === "approve";
  return (
    <Message mine={mine} grouped={!!grouped}>
      {!grouped && (
        <MessageHead who={w} name={mine ? "You" : e.author}>
          {label && <Kind>{label}</Kind>}
          {e.meta?.deliveredAt && <Kind>delivered {clock(e.meta.deliveredAt)}</Kind>}
          {streaming ? <Kind>writing</Kind> : <time>{clock(e.ts)}</time>}
          {e.meta?.run && (
            <a className="run-link" href={`#/p/${proj}/runs/${encodeURIComponent(e.meta.run)}`}>
              run →
            </a>
          )}
        </MessageHead>
      )}
      <Bubble who={w} streaming={streaming || text.length < e.text.length}>
        {e.kind === "review" && e.meta?.verdict && <Verdict verdict={e.meta.verdict} round={e.meta.round} />}
        {e.kind === "review" && e.meta?.comments?.length ? (
          <Comments items={e.meta.comments} />
        ) : approved ? null : (
          text && <Markdown text={text} />
        )}
        {e.meta?.subtasks && e.meta.subtasks.length > 0 && (
          <div className="subtasks">
            <span className="subtasks-label">Split off {e.meta.subtasks.length} more</span>
            {e.meta.subtasks.map((s) => (
              <LinkRow key={s.id} href={`#/p/${proj}/t/${s.id}`}>
                {s.title}
              </LinkRow>
            ))}
          </div>
        )}
      </Bubble>
    </Message>
  );
}

export type Live = { steps: string[]; count: number; since?: number };

/** Seconds since `since`, ticking while shown. */
function useElapsed(since?: number) {
  const [now, setNow] = useState(Date.now());
  useEffect(() => {
    if (!since) return;
    const i = setInterval(() => setNow(Date.now()), 1000);
    return () => clearInterval(i);
  }, [since]);
  return since ? Math.max(0, Math.round((now - since) / 1000)) : null;
}

const elapsed = (s: number) => (s < 60 ? `${s}s` : `${Math.floor(s / 60)}m ${String(s % 60).padStart(2, "0")}s`);

/** A feed line's kind from its mark: a tool call, the agent's own note, or a failure. */
function step(line: string): { kind: "tool" | "note" | "err"; text: string } {
  const m = line.match(/^([→✗│])\s?/);
  const kind = m?.[1] === "✗" ? "err" : m?.[1] === "│" ? "note" : "tool";
  const text = m ? line.slice(m[0].length) : line;
  return {
    kind,
    text: text === "This command requires approval" ? "Blocked: not in this agent's allowed tools" : text,
  };
}

/**
 * An agent at work: what it is doing now, the few steps before it, how many
 * so far and for how long. Without steps yet, `line` says what it is about to do.
 */
export function Working({ who, line, sub, live }: { who: string; line: string; sub?: string; live?: Live | null }) {
  const w = tone(who);
  const secs = useElapsed(live?.since);
  const steps = live?.steps ?? [];
  const meta = [
    sub,
    live && live.count > 0 ? `${live.count} step${live.count === 1 ? "" : "s"}` : null,
    secs !== null ? elapsed(secs) : null,
  ].filter(Boolean);
  const now = steps.length ? step(steps[steps.length - 1]) : { kind: "tool" as const, text: line };
  const hidden = (live?.count ?? 0) - steps.length;
  return (
    <Message>
      <MessageHead who={w} name={who}>
        <Kind>working{meta.length ? ` · ${meta.join(" · ")}` : ""}</Kind>
      </MessageHead>
      <Bubble who={w} working className={steps.length > 1 ? "has-steps" : undefined}>
        {steps.length > 1 && (
          <ol className="steps">
            {hidden > 0 && <li className="step more">{hidden} earlier</li>}
            {steps.slice(0, -1).map((l, i) => {
              const s = step(l);
              return (
                <li key={`${live!.count}-${i}`} className={`step ${s.kind}`}>
                  <span className="step-mark" aria-hidden>
                    {s.kind === "err" ? "✗" : s.kind === "note" ? "“" : "✓"}
                  </span>
                  {s.kind === "note" ? <span>{s.text}</span> : <code>{s.text}</code>}
                </li>
              );
            })}
          </ol>
        )}
        <div className="step-now">
          <Typing />
          {now.kind === "note" ? <span className="step-note">{now.text}</span> : <code>{now.text}</code>}
        </div>
      </Bubble>
    </Message>
  );
}

type Denial = {
  tool: string;
  what: string;
  rule: string | null;
  allowed: boolean;
  /** Why the auto mode classifier refused it; null for the rules. */
  reason: string | null;
  /** What the approver decided on this call, when it took part. */
  approver?: { verdict: string; scores: Record<string, number>; reason: string | null } | null;
};

/** How the approver's refusal reads on the card. */
function approverLine(a: NonNullable<Denial["approver"]>): string {
  if (a.verdict === "denied_list") return "blocked by harn's deny list";
  if (a.verdict === "error") return "Jev unavailable";
  const scores = Object.entries(a.scores ?? {}).map(([q, v]) => `${q} ${v.toFixed(2)}`);
  return scores.length ? `Jev: ${scores.join(" · ")}` : "Jev refused it";
}

function ApprovalHold({ t, onChange }: { t: Task; onChange: () => void }) {
  const [busy, setBusy] = useState(false);
  const [err, setErr] = useState<string | null>(null);
  const hold = t.hold;
  if (!hold) return null;
  const act = async (what: "approve" | "reject") => {
    setBusy(true);
    setErr(null);
    try {
      await api("POST", `/api/tasks/${t.id}/${what}`);
      onChange();
    } catch (e) {
      setErr((e as Error).message);
    } finally {
      setBusy(false);
    }
  };
  return (
    <section className="blocked" role="alert">
      <div className="blocked-head">
        <b>{hold.state === "waiting" ? "Waiting for approval" : "Approval rejected"}</b>
        <span>
          {hold.rule}. Autopilot {hold.state === "waiting" ? "will not" : "does not"}{" "}
          {hold.step === "pr" ? "open a pull request for" : "merge"} this card on its own.
        </span>
      </div>
      {hold.state === "waiting" && (
        <Actions start>
          <Button variant="primary" disabled={busy} onClick={() => act("approve")}>
            Approve
          </Button>
          <Button disabled={busy} onClick={() => act("reject")}>
            Reject
          </Button>
        </Actions>
      )}
      {err && <FieldError>{err}</FieldError>}
    </section>
  );
}

/**
 * Tool calls the agent's permissions refused in its latest run. Nobody is
 * there to approve them, so each one offers the rule that lets it through
 * next time, written into harn.toml.
 */
function Blocked({ t }: { t: Task }) {
  const { data, reload } = usePoll<{
    agent: string | null;
    denials: Denial[];
    missing: { name: string; command: string } | null;
    fallback: { wanted: string; started: string } | null;
    approved?: { command: string; scores: Record<string, number> }[];
    egress?: { host: string; count: number }[];
  }>(`/api/tasks/${t.id}/denials`, t.column === "running" ? 3000 : 15000);
  const [done, setDone] = useState<Record<string, boolean>>({});
  const [busy, setBusy] = useState<string | null>(null);
  const [err, setErr] = useState<string | null>(null);
  useEffect(reload, [t.runs.length]); // eslint-disable-line react-hooks/exhaustive-deps
  const list = data?.denials ?? [];
  const missing = data?.missing ?? null;
  const fallback = data?.fallback ?? null;
  const approved = data?.approved ?? [];
  const hosts = data?.egress ?? [];
  if ((!list.length && !missing && !fallback && !approved.length && !hosts.length) || t.column === "done") return null;
  const who = data?.agent ?? "implementer";
  const allow = async (rule: string) => {
    setBusy(rule);
    setErr(null);
    try {
      await api("POST", `/api/tasks/${t.id}/allow`, { rule });
      setDone((d) => ({ ...d, [rule]: true }));
    } catch (e) {
      setErr((e as Error).message);
    } finally {
      setBusy(null);
    }
  };
  const allowHost = async (host: string) => {
    const key = `host:${host}`;
    setBusy(key);
    setErr(null);
    try {
      await api("POST", `/api/tasks/${t.id}/allow-host`, { host });
      setDone((d) => ({ ...d, [key]: true }));
    } catch (e) {
      setErr((e as Error).message);
    } finally {
      setBusy(null);
    }
  };
  const deniedHosts = hosts.length > 0 && (
    <>
      <div className="blocked-head">
        <b>Blocked hosts</b>
        <span>
          The card's container could not reach {hosts.length === 1 ? "this host" : `these ${hosts.length} hosts`}: its
          network only lets the allowed hosts through.
        </span>
      </div>
      <ul>
        {hosts.map((h) => (
          <li key={h.host}>
            <span className="blocked-what">
              <span className="blocked-tool">Host</span>
              <code>{h.host}</code>
              <span className="blocked-reason">
                Denied {h.count} {h.count === 1 ? "time" : "times"}
              </span>
            </span>
            {done[`host:${h.host}`] ? (
              <span className="blocked-note ok">✓ Allowed from the next attempt</span>
            ) : (
              <Button
                className="allow-btn"
                aria-label={`Allow host ${h.host}`}
                disabled={busy !== null}
                onClick={() => allowHost(h.host)}
              >
                {busy === `host:${h.host}` ? "Allowing…" : "Allow host"}
              </Button>
            )}
          </li>
        ))}
      </ul>
      {!list.length && err && <FieldError>{err}</FieldError>}
      <p className="blocked-foot">
        Allowing adds the host to <code>[env] allow_hosts</code> in <code>.harn/allow.toml</code>, a local file next to
        harn.toml that is not committed.
      </p>
    </>
  );
  const denials = (
    <>
      <ul>
        {list.map((d) => (
          <li key={d.what}>
            <span className="blocked-what">
              <span className="blocked-tool">{d.tool}</span>
              <code>{d.what.startsWith(`${d.tool} `) ? d.what.slice(d.tool.length + 1) : d.what}</code>
              {d.reason && <span className="blocked-reason">Classifier: {d.reason}</span>}
              {d.approver && <span className="blocked-reason">{approverLine(d.approver)}</span>}
            </span>
            {d.rule && (done[d.rule] || (d.allowed && !/[|;&]/.test(d.what))) ? (
              <span className="blocked-note ok">✓ Allowed from the next attempt</span>
            ) : d.rule && d.allowed ? (
              <span className="blocked-note">
                <code>{d.rule}</code> is already allowed: part of the chained command (<code>|</code>, <code>&&</code>,{" "}
                <code>;</code>) is not.
              </span>
            ) : d.rule ? (
              <Button
                className="allow-btn"
                aria-label={`Allow ${d.rule}`}
                disabled={busy !== null}
                onClick={() => allow(d.rule!)}
              >
                {busy === d.rule ? (
                  "Allowing…"
                ) : (
                  <>
                    Allow <code>{d.rule}</code>
                  </>
                )}
              </Button>
            ) : (
              <span className="blocked-note">
                Runs any command, so it is not offered. Add a narrower rule in Config.
              </span>
            )}
          </li>
        ))}
      </ul>
      {err && <FieldError>{err}</FieldError>}
      <p className="blocked-foot">Allowing adds the rule for the {who} to <code>.harn/allow.toml</code>, a local file next to harn.toml that is not committed.</p>
    </>
  );
  if (missing) {
    return (
      <section className="envfail" role="alert">
        <div className="envfail-head">
          <b>
            Check command not found: <code>{missing.name}</code>
          </b>
          <span>
            The server's PATH doesn't have it, so <code>{missing.command}</code> could not run. No attempt can fix that:
            start harn with <code>{missing.name}</code> on its PATH, then press Retry.
          </span>
        </div>
        {list.length > 0 && (
          <details className="envfail-more">
            <summary>
              {list.length} refused tool {list.length === 1 ? "call" : "calls"}, likely the {who} looking for it
            </summary>
            <div className="blocked">{denials}</div>
          </details>
        )}
      </section>
    );
  }
  const fallbackNote = fallback && (
    <p className="blocked-fallback">
      Asked for <code>{fallback.wanted}</code> mode, but the CLI started in <code>{fallback.started}</code>: this model
      has no classifier, so only the allowed tools went through.
    </p>
  );
  const byClassifier = list.length > 0 && list.every((d) => d.reason);
  return (
    <section className="blocked">
      {(list.length > 0 || fallback || approved.length > 0) && (
        <div className="blocked-head">
          <b>{list.length ? "Blocked by permissions" : "Permission mode"}</b>
          {list.length > 0 && (
            <span>
              The {who} could not run {list.length === 1 ? "this" : `these ${list.length}`}.{" "}
              {byClassifier
                ? "The auto mode classifier refused it; a rule lets it through anyway."
                : "Agents run with no one to approve, so anything outside its allowed tools is refused."}
            </span>
          )}
        </div>
      )}
      {fallbackNote}
      {list.length > 0 && denials}
      {deniedHosts}
      {approved.length > 0 && (
        <details className="blocked-approved">
          <summary>
            Jev approved {approved.length} {approved.length === 1 ? "call" : "calls"}
          </summary>
          <ul>
            {approved.map((a, i) => (
              <li key={i}>
                <code>{a.command}</code>
              </li>
            ))}
          </ul>
        </details>
      )}
    </section>
  );
}

function PlannerWorking({ id }: { id: string }) {
  const { data } = usePoll<Live | null>(`/api/tasks/${id}/live`, 1000);
  return <Working who="planner" line="Reading the repo…" live={data} />;
}

function LiveWorking({ t }: { t: Task }) {
  const log = t.runs[t.runs.length - 1];
  const { data } = usePoll<RunDetail>(
    log ? `/api/projects/${encodeURIComponent(t.project)}/runs/${encodeURIComponent(log)}` : null,
    1500,
  );
  const feed = (data?.events ?? []).filter((e) => e.event === "feed");
  const last = feed[feed.length - 1];
  const who = last?.round ? "reviewer" : (t.agent ?? "agent");
  const line = "starting…";
  const live: Live = {
    steps: feed.slice(-6).map((e) => String(e.line ?? "").trim()),
    count: feed.length,
    since: feed[0]?.ts_ms,
  };
  const sub = last?.round ? `round ${last.round}` : data ? `attempt ${(data.summary.attempts ?? 0) + 1}` : undefined;
  return (
    <>
      <Working who={who} line={line} sub={sub} live={live} />
      {log && (
        <a className="run-link live-link" href={`#/p/${encodeURIComponent(t.project)}/runs/${encodeURIComponent(log)}`}>
          Watch the full feed →
        </a>
      )}
    </>
  );
}

function Details({
  t,
  tasks,
  prefix,
  agents,
  busy,
  act,
}: {
  t: Task;
  tasks: Task[];
  prefix: string;
  agents: ReturnType<typeof useAgents>;
  busy: boolean;
  act: (method: string, path: string, payload?: unknown) => Promise<void>;
}) {
  const editable = (t.column === "backlog" || t.column === "ready" || t.column === "failed") && !t.planning;
  const [title, setTitle] = useState(t.title);
  const [body, setBody] = useState(t.body);
  useEffect(() => {
    setTitle(t.title);
    setBody(t.body);
  }, [t.title, t.body]);
  const dirty = title !== t.title || body !== t.body;
  const proj = encodeURIComponent(t.project);
  // A written spec reads better rendered; an empty card opens for writing.
  const [editing, setEditing] = useState(!t.body.trim());
  useEffect(() => setEditing(!t.body.trim()), [t.id]); // eslint-disable-line react-hooks/exhaustive-deps

  // Cards of the sibling projects in this card's group, which it may depend on.
  const siblings = usePoll<(Task & { projectName: string; prefix: string })[]>(`/api/tasks/${t.id}/group`, 5000).data ?? [];
  const sibling = new Map(siblings.map((x) => [x.id, x]));
  const depRef = (x: Task) => {
    const s = sibling.get(x.id);
    return s ? `${s.projectName} ${cardRef(x, s.prefix)}` : cardRef(x, prefix);
  };
  const byId = new Map([...siblings, ...tasks].map((x) => [x.id, x]));
  const parent = t.parent ? byId.get(t.parent) : undefined;
  const epic = epicOf(t, byId);
  const below = new Set(descendants(tasks, t.id).map((x) => x.id));
  const epics = tasks.filter(
    (x) => x.kind === "epic" && x.project === t.project && x.id !== t.id && !below.has(x.id) && x.column !== "done",
  );
  const children = t.kind === "epic" ? descendants(tasks, t.id) : tasks.filter((x) => x.parent === t.id);
  const isEpic = t.kind === "epic";
  const canEditDeps = t.column !== "running" && t.column !== "done";
  const depCandidates = [...tasks.filter((x) => x.project === t.project), ...siblings].filter(
    (x) => x.id !== t.id && x.kind !== "epic" && !t.dependsOn.includes(x.id),
  );
  const link = (x: Task) => (
    <LinkRow key={x.id} href={cardHref(x)}>
      <Dot col={x.column} /> <span className="ref">{cardRef(x, prefix)}</span> {x.title}
    </LinkRow>
  );

  return (
    <div className="drawer-body">
      {t.column !== "done" && (
        <Form as="section" className="card-meta">
          <PriorityChoice value={t.priority} onChange={(p) => act("PATCH", "", { priority: p })} />
          {t.column === "backlog" && !t.planning && (
            <Choice
              label="Kind"
              value={t.kind}
              onChange={(k) => act("PATCH", "", { kind: k })}
              options={[
                { value: "task", label: "Task", hint: "Work for one agent run." },
                {
                  value: "epic",
                  label: "Epic",
                  hint: "Groups other cards. It never runs; it is done when they all are.",
                },
              ]}
            />
          )}
          {!isEpic && (!parent || parent.kind === "epic") && epics.length > 0 && (
            <EpicPicker
              epics={epics}
              prefix={prefix}
              value={parent?.id ?? ""}
              onChange={(id) => act("PATCH", "", { parent: id })}
            />
          )}
        </Form>
      )}
      {isEpic && (
        <section className="epic-cards">
          <h3>Cards in this epic</h3>
          <Progress {...progress(tasks, t.id)} />
          {children.length === 0 ? (
            <p className="muted small">None yet. Pick this epic on a card, or create one with it.</p>
          ) : (
            <div className="link-list">{children.map(link)}</div>
          )}
        </section>
      )}
      {!isEpic && children.length > 0 && (
        <section className="epic-cards">
          <h3>Split into</h3>
          <div className="link-list">{children.map(link)}</div>
        </section>
      )}
      {!isEpic && t.column !== "done" && (
        <section className="depends-on">
          <h3>Depends on</h3>
          {t.dependsOn.length > 0 ? (
            <div className="link-list">
              {t.dependsOn.map((id) => {
                const d = byId.get(id);
                if (!d) return null;
                return (
                  <div key={id} className="depend-row">
                    <LinkRow href={cardHref(d)}>
                      <Dot col={d.column} /> <span className="ref">{depRef(d)}</span> {d.title}
                    </LinkRow>
                    {canEditDeps && (
                      <CloseButton
                        onClick={() => act("PATCH", "", { dependsOn: t.dependsOn.filter((x) => x !== id) })}
                      />
                    )}
                  </div>
                );
              })}
            </div>
          ) : (
            <p className="muted small">None.</p>
          )}
          {canEditDeps && depCandidates.length > 0 && (
            <Picker
              label="Add dependency"
              bare
              searchable
              searchPlaceholder="Number or title…"
              placeholder="+ Add dependency"
              value=""
              onChange={(id) => act("PATCH", "", { dependsOn: [...t.dependsOn, id] })}
              options={depCandidates.map((c) => ({ value: c.id, label: `${depRef(c)} ${c.title}` }))}
            />
          )}
        </section>
      )}
      {editable && !editing ? (
        <section className="spec">
          <div className="spec-head">
            <span className="field-label">Spec</span>
            <span className="spacer" />
            <Button variant="ghost" size="sm" onClick={() => setEditing(true)}>
              Edit
            </Button>
          </div>
          <Markdown text={t.body} />
          <AgentPicker agents={agents} value={t.agent ?? ""} onChange={(v) => act("PATCH", "", { agent: v })} />
        </section>
      ) : editable ? (
        <Form as="section">
          <Field label="Title">
            <Input value={title} onChange={(e) => setTitle(e.target.value)} />
          </Field>
          <Field label="Details">
            <Textarea
              rows={Math.min(14, Math.max(4, body.split("\n").length + 1))}
              value={body}
              placeholder={"## Goal\n\n## Context\n\n## Acceptance criteria\n- [ ] \n\n## Out of scope"}
              onChange={(e) => setBody(e.target.value)}
            />
          </Field>
          {dirty && (
            <Actions start>
              <Button
                variant="primary"
                disabled={busy || !title.trim()}
                onClick={() => act("PATCH", "", { title, body }).then(() => body.trim() && setEditing(false))}
              >
                Save
              </Button>
              <Button
                variant="ghost"
                onClick={() => {
                  setTitle(t.title);
                  setBody(t.body);
                  if (t.body.trim()) setEditing(false);
                }}
              >
                Revert
              </Button>
            </Actions>
          )}
          {!dirty && t.body.trim() && (
            <Actions start>
              <Button variant="ghost" onClick={() => setEditing(false)}>
                Done
              </Button>
            </Actions>
          )}
          <AgentPicker agents={agents} value={t.agent ?? ""} onChange={(v) => act("PATCH", "", { agent: v })} />
        </Form>
      ) : t.body ? (
        <section className="spec">
          <Markdown text={t.body} />
        </section>
      ) : (
        <p className="muted small">No details.</p>
      )}

      {parent && parent.kind !== "epic" && (
        <p className="muted small">
          Split from{" "}
          <a className="link" href={cardHref(parent)}>
            {cardRef(parent, prefix)} {parent.title}
          </a>{" "}
          by the planner{epic ? "" : "."}
          {epic && (
            <>
              , in the epic{" "}
              <a className="link" href={cardHref(epic)}>
                {cardRef(epic, prefix)} {epic.title}
              </a>
              .
            </>
          )}
        </p>
      )}
      {t.error && <ErrorBlock boxed>{t.error}</ErrorBlock>}
      {waitingText(t, prefix) && <p className="muted small">{waitingText(t, prefix)}</p>}
      {t.worktreeTrimmedAt ? (
        <p className="muted small">
          Worktree removed on {new Date(t.worktreeTrimmedAt).toLocaleDateString()}; it is restored when the card runs.
        </p>
      ) : t.buildDirsTrimmedAt ? (
        <p className="muted small">
          Build folders deleted on {new Date(t.buildDirsTrimmedAt).toLocaleDateString()}; they are rebuilt when the card runs.
        </p>
      ) : null}
      {t.model && (
        <p className="muted small">
          Model <code>{t.model}</code>
          {t.modelReason ? `: ${t.modelReason}` : ""}
        </p>
      )}
      {(() => {
        const n = landNote(t);
        if (!n) return null;
        return (
          <p className="muted small">
            {n.label}
            {n.label && n.retry ? " · " : ""}
            {n.retry}
          </p>
        );
      })()}

      <dl className="facts">
        <div>
          <dt>Attempts</dt>
          <dd>{t.attempts || "–"}</dd>
        </div>
        <div>
          <dt>Tokens</dt>
          <dd>{t.tokens ? tokens(t.tokens) : "–"}</dd>
        </div>
        <div>
          <dt>Cost</dt>
          <dd>{t.costUsd ? usd(t.costUsd) : "–"}</dd>
        </div>
        <div>
          <dt>Updated</dt>
          <dd>{ago(t.updatedAt)}</dd>
        </div>
        {[...new Map((t.routes ?? []).map((r) => [r.role, r])).values()].map((r) => (
          <div key={r.role}>
            <dt>Route · {r.role}</dt>
            <dd title={r.reason}>
              {r.route}
              {r.costUsd > 0 && ` · ${usd(r.costUsd)}`}
              {r.reason && <span className="muted small"> {r.reason}</span>}
            </dd>
          </div>
        ))}
      </dl>
      {t.branch && (
        <p className="muted small">
          branch <code>{t.branch}</code>
        </p>
      )}
      {t.pr && (
        <p className="muted small">
          PR{" "}
          <a href={t.prUrl ?? t.pr.url} target="_blank" rel="noreferrer">
            {t.pr.title || t.pr.url}
          </a>{" "}
          <Pill tone={t.pr.state === "MERGED" ? "ok" : t.pr.state === "CLOSED" ? "bad" : "warn"} compact>
            {t.pr.state.toLowerCase()}
          </Pill>{" "}
          <Pill tone={t.pr.checksOk ? "ok" : "bad"} compact>
            {t.pr.checksOk ? "checks ok" : "checks failing"}
          </Pill>
        </p>
      )}
      {t.landedSha && (
        <p className="muted small">
          landed <code>{t.landedSha.slice(0, 8)}</code>
          {t.landedAt ? ` · ${clock(t.landedAt)} · ${ago(t.landedAt)}` : ""}
        </p>
      )}
      {t.touches.length > 0 && (
        <section>
          <h3>Touches</h3>
          <ul className="touches-list">
            {t.touches.map((p) => (
              <li key={p}>
                <code>{p}</code>
              </li>
            ))}
          </ul>
        </section>
      )}

      {t.runs.length > 0 && (
        <section>
          <h3>Runs</h3>
          <ul className="run-list">
            {[...t.runs].reverse().map((r) => {
              const ts = Number(r.split("-")[0]);
              const planner = r.slice(String(ts).length + 1).startsWith("plan-");
              return (
                <li key={r}>
                  <a href={`#/p/${proj}/runs/${encodeURIComponent(r)}`}>
                    <span className={`run-kind ${planner ? "planner" : ""}`}>
                      {planner ? "planner" : (t.agent ?? "implementer")}
                    </span>
                    <span className="run-when">{ts ? `${clock(ts)} · ${ago(ts)}` : r}</span>
                    <span className="run-go">Open run →</span>
                  </a>
                </li>
              );
            })}
          </ul>
        </section>
      )}
    </div>
  );
}

function DiffView({ id }: { id: string }) {
  const [diff, setDiff] = useState<Diff | null>(null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    api<Diff>("GET", `/api/tasks/${id}/diff`).then(setDiff, (e) => setError(e.message));
  }, [id]);
  if (error) return <FieldError>{error}</FieldError>;
  if (!diff) return <p className="muted">Loading diff…</p>;
  return (
    <section>
      <pre className="diff-stat">{diff.stat || "No changes yet."}</pre>
      {diff.patch && (
        <div className="diff">
          {diff.patch.split("\n").map((l, i) => (
            <div
              key={i}
              className={
                l.startsWith("+++") || l.startsWith("---") || l.startsWith("diff ") || l.startsWith("index ")
                  ? "meta"
                  : l.startsWith("@@")
                    ? "hunk"
                    : l.startsWith("+")
                      ? "add"
                      : l.startsWith("-")
                        ? "del"
                        : ""
              }
            >
              {l || " "}
            </div>
          ))}
        </div>
      )}
    </section>
  );
}
