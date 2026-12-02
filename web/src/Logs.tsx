import { useMemo, useState } from "react";
import {
  api,
  usePoll,
  type ErrorGroup,
  type ErrorLog,
  type Project,
} from "./api";
import {
  Button,
  Card,
  Choice,
  ChoicePill,
  ConfirmButton,
  Empty,
  ErrorBlock,
  FieldError,
  Input,
  Pill,
} from "./ui";
import "./Logs.css";

const ago = (ts: number) => {
  const s = Math.max(0, Math.round((Date.now() - ts) / 1000));
  if (s < 60) return `${s}s ago`;
  if (s < 3600) return `${Math.round(s / 60)}m ago`;
  if (s < 86400) return `${Math.round(s / 3600)}h ago`;
  return `${Math.round(s / 86400)}d ago`;
};
const when = (ts: number) => new Date(ts).toLocaleString();

/**
 * harn's own errors, grouped, with the card each one became, and the
 * server's last lines. New groups are filed as cards on harn's own board on
 * their own; this page is where you read, mute, refile or clear them.
 */
export function Logs({
  open,
  projects,
}: {
  open?: string;
  projects: Project[];
}) {
  const { data, error, reload } = usePoll<ErrorLog>("/api/errors", 3000);
  const [tab, setTab] = useState<"errors" | "server">("errors");
  const [source, setSource] = useState("all");
  const [q, setQ] = useState("");
  const [fail, setFail] = useState<string | null>(null);

  const groups = data?.groups ?? [];
  const sources = useMemo(
    () => ["all", ...new Set(groups.map((g) => g.source))],
    [groups],
  );
  const shown = groups.filter(
    (g) =>
      (source === "all" || g.source === source) &&
      (!q ||
        `${g.message}\n${g.detail}`.toLowerCase().includes(q.toLowerCase())),
  );

  const act = async (method: string, url: string, body?: unknown) => {
    setFail(null);
    try {
      await api(method, url, body);
      reload();
    } catch (e) {
      setFail((e as Error).message);
    }
  };

  if (!data) return <p className="muted">{error ?? "Loading…"}</p>;
  const target = projects.find((p) => p.id === data.project);

  return (
    <>
      <Card className="logs-settings">
        <Choice
          label="New errors"
          value={data.settings.column}
          onChange={(column) =>
            act("PUT", "/api/errors/settings", { ...data.settings, column })
          }
          options={[
            {
              value: "backlog",
              label: "Card in Backlog",
              hint: "Each new error becomes a card; you or the planner queue it.",
            },
            {
              value: "ready",
              label: "Card in Ready",
              hint: "Each new error becomes a card that starts on its own.",
            },
            {
              value: "off",
              label: "Only log",
              hint: "Errors are logged here; file cards by hand.",
            },
          ]}
        />
        <div className="field">
          <span className="field-label">Filed in</span>
          <div className="choice">
            {projects.map((p) => (
              <ChoicePill
                key={p.id}
                on={p.id === data.project}
                onClick={() =>
                  act("PUT", "/api/errors/settings", {
                    ...data.settings,
                    project: p.id,
                  })
                }
              >
                {p.name}
              </ChoicePill>
            ))}
            {data.settings.project && (
              <ChoicePill
                onClick={() =>
                  act("PUT", "/api/errors/settings", {
                    ...data.settings,
                    project: null,
                  })
                }
              >
                Auto
              </ChoicePill>
            )}
          </div>
          <span className="field-hint">
            {target
              ? `Cards go to ${target.name}'s board.`
              : "No project: register the checkout harn runs from as a project, or pick one."}
            {!data.settings.project &&
              " Auto is the project at the checkout harn runs from."}
          </span>
        </div>
      </Card>

      <div className="logs-bar">
        <div className="choice">
          <ChoicePill on={tab === "errors"} onClick={() => setTab("errors")}>
            Errors · {groups.length}
          </ChoicePill>
          <ChoicePill on={tab === "server"} onClick={() => setTab("server")}>
            Server log · {data.lines.length}
          </ChoicePill>
        </div>
        <span className="spacer" />
        {tab === "errors" && groups.length > 0 && (
          <ConfirmButton
            label="Clear all"
            question="Delete every error group? Their cards stay."
            onConfirm={() => act("DELETE", "/api/errors")}
          />
        )}
      </div>
      {fail && <FieldError>{fail}</FieldError>}

      {tab === "server" ? (
        <ServerLines lines={data.lines} />
      ) : groups.length === 0 ? (
        <Empty card>
          No errors logged. Failed updates, worker errors, HTTP 500s, panics and
          web app crashes show up here.
        </Empty>
      ) : (
        <>
          <div className="logs-filter">
            <Input
              placeholder="Search message and detail"
              value={q}
              onChange={(e) => setQ(e.target.value)}
            />
            <div className="choice">
              {sources.map((s) => (
                <ChoicePill
                  key={s}
                  on={s === source}
                  onClick={() => setSource(s)}
                >
                  {s}
                </ChoicePill>
              ))}
            </div>
          </div>
          {shown.map((g) => (
            <Group key={g.id} g={g} initiallyOpen={g.id === open} act={act} />
          ))}
        </>
      )}
    </>
  );
}

function Group({
  g,
  initiallyOpen,
  act,
}: {
  g: ErrorGroup;
  initiallyOpen: boolean;
  act: (method: string, url: string, body?: unknown) => Promise<void>;
}) {
  const [open, setOpen] = useState(initiallyOpen);
  const id = encodeURIComponent(g.id);
  const c = g.cardState;
  const cardOpen = c && c.column !== "done";
  return (
    <Card
      className={`log-group ${g.muted ? "muted-group" : ""}`}
      id={`log-${g.id}`}
    >
      <button
        className="log-head"
        onClick={() => setOpen(!open)}
        aria-expanded={open}
      >
        <Pill
          tone={
            g.source === "web" ? "info" : g.source === "update" ? "warn" : "bad"
          }
          compact
        >
          {g.source}
        </Pill>
        <span className="log-msg">{g.message}</span>
        <span className="muted small log-meta">
          ×{g.count} · {ago(g.lastAt)}
        </span>
      </button>
      <div className="log-row">
        {c ? (
          <a
            href={`#/p/${encodeURIComponent(c.project)}/t/${encodeURIComponent(g.card!)}`}
          >
            #{c.number} {c.title}
          </a>
        ) : g.card ? (
          <span className="muted small">card deleted</span>
        ) : (
          <span className="muted small">no card</span>
        )}
        {c && (
          <Pill
            tone={
              c.column === "done"
                ? "ok"
                : c.column === "failed"
                  ? "bad"
                  : "neutral"
            }
            compact
          >
            {c.column}
          </Pill>
        )}
        {g.muted && (
          <Pill tone="ghost" compact>
            muted
          </Pill>
        )}
        <span className="spacer" />
        {!cardOpen && (
          <Button onClick={() => act("POST", `/api/errors/${id}/file`)}>
            {g.card ? "File again" : "File card"}
          </Button>
        )}
        <Button
          onClick={() =>
            act("POST", `/api/errors/${id}/${g.muted ? "unmute" : "mute"}`)
          }
        >
          {g.muted ? "Unmute" : "Mute"}
        </Button>
        <Button onClick={() => act("DELETE", `/api/errors/${id}`)}>
          Delete
        </Button>
      </div>
      {open && (
        <div className="log-detail">
          <p className="muted small">
            First {when(g.firstAt)} · last {when(g.lastAt)} · group{" "}
            <code>{g.id}</code>
          </p>
          {g.detail ? (
            <ErrorBlock boxed>{g.detail}</ErrorBlock>
          ) : (
            <p className="muted small">No detail.</p>
          )}
          <Button
            onClick={() =>
              navigator.clipboard?.writeText(
                `${g.source}: ${g.message}\n\n${g.detail}`,
              )
            }
          >
            Copy
          </Button>
        </div>
      )}
    </Card>
  );
}

function ServerLines({ lines }: { lines: ErrorLog["lines"] }) {
  const [errorsOnly, setErrorsOnly] = useState(false);
  const shown = (errorsOnly ? lines.filter((l) => l.level === "error") : lines)
    .slice()
    .reverse();
  return (
    <Card className="server-lines">
      <div className="choice">
        <ChoicePill on={!errorsOnly} onClick={() => setErrorsOnly(false)}>
          All
        </ChoicePill>
        <ChoicePill on={errorsOnly} onClick={() => setErrorsOnly(true)}>
          Errors
        </ChoicePill>
      </div>
      {shown.length === 0 ? (
        <p className="muted small">Nothing since the server started.</p>
      ) : (
        <pre className="server-log">
          {shown.map((l, i) => (
            <div
              key={i}
              className={l.level === "error" ? "line-error" : undefined}
            >
              <span className="muted">
                {new Date(l.at).toLocaleTimeString()}
              </span>{" "}
              {l.text}
            </div>
          ))}
        </pre>
      )}
    </Card>
  );
}
