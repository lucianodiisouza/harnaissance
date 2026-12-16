import { useEffect, useRef, useState } from "react";
import { api, usePoll, type Question } from "./api";
import { ENOUGH, formatAnswers, initial, parseQuestions, suggestionAnswers, type Answer } from "./answers";
import { ago, tokens, usd } from "./format";
import { go } from "./App";
import { Entry, Working, type ChatEntry, type Live } from "./TaskPanel";
import { BackLink, ChoicePill, Composer as ComposerBox, ConfirmButton, Pulse, Thread as ThreadBox } from "./ui";
import "./Chat.css";

export type Session = {
  id: string;
  project: string;
  title: string;
  createdAt: number;
  updatedAt: number;
  busy: boolean;
  tokens: number;
  costUsd: number;
};

type Detail = { session: Session; entries: ChatEntry[]; live: Live | null; draft: string | null };

const SUGGESTIONS = [
  "What is running, and how is it going?",
  "What failed, and why?",
  "What did the agents cost so far?",
  "Turn this into cards: ",
];

export function Chat({ project, session: arg }: { project: string; session?: string }) {
  // `chat/new` is the start screen as a page of its own (the phone needs one).
  const session = arg === "new" ? undefined : arg;
  const composing = arg === "new";
  const proj = encodeURIComponent(project);
  const list = usePoll<Session[]>(`/api/projects/${proj}/sessions`, 3000);
  const base = `#/p/${proj}/chat`;

  return (
    <div className={`chat ${session || composing ? "has-session" : ""} ${list.data?.length === 0 ? "no-sessions" : ""}`}>
      <aside className="sessions">
        <a className={`session-new ${!session ? "on" : ""}`} href={`${base}/new`}>
          + New conversation
        </a>
        <div className="session-list">
          {list.data?.length === 0 && <p className="sessions-empty">Past conversations show up here.</p>}
          {list.data?.map((s) => (
            <a key={s.id} className={`session ${s.id === session ? "on" : ""}`} href={`${base}/${s.id}`}>
              <span className="session-title">{s.title}</span>
              <span className="session-meta">
                {s.busy ? (
                  <>
                    <Pulse />
                    answering
                  </>
                ) : (
                  ago(s.updatedAt)
                )}
              </span>
            </a>
          ))}
        </div>
      </aside>
      <section className="chat-main">
        {session ? (
          <Thread
            key={session}
            project={project}
            id={session}
            onChange={list.reload}
            onDeleted={() => {
              list.reload();
              go(base);
            }}
          />
        ) : (
          <Start project={project} onStarted={(s) => (list.reload(), go(`${base}/${s.id}`))} />
        )}
      </section>
    </div>
  );
}

function Start({ project, onStarted }: { project: string; onStarted: (s: Session) => void }) {
  const [text, setText] = useState("");
  const input = useRef<HTMLTextAreaElement>(null);
  return (
    <div className="chat-start">
      <BackLink className="start-back" href={`#/p/${encodeURIComponent(project)}/chat`} label="All conversations" />
      <div className="chat-hello">
        <h2>Ask harn</h2>
        <p className="muted">
          It knows this board and reads the repository. It can add cards, edit them, queue them and send them to the
          planner. It never touches the code.
        </p>
        <div className="suggest">
          {SUGGESTIONS.map((q) => (
            <ChoicePill
              key={q}
              onClick={() => {
                setText(q);
                input.current?.focus();
              }}
            >
              {q.replace(/: $/, "…")}
            </ChoicePill>
          ))}
        </div>
      </div>
      <Composer
        inputRef={input}
        text={text}
        setText={setText}
        placeholder="Ask harn anything…"
        hint="Enter sends. Shift+Enter for a new line."
        send="Send"
        project={project}
        onSend={async (t, extra) =>
          onStarted(await api<Session>("POST", `/api/projects/${encodeURIComponent(project)}/sessions`, { text: t, ...extra }))
        }
      />
    </div>
  );
}

function Thread({
  project,
  id,
  onChange,
  onDeleted,
}: {
  project: string;
  id: string;
  onChange: () => void;
  onDeleted: () => void;
}) {
  const proj = encodeURIComponent(project);
  const url = `/api/projects/${proj}/sessions/${id}`;
  const [fast, setFast] = useState(false);
  const { data, error, reload } = usePoll<Detail>(url, fast ? 350 : 1200);
  const [text, setText] = useState("");
  const box = useRef<HTMLDivElement>(null);
  const count = data?.entries.length ?? 0;
  const busy = data?.session.busy ?? false;
  useEffect(() => setFast(busy), [busy]);

  // Entries already there when the thread opened appear at once; a reply
  // that arrives while it is open types itself out, from where its draft got.
  const firstCount = useRef<number | null>(null);
  if (data && firstCount.current === null) firstCount.current = count;
  const draftSeen = useRef(0);
  const last = data?.entries[count - 1];
  // Only the latest questions entry nobody has answered yet takes answers.
  const lastQ = data?.entries.map((e) => e.kind).lastIndexOf("questions") ?? -1;
  const openAt = lastQ >= 0 && !data!.entries.slice(lastQ + 1).some((e) => e.author === "you") ? lastQ : -1;
  const draft = data?.draft && !(last?.author === "harn" && last.kind === "message" && last.text.startsWith(data.draft)) ? data.draft : null;
  if (draft) draftSeen.current = draft.length;

  // Follow the bottom while it grows, unless the person scrolled up to read.
  const atBottom = useRef(true);
  useEffect(() => {
    const el = box.current;
    if (!el) return;
    const toBottom = () => {
      if (atBottom.current) el.scrollTop = el.scrollHeight;
    };
    toBottom();
    const obs = new MutationObserver(toBottom);
    obs.observe(el, { childList: true, subtree: true, characterData: true });
    return () => obs.disconnect();
  }, [data !== null]);
  const wasBusy = useRef(busy);
  useEffect(() => {
    if (wasBusy.current && !busy) onChange();
    wasBusy.current = busy;
  }, [busy, onChange]);

  if (!data) return <p className="muted pad">{error?.startsWith("404") ? "This conversation was deleted." : error ?? "Loading…"}</p>;
  const s = data.session;

  return (
    <>
      <header className="thread-head">
        <BackLink href={`#/p/${proj}/chat`} label="All conversations" />
        <div className="thread-title">
          <h2>{s.title}</h2>
          <span className="muted small">
            {s.tokens ? `${tokens(s.tokens)} tokens · ${usd(s.costUsd)} · ` : ""}started {ago(s.createdAt)}
          </span>
        </div>
        {!busy && (
          <ConfirmButton
            label="Delete"
            question="Delete this conversation?"
            onConfirm={() => api("DELETE", url).then(onDeleted)}
          />
        )}
      </header>
      <ThreadBox
        ref={box}
        onScroll={(ev) => {
          const el = ev.currentTarget;
          atBottom.current = el.scrollHeight - el.scrollTop - el.clientHeight < 48;
        }}
      >
        {data.entries.map((e, i) =>
          e.kind === "questions" ? (
            <Questions
              key={i}
              qs={parseQuestions(e.meta)}
              live={i === openAt}
              busy={busy}
              onSend={async (t) => {
                await api("POST", url, { text: t });
                reload();
                onChange();
              }}
            />
          ) : (
          <Entry
            key={i}
            e={e}
            proj={proj}
            prev={data.entries[i - 1]}
            reveal={
              i >= (firstCount.current ?? count) && e.author === "harn" && e.kind === "message"
                ? Math.min(draftSeen.current, e.text.length)
                : undefined
            }
          />
          ),
        )}
        {busy && draft ? (
          <Entry
            e={{ author: "harn", kind: "message", text: draft, ts: Date.now() } as ChatEntry}
            proj={proj}
            prev={last}
            reveal={0}
            streaming
          />
        ) : busy ? (
          <Working who="harn" line="Reading the board…" live={data.live} />
        ) : null}
      </ThreadBox>
      <Composer
        text={text}
        setText={setText}
        disabled={busy}
        placeholder={busy ? "harn is answering…" : "Reply…"}
        hint="harn continues this conversation where it left off."
        send="Send"
        project={project}
        onSend={async (t, extra) => {
          await api("POST", url, { text: t, ...extra });
          reload();
          onChange();
        }}
      />
    </>
  );
}

/** The agent's structured questions: option chips, a free-text box, and three ways to answer. */
export function Questions({
  qs,
  live,
  busy,
  onSend,
}: {
  qs: Question[];
  live: boolean;
  busy: boolean;
  onSend: (text: string) => Promise<void>;
}) {
  const [answers, setAnswers] = useState<Record<string, Answer>>(() => Object.fromEntries(qs.map((q) => [q.id, initial(q)])));
  const [sending, setSending] = useState(false);
  const [error, setError] = useState<string | null>(null);
  if (qs.length === 0) return null;
  const off = !live || busy || sending;
  const get = (q: Question) => answers[q.id] ?? initial(q);
  const set = (q: Question, a: Answer) => setAnswers({ ...answers, [q.id]: a });
  const toggle = (q: Question, o: string) => {
    const a = get(q);
    const has = a.picked.includes(o);
    set(q, { ...a, picked: q.multi ? (has ? a.picked.filter((p) => p !== o) : [...a.picked, o]) : has ? [] : [o] });
  };
  const send = async (text: string) => {
    setSending(true);
    setError(null);
    try {
      await onSend(text);
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setSending(false);
    }
  };
  return (
    <div className={`questions ${live ? "" : "readonly"}`}>
      {qs.map((q) => (
        <div key={q.id} className="question">
          <p className="question-text">{q.text}</p>
          {q.why && <p className="question-why muted small">{q.why}</p>}
          {q.options.length > 0 && (
            <div className="choice" role={q.multi ? "group" : "radiogroup"} aria-label={q.text}>
              {q.options.map((o) => (
                <ChoicePill
                  key={o}
                  role={q.multi ? "checkbox" : "radio"}
                  aria-checked={get(q).picked.includes(o)}
                  on={get(q).picked.includes(o)}
                  disabled={off}
                  onClick={() => toggle(q, o)}
                >
                  {o}
                </ChoicePill>
              ))}
            </div>
          )}
          {q.free_text && (
            <input
              className="question-free"
              type="text"
              placeholder="Or write your own…"
              value={get(q).free}
              disabled={off}
              onChange={(ev) => set(q, { ...get(q), free: ev.target.value })}
            />
          )}
        </div>
      ))}
      {live && (
        <div className="question-actions">
          <button className="btn" disabled={off} onClick={() => send(formatAnswers(qs, answers))}>
            Send answers
          </button>
          <button className="btn" disabled={off} onClick={() => send(suggestionAnswers(qs))}>
            Go with the suggestions
          </button>
          <button className="btn" disabled={off} onClick={() => send(ENOUGH)}>
            Enough, start
          </button>
        </div>
      )}
      {error && <p className="question-error">{error}</p>}
    </div>
  );
}

function Composer({
  text,
  setText,
  onSend,
  placeholder,
  hint,
  send,
  disabled,
  inputRef,
  project,
}: {
  text: string;
  setText: (t: string) => void;
  onSend: (t: string, extra: { ask?: "always" | "never" }) => Promise<void>;
  placeholder: string;
  hint: string;
  send: string;
  disabled?: boolean;
  inputRef?: React.RefObject<HTMLTextAreaElement>;
  project: string;
}) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  // Unset by default; a choice applies to the next message only.
  const [ask, setAsk] = useState<"always" | "never" | null>(null);
  const [setting, setSetting] = useState<string | null>(null);
  useEffect(() => {
    api<{ ask?: string }>("GET", `/api/projects/${encodeURIComponent(project)}/knobs`).then(
      (k) => setSetting(k.ask ?? null),
      () => setSetting(null),
    );
  }, [project]);
  const go = async () => {
    if (!text.trim() || busy || disabled) return;
    setBusy(true);
    setError(null);
    try {
      await onSend(text.trim(), ask ? { ask } : {});
      setText("");
      setAsk(null);
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(false);
    }
  };
  const pick = (v: "always" | "never") => setAsk(ask === v ? null : v);
  return (
    <>
      <div className="choice" role="radiogroup" aria-label="Ask before building">
        <ChoicePill role="radio" aria-checked={ask === "always"} on={ask === "always"} onClick={() => pick("always")}>
          Ask first
        </ChoicePill>
        <ChoicePill role="radio" aria-checked={ask === "never"} on={ask === "never"} onClick={() => pick("never")}>
          Just do it
        </ChoicePill>
        {!ask && setting && <span className="muted small">Project setting: {setting}</span>}
      </div>
      <ComposerBox
        inputRef={inputRef}
        text={text}
        setText={setText}
        onSend={go}
        placeholder={placeholder}
        hint={hint}
        error={error}
        send={send}
        canSend={!busy && !disabled && !!text.trim()}
      />
    </>
  );
}
