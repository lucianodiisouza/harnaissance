import { useEffect, useMemo, useRef, useState } from "react";
import { Dialog, DialogContent, DialogTitle } from "@/components/ui/dialog";
import { api, type Group, type Project, type Task } from "./api";
import { cardHref } from "./cards";
import { rank, type SwitchItem } from "./nav";
import { cx } from "./ui";
import "./Switcher.css";

/** Opens on Cmd/Ctrl+K anywhere; `onOpen` is also given to the sidebar's Search button. */
export function useSwitcherKey(onOpen: () => void) {
  useEffect(() => {
    const on = (e: KeyboardEvent) => {
      if ((e.metaKey || e.ctrlKey) && e.key.toLowerCase() === "k") {
        e.preventDefault();
        onOpen();
      }
    };
    window.addEventListener("keydown", on);
    return () => window.removeEventListener("keydown", on);
  }, [onOpen]);
}

const SETTINGS = "#settings";

/** Jump to any page, project, group or card by typing part of its name or number. */
export function Switcher({
  projects,
  onClose,
  onSettings,
}: {
  projects: Project[];
  onClose: () => void;
  onSettings: () => void;
}) {
  const [q, setQ] = useState("");
  const [sel, setSel] = useState(0);
  const [tasks, setTasks] = useState<Task[]>([]);
  const [groups, setGroups] = useState<Group[]>([]);
  const list = useRef<HTMLDivElement>(null);
  useEffect(() => {
    api<Task[]>("GET", "/api/tasks").then(setTasks, () => {});
    api<Group[]>("GET", "/api/groups").then(setGroups, () => {});
  }, []);

  const items = useMemo<SwitchItem[]>(() => {
    const names = Object.fromEntries(projects.map((p) => [p.id, p]));
    const proj = (id: string) => `#/p/${encodeURIComponent(id)}`;
    const out: SwitchItem[] = [
      { kind: "Page", label: "All projects", href: "#/" },
      { kind: "Page", label: "Inbox", href: "#/inbox" },
      { kind: "Page", label: "Logs", href: "#/logs" },
      { kind: "Page", label: "Settings", href: SETTINGS },
    ];
    for (const p of projects) {
      const g = groups.find((g) => g.id === p.groupId);
      out.push({ kind: "Project", label: p.name, hint: g ? `${g.name} · ${p.path}` : p.path, href: proj(p.id) });
    }
    for (const g of groups) {
      const first = g.projects[0];
      if (first) out.push({ kind: "Group", label: g.name, hint: g.projects.map((p) => p.name).join(", "), href: proj(first.id) });
    }
    for (const p of projects) {
      for (const [view, label] of [["board", "Board"], ["chat", "Chat"], ["config", "Config"], ["evals", "Evals"]]) {
        out.push({ kind: "Page", label: `${p.name} / ${label}`, href: `${proj(p.id)}/${view}` });
      }
    }
    const recent = [...tasks].sort((a, b) => (b.updatedAt ?? 0) - (a.updatedAt ?? 0));
    for (const t of recent) {
      const p = names[t.project];
      const num = t.number ? `${p?.prefix ? `${p.prefix}-` : "#"}${t.number} ` : "";
      out.push({ kind: "Card", label: `${num}${t.title}`, hint: `${p?.name ?? t.project} · ${t.column}`, href: cardHref(t) });
    }
    return out;
  }, [projects, groups, tasks]);

  // Empty query: pages and projects only, not every card.
  const shown = q.trim() ? rank(items, q, 40) : items.filter((i) => i.kind !== "Card" && !i.label.includes(" / ")).slice(0, 40);
  useEffect(() => setSel(0), [q]);
  useEffect(() => {
    list.current?.querySelector(".switch-item.on")?.scrollIntoView({ block: "nearest" });
  }, [sel]);

  const open = (it: SwitchItem | undefined) => {
    if (!it) return;
    onClose();
    if (it.href === SETTINGS) onSettings();
    else window.location.hash = it.href;
  };

  return (
    <Dialog open onOpenChange={(o) => !o && onClose()}>
      <DialogContent className="modal switcher">
        <DialogTitle className="sr-only">Search</DialogTitle>
        <input
          className="switch-input"
          autoFocus
          placeholder="Search projects, groups, cards, pages…"
          value={q}
          onChange={(e) => setQ(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "ArrowDown") {
              e.preventDefault();
              setSel((s) => Math.min(s + 1, shown.length - 1));
            } else if (e.key === "ArrowUp") {
              e.preventDefault();
              setSel((s) => Math.max(s - 1, 0));
            } else if (e.key === "Enter") {
              e.preventDefault();
              open(shown[sel]);
            }
          }}
          aria-label="Search"
        />
        <div className="switch-list" ref={list} role="listbox">
          {shown.length === 0 && <p className="switch-empty">Nothing matches “{q}”.</p>}
          {shown.map((it, i) => (
            <button
              key={`${it.kind}${it.href}${it.label}`}
              role="option"
              aria-selected={i === sel}
              className={cx("switch-item", i === sel && "on")}
              onMouseMove={() => setSel(i)}
              onClick={() => open(it)}
            >
              <span className="switch-kind">{it.kind}</span>
              <span className="switch-label">{it.label}</span>
              {it.hint && <small>{it.hint}</small>}
            </button>
          ))}
        </div>
        <p className="switch-help">↑↓ to move · Enter to open · Esc to close</p>
      </DialogContent>
    </Dialog>
  );
}
