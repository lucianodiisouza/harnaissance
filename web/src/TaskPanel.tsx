import { useEffect, useState } from "react";
import { api, useAgents, usePoll, type RunDetail, type Task } from "./api";
import { AgentPicker, ConfirmButton } from "./Dialogs";
import { ago, clock, tokens, usd } from "./format";
import { COLUMNS } from "./Board";
import { Feed } from "./Run";

type Diff = { stat: string; patch: string };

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
  const editable = (t.column === "backlog" || t.column === "ready" || t.column === "failed") && !t.planning;
  const [title, setTitle] = useState(t.title);
  const [body, setBody] = useState(t.body);
  const [change, setChange] = useState("");
  const agents = useAgents(t.project);
  // The planner rewrites the card; show its version once it is done.
  useEffect(() => {
    if (!t.planning) {
      setTitle(t.title);
      setBody(t.body);
    }
  }, [t.planning, t.title, t.body]);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const dirty = title !== t.title || body !== t.body;
  const col = COLUMNS.find((c) => c.id === t.column)!;
  const proj = encodeURIComponent(t.project);

  const act = async (method: string, path: string, payload?: unknown, close = false) => {
    setBusy(true);
    setError(null);
    try {
      await api(method, `/api/tasks/${t.id}${path}`, payload);
      onChange();
      if (close) onClose();
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(false);
    }
  };
  const save = () => act("PATCH", "", { title, body });
  const move = (column: string) => act("PATCH", "", dirty ? { title, body, column } : { column });

  return (
    <>
      <header className="drawer-head">
        <span className={`col-pill ${t.column}`}>
          <i className={`dot ${t.column}`} />
          {col.label}
        </span>
        {projectName && <span className="muted small">{projectName}</span>}
        {t.agent && <span className="role-chip">{t.agent}</span>}
        {agents?.review.enabled && (
          <span className="meta-chip" title={`After the checks pass, the ${agents.review.agent} agent reads the diff (up to ${agents.review.maxRounds} rounds).`}>
            review on
          </span>
        )}
        <span className="spacer" />
        <button className="icon" onClick={onClose} aria-label="Close">
          ×
        </button>
      </header>

      <div className="drawer-body">
        {editable ? (
          <>
            <input className="title-input" value={title} onChange={(e) => setTitle(e.target.value)} />
            <textarea
              className="body-input"
              rows={Math.min(14, Math.max(4, body.split("\n").length + 1))}
              value={body}
              placeholder="Details for the agent: what done looks like, files, constraints."
              onChange={(e) => setBody(e.target.value)}
            />
          </>
        ) : (
          <>
            <h2 className="title">{t.title}</h2>
            {t.body && <p className="body-text">{t.body}</p>}
          </>
        )}

        {editable && (
          <AgentPicker agents={agents} value={t.agent ?? ""} onChange={(v) => act("PATCH", "", { agent: v })} />
        )}

        {t.planning && (
          <div className="status-line planning big">
            <i className="pulse" />
            The planner is reading the repo and rewriting this card.
          </div>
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
        {t.feedback && (
          <div className="note">
            <b>Change request</b>
            <p>{t.feedback}</p>
          </div>
        )}
        {t.review && (t.column === "review" || t.column === "done") && (
          <div className={`note ${t.review.verdict === "approve" ? "ok-note" : "warn-note"}`}>
            <b>
              Reviewer {t.review.verdict === "approve" ? "approved" : t.review.verdict === "changes" ? "asked for changes" : "gave no verdict"}
              <span className="muted"> · round {t.review.round}</span>
            </b>
            {t.review.comments.length > 0 && (
              <ul className="comments">
                {t.review.comments.map((c, i) => (
                  <li key={i}>{c}</li>
                ))}
              </ul>
            )}
          </div>
        )}
        {t.error && <pre className="errors boxed">{t.error}</pre>}
        {error && <p className="form-err">{error}</p>}

        <div className="actions left">
          {dirty && (
            <button disabled={busy || !title.trim()} onClick={save}>
              Save
            </button>
          )}
          {t.column === "backlog" && (
            <button className="primary" disabled={busy || t.planning} onClick={() => move("ready")}>
              Queue it
            </button>
          )}
          {t.column === "backlog" && (
            <button disabled={busy || t.planning || dirty} onClick={() => act("POST", "/plan")} title="The planner reads the repo and rewrites this card as a spec; big requests become several cards.">
              {t.planning ? "Planning…" : "Plan with planner"}
            </button>
          )}
          {t.column === "ready" && (
            <button disabled={busy} onClick={() => move("backlog")}>
              Back to backlog
            </button>
          )}
          {t.column === "failed" && (
            <button className="primary" disabled={busy} onClick={() => move("ready")}>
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

        {t.column === "running" && t.runs.length > 0 && <LiveRun project={t.project} log={t.runs[t.runs.length - 1]} />}
        {t.column === "review" && <DiffView id={t.id} />}
        {t.column === "review" && (
          <section className="form change-box">
            <h3>Request changes</h3>
            <label>
              <textarea
                rows={3}
                value={change}
                placeholder="What should change. The agent continues on the same branch with this."
                onChange={(e) => setChange(e.target.value)}
              />
            </label>
            <div className="actions left">
              <button disabled={busy || !change.trim()} onClick={() => act("POST", "/changes", { text: change })}>
                Send back to the agent
              </button>
            </div>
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
    </>
  );
}

function LiveRun({ project, log }: { project: string; log: string }) {
  const { data } = usePoll<RunDetail>(`/api/projects/${encodeURIComponent(project)}/runs/${encodeURIComponent(log)}`, 1500);
  const feed = (data?.events ?? []).filter((e) => e.event === "feed");
  return <Feed feed={feed} live />;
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
      <h3>Changes</h3>
      <pre className="stat">{diff.stat || "No changes."}</pre>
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
