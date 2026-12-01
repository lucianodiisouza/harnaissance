import { useEffect, useState, type ReactNode } from "react";
import { api, useAgents, type Column, type Project, type Settings } from "./api";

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
  const [agent, setAgent] = useState("");
  const agents = useAgents(pid);
  const { busy, error, run } = useSubmit();
  const create = (column: Column) =>
    run(async () => {
      await api("POST", "/api/tasks", { project: pid, title, body, column, agent: agent || null });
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
        {!project && projects.length > 1 && (
          <Choice
            label="Project"
            value={pid}
            onChange={setPid}
            options={projects.map((p) => ({ value: p.id, label: p.name }))}
          />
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
          <span>
            Details <span className="opt">· optional</span>
          </span>
          <textarea
            rows={7}
            value={body}
            onChange={(e) => setBody(e.target.value)}
            placeholder="What done looks like, files to look at, constraints. Paths named here go into the agent's context."
          />
        </label>
        <AgentPicker agents={agents} value={agent} onChange={setAgent} />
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
          <span>
            Name <span className="opt">· optional, defaults to the folder name</span>
          </span>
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
              onChange={(e) => setS({ ...s, maxParallel: Number(e.target.value) })}
            />
          </label>
          <p className="muted small">Across all projects. Each agent works in its own worktree and spends its own tokens.</p>
          <label>
            <span>
              Budget for 24 hours <span className="opt">· USD, 0 for none</span>
            </span>
            <div className="money">
              <span>$</span>
              <input
                type="number"
                min={0}
                step={1}
                value={s.dailyBudgetUsd}
                onChange={(e) => setS({ ...s, dailyBudgetUsd: Math.max(0, Number(e.target.value) || 0) })}
              />
            </div>
          </label>
          <p className="muted small">
            Once agents spent this much in the last 24 hours, no new card starts until older spending rolls off. Running cards
            finish. Each card can also have its own cap: <code>max_cost_usd</code> in harn.toml.
          </p>
          <div className="form-sep" />
          <ThemeChoice />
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

/** A row of selectable pills; the selected one's hint shows underneath. */
export function Choice<T extends string>({
  label,
  options,
  value,
  onChange,
}: {
  label: string;
  options: { value: T; label: string; hint?: string }[];
  value: T;
  onChange: (v: T) => void;
}) {
  const hint = options.find((o) => o.value === value)?.hint;
  return (
    <div className="field">
      <span className="field-label">{label}</span>
      <div className="choice" role="radiogroup" aria-label={label}>
        {options.map((o) => (
          <button
            key={o.value}
            type="button"
            role="radio"
            aria-checked={o.value === value}
            className={`choice-item ${o.value === value ? "on" : ""}`}
            onClick={() => onChange(o.value)}
          >
            {o.label}
          </button>
        ))}
      </div>
      {hint && <span className="field-hint">{hint}</span>}
    </div>
  );
}

/** Agent picker: the base agent plus the project's implementing roles. */
export function AgentPicker({
  agents,
  value,
  onChange,
}: {
  agents: ReturnType<typeof useAgents>;
  value: string;
  onChange: (v: string) => void;
}) {
  const roles = agents?.agents.filter((a) => a.implements) ?? [];
  if (!agents || roles.length === 0) return null;
  return (
    <Choice
      label="Agent"
      value={value}
      onChange={onChange}
      options={[
        { value: "", label: "Default", hint: "The base [agent] from harn.toml." },
        ...roles.map((a) => ({ value: a.name, label: a.name, hint: a.description || undefined })),
      ]}
    />
  );
}

/** A destructive button that asks inline instead of a browser dialog. */
export function ConfirmButton({
  label,
  question,
  onConfirm,
  disabled,
}: {
  label: string;
  question: string;
  onConfirm: () => void;
  disabled?: boolean;
}) {
  const [asking, setAsking] = useState(false);
  if (!asking) {
    return (
      <button type="button" className="ghost danger" disabled={disabled} onClick={() => setAsking(true)}>
        {label}
      </button>
    );
  }
  return (
    <span className="confirm">
      <span className="confirm-q">{question}</span>
      <button type="button" className="ghost" onClick={() => setAsking(false)}>
        Cancel
      </button>
      <button
        type="button"
        className="danger-solid"
        disabled={disabled}
        onClick={() => {
          setAsking(false);
          onConfirm();
        }}
      >
        {label}
      </button>
    </span>
  );
}

type Theme = "system" | "dark" | "light";

function readTheme(): Theme {
  try {
    const t = localStorage.getItem("harn.theme");
    return t === "light" || t === "dark" ? t : "system";
  } catch {
    return "system";
  }
}

/** Applies right away and stays in this browser; the other settings are the server's. */
function ThemeChoice() {
  const [theme, setTheme] = useState<Theme>(readTheme);
  const pick = (t: Theme) => {
    setTheme(t);
    const el = document.documentElement;
    if (t === "system") delete el.dataset.theme;
    else el.dataset.theme = t;
    try {
      if (t === "system") localStorage.removeItem("harn.theme");
      else localStorage.setItem("harn.theme", t);
    } catch {
      /* private mode: the choice lasts until reload */
    }
  };
  return (
    <Choice
      label="Theme"
      value={theme}
      onChange={pick}
      options={[
        { value: "system", label: "System", hint: "Follows the system. Saved in this browser." },
        { value: "dark", label: "Dark", hint: "Saved in this browser." },
        { value: "light", label: "Light", hint: "Saved in this browser." },
      ]}
    />
  );
}
