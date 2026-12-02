import { useEffect, useState } from "react";
import { usePoll, type Project, type ServerStatus } from "./api";
import { Board } from "./Board";
import { Run } from "./Run";
import { Evals } from "./Evals";
import { Inbox } from "./Inbox";
import { Chat } from "./Chat";
import { ConfigPage } from "./Config";
import { AddProject, SettingsDialog } from "./Dialogs";
import { Badge, Button, Card, Hint, Tabs, Toast } from "./ui";

function useHash() {
  const [hash, setHash] = useState(window.location.hash || "#/");
  useEffect(() => {
    const on = () => setHash(window.location.hash || "#/");
    window.addEventListener("hashchange", on);
    return () => window.removeEventListener("hashchange", on);
  }, []);
  return hash;
}

export const go = (h: string) => (window.location.hash = h);

/** `#/p/<project>/<view>/<arg>`; `#/` is the All board. */
function parse(hash: string) {
  const parts = hash.replace(/^#\/?/, "").split("/").map(decodeURIComponent);
  if (parts[0] === "inbox") return { project: "all", view: "inbox", arg: undefined };
  if (parts[0] !== "p" || !parts[1]) return { project: "all", view: "board", arg: undefined };
  return { project: parts[1], view: parts[2] || "board", arg: parts.slice(3).join("/") || undefined };
}

export function App() {
  const route = parse(useHash());
  const projects = usePoll<Project[]>("/api/projects", 3000);
  const [dialog, setDialog] = useState<"project" | "settings" | null>(null);
  const [notice, setNotice] = useState<string | null>(null);
  useEffect(() => {
    if (!notice) return;
    const t = setTimeout(() => setNotice(null), 6000);
    return () => clearTimeout(t);
  }, [notice]);
  const list = projects.data ?? [];
  const current = list.find((p) => p.id === route.project);
  const base = `#/p/${encodeURIComponent(route.project)}`;

  return (
    <div className="app">
      <aside className="side">
        <a className="brand" href="#/">
          harn<span>aissance</span>
        </a>
        <div className="side-label">Boards</div>
        <a className={`side-item ${route.view === "board" && route.project === "all" ? "on" : ""}`} href="#/">
          <span>All projects</span>
          <Badge n={list.reduce((s, p) => s + p.counts.running, 0)} live />
        </a>
        <a className={`side-item ${route.view === "inbox" ? "on" : ""}`} href="#/inbox">
          <span>Inbox</span>
        </a>
        {list.map((p) => (
          <Hint key={p.id} text={p.path}>
            <a className={`side-item ${route.project === p.id ? "on" : ""}`} href={`#/p/${encodeURIComponent(p.id)}`}>
              <span>{p.name}</span>
              <Badge n={p.counts.running} live />
              <Badge n={p.counts.review} />
            </a>
          </Hint>
        ))}
        <Button className="side-add" onClick={() => setDialog("project")}>
          + Add project
        </Button>
        <div className="side-foot">
          <Button className="side-item" onClick={() => setDialog("settings")}>
            Settings
          </Button>
        </div>
      </aside>

      <main className="main">
        <LimitBanner reviewCount={list.reduce((s, p) => s + p.counts.review, 0)} />
        {projects.error && !projects.data ? (
          <Offline error={projects.error} />
        ) : route.view === "runs" && route.arg ? (
          <Run project={route.project} log={route.arg} />
        ) : route.view === "inbox" ? (
          <>
            <header className="page-head">
              <h1>Inbox</h1>
            </header>
            <Inbox />
          </>
        ) : (
          <>
            <header className="page-head">
              <h1>{route.project === "all" ? "All projects" : current?.name ?? route.project}</h1>
              {current && <code className="muted">{current.path}</code>}
              {route.project !== "all" && (
                <Tabs
                  variant="pill"
                  value={route.view === "t" ? "board" : route.view}
                  items={[
                    { id: "board", label: "Board", href: base },
                    { id: "chat", label: "Chat", href: `${base}/chat` },
                    { id: "config", label: "Config", href: `${base}/config` },
                    { id: "evals", label: "Evals", href: `${base}/evals` },
                  ]}
                />
              )}
            </header>
            {route.view === "chat" && route.project !== "all" ? (
              <Chat project={route.project} session={route.arg} />
            ) : route.view === "config" ? (
              <ConfigPage project={route.project} onRemoved={() => { projects.reload(); go("#/"); }} />
            ) : route.view === "evals" ? (
              <Evals project={route.project} />
            ) : (
              <Board
                project={route.project}
                projects={list}
                openTask={route.view === "t" ? route.arg : undefined}
                onAddProject={() => setDialog("project")}
                onChange={projects.reload}
              />
            )}
          </>
        )}
      </main>

      {dialog === "project" && (
        <AddProject
          onClose={() => setDialog(null)}
          onAdded={(p) => {
            setDialog(null);
            projects.reload();
            go(`#/p/${encodeURIComponent(p.id)}`);
            const done = [p.wroteToml && "wrote harn.toml", p.indexed && `mapped ${p.indexed.files.toLocaleString()} files`]
              .filter(Boolean)
              .join(" and ");
            setNotice(`Added ${p.name}${done ? `: ${done}` : ""}. Create a card, or ask in Chat.`);
          }}
        />
      )}
      {notice && (
        <Toast ok onClick={() => setNotice(null)}>
          {notice}
        </Toast>
      )}
      {dialog === "settings" && <SettingsDialog onClose={() => setDialog(null)} />}
    </div>
  );
}

function Offline({ error }: { error: string }) {
  return (
    <Card as="div" className="offline">
      <h2>harn serve is not reachable</h2>
      <p className="muted">The board needs the harn server running. Start it in the repo you build harn from:</p>
      <pre>cargo run -q -- serve</pre>
      <p className="muted small">{error}</p>
    </Card>
  );
}

const WINDOWS: Record<string, string> = {
  five_hour: "5-hour window",
  seven_day: "weekly limit",
  seven_day_opus: "weekly Opus limit",
  seven_day_sonnet: "weekly Sonnet limit",
};

/**
 * The Claude plan's usage limit, on every page: red once it is reached (the
 * cards wait in Ready until the reset), yellow when the CLI says it is near,
 * blue while finish mode holds new cards back so running work can wrap up.
 * Only what the CLI reports; harn does not estimate usage.
 */
function LimitBanner({ reviewCount }: { reviewCount: number }) {
  const { data } = usePoll<ServerStatus>("/api/status", 10000);
  const hold = data?.hold?.kind === "usage_limit" ? data.hold : null;
  const finishMode = data?.hold?.kind === "finish_mode" ? data.hold : null;
  const limit = data?.limit ?? null;
  const reached = !!hold || limit?.status === "rejected";
  const near = !reached && limit?.status === "allowed_warning";
  const nudge = reviewCount > 0 && (reached || near || !!finishMode) ? (
    <span className="limit-nudge">
      {reviewCount} card{reviewCount === 1 ? "" : "s"} wait for your review — reviewing costs no tokens.
    </span>
  ) : null;
  if (finishMode) {
    const window = limit?.kind ? WINDOWS[limit.kind] ?? limit.kind.replace(/_/g, " ") : null;
    const used = limit?.utilization != null ? `${Math.round(limit.utilization * 100)}%` : null;
    const resets = limit?.resetsAt ?? finishMode.until ?? null;
    return (
      <div className="limit-banner finishing" role="status">
        <b>Finish mode</b>
        <span className="limit-why">
          {used && window ? `Near the ${window} (${used}${resets ? `, resets ${atDay(resets)}` : ""}): ` : ""}
          finishing work in progress, no new cards.
        </span>
        {nudge}
      </div>
    );
  }
  if (!reached && !near) return null;
  const at = (ts: number) => new Date(ts).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
  const resets = limit?.resetsAt ?? hold?.until ?? null;
  const window = limit?.kind ? WINDOWS[limit.kind] ?? limit.kind.replace(/_/g, " ") : null;
  const used = limit?.utilization != null ? `${Math.round(limit.utilization * 100)}% of the ${window ?? "window"} used` : window;
  return (
    <div className={`limit-banner ${reached ? "reached" : "near"}`} role={reached ? "alert" : "status"}>
      <b>{reached ? "Claude usage limit reached" : "Near the Claude usage limit"}</b>
      {resets && <span>resets {at(resets)}</span>}
      {near && used && <span>{used}</span>}
      <span className="limit-why">
        {reached
          ? "Cards wait in Ready and start again on their own after the reset."
          : "Cards keep running; they pause on their own if the limit is reached."}
      </span>
      {nudge}
    </div>
  );
}

/** "Fri 09:00" — day and time, for a reset that may not be today. */
function atDay(ts: number) {
  const d = new Date(ts);
  return `${d.toLocaleDateString([], { weekday: "short" })} ${d.toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" })}`;
}
