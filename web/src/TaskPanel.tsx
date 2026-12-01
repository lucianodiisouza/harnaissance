import { useEffect, useRef, useState } from "react";
import { useReveal } from "./reveal";
import { api, useAgents, usePoll, type RunDetail, type Task } from "./api";
import { AgentPicker } from "./Dialogs";
import { ago, clock, tokens, usd } from "./format";
import { COLUMNS } from "./Board";
import { Markdown } from "./Markdown";
import {
  Actions,
  BoardActions,
  Bubble,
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
  Form,
  Input,
  Kind,
  LinkRow,
  Message,
  MessageHead,
  Pill,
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
  return (
    <Drawer onClose={onClose}>
      {task ? (
        <Body key={task.id} t={task} projectName={projectName} onClose={onClose} onChange={onChange} />
      ) : (
        <p className="muted pad">Task not found.</p>
      )}
    </Drawer>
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
        <Pill tone="neutral" outline className="col-pill">
          <Dot col={t.column} />
          {col.label}
        </Pill>
        {projectName && <span className="muted small ellip">{projectName}</span>}
        {t.agent && (
          <Tag size="sm" className="role-chip">
            {t.agent}
          </Tag>
        )}
        {agents?.review.enabled && (
          <Pill
            tone="ghost"
            outline
            compact
            className="meta-chip"
            title={`After the checks pass, the ${agents.review.agent} agent reads the diff (up to ${agents.review.maxRounds} rounds).`}
          >
            review on
          </Pill>
        )}
        <span className="spacer" />
        <CloseButton onClick={onClose} />
      </header>

      <div className="drawer-top">
        <h2 className="title">{t.title}</h2>
        <Actions start>
          {t.column === "backlog" && (
            <Button variant="primary" disabled={busy || t.planning} onClick={() => act("PATCH", "", { column: "ready" })}>
              Queue it
            </Button>
          )}
          {t.column === "backlog" && (
            <Button
              disabled={busy || t.planning}
              onClick={() => act("POST", "/plan")}
              title="The planner reads the repo and rewrites this card as a spec; big requests become several cards."
            >
              {t.planning ? "Planning…" : "Plan with planner"}
            </Button>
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
          <span className="spacer" />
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
  ready: { placeholder: "Add something before it runs…", send: "Add", hint: "Goes into the task details." },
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
      <Thread ref={box}>
        {entries === null && <p className="muted small">Loading…</p>}
        {entries?.length === 0 && (
          <p className="muted small thread-empty">No conversation yet. Cards made before conversations existed start empty.</p>
        )}
        {entries?.map((e, i) => <Entry key={i} e={e} proj={proj} prev={entries[i - 1]} />)}
        {t.planning && <Working who="planner" line="Reading the repo and rewriting the card…" />}
        {t.column === "running" && <LiveWorking t={t} />}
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
        ) : approved ? null : mine ? (
          e.text && <p>{e.text}</p>
        ) : (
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

export function Working({ who, line, sub }: { who: string; line: string; sub?: string }) {
  const w = tone(who);
  return (
    <Message>
      <MessageHead who={w} name={who}>
        <Kind>working{sub ? ` · ${sub}` : ""}</Kind>
      </MessageHead>
      <Bubble who={w} working>
        <Typing />
        <code>{line}</code>
      </Bubble>
    </Message>
  );
}

function LiveWorking({ t }: { t: Task }) {
  const log = t.runs[t.runs.length - 1];
  const { data } = usePoll<RunDetail>(
    log ? `/api/projects/${encodeURIComponent(t.project)}/runs/${encodeURIComponent(log)}` : null,
    1500,
  );
  const last = [...(data?.events ?? [])].reverse().find((e) => e.event === "feed");
  const who = last?.round ? "reviewer" : t.agent ?? "agent";
  const line = String(last?.line ?? "starting…").replace(/^[→✗│]\s?/, "");
  const sub = last?.round ? `round ${last.round}` : data ? `attempt ${(data.summary.attempts ?? 0) + 1}` : undefined;
  return (
    <>
      <Working who={who} line={line} sub={sub} />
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

  return (
    <div className="drawer-body">
      {editable ? (
        <Form as="section">
          <Field label="Title">
            <Input value={title} onChange={(e) => setTitle(e.target.value)} />
          </Field>
          <Field label="Details">
            <Textarea
              rows={Math.min(14, Math.max(4, body.split("\n").length + 1))}
              value={body}
              placeholder="What done looks like, files, constraints."
              onChange={(e) => setBody(e.target.value)}
            />
          </Field>
          {dirty && (
            <Actions start>
              <Button variant="primary" disabled={busy || !title.trim()} onClick={() => act("PATCH", "", { title, body })}>
                Save
              </Button>
              <Button
                variant="ghost"
                onClick={() => {
                  setTitle(t.title);
                  setBody(t.body);
                }}
              >
                Revert
              </Button>
            </Actions>
          )}
          <AgentPicker agents={agents} value={t.agent ?? ""} onChange={(v) => act("PATCH", "", { agent: v })} />
        </Form>
      ) : t.body ? (
        <p className="body-text">{t.body}</p>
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
      {t.error && <ErrorBlock boxed>{t.error}</ErrorBlock>}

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
                    <span className={`run-kind ${planner ? "planner" : ""}`}>{planner ? "planner" : t.agent ?? "implementer"}</span>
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
