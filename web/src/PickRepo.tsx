import { useEffect, useMemo, useRef, useState, type DragEvent, type KeyboardEvent } from "react";
import { api } from "./api";
import { ago } from "./format";
import { Actions, Button, FieldError, Hint, Input, List, ListEmpty, Row, Tag } from "./ui";
import "./PickRepo.css";

type Repo = { name: string; path: string; modified: number; addedAs: string | null };
type Listing = { path: string; parent: string | null; isRepo: boolean; dirs: { name: string; path: string; isRepo: boolean }[] };

const looksLikePath = (q: string) => /^(\/|~\/?)/.test(q.trim());

/** `~/…` for paths in the home folder. */
const tilde = (p: string, home: string) => (!home ? p : p === home ? "~" : p.startsWith(home + "/") ? "~" + p.slice(home.length) : p);

/**
 * Pick a repository: the ones found in the usual code folders, searchable,
 * a folder browser for the rest, a typed path, or a folder dropped from the
 * Finder (matched by name, since browsers don't give the dropped path).
 */
export function PickRepo({
  busy,
  error,
  onPick,
  onOpen,
  onCancel,
  onPickGroup,
  onStart,
}: {
  busy: boolean;
  error: string | null;
  onPick: (path: string) => void;
  onOpen: (projectId: string) => void;
  onCancel: () => void;
  /** Registers every repo directly under a non-git folder as a group, in one step. */
  onPickGroup?: (root: string, repos: string[]) => void;
  /** Starts a new project; `parent` is the folder being browsed, if any. */
  onStart?: (parent?: string) => void;
}) {
  const [repos, setRepos] = useState<Repo[] | null>(null);
  const [home, setHome] = useState("");
  const [q, setQ] = useState("");
  const [sel, setSel] = useState(0);
  const [browse, setBrowse] = useState<Listing | null>(null);
  const [browseErr, setBrowseErr] = useState<string | null>(null);
  const [dragging, setDragging] = useState(false);
  const [dropNote, setDropNote] = useState<string | null>(null);
  const listRef = useRef<HTMLDivElement>(null);

  useEffect(() => {
    api<{ home: string; repos: Repo[] }>("GET", "/api/fs/repos").then(
      (r) => {
        setRepos(r.repos);
        setHome(r.home);
      },
      () => setRepos([]),
    );
  }, []);

  const shown = useMemo(() => {
    if (!repos) return [];
    const t = q.trim().toLowerCase();
    if (!t || looksLikePath(t)) return repos;
    return repos
      .filter((r) => r.name.toLowerCase().includes(t) || r.path.toLowerCase().includes(t))
      .sort((a, b) => Number(!a.name.toLowerCase().startsWith(t)) - Number(!b.name.toLowerCase().startsWith(t)));
  }, [repos, q]);
  const pathRow = looksLikePath(q);
  const rows = (pathRow ? 1 : 0) + shown.length;
  useEffect(() => setSel(0), [q]);
  useEffect(() => {
    listRef.current?.querySelector(".row.sel")?.scrollIntoView({ block: "nearest" });
  }, [sel]);

  const choose = (i: number) => {
    if (pathRow && i === 0) return onPick(q.trim());
    const r = shown[i - (pathRow ? 1 : 0)];
    if (!r) return;
    if (r.addedAs) onOpen(r.addedAs);
    else onPick(r.path);
  };
  const onKey = (e: KeyboardEvent) => {
    if (e.key === "ArrowDown") {
      e.preventDefault();
      setSel((s) => Math.min(rows - 1, s + 1));
    } else if (e.key === "ArrowUp") {
      e.preventDefault();
      setSel((s) => Math.max(0, s - 1));
    } else if (e.key === "Enter") {
      e.preventDefault();
      if (rows) choose(sel);
    }
  };

  const open = (path?: string) => {
    setBrowseErr(null);
    api<Listing>("GET", `/api/fs/dirs${path ? `?path=${encodeURIComponent(path)}` : ""}`).then(setBrowse, (e) =>
      setBrowseErr(e.message),
    );
  };

  const onDrop = (e: DragEvent) => {
    e.preventDefault();
    setDragging(false);
    const item = e.dataTransfer.items?.[0];
    const entry = item?.webkitGetAsEntry?.();
    const name = entry?.name ?? e.dataTransfer.files?.[0]?.name;
    if (!name) return;
    if (entry && !entry.isDirectory) {
      setDropNote(`${name} is a file. Drop the repository's folder.`);
      return;
    }
    const matches = (repos ?? []).filter((r) => r.name === name);
    setBrowse(null);
    if (matches.length === 1 && !matches[0].addedAs) {
      setDropNote(null);
      onPick(matches[0].path);
    } else {
      setQ(name);
      setDropNote(
        matches.length === 0
          ? `No repository named ${name} in your code folders. Browse to it, or paste its path.`
          : matches.length > 1
            ? `${matches.length} repositories are named ${name}. Pick one.`
            : null,
      );
    }
  };

  return (
    <div
      className={`pick ${dragging ? "dragging" : ""}`}
      onDragOver={(e) => {
        e.preventDefault();
        setDragging(true);
      }}
      onDragLeave={(e) => e.currentTarget === e.target && setDragging(false)}
      onDrop={onDrop}
    >
      {browse ? (
        <>
          <div className="pick-crumbs">
            <Button variant="ghost" size="sm" disabled={!browse.parent} onClick={() => open(browse.parent!)}>
              ↑ Up
            </Button>
            <Hint text={browse.path}>
              <code>{tilde(browse.path, home)}</code>
            </Hint>
            {browse.isRepo && (
              <Button variant="primary" size="sm" disabled={busy} onClick={() => onPick(browse.path)}>
                Use this one
              </Button>
            )}
            {!browse.isRepo && onStart && (
              <Button variant="ghost" size="sm" disabled={busy} onClick={() => onStart(browse.path)}>
                Start a project here
              </Button>
            )}
            {!browse.isRepo && onPickGroup && browse.dirs.some((d) => d.isRepo) && (
              <Button
                variant="primary"
                size="sm"
                disabled={busy}
                onClick={() => onPickGroup!(browse.path, browse.dirs.filter((d) => d.isRepo).map((d) => d.path))}
              >
                Add as group
              </Button>
            )}
          </div>
          <List variant="menu" className="pick-list" ref={listRef}>
            {browse.dirs.map((d) => (
              <Row
                key={d.path}
                icon={d.isRepo ? "◆" : "▸"}
                title={d.name}
                onClick={() => (d.isRepo ? onPick(d.path) : open(d.path))}
                disabled={busy}
              >
                {d.isRepo ? (
                  <Tag size="sm" className="pick-tag">
                    git
                  </Tag>
                ) : (
                  <span className="pick-go">Open</span>
                )}
              </Row>
            ))}
            {browse.dirs.length === 0 && <ListEmpty>No folders here.</ListEmpty>}
          </List>
        </>
      ) : (
        <>
          <Input
            autoFocus
            value={q}
            onChange={(e) => {
              setQ(e.target.value);
              setDropNote(null);
            }}
            onKeyDown={onKey}
            placeholder="Search your repositories, or paste a path"
            spellCheck={false}
          />
          <List variant="menu" className="pick-list" ref={listRef} role="listbox">
            {onStart && !q.trim() && <Row icon="+" title="New project" sub="Start from scratch in a new folder" onClick={() => onStart()} disabled={busy} />}
            {pathRow && (
              <Row
                icon="→"
                title={
                  <>
                    Use <code>{q.trim()}</code>
                  </>
                }
                selected={sel === 0}
                onMouseEnter={() => setSel(0)}
                onClick={() => choose(0)}
              />
            )}
            {shown.map((r, i) => {
              const k = i + (pathRow ? 1 : 0);
              return (
                <Row
                  key={r.path}
                  icon="◆"
                  title={r.name}
                  sub={tilde(r.path, home)}
                  selected={sel === k}
                  onMouseEnter={() => setSel(k)}
                  onClick={() => choose(k)}
                  disabled={busy}
                >
                  {r.addedAs ? (
                    <Tag tone="neutral" size="sm" sans className="pick-tag">
                      Added · open
                    </Tag>
                  ) : (
                    <span className="pick-when">{r.modified ? ago(r.modified) : ""}</span>
                  )}
                </Row>
              );
            })}
            {repos === null && <ListEmpty>Looking in your code folders…</ListEmpty>}
            {repos !== null && rows === 0 && (
              <ListEmpty>
                {q.trim() ? `No repository matches "${q.trim()}".` : "No repositories in the usual code folders."} Browse
                folders, or paste a path.
              </ListEmpty>
            )}
          </List>
        </>
      )}
      {dragging && <div className="pick-drop">Drop the repository's folder</div>}
      {(dropNote || browseErr || error) && <FieldError>{dropNote || browseErr || error}</FieldError>}
      <Actions>
        {browse ? (
          <Button variant="ghost" onClick={() => setBrowse(null)}>
            Back to the list
          </Button>
        ) : (
          <Button variant="ghost" onClick={() => open()}>
            Browse folders
          </Button>
        )}
        <span className="muted small pick-hint">{busy ? "Looking inside…" : "Or drop a folder from the Finder"}</span>
        <span className="spacer" />
        <Button variant="ghost" onClick={onCancel}>
          Cancel
        </Button>
      </Actions>
    </div>
  );
}
