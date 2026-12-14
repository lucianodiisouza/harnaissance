import { useState } from "react";
import { api, usePoll, type InboxRow } from "./api";
import { Card, ConfirmButton, Empty, FieldError, Pill } from "./ui";
import { go } from "./App";

export function Inbox() {
  const { data, error, reload } = usePoll<InboxRow[]>("/api/inbox", 5000);
  const [busy, setBusy] = useState<string | null>(null);
  const [errors, setErrors] = useState<Record<string, string>>({});
  if (!data) return <p className="muted">{error ?? "Loading…"}</p>;
  if (data.length === 0)
    return <Empty card>No open harn PRs right now. Cards with a pull request show up here once they're in Review.</Empty>;

  const merge = async (row: InboxRow) => {
    setBusy(row.taskId);
    setErrors((e) => ({ ...e, [row.taskId]: "" }));
    try {
      await api("POST", `/api/inbox/${encodeURIComponent(row.taskId)}/merge`);
      reload();
    } catch (e) {
      setErrors((prev) => ({ ...prev, [row.taskId]: (e as Error).message }));
    } finally {
      setBusy(null);
    }
  };

  return (
    <>
      {data.map((row) => (
        <Card key={row.taskId} className={row.checksOk ? "inbox-row ok" : "inbox-row"}>
          <h2>
            <a href={row.url} target="_blank" rel="noreferrer">
              {row.title}
            </a>
            <span className="muted">
              <a href={`#/p/${encodeURIComponent(row.project)}`} onClick={(e) => { e.preventDefault(); go(`#/p/${encodeURIComponent(row.project)}`); }}>
                {row.projectName}
              </a>
            </span>
            <span className="spacer" />
            {row.checksOk ? (
              <ConfirmButton
                label="Approve & merge"
                question={`Merge "${row.title}"?`}
                onConfirm={() => merge(row)}
                disabled={busy === row.taskId}
              />
            ) : (
              <Pill tone="bad">checks failing</Pill>
            )}
          </h2>
          <div className="inbox-checks">
            {row.checks.map((c) => (
              <Pill key={c.name} tone={c.status === "pass" ? "ok" : c.status === "pending" ? "warn" : "bad"} compact>
                {c.name}: {c.status}
              </Pill>
            ))}
          </div>
          {errors[row.taskId] && <FieldError>{errors[row.taskId]}</FieldError>}
        </Card>
      ))}
    </>
  );
}
