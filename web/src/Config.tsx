import { useEffect, useState } from "react";
import { api } from "./api";

export function ConfigPage({ project, onRemoved }: { project: string; onRemoved: () => void }) {
  const url = `/api/projects/${encodeURIComponent(project)}/config`;
  const [text, setText] = useState<string | null>(null);
  const [saved, setSaved] = useState("");
  const [status, setStatus] = useState<{ ok: boolean; msg: string } | null>(null);
  useEffect(() => {
    api<{ text: string }>("GET", url).then((r) => {
      setText(r.text);
      setSaved(r.text);
    });
  }, [url]);
  if (text === null) return <p className="muted">Loading…</p>;
  const dirty = text !== saved;

  const save = async () => {
    try {
      await api("PUT", url, { text });
      setSaved(text);
      setStatus({ ok: true, msg: "Saved. The next run uses it." });
    } catch (e) {
      setStatus({ ok: false, msg: (e as Error).message });
    }
  };

  return (
    <div className="config">
      <section className="card">
        <h2>
          harn.toml <span className="muted">in the repository root, versioned with the project</span>
        </h2>
        <p className="muted small">
          <code>checks</code> must all pass before a task reaches Review. <code>fixes</code> run before them (formatters).{" "}
          <code>max_attempts</code> is how many times the agent gets the errors back. <code>[agent]</code> sets the command,
          model and allowed tools.
        </p>
        <textarea
          className="code-input"
          spellCheck={false}
          rows={Math.max(14, text.split("\n").length + 2)}
          value={text}
          placeholder={'checks = ["cargo test"]\nmax_attempts = 3\n\n[agent]\nmodel = "sonnet"'}
          onChange={(e) => {
            setText(e.target.value);
            setStatus(null);
          }}
        />
        <div className="actions left">
          <button className="primary" disabled={!dirty} onClick={save}>
            Save
          </button>
          {dirty && (
            <button className="ghost" onClick={() => setText(saved)}>
              Revert
            </button>
          )}
          {status && <span className={status.ok ? "ok small" : "form-err"}>{status.msg}</span>}
        </div>
      </section>
      <section className="card">
        <h2>Remove project</h2>
        <p className="muted small">harn forgets this project. The repository and its .harn/ folder stay where they are.</p>
        <div className="actions left">
          <button
            className="ghost danger"
            onClick={async () => {
              if (!confirm("Remove this project from harn?")) return;
              await api("DELETE", `/api/projects/${encodeURIComponent(project)}`);
              onRemoved();
            }}
          >
            Remove project
          </button>
        </div>
      </section>
    </div>
  );
}
