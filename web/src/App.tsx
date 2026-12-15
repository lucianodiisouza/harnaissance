import { useEffect, useRef, useState } from "react";
import { useCallback, type ReactNode } from "react";
import { api, hasCsrf, loadCsrf, usePoll, type Group, type Project, type ServerInfo, type ServerStatus } from "./api";
import { Board } from "./Board";
import { Run } from "./Run";
import { Evals } from "./Evals";
import { Inbox } from "./Inbox";
import { Logs } from "./Logs";
import { ErrorBoundary } from "./ErrorBoundary";
import { Chat } from "./Chat";
import { ConfigPage } from "./Config";
import { AddProject, SettingsDialog } from "./Dialogs";
import { Sidebar } from "./Sidebar";
import { Overview } from "./Overview";
import { Memory } from "./Memory";
import { Switcher, useSwitcherKey } from "./Switcher";
import { Login } from "./Login";
import { Button, Card, Tabs, Toast } from "./ui";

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

/** `#/p/<project>/<view>/<arg>`; `#/` is the All board. A project with no view opens on its overview. */
function parse(hash: string) {
  const parts = hash.replace(/^#\/?/, "").split("/").map(decodeURIComponent);
  if (parts[0] === "inbox") return { project: "all", view: "inbox", arg: undefined };
  if (parts[0] === "logs") return { project: "all", view: "logs", arg: parts[1] || undefined };
  if (parts[0] === "g" && parts[1]) return { project: "all", view: "group", arg: parts[1] };
  if (parts[0] !== "p" || !parts[1]) return { project: "all", view: "board", arg: undefined };
  return { project: parts[1], view: parts[2] || "home", arg: parts.slice(3).join("/") || undefined };
}

export function App() {
  const route = parse(useHash());
  const projects = usePoll<Project[]>("/api/projects", 3000);
  const groups = usePoll<Group[]>("/api/groups", 10000);
  const [dialog, setDialog] = useState<"project" | "settings" | "search" | null>(null);
  const openSwitcher = useCallback(() => setDialog("search"), []);
  useSwitcherKey(openSwitcher);
  const [notice, setNotice] = useState<string | null>(null);
  useEffect(() => {
    if (!notice) return;
    const t = setTimeout(() => setNotice(null), 6000);
    return () => clearTimeout(t);
  }, [notice]);
  const lastReview = useRef<Record<string, number>>({});
  useEffect(() => {
    if (!projects.data) return;
    for (const p of projects.data) {
      const prev = lastReview.current[p.id];
      if (
        prev !== undefined &&
        p.counts.review > prev &&
        typeof Notification !== "undefined" &&
        Notification.permission === "granted" &&
        (document.hidden || !document.hasFocus())
      ) {
        const n = new Notification(`${p.name}: card in Review`, {
          body: "A card is ready for review.",
          tag: `harn-review-${p.id}`,
        });
        n.onclick = () => {
          window.focus();
          go(`#/p/${encodeURIComponent(p.id)}`);
        };
      }
    }
    lastReview.current = Object.fromEntries(projects.data.map((p) => [p.id, p.counts.review]));
  }, [projects.data]);
  const loaded = !!projects.data;
  useEffect(() => {
    if (loaded && !hasCsrf()) loadCsrf().catch(() => {});
  }, [loaded]);
  if (projects.error?.includes("401") && !projects.data) return <Login onDone={projects.reload} />;
  const list = projects.data ?? [];
  const current = list.find((p) => p.id === route.project);
  const base = `#/p/${encodeURIComponent(route.project)}`;
  const group = current?.groupId ? (groups.data ?? []).find((g) => g.id === current.groupId) : undefined;

  return (
    <div className="app">
      <Sidebar
        route={route}
        projects={list}
        groups={groups.data ?? []}
        onGroupsChanged={groups.reload}
        onAddProject={() => setDialog("project")}
        onSettings={() => setDialog("settings")}
        onSearch={openSwitcher}
        onProjectsChanged={projects.reload}
      />

      <main className="main">
        <InsecureBanner />
        <LimitBanner project={route.project} reviewCount={list.reduce((s, p) => s + p.counts.review, 0)} />
        <ReviewOnlyBanner />
        <ErrorBoundary key={route.view + route.project}>
        {projects.error && !projects.data ? (
          <Offline error={projects.error} />
        ) : route.view === "runs" && route.arg ? (
          <Run project={route.project} log={route.arg} />
        ) : route.view === "inbox" ? (
          <>
            <PageHead crumbs={["Overview"]} title="Inbox" />
            <Inbox />
          </>
        ) : route.view === "group" ? (
          (() => {
            const g = (groups.data ?? []).find((x) => x.id === route.arg);
            if (!g) return <p className="muted">{groups.data ? "No such group." : "Loading…"}</p>;
            const members = new Set(g.projects.map((p) => p.id));
            return (
              <>
                <PageHead crumbs={["Groups"]} title={g.name} />
                <Board
                  key={g.id}
                  project="all"
                  group={g}
                  projects={list.filter((p) => members.has(p.id))}
                  onAddProject={() => setDialog("project")}
                  onChange={projects.reload}
                />
              </>
            );
          })()
        ) : route.view === "logs" ? (
          <>
            <PageHead crumbs={["System"]} title="Logs" />
            <Logs open={route.arg} projects={list} />
          </>
        ) : (
          <>
            <PageHead
              crumbs={
                route.project === "all"
                  ? ["Overview"]
                  : [
                      "Projects",
                      ...(group ? [group.name] : []),
                    ]
              }
              title={route.project === "all" ? "All projects" : current?.name ?? route.project}
              avatar={route.project !== "all" ? (current?.name ?? route.project) : undefined}
            >
              {current && <code className="muted">{current.path}</code>}
              {route.project !== "all" && (
                <Tabs
                  variant="pill"
                  value={route.view === "t" ? "board" : route.view}
                  items={[
                    { id: "home", label: "Overview", href: base },
                    { id: "board", label: "Board", href: `${base}/board` },
                    { id: "chat", label: "Chat", href: `${base}/chat` },
                    { id: "config", label: "Config", href: `${base}/config` },
                    { id: "memory", label: "Memory", href: `${base}/memory` },
                    { id: "evals", label: "Evals", href: `${base}/evals` },
                  ]}
                />
              )}
            </PageHead>
            {route.view === "home" ? (
              current ? <Overview project={current} /> : <p className="muted">{projects.data ? "No such project." : "Loading…"}</p>
            ) : route.view === "chat" && route.project !== "all" ? (
              <Chat project={route.project} session={route.arg} />
            ) : route.view === "config" ? (
              <ConfigPage
                project={route.project}
                onRemoved={() => { projects.reload(); go("#/"); }}
              />
            ) : route.view === "memory" && route.project !== "all" ? (
              <Memory project={route.project} />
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
        </ErrorBoundary>
      </main>

      {dialog === "project" && (
        <AddProject
          onClose={() => setDialog(null)}
          onAdded={(p) => {
            setDialog(null);
            projects.reload();
            go(`#/p/${encodeURIComponent(p.id)}/board`);
            const done = [p.wroteToml && "wrote harn.toml", p.indexed && `mapped ${p.indexed.files.toLocaleString()} files`]
              .filter(Boolean)
              .join(" and ");
            setNotice(`Added ${p.name}${done ? `: ${done}` : ""}. Create a card, or ask in Chat.`);
          }}
          onAddedGroup={(ps) => {
            setDialog(null);
            projects.reload();
            if (ps[0]) go(`#/p/${encodeURIComponent(ps[0].id)}`);
            setNotice(`Added ${ps.length} repositories as a group: ${ps.map((p) => p.name).join(", ")}.`);
          }}
        />
      )}
      {notice && (
        <Toast ok onClick={() => setNotice(null)}>
          {notice}
        </Toast>
      )}
      {dialog === "settings" && <SettingsDialog onClose={() => setDialog(null)} />}
      {dialog === "search" && <Switcher projects={list} onClose={() => setDialog(null)} onSettings={() => setDialog("settings")} />}
    </div>
  );
}

/** A page's header: where it sits (crumbs), its title, then whatever follows (path, tabs). */
function PageHead({ crumbs, title, avatar, children }: { crumbs: ReactNode[]; title: string; avatar?: string; children?: ReactNode }) {
  return (
    <header className="page-head">
      <nav className="crumbs" aria-label="Breadcrumb">
        {crumbs.map((c, i) => (
          <span key={i}>{c}</span>
        ))}
      </nav>
      <h1>
        {avatar && (
          <i className="side-avatar head-avatar" aria-hidden>
            {avatar.slice(0, 1).toUpperCase()}
          </i>
        )}
        {title}
      </h1>
      {children}
    </header>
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

/**
 * Shown on every page while this harn runs with `--insecure-no-auth` on a
 * non-loopback bind: there is no login yet, so anyone who can reach the
 * host can run agents with this user's Claude login and git push keys.
 */
function InsecureBanner() {
  const { data } = usePoll<ServerInfo>("/api/server", 10000);
  if (!data?.insecureNoAuth) return null;
  return (
    <div className="limit-banner reached" role="alert">
      <b>No authentication: reachable from the network</b>
      <span className="limit-why">
        Started with --insecure-no-auth on a non-loopback address. Anyone who can reach this host can run agents
        with your Claude login and git push keys. Put it behind an authenticated proxy (Tailscale, Cloudflare
        Access, Caddy with auth) or bind to loopback.
      </span>
    </div>
  );
}

/** Says the worker is in review-only mode, on every page, with the way out. */
function ReviewOnlyBanner() {
  const { data, reload } = usePoll<ServerStatus>("/api/status", 5000);
  const [busy, setBusy] = useState(false);
  if (!data?.reviewOnly) return null;
  const off = async () => {
    setBusy(true);
    try {
      await api("POST", "/api/worker/all");
      reload();
    } finally {
      setBusy(false);
    }
  };
  return (
    <div className="limit-banner near" role="status">
      <b>Review only</b>
      <span>new cards wait in Ready</span>
      <span className="limit-why">
        Only cards sent back from Review (or retried) run. Nothing is planned from Backlog and standing goals don't fire.{" "}
        <Button size="sm" variant="ghost" disabled={busy} onClick={off}>
          Run all cards
        </Button>
      </span>
    </div>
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
function LimitBanner({ reviewCount, project }: { reviewCount: number; project: string }) {
  const { data } = usePoll<ServerStatus>("/api/status", 10000);
  const hold = data?.hold?.kind === "usage_limit" ? data.hold : null;
  const affected = data?.finishMode?.projects ?? [];
  const finishMode = data?.finishMode && (project === "all" || affected.some((p) => p.id === project)) ? data.finishMode : null;
  const finishNames = project === "all" ? affected.map((p) => p.name).join(", ") : "";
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
        <b>Finish mode{finishNames ? `: ${finishNames}` : ""}</b>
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
