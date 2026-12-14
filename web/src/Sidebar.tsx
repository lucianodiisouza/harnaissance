import { useEffect, useState, type DragEvent } from "react";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import { api, usePoll, type ErrorLog, type Group, type Project, type SidebarPrefs } from "./api";
import { reorder, sections } from "./nav";
import { Badge, Button, Hint, cx } from "./ui";
import {
  IconArchive,
  IconBoards,
  IconChevron,
  IconDots,
  IconFolder,
  IconInbox,
  IconLogs,
  IconPin,
  IconPlus,
  IconSearch,
  IconSettings,
} from "./icons";
import "./Sidebar.css";

const EMPTY: SidebarPrefs = { pinned: [], archived: [], order: [], collapsed: [] };

export type Route = { project: string; view: string; arg?: string };

/**
 * The app's navigation in three bands that never look alike: overview
 * (All projects, Inbox), the projects (pinned, by group, the rest; each with
 * its avatar), and the system (Logs, Settings) in the footer.
 */
export function Sidebar({
  route,
  projects,
  onAddProject,
  onSettings,
  onSearch,
  onProjectsChanged,
  groups: groupList,
  onGroupsChanged,
}: {
  route: Route;
  projects: Project[];
  groups: Group[];
  onGroupsChanged: () => void;
  onAddProject: () => void;
  onSettings: () => void;
  onSearch: () => void;
  onProjectsChanged: () => void;
}) {
  const [prefs, setPrefs] = useState<SidebarPrefs>(EMPTY);
  const [showArchived, setShowArchived] = useState(false);
  const [dragging, setDragging] = useState<string | null>(null);
  useEffect(() => {
    api<SidebarPrefs>("GET", "/api/sidebar").then(setPrefs, () => {});
  }, []);

  const save = (next: SidebarPrefs) => {
    setPrefs(next);
    api<SidebarPrefs>("PUT", "/api/sidebar", next).then(setPrefs, () => {});
  };
  const toggle = (list: keyof SidebarPrefs, id: string, on: boolean) =>
    save({ ...prefs, [list]: on ? [...prefs[list].filter((x) => x !== id), id] : prefs[list].filter((x) => x !== id) });

  const { sections: secs, archived } = sections(projects, groupList, prefs);
  const visible = secs.filter((s) => s.kind !== "pinned").flatMap((s) => s.projects.map((p) => p.id));

  const drop = (e: DragEvent, before: string | null) => {
    e.preventDefault();
    const id = e.dataTransfer.getData("text/x-harn-project") || dragging;
    setDragging(null);
    if (!id || id === before) return;
    save({ ...prefs, order: reorder(visible, id, before) });
  };

  const moveTo = async (p: Project, groupId: string | null, newName?: string) => {
    if (newName) {
      // A project is in one group at most: leave the old one first.
      if (p.groupId) await api("PATCH", `/api/projects/${encodeURIComponent(p.id)}`, { groupId: "" });
      await api("POST", "/api/groups", { name: newName, projectIds: [p.id] });
    }
    else await api("PATCH", `/api/projects/${encodeURIComponent(p.id)}`, { groupId: groupId ?? "" });
    onGroupsChanged();
    onProjectsChanged();
  };

  const row = (p: Project, opts: { pinned?: boolean; archived?: boolean } = {}) => (
    <ProjectRow
      key={p.id}
      p={p}
      on={route.project === p.id}
      pinned={!!opts.pinned}
      archived={!!opts.archived}
      draggable={!opts.pinned && !opts.archived}
      dragOver={dragging !== null && dragging !== p.id}
      groups={groupList}
      onDragStart={(e) => {
        e.dataTransfer.setData("text/x-harn-project", p.id);
        e.dataTransfer.effectAllowed = "move";
        setDragging(p.id);
      }}
      onDragEnd={() => setDragging(null)}
      onDrop={(e) => drop(e, p.id)}
      onPin={(on) => toggle("pinned", p.id, on)}
      onArchive={(on) =>
        save({
          ...prefs,
          archived: on ? [...prefs.archived, p.id] : prefs.archived.filter((x) => x !== p.id),
          pinned: on ? prefs.pinned.filter((x) => x !== p.id) : prefs.pinned,
        })
      }
      onMove={(gid, name) => moveTo(p, gid, name)}
    />
  );

  const errors = usePoll<ErrorLog>("/api/errors", 15000);
  const day = Date.now() - 86_400_000;
  const unhandled = (errors.data?.groups ?? []).filter(
    (g) => !g.muted && g.lastAt > day && (!g.cardState || g.cardState.column === "done"),
  ).length;

  return (
    <aside className="side">
      <a className="brand" href="#/">
        harn<span>aissance</span>
      </a>
      <button className="side-search" onClick={onSearch}>
        <IconSearch />
        <span>Search</span>
        <kbd>{navigator.platform.includes("Mac") ? "⌘K" : "Ctrl K"}</kbd>
      </button>

      <nav className="side-band" aria-label="Overview">
        <a className={cx("side-item", route.view === "board" && route.project === "all" && "on")} href="#/">
          <IconBoards className="side-icon" />
          <span>All projects</span>
          <Badge n={projects.reduce((s, p) => s + p.counts.running, 0)} live />
        </a>
        <a className={cx("side-item", route.view === "inbox" && "on")} href="#/inbox">
          <IconInbox className="side-icon" />
          <span>Inbox</span>
        </a>
      </nav>

      <nav className="side-band side-projects" aria-label="Projects">
        {secs.filter((s) => s.kind !== "projects" || s.projects.length > 0 || secs.length === 1).map((s) => {
          const collapsed = s.kind === "group" && prefs.collapsed.includes(s.id);
          return (
            <section key={s.id} className="side-section">
              {s.kind === "group" ? (
                <button
                  className="side-section-head side-group-head"
                  aria-expanded={!collapsed}
                  onClick={() => toggle("collapsed", s.id, !collapsed)}
                >
                  <IconChevron className={cx("side-chevron", !collapsed && "open")} />
                  <IconFolder className="side-icon" />
                  <span>{s.label}</span>
                  <small>{s.projects.length}</small>
                </button>
              ) : (
                <div className="side-section-head">
                  {s.kind === "pinned" && <IconPin className="side-icon side-icon--small" />}
                  <span>{s.label}</span>
                </div>
              )}
              {!collapsed && s.kind === "group" && s.projects.length > 0 && (
                <a className={cx("side-item", route.view === "group" && route.arg === s.id && "on")} href={`#/g/${encodeURIComponent(s.id)}`}>
                  <IconBoards className="side-icon" />
                  <span>Combined board</span>
                </a>
              )}
              {!collapsed && (
                <div
                  className={cx("side-rows", s.kind === "group" && "side-rows--group")}
                  onDragOver={(e) => s.kind !== "pinned" && dragging && e.preventDefault()}
                  onDrop={(e) => s.kind !== "pinned" && drop(e, null)}
                >
                  {s.projects.map((p) => row(p, { pinned: s.kind === "pinned" }))}
                  {s.kind === "group" && s.projects.length === 0 && <p className="side-empty">No projects in this group.</p>}
                </div>
              )}
            </section>
          );
        })}
        <button className="side-add" onClick={onAddProject}>
          <IconPlus className="side-icon" />
          <span>Add project</span>
        </button>
        {archived.length > 0 && (
          <>
            <button className="side-archived-toggle" onClick={() => setShowArchived(!showArchived)} aria-expanded={showArchived}>
              <IconArchive className="side-icon side-icon--small" />
              <span>
                {showArchived ? "Hide" : "Show"} archived ({archived.length})
              </span>
            </button>
            {showArchived && <div className="side-rows side-rows--archived">{archived.map((p) => row(p, { archived: true }))}</div>}
          </>
        )}
      </nav>

      <nav className="side-foot" aria-label="System">
        <a className={cx("side-item side-tool", route.view === "logs" && "on")} href="#/logs">
          <IconLogs className="side-icon" />
          <span>Logs</span>
          {unhandled > 0 && (
            <Hint text="errors from the last day without an open card">
              <span className="side-alert">{unhandled}</span>
            </Hint>
          )}
        </a>
        <Button className="side-item side-tool" onClick={onSettings}>
          <IconSettings className="side-icon" />
          <span>Settings</span>
        </Button>
      </nav>
    </aside>
  );
}

function ProjectRow({
  p,
  on,
  pinned,
  archived,
  draggable,
  dragOver,
  groups,
  onDragStart,
  onDragEnd,
  onDrop,
  onPin,
  onArchive,
  onMove,
}: {
  p: Project;
  on: boolean;
  pinned: boolean;
  archived: boolean;
  draggable: boolean;
  dragOver: boolean;
  groups: Group[];
  onDragStart: (e: DragEvent) => void;
  onDragEnd: () => void;
  onDrop: (e: DragEvent) => void;
  onPin: (on: boolean) => void;
  onArchive: (on: boolean) => void;
  onMove: (groupId: string | null, newGroupName?: string) => Promise<void>;
}) {
  const [over, setOver] = useState(false);
  return (
    <div
      className={cx("side-project", over && "drop-before", archived && "is-archived")}
      draggable={draggable}
      onDragStart={onDragStart}
      onDragEnd={onDragEnd}
      onDragOver={(e) => {
        if (!draggable || !dragOver) return;
        e.preventDefault();
        e.stopPropagation();
        setOver(true);
      }}
      onDragLeave={() => setOver(false)}
      onDrop={(e) => {
        setOver(false);
        if (!draggable) return;
        e.stopPropagation();
        onDrop(e);
      }}
    >
      <Hint text={p.path}>
        <a className={cx("side-item", on && "on")} href={`#/p/${encodeURIComponent(p.id)}`}>
          <i className="side-avatar" aria-hidden>
            {p.name.slice(0, 1).toUpperCase()}
          </i>
          <span>{p.name}</span>
          <Badge n={p.counts.running} live />
          <Badge n={p.counts.review} />
        </a>
      </Hint>
      <ProjectMenu p={p} pinned={pinned} archived={archived} groups={groups} onPin={onPin} onArchive={onArchive} onMove={onMove} />
    </div>
  );
}

function ProjectMenu({
  p,
  pinned,
  archived,
  groups,
  onPin,
  onArchive,
  onMove,
}: {
  p: Project;
  pinned: boolean;
  archived: boolean;
  groups: Group[];
  onPin: (on: boolean) => void;
  onArchive: (on: boolean) => void;
  onMove: (groupId: string | null, newGroupName?: string) => Promise<void>;
}) {
  const [open, setOpen] = useState(false);
  const [naming, setNaming] = useState<string | null>(null);
  const [error, setError] = useState<string | null>(null);
  const close = () => {
    setOpen(false);
    setNaming(null);
    setError(null);
  };
  const move = async (gid: string | null, name?: string) => {
    try {
      await onMove(gid, name);
      close();
    } catch (e) {
      setError((e as Error).message);
    }
  };
  return (
    <Popover open={open} onOpenChange={(o) => (o ? setOpen(true) : close())}>
      <PopoverTrigger asChild>
        <button className="side-more" aria-label={`${p.name} options`}>
          <IconDots />
        </button>
      </PopoverTrigger>
      <PopoverContent align="start" side="right" aria-label={`${p.name} options`}>
        <div className="picker-menu side-menu">
          {!archived && (
            <button className="picker-item" onClick={() => { onPin(!pinned); close(); }}>
              {pinned ? "Unpin" : "Pin to top"}
            </button>
          )}
          <button className="picker-item" onClick={() => { onArchive(!archived); close(); }}>
            {archived ? "Unarchive" : "Archive"}
            {!archived && <small>Hides it here; its board and cards stay.</small>}
          </button>
          <div className="side-menu-label">Group</div>
          {groups.map((g) => (
            <button key={g.id} className={cx("picker-item", p.groupId === g.id && "on")} onClick={() => move(g.id)}>
              {g.name}
            </button>
          ))}
          {p.groupId && (
            <button className="picker-item" onClick={() => move(null)}>
              No group
            </button>
          )}
          {naming === null ? (
            <button className="picker-item" onClick={() => setNaming("")}>
              New group…
            </button>
          ) : (
            <form
              className="side-menu-form"
              onSubmit={(e) => {
                e.preventDefault();
                if (naming.trim()) move(null, naming.trim());
              }}
            >
              <input
                className="picker-search"
                autoFocus
                placeholder="Group name"
                value={naming}
                onChange={(e) => setNaming(e.target.value)}
              />
            </form>
          )}
          {error && <p className="picker-empty side-menu-error">{error}</p>}
        </div>
      </PopoverContent>
    </Popover>
  );
}
