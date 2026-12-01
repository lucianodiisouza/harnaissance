import { useEffect, useRef, useState } from "react";
import { api, usePoll } from "./api";
import { ago, tokens, usd } from "./format";
import { go } from "./App";
import { ConfirmButton } from "./Dialogs";
import { Entry, Working, type ChatEntry } from "./TaskPanel";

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

type Detail = { session: Session; entries: ChatEntry[]; live: string | null; draft: string | null };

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
                    <i className="pulse" />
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
      <a className="back start-back" href={`#/p/${encodeURIComponent(project)}/chat`} aria-label="All conversations">
        ‹
      </a>
      <div className="chat-hello">
        <h2>Ask harn</h2>
        <p className="muted">
          It knows this board and reads the repository. It can add cards, edit them, queue them and send them to the
          planner. It never touches the code.
        </p>
        <div className="suggest">
          {SUGGESTIONS.map((q) => (
            <button
              key={q}
              type="button"
              className="choice-item"
              onClick={() => {
                setText(q);
                input.current?.focus();
              }}
            >
              {q.replace(/: $/, "…")}
            </button>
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
        onSend={async (t) => onStarted(await api<Session>("POST", `/api/projects/${encodeURIComponent(project)}/sessions`, { text: t }))}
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
        <a className="back" href={`#/p/${proj}/chat`} aria-label="All conversations">
          ‹
        </a>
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
      <div
        className="thread"
        ref={box}
        onScroll={(ev) => {
          const el = ev.currentTarget;
          atBottom.current = el.scrollHeight - el.scrollTop - el.clientHeight < 48;
        }}
      >
        {data.entries.map((e, i) => (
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
        ))}
        {busy && draft ? (
          <Entry
            e={{ author: "harn", kind: "message", text: draft, ts: Date.now() } as ChatEntry}
            proj={proj}
            prev={last}
            reveal={0}
            streaming
          />
        ) : busy ? (
          <Working who="harn" line={(data.live ?? "Reading the board…").replace(/^[→✗│]\s?/, "")} />
        ) : null}
      </div>
      <Composer
        text={text}
        setText={setText}
        disabled={busy}
        placeholder={busy ? "harn is answering…" : "Reply…"}
        hint="harn continues this conversation where it left off."
        send="Send"
        onSend={async (t) => {
          await api("POST", url, { text: t });
          reload();
          onChange();
        }}
      />
    </>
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
}: {
  text: string;
  setText: (t: string) => void;
  onSend: (t: string) => Promise<void>;
  placeholder: string;
  hint: string;
  send: string;
  disabled?: boolean;
  inputRef?: React.RefObject<HTMLTextAreaElement>;
}) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const go = async () => {
    if (!text.trim() || busy || disabled) return;
    setBusy(true);
    setError(null);
    try {
      await onSend(text.trim());
      setText("");
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(false);
    }
  };
  return (
    <form
      className="composer"
      onSubmit={(e) => {
        e.preventDefault();
        go();
      }}
    >
      <div className="composer-box">
        <textarea
          ref={inputRef}
          rows={Math.min(6, Math.max(1, text.split("\n").length))}
          value={text}
          placeholder={placeholder}
          onChange={(e) => setText(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) {
              e.preventDefault();
              go();
            }
          }}
        />
        <button type="submit" className="primary" disabled={busy || disabled || !text.trim()}>
          {send}
        </button>
      </div>
      <p className="composer-hint">{error ? <span className="form-err">{error}</span> : hint}</p>
    </form>
  );
}
