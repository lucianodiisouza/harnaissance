import { useEffect, useState, type ReactNode } from "react";
import { api, type Column, type Project, type Settings } from "./api";

export function Modal({
  title,
  onClose,
  children,
  wide,
}: {
  title: ReactNode;
  onClose: () => void;
  children: ReactNode;
  wide?: boolean;
}) {
  useEffect(() => {
    const on = (e: KeyboardEvent) => e.key === "Escape" && onClose();
    window.addEventListener("keydown", on);
    return () => window.removeEventListener("keydown", on);
  }, [onClose]);
  return (
    <div className="scrim" onMouseDown={(e) => e.target === e.currentTarget && onClose()}>
      <div className={`modal ${wide ? "wide" : ""}`} role="dialog" aria-modal="true">
        <header>
          <h2>{title}</h2>
          <button className="icon" onClick={onClose} aria-label="Close">
            ×
          </button>
        </header>
        {children}
      </div>
    </div>
  );
}

function useSubmit() {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const run = async (f: () => Promise<void>) => {
    setBusy(true);
    setError(null);
    try {
      await f();
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(false);
    }
  };
  return { busy, error, run };
}

export function NewTask({
  projects,
  project,
  onClose,
  onCreated,
}: {
  projects: Project[];
  project: string | null;
  onClose: () => void;
  onCreated: () => void;
}) {
  const [pid, setPid] = useState(project ?? projects[0]?.id ?? "");
  const [title, setTitle] = useState("");
  const [body, setBody] = useState("");
  const { busy, error, run } = useSubmit();
  const create = (column: Column) =>
    run(async () => {
      await api("POST", "/api/tasks", { project: pid, title, body, column });
      onCreated();
    });
  return (
    <Modal title="New task" onClose={onClose}>
      <form
        className="form"
        onSubmit={(e) => {
          e.preventDefault();
          create("backlog");
        }}
      >
        {!project && (
          <label>
            Project
            <select value={pid} onChange={(e) => setPid(e.target.value)}>
              {projects.map((p) => (
                <option key={p.id} value={p.id}>
                  {p.name}
                </option>
              ))}
            </select>
          </label>
        )}
        <label>
          Title
          <input
            autoFocus
            value={title}
            onChange={(e) => setTitle(e.target.value)}
            placeholder="Add a --json flag to harn eval"
          />
        </label>
        <label>
          Details <span className="muted">optional</span>
          <textarea
            rows={7}
            value={body}
            onChange={(e) => setBody(e.target.value)}
            placeholder="What done looks like, files to look at, constraints. Paths named here go into the agent's context."
          />
        </label>
        {error && <p className="form-err">{error}</p>}
        <div className="actions">
          <button type="button" className="ghost" onClick={onClose}>
            Cancel
          </button>
          <button type="submit" disabled={busy || !title.trim() || !pid}>
            Add to backlog
          </button>
          <button type="button" className="primary" disabled={busy || !title.trim() || !pid} onClick={() => create("ready")}>
            Add and queue
          </button>
        </div>
      </form>
    </Modal>
  );
}

export function AddProject({ onClose, onAdded }: { onClose: () => void; onAdded: (p: Project) => void }) {
  const [path, setPath] = useState("");
  const [name, setName] = useState("");
  const { busy, error, run } = useSubmit();
  return (
    <Modal title="Add project" onClose={onClose}>
      <form
        className="form"
        onSubmit={(e) => {
          e.preventDefault();
          run(async () => onAdded(await api<Project>("POST", "/api/projects", { path, name: name || null })));
        }}
      >
        <label>
          Repository path
          <input
            autoFocus
            className="mono"
            value={path}
            onChange={(e) => setPath(e.target.value)}
            placeholder="~/code/my-app"
          />
        </label>
        <label>
          Name <span className="muted">optional, defaults to the folder name</span>
          <input value={name} onChange={(e) => setName(e.target.value)} />
        </label>
        <p className="muted small">
          harn keeps its board, worktrees and logs in the repo's <code>.harn/</code> folder, excluded from git. Nothing is committed
          until you merge a task.
        </p>
        {error && <p className="form-err">{error}</p>}
        <div className="actions">
          <button type="button" className="ghost" onClick={onClose}>
            Cancel
          </button>
          <button type="submit" className="primary" disabled={busy || !path.trim()}>
            Add project
          </button>
        </div>
      </form>
    </Modal>
  );
}

export function SettingsDialog({ onClose }: { onClose: () => void }) {
  const [s, setS] = useState<Settings | null>(null);
  const { busy, error, run } = useSubmit();
  useEffect(() => {
    api<Settings>("GET", "/api/settings").then(setS);
  }, []);
  return (
    <Modal title="Settings" onClose={onClose}>
      {s && (
        <form
          className="form"
          onSubmit={(e) => {
            e.preventDefault();
            run(async () => {
              await api("PUT", "/api/settings", s);
              onClose();
            });
          }}
        >
          <label>
            Agents at the same time
            <input
              type="number"
              min={1}
              max={16}
              value={s.maxParallel}
              onChange={(e) => setS({ maxParallel: Number(e.target.value) })}
            />
          </label>
          <p className="muted small">Across all projects. Each agent works in its own worktree and spends its own tokens.</p>
          {error && <p className="form-err">{error}</p>}
          <div className="actions">
            <button type="button" className="ghost" onClick={onClose}>
              Cancel
            </button>
            <button type="submit" className="primary" disabled={busy}>
              Save
            </button>
          </div>
        </form>
      )}
    </Modal>
  );
}
