import { useEffect, useRef, useState } from "react";
import { useReveal } from "./reveal";
import { api, useAgents, usePoll, type RunDetail, type Task } from "./api";
import { AgentPicker, ConfirmButton } from "./Dialogs";
import { ago, clock, tokens, usd } from "./format";
import { COLUMNS } from "./Board";
import { Markdown } from "./Markdown";

type Diff = { stat: string; patch: string };

export type ChatEntry = {
  ts: number;
  author: string;
  kind: "message" | "spec" | "summary" | "review" | "status" | "error";
  text: string;
  meta?: {
    run?: string | null;
    verdict?: string;
    comments?: string[];
    round?: number;
    subtasks?: { id: string; title: string }[];
    cards?: { id: string; title: string }[];
  };
};

type Tab = "conversation" | "details" | "changes";

export function TaskPanel({
  task,
  projectName,
  onClose,
  onChange,
}: {
  task: Task | null;
  projectName?: string;
  onClose: () => void;
  onChange: () => void;
}) {
  useEffect(() => {
    const on = (e: KeyboardEvent) => e.key === "Escape" && onClose();
    window.addEventListener("keydown", on);
    return () => window.removeEventListener("keydown", on);
  }, [onClose]);

  return (
    <div className="scrim" onMouseDown={(e) => e.target === e.currentTarget && onClose()}>
      <aside className="drawer" role="dialog" aria-modal="true">
        {task ? (
          <Body key={task.id} t={task} projectName={projectName} onClose={onClose} onChange={onChange} />
        ) : (
          <p className="muted pad">Task not found.</p>
        )}
      </aside>
    </div>
  );
}

function Body({
  t,
  projectName,
  onClose,
  onChange,
}: {
  t: Task;
  projectName?: string;
  onClose: () => void;
  onChange: () => void;
}) {
  const [tab, setTab] = useState<Tab>("conversation");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const agents = useAgents(t.project);
  const chat = usePoll<ChatEntry[]>(`/api/tasks/${t.id}/chat`, 1500);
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
        <span className={`col-pill ${t.column}`}>
          <i className={`dot ${t.column}`} />
          {col.label}
        </span>
        {projectName && <span className="muted small ellip">{projectName}</span>}
        {t.agent && <span className="role-chip">{t.agent}</span>}
        {agents?.review.enabled && (
          <span
            className="meta-chip"
            title={`After the checks pass, the ${agents.review.agent} agent reads the diff (up to ${agents.review.maxRounds} rounds).`}
          >
            review on
          </span>
        )}
        <span className="spacer" />
        <button className="icon" onClick={onClose} aria-label="Close">
          ×
        </button>
      </header>

      <div className="drawer-top">
        <h2 className="title">{t.title}</h2>
        <div className="actions left">
          {t.column === "backlog" && (
            <button
              className="primary"
              disabled={busy || t.planning}
              onClick={() => act("PATCH", "", { column: "ready" })}
            >
              Queue it
            </button>
          )}
          {t.column === "backlog" && (
            <button
              disabled={busy || t.planning}
              onClick={() => act("POST", "/plan")}
              title="The planner reads the repo and rewrites this card as a spec; big requests become several cards."
            >
              {t.planning ? "Planning…" : "Plan with planner"}
            </button>
          )}
          {t.column === "ready" && (
            <button disabled={busy} onClick={() => act("PATCH", "", { column: "backlog" })}>
              Back to backlog
            </button>
          )}
          {t.column === "failed" && (
            <button className="primary" disabled={busy} onClick={() => act("PATCH", "", { column: "ready" })}>
              Retry
            </button>
          )}
          {t.column === "review" && (
            <button className="primary" disabled={busy} onClick={() => act("POST", "/merge", undefined, true)}>
              Merge
            </button>
          )}
          {(t.column === "review" || t.column === "failed") && (
            <button disabled={busy} onClick={() => act("POST", "/discard")}>
              Discard to backlog
            </button>
          )}
          <span className="spacer" />
          {t.column !== "running" && (
            <ConfirmButton
              label="Delete"
              question="Delete the card, its branch and worktree?"
              disabled={busy}
              onConfirm={() => act("DELETE", "", undefined, true)}
            />
          )}
        </div>
        {error && <p className="form-err">{error}</p>}
        <nav className="dtabs" role="tablist">
          {tabs.map((x) => (
            <button
              key={x.id}
              role="tab"
              aria-selected={shown === x.id}
              className={shown === x.id ? "on" : ""}
              onClick={() => setTab(x.id)}
            >
              {x.label}
            </button>
          ))}
        </nav>
      </div>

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
      {shown === "details" && <Details t={t} agents={agents} busy={busy} act={act} />}
      {shown === "changes" && (
        <div className="drawer-body">
          <DiffView id={t.id} />
        </div>
      )}
    </>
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
    placeholder: "Leave a note…",
    send: "Add note",
    hint: "The agent is mid-run and won't see this. Ask for changes once it lands in Review.",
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
  const composer = COMPOSER[t.column];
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
      <div className="thread" ref={box}>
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
        {t.runs.length > 0 && <Blocked t={t} />}
      </div>
      {composer ? (
        <form
          className="composer"
          onSubmit={(e) => {
            e.preventDefault();
            send();
          }}
        >
          <div className="composer-box">
            <textarea
              rows={Math.min(6, Math.max(1, text.split("\n").length))}
              value={text}
              placeholder={composer.placeholder}
              onChange={(e) => setText(e.target.value)}
              onKeyDown={(e) => {
                if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) {
                  e.preventDefault();
                  send();
                }
              }}
            />
            <button type="submit" className="primary" disabled={busy || !text.trim() || t.planning}>
              {composer.send}
            </button>
          </div>
          <p className="composer-hint">{error ? <span className="form-err">{error}</span> : composer.hint}</p>
        </form>
      ) : (
        <p className="composer-done">Merged. The conversation is closed.</p>
      )}
    </>
  );
}

const tone = (author: string) =>
  author === "you"
    ? "you"
    : author === "planner"
      ? "planner"
      : author === "reviewer"
        ? "reviewer"
        : author === "harn"
          ? "harn"
          : "agent";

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
    const cards = e.meta.cards;
    return (
      <div className="acts">
        <div className="acts-head">
          <span>Board</span>
          <time>{clock(e.ts)}</time>
        </div>
        {e.text.split("\n").map((line, i) => (
          <div key={i} className={`act ${line.startsWith("Could not") ? "bad" : ""}`}>
            {line}
          </div>
        ))}
        {cards.length > 0 && (
          <div className="act-cards">
            {cards.map((c) => (
              <a key={c.id} className="sub-link" href={`#/p/${proj}/t/${c.id}`}>
                <span>{c.title}</span>
                <span className="arrow">→</span>
              </a>
            ))}
          </div>
        )}
      </div>
    );
  }
  if (e.kind === "status" || e.kind === "error") {
    return (
      <div className={`sys ${e.kind}`}>
        <span>{e.text}</span>
        <time>{clock(e.ts)}</time>
      </div>
    );
  }
  const who = tone(e.author);
  const mine = who === "you";
  const grouped =
    prev && prev.author === e.author && prev.kind !== "status" && prev.kind !== "error" && e.ts - prev.ts < 5 * 60_000;
  const label = e.kind === "spec" ? "spec" : e.kind === "summary" ? "summary" : e.kind === "review" ? "review" : "";
  const approved = e.kind === "review" && e.meta?.verdict === "approve";
  return (
    <div className={`msg ${mine ? "mine" : ""} ${grouped ? "grouped" : ""}`}>
      {!grouped && (
        <div className="msg-head">
          {!mine && <i className={`av ${who}`} />}
          <b className={who}>{mine ? "You" : e.author}</b>
          {label && <span className="msg-kind">{label}</span>}
          {streaming ? <span className="msg-kind">writing</span> : <time>{clock(e.ts)}</time>}
          {e.meta?.run && (
            <a className="run-link" href={`#/p/${proj}/runs/${encodeURIComponent(e.meta.run)}`}>
              run →
            </a>
          )}
        </div>
      )}
      <div className={`bubble ${who} ${streaming || text.length < e.text.length ? "streaming" : ""}`}>
        {e.kind === "review" && e.meta?.verdict && (
          <span className={`verdict ${e.meta.verdict}`}>
            {approved ? "Approved" : e.meta.verdict === "changes" ? "Changes requested" : "No verdict"}
            {e.meta.round ? <span className="verdict-round"> · round {e.meta.round}</span> : null}
          </span>
        )}
        {e.kind === "review" && e.meta?.comments?.length ? (
          <ul className="comments">
            {e.meta.comments.map((c, i) => (
              <li key={i}>{c}</li>
            ))}
          </ul>
        ) : approved ? null : (
          text && <Markdown text={text} />
        )}
        {e.meta?.subtasks && e.meta.subtasks.length > 0 && (
          <div className="subtasks">
            <span className="subtasks-label">Split off {e.meta.subtasks.length} more</span>
            {e.meta.subtasks.map((s) => (
              <a key={s.id} className="sub-link" href={`#/p/${proj}/t/${s.id}`}>
                <span>{s.title}</span>
                <span className="arrow">→</span>
              </a>
            ))}
          </div>
        )}
      </div>
    </div>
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
    <div className="msg">
      <div className="msg-head">
        <i className={`av ${w}`} />
        <b className={w}>{who}</b>
        <span className="msg-kind">working{meta.length ? ` · ${meta.join(" · ")}` : ""}</span>
      </div>
      <div className={`bubble ${w} working ${steps.length > 1 ? "has-steps" : ""}`}>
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
          <span className="typing" aria-hidden>
            <i />
            <i />
            <i />
          </span>
          {now.kind === "note" ? <span className="step-note">{now.text}</span> : <code>{now.text}</code>}
        </div>
      </div>
    </div>
  );
}

type Denial = {
  tool: string;
  what: string;
  rule: string | null;
  allowed: boolean;
};

/**
 * Tool calls the agent's permissions refused in its latest run. Nobody is
 * there to approve them, so each one offers the rule that lets it through
 * next time, written into harn.toml.
 */
function Blocked({ t }: { t: Task }) {
  const { data, reload } = usePoll<{ agent: string | null; denials: Denial[] }>(
    `/api/tasks/${t.id}/denials`,
    t.column === "running" ? 3000 : 15000,
  );
  const [done, setDone] = useState<Record<string, boolean>>({});
  const [busy, setBusy] = useState<string | null>(null);
  const [err, setErr] = useState<string | null>(null);
  useEffect(reload, [t.runs.length]); // eslint-disable-line react-hooks/exhaustive-deps
  const list = data?.denials ?? [];
  if (!list.length || t.column === "done") return null;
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
  return (
    <section className="blocked">
      <div className="blocked-head">
        <b>Blocked by permissions</b>
        <span>
          The {who} could not run {list.length === 1 ? "this" : `these ${list.length}`}. Agents run with no one to
          approve, so anything outside its allowed tools is refused.
        </span>
      </div>
      <ul>
        {list.map((d) => (
          <li key={d.what}>
            <span className="blocked-what">
              <span className="blocked-tool">{d.tool}</span>
              <code>{d.what.startsWith(`${d.tool} `) ? d.what.slice(d.tool.length + 1) : d.what}</code>
            </span>
            {d.rule && (done[d.rule] || (d.allowed && !/[|;&]/.test(d.what))) ? (
              <span className="blocked-note ok">✓ Allowed from the next attempt</span>
            ) : d.rule && d.allowed ? (
              <span className="blocked-note">
                <code>{d.rule}</code> is already allowed: part of the chained command (<code>|</code>, <code>&&</code>,{" "}
                <code>;</code>) is not.
              </span>
            ) : d.rule ? (
              <button
                type="button"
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
              </button>
            ) : (
              <span className="blocked-note">
                Runs any command, so it is not offered. Add a narrower rule in Config.
              </span>
            )}
          </li>
        ))}
      </ul>
      {err && <p className="form-err">{err}</p>}
      <p className="blocked-foot">Allowing adds the rule to harn.toml, under the {who}'s allowed tools.</p>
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
  agents,
  busy,
  act,
}: {
  t: Task;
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

  return (
    <div className="drawer-body">
      {editable && !editing ? (
        <section className="spec">
          <div className="spec-head">
            <span className="field-label">Spec</span>
            <span className="spacer" />
            <button className="ghost small-btn" onClick={() => setEditing(true)}>
              Edit
            </button>
          </div>
          <Markdown text={t.body} />
          <AgentPicker agents={agents} value={t.agent ?? ""} onChange={(v) => act("PATCH", "", { agent: v })} />
        </section>
      ) : editable ? (
        <section className="form">
          <label>
            Title
            <input value={title} onChange={(e) => setTitle(e.target.value)} />
          </label>
          <label>
            Details
            <textarea
              rows={Math.min(14, Math.max(4, body.split("\n").length + 1))}
              value={body}
              placeholder={"## Goal\n\n## Context\n\n## Acceptance criteria\n- [ ] \n\n## Out of scope"}
              onChange={(e) => setBody(e.target.value)}
            />
          </label>
          {dirty && (
            <div className="actions left">
              <button
                className="primary"
                disabled={busy || !title.trim()}
                onClick={() => act("PATCH", "", { title, body }).then(() => body.trim() && setEditing(false))}
              >
                Save
              </button>
              <button
                className="ghost"
                onClick={() => {
                  setTitle(t.title);
                  setBody(t.body);
                  if (t.body.trim()) setEditing(false);
                }}
              >
                Revert
              </button>
            </div>
          )}
          {!dirty && t.body.trim() && (
            <div className="actions left">
              <button className="ghost" onClick={() => setEditing(false)}>
                Done
              </button>
            </div>
          )}
          <AgentPicker agents={agents} value={t.agent ?? ""} onChange={(v) => act("PATCH", "", { agent: v })} />
        </section>
      ) : t.body ? (
        <section className="spec">
          <Markdown text={t.body} />
        </section>
      ) : (
        <p className="muted small">No details.</p>
      )}

      {t.parent && (
        <p className="muted small">
          Split from{" "}
          <a className="link" href={`#/p/${proj}/t/${t.parent}`}>
            its parent card
          </a>{" "}
          by the planner.
        </p>
      )}
      {t.error && <pre className="errors boxed">{t.error}</pre>}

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
      </dl>
      {t.branch && (
        <p className="muted small">
          branch <code>{t.branch}</code>
        </p>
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
  if (error) return <p className="form-err">{error}</p>;
  if (!diff) return <p className="muted">Loading diff…</p>;
  return (
    <section>
      <pre className="stat">{diff.stat || "No changes yet."}</pre>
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
