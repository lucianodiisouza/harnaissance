import { useEffect, useState } from "react";
import { PickRepo } from "./PickRepo";
import { addGroup, api, useAgents, usePoll, type CatalogEntry, type Column, type Priority, type Project, type ProviderStatus, type ServerInfo, type Settings, type Task } from "./api";
import { cardRef, PRIORITIES } from "./cards";
import { ago, bytes } from "./format";
import { Actions, Button, Choice, CodeBlock, ConfirmButton, ErrorBlock, Field, FieldError, Form, FormSep, Hint, Input, List, Modal, MoneyInput, Picker, Pill, Textarea } from "./ui";
import { subscribeToPush, unsubscribeFromPush } from "./push";
import "./Dialogs.css";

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
  epics,
  onClose,
  onCreated,
}: {
  projects: Project[];
  project: string | null;
  /** Epics on the board, to put the new card in one. */
  epics: Task[];
  onClose: () => void;
  onCreated: () => void;
}) {
  const [pid, setPid] = useState(project ?? projects[0]?.id ?? "");
  const [title, setTitle] = useState("");
  const [body, setBody] = useState("");
  const [agent, setAgent] = useState("");
  const [priority, setPriority] = useState<Priority>(2);
  const [kind, setKind] = useState<"task" | "epic">("task");
  const [parent, setParent] = useState("");
  const agents = useAgents(pid);
  const prefix = projects.find((p) => p.id === pid)?.prefix ?? "";
  const mine = epics.filter((e) => e.project === pid && e.column !== "done");
  const { busy, error, run } = useSubmit();
  const create = (column: Column) =>
    run(async () => {
      await api("POST", "/api/tasks", { project: pid, title, body, column, agent: agent || null, priority, kind, parent: parent || null });
      onCreated();
    });
  return (
    <Modal title="New task" onClose={onClose}>
      <Form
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
        <Field label="Title">
          <Input autoFocus value={title} onChange={(e) => setTitle(e.target.value)} placeholder="Add a --json flag to harn eval" />
        </Field>
        <Field label="Details" optional="optional">
          <Textarea
            rows={7}
            value={body}
            onChange={(e) => setBody(e.target.value)}
            placeholder="What done looks like, files to look at, constraints. Paths named here go into the agent's context."
          />
        </Field>
        <Choice
          label="Kind"
          value={kind}
          onChange={setKind}
          options={[
            { value: "task", label: "Task", hint: "Work for one agent run." },
            { value: "epic", label: "Epic", hint: "Groups other cards. It never runs; it is done when they all are." },
          ]}
        />
        <PriorityChoice value={priority} onChange={setPriority} />
        {kind === "task" && <AgentPicker agents={agents} value={agent} onChange={setAgent} />}
        {kind === "task" && mine.length > 0 && <EpicPicker epics={mine} prefix={prefix} value={parent} onChange={setParent} />}
        {error && <FieldError>{error}</FieldError>}
        <Actions>
          <Button variant="ghost" onClick={onClose}>
            Cancel
          </Button>
          <Button type="submit" variant={kind === "epic" ? "primary" : undefined} disabled={busy || !title.trim() || !pid}>
            {kind === "epic" ? "Add epic" : "Add to backlog"}
          </Button>
          {kind === "task" && (
            <Button variant="primary" disabled={busy || !title.trim() || !pid} onClick={() => create("ready")}>
              Add and queue
            </Button>
          )}
        </Actions>
      </Form>
    </Modal>
  );
}

type Found = {
  root: string;
  name: string;
  stacks: { name: string; dir: string; hint: string; checks: string[]; fixes: string[] }[];
  rules: string[];
  files: number;
  hasToml: boolean;
  toml: string;
  registeredAs: string | null;
};

/** The last folders of a long path, so the repository's own name stays visible. */
function shortPath(p: string, max = 64) {
  if (p.length <= max) return p;
  const parts = p.split("/");
  let out = parts.pop() ?? "";
  while (parts.length && out.length + parts[parts.length - 1].length + 1 <= max - 2) out = `${parts.pop()}/${out}`;
  return `…/${out}`;
}

const count = (n: number, one: string, many = one + "s") => `${n.toLocaleString()} ${n === 1 ? one : many}`;

/**
 * Two steps: look inside the repository (stacks, rules files, a harn.toml to
 * start from), then add it, which writes that harn.toml and builds the map
 * agents read.
 */
/** Starts a project from scratch: a new folder, a git repository, optionally a first card and a GitHub repository. */
function StartProject({
  parent: initial,
  onClose,
  onBack,
  onAdded,
}: {
  /** The folder browsed when started from there; empty for the default. */
  parent: string;
  onClose: () => void;
  onBack: () => void;
  onAdded: (p: Project) => void;
}) {
  const [name, setName] = useState("");
  const [parent, setParent] = useState(initial || "~/Documents/projects");
  const [description, setDescription] = useState("");
  const [github, setGithub] = useState(false);
  const [visibility, setVisibility] = useState<"private" | "public">("private");
  const [done, setDone] = useState<{ project: Project; notice: string } | null>(null);
  const { busy, error, run } = useSubmit();

  if (done) {
    return (
      <Modal title="Project started" onClose={() => onAdded(done.project)}>
        <FieldError>{done.notice}</FieldError>
        <Actions>
          <Button variant="primary" onClick={() => onAdded(done.project)}>
            Continue
          </Button>
        </Actions>
      </Modal>
    );
  }

  return (
    <Modal title="Start a project" onClose={onClose} wide>
      <Form
        onSubmit={(e) => {
          e.preventDefault();
          if (!name.trim()) return;
          run(async () => {
            const r = await api<Project & { project?: Project; githubError?: string | null }>("POST", "/api/projects/start", {
              parent: parent.trim(),
              name: name.trim(),
              description: description.trim() || null,
              github: { enabled: github, private: visibility === "private" },
            });
            const project = r.project ?? r;
            if (r.githubError) setDone({ project, notice: `The project was created, but not the GitHub repository: ${r.githubError}` });
            else onAdded(project);
          });
        }}
      >
        <Field label="Name">
          <Input autoFocus value={name} onChange={(e) => setName(e.target.value)} placeholder="my-landing-page" />
        </Field>
        <Field label="Parent folder" optional="the project gets its own folder inside it">
          <Input value={parent} onChange={(e) => setParent(e.target.value)} spellCheck={false} />
        </Field>
        <Field label="What is this project?" optional="optional">
          <Textarea rows={3} value={description} onChange={(e) => setDescription(e.target.value)} placeholder="a landing page in Next.js" />
        </Field>
        <label className="small">
          <input type="checkbox" checked={github} onChange={(e) => setGithub(e.target.checked)} /> Create a GitHub repository
        </label>
        {github && (
          <Choice
            label="Visibility"
            options={[
              { value: "private", label: "Private" },
              { value: "public", label: "Public" },
            ]}
            value={visibility}
            onChange={setVisibility}
          />
        )}
        {error && <FieldError>{error}</FieldError>}
        <Actions>
          <Button variant="ghost" onClick={onBack} disabled={busy}>
            Back
          </Button>
          <Button type="submit" variant="primary" disabled={busy || !name.trim()}>
            {busy ? "Starting…" : "Start project"}
          </Button>
        </Actions>
      </Form>
    </Modal>
  );
}

export function AddProject({
  onClose,
  onAdded,
  onAddedGroup,
}: {
  onClose: () => void;
  onAdded: (p: Project) => void;
  /** Called instead of `onAdded` after "Add as group" registers every repo under a folder at once. */
  onAddedGroup?: (projects: Project[]) => void;
}) {
  const [name, setName] = useState("");
  const [found, setFound] = useState<Found | null>(null);
  const [toml, setToml] = useState("");
  const { busy, error, run } = useSubmit();
  const [start, setStart] = useState<string | null>(null);

  if (start !== null && !found) {
    return <StartProject parent={start} onClose={onClose} onBack={() => setStart(null)} onAdded={onAdded} />;
  }

  if (!found) {
    const look = (p: string) =>
      run(async () => {
        const f = await api<Found>("POST", "/api/projects/inspect", { path: p });
        setFound(f);
        setToml(f.toml);
      });
    const pickGroup = (root: string, repos: string[]) =>
      run(async () => {
        const r = await addGroup(root, null, repos);
        onClose();
        onAddedGroup?.(r.projects);
      });
    return (
      <Modal title="Add project" onClose={onClose} wide>
        <PickRepo
          busy={busy}
          error={error}
          onPick={look}
          onPickGroup={onAddedGroup ? pickGroup : undefined}
          onStart={(parent) => setStart(parent ?? "")}
          onOpen={(id) => {
            onClose();
            window.location.hash = `#/p/${encodeURIComponent(id)}`;
          }}
          onCancel={onClose}
        />
      </Modal>
    );
  }

  const taken = found.registeredAs;
  return (
    <Modal title="Add project" onClose={onClose} wide>
      <Form
        onSubmit={(e) => {
          e.preventDefault();
          run(async () =>
            onAdded(
              await api<Project>("POST", "/api/projects", {
                path: found.root,
                name: name.trim() || null,
                toml: found.hasToml ? null : toml,
              }),
            ),
          );
        }}
      >
        <div className="found-head">
          <Hint text={found.root}>
            <code className="found-root">{shortPath(found.root)}</code>
          </Hint>
          <span className="muted small num">{count(found.files, "file")}</span>
        </div>
        <List variant="divided" className="found">
          {found.stacks.map((s) => (
            <li key={s.name + s.dir}>
              <span className="found-kind">{s.name}</span>
              <span className="muted">
                <code>{s.dir ? `${s.dir}/` : "root"}</code> · {s.hint}
              </span>
            </li>
          ))}
          {found.stacks.length === 0 && (
            <li className="found-none">No Rust, Node, Python or Go project found. Write the checks yourself below.</li>
          )}
          <li>
            <span className="found-kind">Rules</span>
            {found.rules.length > 0 ? (
              <span className="muted">
                Agents read {found.rules.map((r, i) => (
                  <span key={r}>
                    {i > 0 && ", "}
                    <code>{r}</code>
                  </span>
                ))}{" "}
                first
              </span>
            ) : (
              <span className="muted">
                No <code>AGENTS.md</code> or <code>CLAUDE.md</code>. Agents get the repository map only.
              </span>
            )}
          </li>
        </List>
        <Field label="Name" optional="optional">
          <Input value={name} onChange={(e) => setName(e.target.value)} placeholder={found.name} />
        </Field>
        {found.hasToml ? (
          <Field as="div" label="harn.toml" optional="the repository's own, kept as it is">
            <CodeBlock className="found-toml">{found.toml}</CodeBlock>
          </Field>
        ) : (
          <Field label="harn.toml" optional="written to the repository root; commit it when you like">
            <Textarea
              code
              spellCheck={false}
              rows={Math.min(16, toml.split("\n").length + 1)}
              value={toml}
              onChange={(e) => setToml(e.target.value)}
            />
          </Field>
        )}
        <p className="muted small">
          Adding it also builds the map of the repository agents read (<code>.harn/index.md</code>, excluded from git). No
          model is called.
        </p>
        {taken && <FieldError>Already added as {taken}.</FieldError>}
        {error && <FieldError>{error}</FieldError>}
        <Actions>
          <Button variant="ghost" onClick={() => setFound(null)} disabled={busy}>
            Back
          </Button>
          <Button type="submit" variant="primary" disabled={busy || !!taken}>
            {busy ? `Indexing ${count(found.files, "file")}…` : "Add project"}
          </Button>
        </Actions>
      </Form>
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
        <Form
          onSubmit={(e) => {
            e.preventDefault();
            run(async () => {
              await api("PUT", "/api/settings", s);
              onClose();
            });
          }}
        >
          <Field label="Agents at the same time">
            <Input
              type="number"
              min={1}
              max={16}
              value={s.maxParallel}
              onChange={(e) => setS({ ...s, maxParallel: Number(e.target.value) })}
            />
          </Field>
          <p className="muted small">Across all projects. Each agent works in its own worktree and spends its own tokens.</p>
          <Field label="Budget for 24 hours" optional="USD, 0 for none">
            <MoneyInput
              prefix="$"
              min={0}
              step={1}
              value={s.dailyBudgetUsd}
              onChange={(e) => setS({ ...s, dailyBudgetUsd: Math.max(0, Number(e.target.value) || 0) })}
            />
          </Field>
          <p className="muted small">
            Once agents spent this much in the last 24 hours, no new card starts until older spending rolls off. Running cards
            finish. Each card can also have its own cap: <code>max_cost_usd</code> in harn.toml.
          </p>
          <FormSep />
          <DiskSection s={s} setS={setS} />
          <FormSep />
          <Choice
            label="Isolation"
            value={s.isolation ?? "best-effort"}
            onChange={(isolation) => setS({ ...s, isolation })}
            options={[
              { value: "best-effort", label: "Best-effort", hint: "Run on the host when the sandbox or container cannot start." },
              { value: "required", label: "Required", hint: "A card fails unless it is isolated." },
            ]}
          />
          <p className="muted small">
            best-effort: run on the host when the sandbox or container cannot start. required: a card fails unless it is isolated.
          </p>
          <FormSep />
          <NotificationsToggle
            enabled={s.notificationsEnabled}
            onChange={(notificationsEnabled) => setS({ ...s, notificationsEnabled })}
          />
          <Choice
            label="Morning digest"
            value={s.digestEnabled ? "on" : "off"}
            onChange={(v) => setS({ ...s, digestEnabled: v === "on" })}
            options={[
              { value: "on", label: "On", hint: "A summary of the night, every morning." },
              { value: "off", label: "Off" },
            ]}
          />
          {s.digestEnabled && (
            <Field label="Digest time" optional="hour, local time">
              <Input
                type="number"
                min={0}
                max={23}
                value={s.digestHour}
                onChange={(e) => setS({ ...s, digestHour: Math.min(23, Math.max(0, Number(e.target.value) || 0)) })}
              />
            </Field>
          )}
          <FormSep />
          <Providers />
          <FormSep />
          <AgentCatalog />
          <FormSep />
          <ServerControls />
          <FormSep />
          <ThemeChoice />
          <FormSep />
          <NotificationChoice />
          {error && <FieldError>{error}</FieldError>}
          <Actions>
            <Button variant="ghost" onClick={onClose}>
              Cancel
            </Button>
            <Button type="submit" variant="primary" disabled={busy}>
              Save
            </Button>
          </Actions>
        </Form>
      )}
    </Modal>
  );
}

/** Free-space floor, and per project the space worktrees and build folders take, with a cleanup button. */
function DiskSection({ s, setS }: { s: Settings; setS: (s: Settings) => void }) {
  const { data: projects, reload } = usePoll<Project[]>("/api/projects", 15000);
  const [freed, setFreed] = useState<Record<string, string>>({});
  const [busy, setBusy] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const clean = async (id: string) => {
    setBusy(id);
    setError(null);
    try {
      const r = await api<{ freedBytes: number }>("POST", `/api/projects/${encodeURIComponent(id)}/cleanup`);
      setFreed((f) => ({ ...f, [id]: `Freed ${bytes(r.freedBytes ?? 0)}` }));
      reload();
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(null);
    }
  };
  return (
    <>
      <Field label="Keep at least N GB free" optional="0 for no limit">
        <MoneyInput
          unit="GB"
          min={0}
          value={s.minFreeGb ?? 0}
          onChange={(e) => setS({ ...s, minFreeGb: Math.max(0, Math.floor(Number(e.target.value) || 0)) })}
        />
      </Field>
      <p className="muted small">
        Below this, no new card starts until space is free. Idle cards lose their build folders and worktrees on their own
        ([cleanup] in harn.toml).
      </p>
      {(projects ?? []).map((p) => (
        <div key={p.id} className="agent-item">
          <code>{p.name}</code>
          <span className="muted small">
            worktrees {bytes(p.disk?.worktreesBytes ?? 0)} · build folders {bytes(p.disk?.buildDirsBytes ?? 0)}
          </span>
          <Button disabled={busy === p.id} onClick={() => clean(p.id)}>
            Clean up now
          </Button>
          {freed[p.id] && <span className="ok small">{freed[p.id]}</span>}
        </div>
      ))}
      {error && <FieldError>{error}</FieldError>}
    </>
  );
}

/** Provider keys: write-only. The server says whether a key is set and when, never the key. */
function Providers() {
  const [list, setList] = useState<ProviderStatus[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  const load = () =>
    api<ProviderStatus[]>("GET", "/api/providers")
      .then(setList)
      .catch((e) => setError((e as Error).message));
  useEffect(() => {
    load();
  }, []);
  return (
    <div className="field">
      <span className="field-label">Providers</span>
      <p className="muted small">API keys for the providers agents may call. A key is stored on the server and never shown again.</p>
      {error && <FieldError>{error}</FieldError>}
      {list?.map((p) => (
        <ProviderRow key={p.id} p={p} reload={load} />
      ))}
    </div>
  );
}

function ProviderRow({ p, reload }: { p: ProviderStatus; reload: () => Promise<unknown> }) {
  const [key, setKey] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [test, setTest] = useState<string | null>(null);
  const url = `/api/providers/${encodeURIComponent(p.id)}`;
  const act = async (f: () => Promise<void>) => {
    setBusy(true);
    setError(null);
    setTest(null);
    try {
      await f();
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(false);
    }
  };
  const save = () =>
    act(async () => {
      const value = key;
      setKey("");
      await api("PUT", url, { key: value });
      await reload();
    });
  return (
    <div className="provider">
      <div>
        <strong>{p.name}</strong>{" "}
        <Pill tone={p.set ? "ok" : "neutral"}>{p.set ? "set" : "not set"}</Pill>
        {p.set && p.setAt != null && <span className="muted small"> {ago(p.setAt)}</span>}
      </div>
      <Input
        type="password"
        autoComplete="off"
        placeholder={p.set ? "New key" : "Key"}
        aria-label={`${p.name} key`}
        value={key}
        onChange={(e) => setKey(e.target.value)}
      />
      <Actions>
        <Button disabled={busy || !key.trim()} onClick={save}>
          {p.set ? "Replace" : "Save"}
        </Button>
        {p.set && (
          <>
            <Button
              disabled={busy}
              onClick={() =>
                act(async () => {
                  const r = await api<{ ok?: boolean; error?: string | null }>("POST", `${url}/test`);
                  setTest(r.ok === false || r.error ? (r.error ?? "failed") : "ok");
                })
              }
            >
              Test
            </Button>
            <ConfirmButton
              label="Remove"
              question="Remove this key?"
              disabled={busy}
              onConfirm={() =>
                act(async () => {
                  await api("DELETE", url);
                  await reload();
                })
              }
            />
          </>
        )}
      </Actions>
      {test && <span className="muted small">{test}</span>}
      {error && <FieldError>{error}</FieldError>}
    </div>
  );
}

/** The agent CLIs this machine can run, with models and effort levels. */
function AgentCatalog() {
  const [agents, setAgents] = useState<CatalogEntry[] | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    api<{ agents: CatalogEntry[] }>("GET", "/api/agent-catalog").then((r) => setAgents(r.agents), (e) => setError(String(e)));
  }, []);
  const refresh = async () => {
    setBusy(true);
    setError(null);
    try {
      setAgents((await api<{ agents: CatalogEntry[] }>("POST", "/api/agent-catalog/refresh")).agents);
    } catch (e) {
      setError(String(e));
    } finally {
      setBusy(false);
    }
  };
  return (
    <div>
      <strong>Agents</strong>
      {agents?.map((a) => (
        <p key={a.command} className="muted small">
          <code>{a.command}</code>: {a.found ? "Found" : "Not found"}
          {a.version ? `, ${a.version}` : ""}. Logged in: {a.logged_in === null ? "Unknown" : a.logged_in ? "Yes" : "No"}. Models:{" "}
          {a.models.length ? a.models.join(", ") : "none"}. Effort: {a.effort ? a.effort.levels.join(", ") : "Not supported"}.
        </p>
      ))}
      {error && <FieldError>{error}</FieldError>}
      <Button type="button" variant="ghost" disabled={busy} onClick={refresh}>
        Refresh
      </Button>
    </div>
  );
}

/** Turning it on registers the service worker and subscribes this device; turning it off unsubscribes. */
function NotificationsToggle({ enabled, onChange }: { enabled: boolean; onChange: (v: boolean) => void }) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const toggle = async (next: boolean) => {
    setBusy(true);
    setError(null);
    try {
      if (next) await subscribeToPush();
      else await unsubscribeFromPush();
      onChange(next);
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className="field">
      <Choice
        label="Push notifications"
        value={enabled ? "on" : "off"}
        onChange={(v) => toggle(v === "on")}
        options={[
          { value: "on", label: "On", hint: "Asks the browser for permission and subscribes this device." },
          { value: "off", label: "Off" },
        ]}
      />
      {busy && <span className="field-hint">Working…</span>}
      {error && <FieldError>{error}</FieldError>}
    </div>
  );
}

/**
 * This server: pause the worker, check for and apply updates, restart.
 * An update builds and checks the latest commits, installs them only if every gate passes, then restarts once no agent is working.
 */
function ServerControls() {
  const { data: info, error: down, reload } = usePoll<ServerInfo>("/api/server", 2000);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [restarting, setRestarting] = useState(false);
  const step = info?.update.step;
  // Seen going down for a restart: reload the page once it answers again, for the new web app.
  useEffect(() => {
    if (step === "waiting" || step === "restarting") setRestarting(true);
    else if (restarting && !down && step === "idle") window.location.reload();
  }, [step, down, restarting]);
  const act = (url: string, body?: unknown) => async () => {
    setBusy(true);
    setError(null);
    try {
      await api("POST", url, body);
      reload();
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(false);
    }
  };
  if (!info) return null;
  const working = step !== "idle" && step !== "failed";
  const status = restarting && down ? "Restarting…" : info.update.message;
  return (
    <div className="field server">
      <span className="field-label">Server</span>
      <p className="small">
        {info.version && <code>{info.version}</code>}
        {info.dirty && <span className="muted"> · local edits</span>}
        {info.source ? (
          <span className="muted"> · updates from {info.source}</span>
        ) : (
          <span className="muted">
            No source checkout is known, so it cannot update itself. Run <code>harn service install</code> from one.
          </span>
        )}
      </p>
      <Actions start>
        <Button size="sm" disabled={busy} onClick={act(info.paused ? "/api/worker/run" : "/api/worker/pause")}>
          {info.paused ? "Run worker" : "Pause worker"}
        </Button>
        <Hint
          text={
            info.reviewOnly
              ? "Back to normal: every Ready card runs, Backlog is planned, standing goals fire."
              : "Only cards sent back from Review (or retried) run. New Ready cards wait; no planning, no standing goals."
          }
        >
          <Button size="sm" disabled={busy} onClick={act(info.reviewOnly ? "/api/worker/all" : "/api/worker/review-only")}>
            {info.reviewOnly ? "Run all cards" : "Review only"}
          </Button>
        </Hint>
        {info.source && (
          <>
            <Button size="sm" disabled={busy || working} onClick={act("/api/server/check")}>
              Check for updates
            </Button>
            <Hint text="Pulls, then builds and checks the new version, and only if it passes switches to it and restarts once no agent is working. A failure leaves the running version as it is.">
            <Button size="sm" disabled={busy || working} onClick={act("/api/server/update")}>
              Update and restart
            </Button>
            </Hint>
            <Button size="sm" variant="ghost" disabled={busy || working} onClick={act("/api/server/restart")}>
              Restart
            </Button>
          </>
        )}
      </Actions>
      {status && <p className="muted small">{status}</p>}
      {step === "failed" && info.update.log.length > 0 && <ErrorBlock boxed>{info.update.log.join("\n")}</ErrorBlock>}
      <Choice
        label="Finish mode"
        value={info.finishOverride}
        onChange={(v) => act("/api/worker/finish-mode", { on: v === "auto" ? null : v === "on" })()}
        options={[
          { value: "auto", label: "Auto", hint: "Kicks in on its own near the usage limit." },
          { value: "on", label: "Force on", hint: "Running cards finish, nothing new starts, regardless of usage." },
          { value: "off", label: "Force off", hint: "New cards keep starting even near the usage limit." },
        ]}
      />
      {error && <FieldError>{error}</FieldError>}
    </div>
  );
}

/** Agent picker: the base agent plus the project's implementing roles. */
/** P0 to P3, all in view. */
export function PriorityChoice({ value, onChange }: { value: Priority; onChange: (p: Priority) => void }) {
  return (
    <Choice
      label="Priority"
      value={String(value)}
      onChange={(v) => onChange(Number(v) as Priority)}
      options={PRIORITIES.map((p) => ({ value: String(p.value), label: `${p.label} ${p.name}`, hint: p.hint }))}
    />
  );
}

/** The epic a card belongs to. */
export function EpicPicker({
  epics,
  prefix,
  value,
  onChange,
}: {
  epics: Task[];
  prefix: string;
  value: string;
  onChange: (id: string) => void;
}) {
  return (
    <Field label="Epic" as="div">
      <Picker
        label="Epic"
        bare
        value={value}
        onChange={onChange}
        options={[{ value: "", label: "None" }, ...epics.map((e) => ({ value: e.id, label: `${cardRef(e, prefix)} ${e.title}` }))]}
      />
    </Field>
  );
}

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

/** Lets a card reaching Review raise a browser notification while this tab or the installed app is open. */
function NotificationChoice() {
  const supported = typeof Notification !== "undefined";
  const [permission, setPermission] = useState(supported ? Notification.permission : "denied");
  return (
    <div className="field">
      <span className="field-label">Notifications</span>
      <p className="muted small">
        Notify when a card reaches Review, while this tab or the installed app is open in the background.
      </p>
      <Actions start>
        <Button
          size="sm"
          disabled={!supported || permission !== "default"}
          onClick={async () => setPermission(await Notification.requestPermission())}
        >
          {!supported
            ? "Not supported"
            : permission === "granted"
              ? "Allowed"
              : permission === "denied"
                ? "Blocked"
                : "Allow notifications"}
        </Button>
      </Actions>
    </div>
  );
}
