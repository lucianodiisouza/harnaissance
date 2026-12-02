import { useEffect, useState } from "react";
import { api, setProjectGroup, useAgents, type Group } from "./api";
import { Actions, Button, Card, Choice, CodeBlock, ConfirmButton, Field, FieldError, Input, MoneyInput, Picker, Textarea } from "./ui";
import "./Config.css";

export function ConfigPage({
  project,
  groupId,
  onRemoved,
  onChanged,
}: {
  project: string;
  /** The group this project is in, if any. */
  groupId: string | null;
  onRemoved: () => void;
  /** Called after the project's group membership changes. */
  onChanged: () => void;
}) {
  const url = `/api/projects/${encodeURIComponent(project)}/config`;
  const [text, setText] = useState<string | null>(null);
  const [saved, setSaved] = useState("");
  const [status, setStatus] = useState<{ ok: boolean; msg: string } | null>(null);
  const agents = useAgents(project);
  const [version, setVersion] = useState(0);
  useEffect(() => {
    api<{ text: string }>("GET", url).then((r) => {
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

  return (
    <div className="config">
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
      <GroupCard project={project} groupId={groupId} onChanged={onChanged} />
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

/** Join or leave a [`Group`], from the project's own settings. */
function GroupCard({ project, groupId, onChanged }: { project: string; groupId: string | null; onChanged: () => void }) {
  const [groups, setGroups] = useState<Group[] | null>(null);
  const [error, setError] = useState<string | null>(null);
  useEffect(() => {
    api<Group[]>("GET", "/api/groups").then(setGroups, () => setGroups([]));
  }, []);
  const current = groups?.find((g) => g.id === groupId);
  const set = async (id: string) => {
    setError(null);
    try {
      await setProjectGroup(project, id || null);
      onChanged();
    } catch (e) {
      setError((e as Error).message);
    }
  };
  return (
    <Card>
      <h2>
        Group <span className="muted">bundles this project with others added as the same product</span>
      </h2>
      {groups && groups.length > 0 ? (
        <Field label="Group" as="div">
          <Picker
            label="Group"
            bare
            value={groupId ?? ""}
            onChange={set}
            options={[{ value: "", label: "None" }, ...groups.map((g) => ({ value: g.id, label: g.name }))]}
          />
        </Field>
      ) : (
        <p className="muted small">
          No groups yet. Add a non-git folder of repos as one from the project picker's "Add as group".
        </p>
      )}
      {current && (
        <p className="muted small">
          In <code>{current.root}</code>.
        </p>
      )}
      {error && <FieldError>{error}</FieldError>}
    </Card>
  );
}

type Knobs = {
  queue: boolean;
  plan: boolean;
  land: "review" | "merge";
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
          onChange={(v) => set({ land: v, review: v === "merge" ? true : k.review })}
          options={[
            { value: "review", label: "Wait in Review", hint: "A person merges or sends it back." },
            {
              value: "merge",
              label: "Merge when approved",
              hint: "Merges into the branch checked out in the repo once the reviewer approves. Needs the reviewer.",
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
            placeholder="e.g. &quot;Keep the eval suite's cost going down&quot;"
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
