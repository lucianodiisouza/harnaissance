import { api, usePoll, type InboxRow } from "./api";
import { Card, ConfirmButton, Empty, Pill } from "./ui";
import { go } from "./App";

export function Inbox() {
  const { data, error, reload } = usePoll<InboxRow[]>("/api/inbox", 5000);
  if (!data) return <p className="muted">{error ?? "Loading…"}</p>;
  if (data.length === 0)
    return <Empty card>No open harn PRs right now. Cards with a pull request show up here once they're in Review.</Empty>;

  const merge = async (row: InboxRow) => {
    await api("POST", `/api/inbox/${encodeURIComponent(row.taskId)}/merge`);
    reload();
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
              <ConfirmButton label="Approve & merge" question={`Merge "${row.title}"?`} onConfirm={() => merge(row)} />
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
        </Card>
      ))}
    </>
  );
}
