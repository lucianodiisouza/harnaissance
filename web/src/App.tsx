import { useEffect, useState } from "react";
import { usePoll, type Project } from "./api";
import { Board } from "./Board";
import { Run } from "./Run";
import { Evals } from "./Evals";
import { Chat } from "./Chat";
import { ConfigPage } from "./Config";
import { AddProject, SettingsDialog } from "./Dialogs";
import { Badge, Card, Tabs, Toast } from "./ui";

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
        <a className={`side-item ${route.project === "all" ? "on" : ""}`} href="#/">
          <span>All projects</span>
          <Badge n={list.reduce((s, p) => s + p.counts.running, 0)} live />
        </a>
        {list.map((p) => (
          <a
            key={p.id}
            className={`side-item ${route.project === p.id ? "on" : ""}`}
            href={`#/p/${encodeURIComponent(p.id)}`}
            title={p.path}
          >
            <span>{p.name}</span>
            <Badge n={p.counts.running} live />
            <Badge n={p.counts.review} />
          </a>
        ))}
        <button className="side-add" onClick={() => setDialog("project")}>
          + Add project
        </button>
        <div className="side-foot">
          <button className="side-item" onClick={() => setDialog("settings")}>
            Settings
          </button>
        </div>
      </aside>

      <main className="main">
        {projects.error && !projects.data ? (
          <Offline error={projects.error} />
        ) : route.view === "runs" && route.arg ? (
          <Run project={route.project} log={route.arg} />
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
