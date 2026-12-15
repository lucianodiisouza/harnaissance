import { useState } from "react";
import { api, usePoll, type MemoryEntry, type MemoryList } from "./api";
import { ago } from "./format";
import "./Memory.css";
import { Actions, Button, Card, ConfirmButton, EmptyState, FieldError, List, Pill, Textarea } from "./ui";

/** What a project has learned: edit, pin, delete or promote each entry. */
export function Memory({ project }: { project: string }) {
  const base = `/api/projects/${encodeURIComponent(project)}/memory`;
  const { data, error, reload } = usePoll<MemoryList>(base, 15000);
  const [failure, setFailure] = useState<string | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  const [editing, setEditing] = useState<string | null>(null);

  if (!data) return <p className="muted">{error ?? "Loading…"}</p>;

  const run = async (fn: () => Promise<unknown>, done?: string) => {
    try {
      await fn();
      setFailure(null);
      setNotice(done ?? null);
      reload();
      return true;
    } catch (e) {
      setFailure((e as Error).message);
      return false;
    }
  };
  const item = (id: string) => `${base}/${encodeURIComponent(id)}`;

  if (data.entries.length === 0) {
    return (
      <EmptyState title="Nothing learned yet">
        <p className="muted small">Lessons appear here after cards land: conventions, failures and commands the agents should remember.</p>
      </EmptyState>
    );
  }

  return (
    <Card>
      <h2>
        Memory <span className="muted">what this project has learned</span>
      </h2>
      {failure && <FieldError>{failure}</FieldError>}
      {notice && <p className="ok small">{notice}</p>}
      <List variant="divided">
        {data.entries.map((e) => (
          <EntryItem
            key={e.id}
            e={e}
            project={project}
            editing={editing === e.id}
            onEdit={() => setEditing(e.id)}
            onCancel={() => setEditing(null)}
            onSave={async (text) => {
              if (await run(() => api("PATCH", item(e.id), { text }))) setEditing(null);
            }}
            onPin={() => run(() => api("PATCH", item(e.id), { pinned: !e.pinned }))}
            onDelete={() => run(() => api("DELETE", item(e.id)))}
            onPromote={() =>
              run(
                () => api("POST", `${item(e.id)}/promote`),
                "Moved into AGENTS.md. The file is changed but not committed.",
              )
            }
          />
        ))}
      </List>
    </Card>
  );
}

function EntryItem({
  e,
  project,
  editing,
  onEdit,
  onCancel,
  onSave,
  onPin,
  onDelete,
  onPromote,
}: {
  e: MemoryEntry;
  project: string;
  editing: boolean;
  onEdit: () => void;
  onCancel: () => void;
  onSave: (text: string) => void;
  onPin: () => void;
  onDelete: () => void;
  onPromote: () => void;
}) {
  const [text, setText] = useState(e.text);
  return (
    <li className="memory-entry">
      <div className="memory-head">
        <Pill tone={e.kind === "failure" ? "bad" : e.kind === "command" ? "info" : "neutral"}>{e.kind}</Pill>
        {e.pinned && <Pill tone="accent">pinned</Pill>}
        {e.card && (
          <a className="small" href={`#/p/${encodeURIComponent(project)}/t/${encodeURIComponent(e.card)}`}>
            from card {e.card}
          </a>
        )}
        <span className="muted small">
          {e.hits > 0 ? `used ${e.hits}×` : ""}
          {e.created ? `${e.hits > 0 ? " · " : ""}${ago(e.created)}` : ""}
        </span>
      </div>
      {editing ? (
        <>
          <Textarea rows={3} value={text} onChange={(x) => setText(x.target.value)} />
          <Actions start>
            <Button variant="primary" disabled={!text.trim() || text === e.text} onClick={() => onSave(text)}>
              Save
            </Button>
            <Button
              variant="ghost"
              onClick={() => {
                setText(e.text);
                onCancel();
              }}
            >
              Cancel
            </Button>
          </Actions>
        </>
      ) : (
        <>
          <p className="memory-text">{e.text}</p>
          <Actions start>
            <Button
              variant="ghost"
              onClick={() => {
                setText(e.text);
                onEdit();
              }}
            >
              Edit
            </Button>
            <Button variant="ghost" onClick={onPin}>
              {e.pinned ? "Unpin" : "Pin"}
            </Button>
            <ConfirmButton
              label="Promote to AGENTS.md"
              question="This changes AGENTS.md but does not commit it."
              onConfirm={onPromote}
            />
            <ConfirmButton label="Delete" question="Delete this entry?" onConfirm={onDelete} />
          </Actions>
        </>
      )}
    </li>
  );
}
