import { useEffect, useState } from "react";
import { api, useAgents } from "./api";
import { ConfirmButton } from "./Dialogs";

export function ConfigPage({ project, onRemoved }: { project: string; onRemoved: () => void }) {
  const url = `/api/projects/${encodeURIComponent(project)}/config`;
  const [text, setText] = useState<string | null>(null);
  const [saved, setSaved] = useState("");
  const [status, setStatus] = useState<{ ok: boolean; msg: string } | null>(null);
  const agents = useAgents(project);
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
        <h2>
          Agents <span className="muted">roles a card can be given</span>
        </h2>
        <div className="agent-list">
          {agents?.agents.map((a) => (
            <div key={a.name} className="agent-item">
              <code className="role-name">{a.name}</code>
              <span>{a.description || <span className="muted">no description</span>}</span>
              <span className="muted small">{a.builtin ? "built in" : "harn.toml"}{a.model ? ` · ${a.model}` : ""}</span>
            </div>
          ))}
        </div>
        <p className="muted small">
          Review is {agents?.review.enabled ? <b className="ok">on</b> : "off"}. Add a role or turn review on in harn.toml:
        </p>
        <pre className="snippet">{`[agents.web]
description = "Frontend: React, the design tokens"
prompt = "Use the tokens in web/src/styles.css; no new colors."
skills = ["docs/web.md"]          # files added to its context
checks = ["cd web && npx tsc --noEmit"]
model = "sonnet"

[review]
enabled = true                    # the reviewer reads the diff after the checks
max_rounds = 1`}</pre>
      </section>
      <section className="card">
        <h2>Remove project</h2>
        <p className="muted small">harn forgets this project. The repository and its .harn/ folder stay where they are.</p>
        <div className="actions left">
          <ConfirmButton
            label="Remove project"
            question="harn forgets it; the repo stays."
            onConfirm={async () => {
              await api("DELETE", `/api/projects/${encodeURIComponent(project)}`);
              onRemoved();
            }}
          />
        </div>
      </section>
    </div>
  );
}
