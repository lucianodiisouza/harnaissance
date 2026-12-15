// What the board knows about cards beyond their columns: numbers, priority,
// epics, search, and the order the worker takes them in (see board::queue_cmp).
import type { Column, Priority, Task } from "./api";

export const PRIORITIES: { value: Priority; label: string; name: string; hint: string }[] = [
  { value: 0, label: "P0", name: "Urgent", hint: "Taken before anything else." },
  { value: 1, label: "P1", name: "High", hint: "Ahead of the normal work." },
  { value: 2, label: "P2", name: "Normal", hint: "The default." },
  { value: 3, label: "P3", name: "Low", hint: "When nothing else is waiting." },
];

/** `HARN-12` with a prefix, `#12` without. */
export const cardRef = (t: Pick<Task, "number">, prefix?: string) =>
  t.number ? (prefix ? `${prefix}-${t.number}` : `#${t.number}`) : "";

/** The worker's order in Ready, and autopilot's in Backlog: priority, then the board's order, then age. */
export const queueCmp = (a: Task, b: Task) => a.priority - b.priority || a.order - b.order || a.createdAt - b.createdAt;

/** Columns whose order is a queue the worker reads. */
export const QUEUED: Column[] = ["backlog", "ready"];

/** The epic a card sits under, at any depth, or null. */
export function epicOf(t: Task, byId: Map<string, Task>): Task | null {
  const seen = new Set<string>();
  let p = t.parent ? byId.get(t.parent) : undefined;
  while (p && !seen.has(p.id)) {
    if (p.kind === "epic") return p;
    seen.add(p.id);
    p = p.parent ? byId.get(p.parent) : undefined;
  }
  return null;
}

/** Cards below `id`, at any depth. */
export function descendants(all: Task[], id: string): Task[] {
  const out: Task[] = [];
  const frontier = [id];
  while (frontier.length) {
    const p = frontier.pop()!;
    for (const t of all) {
      if (t.parent === p && t.id !== id && !out.includes(t)) {
        out.push(t);
        frontier.push(t.id);
      }
    }
  }
  return out;
}

/** An epic's work: done and total over the cards below it that are not epics. */
export function progress(all: Task[], id: string) {
  const work = descendants(all, id).filter((t) => t.kind !== "epic");
  return { done: work.filter((t) => t.column === "done").length, total: work.length };
}

/**
 * Whether a card matches the search box: every word in the title or body, or a
 * card number as `12`, `#12` or `HARN-12`.
 */
export function matches(t: Task, query: string, prefix: string) {
  const q = query.trim().toLowerCase();
  if (!q) return true;
  const num = q.match(/^(?:#|([a-z][a-z0-9]*)-)?(\d+)$/);
  if (num && (!num[1] || num[1] === prefix.toLowerCase()) && Number(num[2]) === t.number) return true;
  const text = `${t.title}\n${t.body}`.toLowerCase();
  return q.split(/\s+/).every((w) => text.includes(w));
}

/** A link to a card: its number when it has one, which stays the same for good. */
export const cardHref = (t: Task) => `#/p/${encodeURIComponent(t.project)}/t/${t.number || t.id}`;

/** Whether path `a` and `b` are the same file, or one is a parent folder of the other. */
function pathOverlap(a: string, b: string): boolean {
  if (a === b) return true;
  const an = a.endsWith("/") ? a : `${a}/`;
  const bn = b.endsWith("/") ? b : `${b}/`;
  return an.startsWith(bn) || bn.startsWith(an);
}

/** Whether two cards' `touches` name the same file or a parent/child folder of it. Ports `board::touches_overlap`. */
export function touchesOverlap(a: string[], b: string[]): boolean {
  return a.length > 0 && b.length > 0 && a.some((x) => b.some((y) => pathOverlap(x, y)));
}

/** `Waiting for #4: shares a.rs, b.rs` for a Ready card held by a Running one; null otherwise. */
export function waitingText(t: Pick<Task, "waitingOn">, prefix?: string): string | null {
  const w = t.waitingOn;
  if (!w) return null;
  return `Waiting for ${cardRef(w, prefix)}: shares ${w.files.join(", ")}`;
}

/** The card a route argument names: an id, or a number within `project`. */
export function findCard(all: Task[], arg: string | undefined, project: string) {
  if (!arg) return undefined;
  return (
    all.find((t) => t.id === arg) ??
    (/^\d+$/.test(arg) ? all.find((t) => String(t.number) === arg && (project === "all" || t.project === project)) : undefined)
  );
}

/** Mirrors the server's cap on automatic land attempts (rebases and retries). */
export const MAX_LAND_ATTEMPTS = 5;

/** What autopilot's landing is doing on a card: attempts so far and a scheduled retry; null when quiet. */
export function landNote(t: { landAttempts?: number; landRetryAt?: number | null }) {
  const attempts = t.landAttempts ?? 0;
  const retryAt = t.landRetryAt ?? null;
  if (attempts <= 0 && retryAt === null) return null;
  const at = retryAt === null ? null : new Date(retryAt).toLocaleTimeString([], { hour: "2-digit", minute: "2-digit" });
  return {
    attempts,
    retryAt,
    label: attempts > 0 ? `Land attempt ${attempts} of ${MAX_LAND_ATTEMPTS} (rebased or retried)` : null,
    retry: at ? `Landing retry scheduled for ${at}` : null,
  };
}
