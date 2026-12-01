import { useEffect, useMemo, useRef, useState, type DragEvent, type KeyboardEvent } from "react";
import { api } from "./api";
import { ago } from "./format";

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
}: {
  busy: boolean;
  error: string | null;
  onPick: (path: string) => void;
  onOpen: (projectId: string) => void;
  onCancel: () => void;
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
    listRef.current?.querySelector(".pick-row.sel")?.scrollIntoView({ block: "nearest" });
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
            <button type="button" className="ghost small-btn" disabled={!browse.parent} onClick={() => open(browse.parent!)}>
              ↑ Up
            </button>
            <code title={browse.path}>{tilde(browse.path, home)}</code>
            {browse.isRepo && (
              <button type="button" className="primary small-btn" disabled={busy} onClick={() => onPick(browse.path)}>
                Use this one
              </button>
            )}
          </div>
          <div className="pick-list" ref={listRef}>
            {browse.dirs.map((d) => (
              <button
                type="button"
                key={d.path}
                className="pick-row"
                onClick={() => (d.isRepo ? onPick(d.path) : open(d.path))}
                disabled={busy}
              >
                <span className="pick-icon" aria-hidden>
                  {d.isRepo ? "◆" : "▸"}
                </span>
                <span className="pick-name">{d.name}</span>
                {d.isRepo ? <span className="pick-tag">git</span> : <span className="pick-go">Open</span>}
              </button>
            ))}
            {browse.dirs.length === 0 && <p className="pick-empty">No folders here.</p>}
          </div>
        </>
      ) : (
        <>
          <input
            autoFocus
            className="pick-search"
            value={q}
            onChange={(e) => {
              setQ(e.target.value);
              setDropNote(null);
            }}
            onKeyDown={onKey}
            placeholder="Search your repositories, or paste a path"
            spellCheck={false}
          />
          <div className="pick-list" ref={listRef} role="listbox">
            {pathRow && (
              <button
                type="button"
                className={`pick-row ${sel === 0 ? "sel" : ""}`}
                onMouseEnter={() => setSel(0)}
                onClick={() => choose(0)}
              >
                <span className="pick-icon" aria-hidden>
                  →
                </span>
                <span className="pick-name">
                  Use <code>{q.trim()}</code>
                </span>
              </button>
            )}
            {shown.map((r, i) => {
              const k = i + (pathRow ? 1 : 0);
              return (
                <button
                  type="button"
                  key={r.path}
                  className={`pick-row ${sel === k ? "sel" : ""}`}
                  onMouseEnter={() => setSel(k)}
                  onClick={() => choose(k)}
                  disabled={busy}
                >
                  <span className="pick-icon" aria-hidden>
                    ◆
                  </span>
                  <span className="pick-main">
                    <span className="pick-name">{r.name}</span>
                    <code className="pick-path">{tilde(r.path, home)}</code>
                  </span>
                  {r.addedAs ? (
                    <span className="pick-tag added">Added · open</span>
                  ) : (
                    <span className="pick-when">{r.modified ? ago(r.modified) : ""}</span>
                  )}
                </button>
              );
            })}
            {repos === null && <p className="pick-empty">Looking in your code folders…</p>}
            {repos !== null && rows === 0 && (
              <p className="pick-empty">
                {q.trim() ? `No repository matches "${q.trim()}".` : "No repositories in the usual code folders."} Browse
                folders, or paste a path.
              </p>
            )}
          </div>
        </>
      )}
      {dragging && <div className="pick-drop">Drop the repository's folder</div>}
      {(dropNote || browseErr || error) && <p className="form-err">{dropNote || browseErr || error}</p>}
      <div className="actions">
        {browse ? (
          <button type="button" className="ghost" onClick={() => setBrowse(null)}>
            Back to the list
          </button>
        ) : (
          <button type="button" className="ghost" onClick={() => open()}>
            Browse folders
          </button>
        )}
        <span className="muted small pick-hint">{busy ? "Looking inside…" : "Or drop a folder from the Finder"}</span>
        <span className="spacer" />
        <button type="button" className="ghost" onClick={onCancel}>
          Cancel
        </button>
      </div>
    </div>
  );
}
