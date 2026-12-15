import { useEffect, useState } from "react";
import { api, useAgents, usePoll, type ApproverStatus, type SecretInfo, type SecretsList } from "./api";
import { ago } from "./format";
import { useDeploy } from "./Deploy";
import { Actions, Button, Card, Choice, CodeBlock, ConfirmButton, Field, FieldError, Hint, Input, MoneyInput, Pill, Textarea } from "./ui";
import "./Config.css";

const VERDICT_TONE: Record<string, "ok" | "bad" | "warn"> = {
  approved: "ok",
  refused_scores: "bad",
  denied_list: "bad",
  error: "warn",
};

function ApproverCard({ project }: { project: string }) {
  const { data: a } = usePoll<ApproverStatus>(`/api/projects/${encodeURIComponent(project)}/approver`, 15000);
  if (!a) return null;
  const key = a.keySource === "env" ? "key found in the environment" : a.keySource === "file" ? "key found in harn's home" : "key missing";
  return (
    <Card>
      <h2>
        Approver <span className="muted">judges tool calls no allow rule covers</span>
      </h2>
      <p className="small">
        <Pill tone={a.on ? "ok" : "neutral"}>{a.on ? "on" : "off"}</Pill> threshold {a.threshold} ·{" "}
        <span className={a.keyPresent ? "ok" : "bad"}>{key}</span>
        {a.profiles.length > 0 && <span className="muted"> · overridden by {a.profiles.join(", ")}</span>}
      </p>
      {a.on && !a.keyPresent && (
        <p className="bad small">
          No OpenRouter key: every call the approver judges will be refused. Set OPENROUTER_API_KEY or store the key in Settings.
        </p>
      )}
      {!a.on && (
        <>
          <p className="muted small">Turn it on in harn.toml:</p>
          <CodeBlock>{`[agent]
approver = "jev"`}</CodeBlock>
        </>
      )}
      {a.recent.length > 0 && (
        <div className="agent-list">
          {a.recent.map((d, i) => (
            <div key={i} className="agent-item">
              <Hint text={d.reason || undefined}>
                <Pill tone={VERDICT_TONE[d.verdict] ?? "neutral"}>{d.verdict}</Pill>
              </Hint>
              <code>{d.command}</code>
              <span className="muted small">
                {Object.entries(d.scores ?? {})
                  .map(([k, v]) => `${k} ${v}`)
                  .join(" · ")}
                {d.at ? ` · ${new Date(d.at).toLocaleString()}` : ""}
              </span>
            </div>
          ))}
        </div>
      )}
    </Card>
  );
}

/** Environments and their secrets: names and ages only, values are write-only. */
function EnvironmentsCard({ project }: { project: string }) {
  const base = `/api/projects/${encodeURIComponent(project)}/secrets`;
  const { data, reload } = usePoll<SecretsList>(base, 15000);
  const [extra, setExtra] = useState<string[]>([]);
  const [newEnv, setNewEnv] = useState("");
  const [error, setError] = useState<string | null>(null);
  if (!data) return null;
  const names = [...data.environments.map((e) => e.name), ...extra.filter((n) => !data.environments.some((e) => e.name === n))];
  const run = async (fn: () => Promise<unknown>) => {
    try {
      await fn();
      setError(null);
      reload();
    } catch (e) {
      setError((e as Error).message);
    }
  };
  return (
    <Card>
      <h2>
        Environments <span className="muted">secrets for deploy and verify</span>
      </h2>
      <p className="muted small">
        Secrets are stored outside the repo, in harn's home, and only deploy and verify receive them. A stored value is never
        shown again: enter a new one to replace it.
      </p>
      {names.length === 0 && <p className="muted small">No environments yet.</p>}
      {names.map((name) => (
        <EnvironmentBlock
          key={name}
          base={base}
          name={name}
          secrets={data.environments.find((e) => e.name === name)?.secrets ?? []}
          run={run}
          onDropped={() => setExtra((x) => x.filter((n) => n !== name))}
        />
      ))}
      <Actions start>
        <Input
          value={newEnv}
          placeholder="new environment, e.g. staging"
          onChange={(e) => setNewEnv(e.target.value)}
        />
        <Button
          disabled={!newEnv.trim()}
          onClick={() => {
            const n = newEnv.trim();
            if (!names.includes(n)) setExtra([...extra, n]);
            setNewEnv("");
          }}
        >
          Add environment
        </Button>
      </Actions>
      {error && <FieldError>{error}</FieldError>}
    </Card>
  );
}

type TrackerStatus = {
  configured: boolean;
  kind?: string;
  team?: string;
  project?: string | null;
  label?: string | null;
  done?: boolean;
  keyStored?: boolean;
};

/** The [tracker] section as read-only facts, the key as a write-only field, and the import button. */
function TrackerCard({ project }: { project: string }) {
  const url = `/api/projects/${encodeURIComponent(project)}/tracker`;
  const [t, setT] = useState<TrackerStatus | null>(null);
  const [key, setKey] = useState("");
  const [msg, setMsg] = useState<{ ok: boolean; text: string } | null>(null);
  const [busy, setBusy] = useState(false);
  const load = () => api<TrackerStatus>("GET", url).then(setT, () => setT(null));
  useEffect(() => {
    load();
  }, [url]);
  if (!t || !t.configured) return null;

  const saveKey = async () => {
    setBusy(true);
    try {
      await api("PUT", `${url}/key`, { key });
      setKey("");
      setMsg({ ok: true, text: "Key saved." });
      load();
    } catch (e) {
      setMsg({ ok: false, text: (e as Error).message });
    } finally {
      setBusy(false);
    }
  };
  const doImport = async () => {
    setBusy(true);
    try {
      const r = await api<{ imported: number; skipped: number }>("POST", `${url}/import`);
      setMsg({ ok: true, text: `Imported ${r.imported}, skipped ${r.skipped}` });
    } catch (e) {
      setMsg({ ok: false, text: (e as Error).message });
    } finally {
      setBusy(false);
    }
  };

  return (
    <Card>
      <h2>
        Tracker <span className="muted">[tracker] in harn.toml</span>
      </h2>
      <p className="small">
        {t.kind} · team {t.team}
        {t.project ? ` · project ${t.project}` : ""}
        {t.label ? ` · label ${t.label}` : ""} · {t.done ? "moves issues to done when a card lands" : "leaves issues open"}{" "}
        <Pill tone={t.keyStored ? "ok" : "warn"}>{t.keyStored ? "Key stored" : "No key"}</Pill>
      </p>
      <Field label="API key" optional="never shown again">
        <Input
          type="password"
          autoComplete="off"
          value={key}
          placeholder={t.keyStored ? "Enter a new key to replace it" : "Linear API key"}
          onChange={(e) => setKey(e.target.value)}
        />
      </Field>
      <Actions start>
        <Button variant="primary" disabled={busy || !key.trim()} onClick={saveKey}>
          {t.keyStored ? "Replace key" : "Save key"}
        </Button>
        <Button disabled={busy || !t.keyStored} onClick={doImport}>
          Import issues
        </Button>
        {msg && (msg.ok ? <span className="ok small">{msg.text}</span> : <FieldError as="span">{msg.text}</FieldError>)}
      </Actions>
    </Card>
  );
}

function EnvironmentBlock({
  base,
  name,
  secrets,
  run,
  onDropped,
}: {
  base: string;
  name: string;
  secrets: SecretInfo[];
  run: (fn: () => Promise<unknown>) => Promise<void>;
  onDropped: () => void;
}) {
  const [secret, setSecret] = useState("");
  const [value, setValue] = useState("");
  const url = `${base}/${encodeURIComponent(name)}`;
  const save = (n: string) =>
    run(async () => {
      await api("PUT", `${url}/${encodeURIComponent(n)}`, { value });
      setSecret("");
      setValue("");
    });
  return (
    <div className="agent-list">
      <p>
        <code>{name}</code>
      </p>
      {secrets.map((s) => (
        <div key={s.name} className="agent-item">
          <code>{s.name}</code>
          <span className="muted small">set {ago(s.setAt)}</span>
          <Button variant="ghost" disabled={!value} onClick={() => save(s.name)}>
            Replace with the value below
          </Button>
          <ConfirmButton
            label="Remove"
            question={`Remove ${s.name}?`}
            onConfirm={() => run(() => api("DELETE", `${url}/${encodeURIComponent(s.name)}`))}
          />
        </div>
      ))}
      <Actions start>
        <Input value={secret} placeholder="NAME" onChange={(e) => setSecret(e.target.value.toUpperCase())} />
        <Input
          type="password"
          autoComplete="new-password"
          value={value}
          placeholder="value"
          onChange={(e) => setValue(e.target.value)}
        />
        <Button variant="primary" disabled={!secret || !value} onClick={() => save(secret)}>
          Set secret
        </Button>
        <ConfirmButton
          label="Remove environment"
          question={`Remove ${name} and its secrets?`}
          onConfirm={() =>
            run(async () => {
              if (secrets.length > 0) await api("DELETE", url);
              onDropped();
            })
          }
        />
      </Actions>
    </div>
  );
}

export function ConfigPage({ project, onRemoved }: { project: string; onRemoved: () => void }) {
  const url = `/api/projects/${encodeURIComponent(project)}/config`;
  const [text, setText] = useState<string | null>(null);
  const [proposed, setProposed] = useState<{ checks: string[]; fixes: string[] } | null>(null);
  const [saved, setSaved] = useState("");
  const [status, setStatus] = useState<{ ok: boolean; msg: string } | null>(null);
  const agents = useAgents(project);
  const { deploy } = useDeploy(project, 15000);
  const [version, setVersion] = useState(0);
  useEffect(() => {
    api<{ text: string; proposedChecks?: { checks: string[]; fixes: string[] } | null }>("GET", url).then((r) => {
      setProposed(r.proposedChecks ?? null);
      setText(r.text);
      setSaved(r.text);
    });
  }, [url, version]);
  if (text === null) return <p className="muted">Loading…</p>;
  const dirty = text !== saved;

  const save = async () => {
    try {
      await api("PUT", url, { text });
      setSaved(text);
      setStatus({ ok: true, msg: "Saved. The next run uses it." });
      setVersion((v) => v + 1);
    } catch (e) {
      setStatus({ ok: false, msg: (e as Error).message });
    }
  };

  const accept = async () => {
    try {
      await api("POST", `${url}/accept`);
      setStatus({ ok: true, msg: "Checks added to harn.toml." });
      setVersion((v) => v + 1);
    } catch (e) {
      setStatus({ ok: false, msg: (e as Error).message });
    }
  };

  return (
    <div className="config">
      {proposed && (
        <Card>
          <h2>
            Proposed checks <span className="muted">this project has none, so autopilot will not merge</span>
          </h2>
          <CodeBlock>{[...proposed.checks, ...proposed.fixes.map((f) => `${f}   # fix`)].join("\n")}</CodeBlock>
          <Actions start>
            <Button variant="primary" disabled={dirty} onClick={accept}>
              Accept
            </Button>
            {dirty && <span className="muted small">Save or revert the harn.toml edits below first.</span>}
          </Actions>
        </Card>
      )}
      <KnobsForm key={version} project={project} tomlDirty={dirty} onSaved={() => setVersion((v) => v + 1)} />
      <Card>
        <h2>
          harn.toml <span className="muted">in the repository root, versioned with the project</span>
        </h2>
        <p className="muted small">
          <code>checks</code> must all pass before a task reaches Review. <code>fixes</code> run before them (formatters).{" "}
          <code>max_attempts</code> is how many times the agent gets the errors back. <code>[agent]</code> sets the command,
          model and allowed tools.
        </p>
        <Textarea
          code
          spellCheck={false}
          rows={Math.max(14, text.split("\n").length + 2)}
          value={text}
          placeholder={'checks = ["cargo test"]\nmax_attempts = 3\n\n[agent]\nmodel = "sonnet"'}
          onChange={(e) => {
            setText(e.target.value);
            setStatus(null);
          }}
        />
        <Actions start>
          <Button variant="primary" disabled={!dirty} onClick={save}>
            Save
          </Button>
          {dirty && (
            <Button variant="ghost" onClick={() => setText(saved)}>
              Revert
            </Button>
          )}
          {status && (status.ok ? <span className="ok small">{status.msg}</span> : <FieldError as="span">{status.msg}</FieldError>)}
        </Actions>
      </Card>
      <Card>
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
        <CodeBlock>{`[agents.web]
description = "Frontend: React, the design tokens"
prompt = "Use the tokens in web/src/styles.css; no new colors."
skills = ["docs/web.md"]          # files added to its context
checks = ["cd web && npx tsc --noEmit"]
model = "sonnet"

[review]
enabled = true                    # the reviewer reads the diff after the checks
max_rounds = 1`}</CodeBlock>
      </Card>
      <ApproverCard project={project} />
      <EnvironmentsCard project={project} />
      <TrackerCard project={project} />
      <Card>
        <h2>
          Deploy <span className="muted">[deploy] in harn.toml</span>
        </h2>
        <p className="muted small">
          {deploy?.configured ? (
            <>
              A deploy command is set and runs <b>{deploy.when === "auto" ? "automatically after each push" : "from the Deploy button on the Overview"}</b>
              {deploy.held && ", and is held after a failure (Retry or Clear on the Overview)"}. Edit the section in harn.toml above.
            </>
          ) : (
            <>
              No <code>[deploy]</code> command, so merged code is not deployed by harn. Add one to deploy after a push:
            </>
          )}
        </p>
        {!deploy?.configured && (
          <CodeBlock>{`[deploy]
command = "fly deploy"            # run in the repo root
when = "manual"                   # "auto": after each push; "manual": the Deploy button
timeout_minutes = 10
health_url = "https://app.example.com/health"   # optional, polled until 2xx
rollback = "fly releases rollback"              # optional, run if the deploy fails`}</CodeBlock>
        )}
      </Card>
      <Card>
        <h2>Remove project</h2>
        <p className="muted small">harn forgets this project. The repository and its .harn/ folder stay where they are.</p>
        <Actions start>
          <ConfirmButton
            label="Remove project"
            question="harn forgets it; the repo stays."
            onConfirm={async () => {
              await api("DELETE", `/api/projects/${encodeURIComponent(project)}`);
              onRemoved();
            }}
          />
        </Actions>
      </Card>
    </div>
  );
}

type Knobs = {
  queue: boolean;
  plan: boolean;
  land: "review" | "merge" | "pr";
  push: "auto" | "manual" | "off";
  review: boolean;
  maxCostUsd: number;
  timeoutMinutes: number;
  idleMinutes: number;
  /** Shown before card numbers: "HARN" makes HARN-12. Empty shows #12. */
  prefix: string;
  /** A standing goal the chat pursues on its own; empty for none. */
  goal: string;
  /** How often the goal fires, in minutes. 0 means off. */
  goalEveryMinutes: number;
  /** Whether the chat asks questions before building. */
  ask: "auto" | "always" | "never";
};

/** Autopilot and limits as a form; it writes the same keys into harn.toml. */
function KnobsForm({ project, tomlDirty, onSaved }: { project: string; tomlDirty: boolean; onSaved: () => void }) {
  const url = `/api/projects/${encodeURIComponent(project)}/knobs`;
  const [k, setK] = useState<Knobs | null>(null);
  const [saved, setSaved] = useState<Knobs | null>(null);
  const [error, setError] = useState<string | null>(null);
  const [busy, setBusy] = useState(false);
  useEffect(() => {
    api<Knobs>("GET", url).then(
      (r) => {
        setK(r);
        setSaved(r);
      },
      (e) => setError(e.message),
    );
  }, [url]);
  if (!k || !saved) return error ? <FieldError>{error}</FieldError> : null;
  const dirty = JSON.stringify(k) !== JSON.stringify(saved);
  const set = (patch: Partial<Knobs>) => {
    setError(null);
    setK({ ...k, ...patch });
  };
  const save = async () => {
    setBusy(true);
    try {
      const r = await api<Knobs>("PUT", url, k);
      setSaved(r);
      onSaved();
    } catch (e) {
      setError((e as Error).message);
    } finally {
      setBusy(false);
    }
  };
  const num = (v: string) => Math.max(0, Math.floor(Number(v) || 0));

  return (
    <Card className="knobs">
      <h2>
        Autopilot and limits <span className="muted">saved into harn.toml</span>
      </h2>
      <div className="knob-grid">
        <Choice
          label="New cards from the planner"
          value={k.queue ? "on" : "off"}
          onChange={(v) => set({ queue: v === "on", plan: v === "off" ? false : k.plan })}
          options={[
            { value: "off", label: "Stay in Backlog", hint: "You read the spec and queue it." },
            { value: "on", label: "Go to Ready", hint: "Planned cards, and the ones split off, start on their own." },
          ]}
        />
        <Choice
          label="Backlog cards"
          value={k.plan ? "on" : "off"}
          onChange={(v) => set({ plan: v === "on", queue: v === "on" ? true : k.queue })}
          options={[
            { value: "off", label: "Wait for you", hint: "A card is planned when you write to it." },
            {
              value: "on",
              label: "Planned as needed",
              hint: "When Ready runs dry, the planner takes the top Backlog card, one at a time. Planned cards go to Ready.",
            },
          ]}
        />
        <Choice
          label="When a card passes"
          value={k.land}
          onChange={(v) => set({ land: v, review: v === "merge" || v === "pr" ? true : k.review })}
          options={[
            { value: "review", label: "Wait in Review", hint: "A person merges or sends it back." },
            {
              value: "merge",
              label: "Merge when approved",
              hint: "Merges into the branch checked out in the repo once the reviewer approves. Needs the reviewer.",
            },
            {
              value: "pr",
              label: "Open a pull request",
              hint: "Pushes the branch and opens a GitHub pull request once the reviewer approves. Needs the reviewer and the gh CLI.",
            },
          ]}
        />
        <Choice
          label="After a merge"
          value={k.push ?? "manual"}
          onChange={(v) => set({ push: v })}
          options={[
            {
              value: "auto",
              label: "Push to origin",
              hint: "Pushes the branch after every merge. Never forced: if origin moved, its commits are merged and checked first.",
            },
            { value: "manual", label: "Wait for Push", hint: "The board shows the commits not pushed and a Push button." },
            { value: "off", label: "Never", hint: "Nothing about the remote on the board." },
          ]}
        />
        <Choice
          label="Reviewer"
          value={k.review ? "on" : "off"}
          onChange={(v) => set({ review: v === "on", land: v === "off" ? "review" : k.land })}
          options={[
            { value: "on", label: "On", hint: "Reads the diff after the checks pass and approves or sends it back." },
            { value: "off", label: "Off", hint: "Cards go to Review as soon as the checks pass." },
          ]}
        />
        <Choice
          label="Ask before building"
          value={k.ask ?? "auto"}
          onChange={(v) => set({ ask: v })}
          options={[
            { value: "auto", label: "Auto", hint: "Asks only when open decisions would change the plan." },
            { value: "always", label: "Always", hint: "Always asks questions before building." },
            { value: "never", label: "Never", hint: "Never asks; goes straight to the plan." },
          ]}
        />
      </div>
      <div className="knob-row">
        <Field label="Cost cap per card" optional="0 for none">
          <MoneyInput prefix="$" min={0} step={0.5} value={k.maxCostUsd} onChange={(e) => set({ maxCostUsd: Math.max(0, Number(e.target.value) || 0) })} />
        </Field>
        <Field label="Stop a call after" optional="0 for never">
          <MoneyInput unit="min" min={0} value={k.timeoutMinutes} onChange={(e) => set({ timeoutMinutes: num(e.target.value) })} />
        </Field>
        <Field label="Stuck after silence" optional="0 for never">
          <MoneyInput unit="min" min={0} value={k.idleMinutes} onChange={(e) => set({ idleMinutes: num(e.target.value) })} />
        </Field>
        <Field label="Card prefix" optional={`${k.prefix || "#"}${k.prefix ? "-" : ""}12`}>
          <Input
            value={k.prefix}
            maxLength={10}
            placeholder="none"
            onChange={(e) => set({ prefix: e.target.value.toUpperCase().replace(/[^A-Z0-9]/g, "") })}
          />
        </Field>
      </div>
      <div className="knob-row">
        <Field label="Standing goal" optional="none">
          <Textarea
            rows={2}
            placeholder={`e.g. "Keep the eval suite's cost going down"`}
            value={k.goal}
            onChange={(e) => set({ goal: e.target.value })}
          />
        </Field>
        <Field label="Goal runs every" optional="0 for off">
          <MoneyInput unit="min" min={0} value={k.goalEveryMinutes} onChange={(e) => set({ goalEveryMinutes: num(e.target.value) })} />
        </Field>
      </div>
      <p className="muted small">
        The cap counts every attempt and review of a card, earlier runs included. The budget for all projects together is in
        Settings.
      </p>
      {error && <FieldError>{error}</FieldError>}
      <Actions start>
        <Button variant="primary" disabled={!dirty || busy || tomlDirty} onClick={save}>
          Save
        </Button>
        {dirty && (
          <Button variant="ghost" onClick={() => setK(saved)}>
            Revert
          </Button>
        )}
        {tomlDirty && <span className="muted small">Save or revert the harn.toml edits below first.</span>}
      </Actions>
    </Card>
  );
}
