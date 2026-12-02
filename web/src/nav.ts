/** Pure helpers behind the sidebar and the quick switcher. No React, so they run under plain Node. */

export type NavProject = { id: string; name: string; groupId?: string | null };
export type NavGroup = { id: string; name: string };
export type NavPrefs = { pinned: string[]; archived: string[]; order: string[]; collapsed: string[] };

export type Section<P> = { id: string; label: string; kind: "pinned" | "group" | "projects"; projects: P[] };

/** Dragged order first, then the rest by name. */
export function sortProjects<P extends NavProject>(list: P[], order: string[]): P[] {
  const pos = new Map(order.map((id, i) => [id, i]));
  return [...list].sort((a, b) => {
    const pa = pos.get(a.id) ?? Infinity;
    const pb = pos.get(b.id) ?? Infinity;
    if (pa !== pb) return pa - pb;
    return a.name.localeCompare(b.name);
  });
}

/**
 * The sidebar's sections: Pinned (in pin order), one per group (with its
 * members), then Projects without a group. Archived projects are left out
 * and returned apart.
 */
export function sections<P extends NavProject>(
  projects: P[],
  groups: NavGroup[],
  prefs: NavPrefs,
): { sections: Section<P>[]; archived: P[] } {
  const archived = new Set(prefs.archived);
  const pinned = new Set(prefs.pinned);
  const live = projects.filter((p) => !archived.has(p.id));
  const out: Section<P>[] = [];
  const pins = prefs.pinned.map((id) => live.find((p) => p.id === id)).filter((p): p is P => !!p);
  if (pins.length) out.push({ id: "pinned", label: "Pinned", kind: "pinned", projects: pins });
  const rest = sortProjects(
    live.filter((p) => !pinned.has(p.id)),
    prefs.order,
  );
  const known = new Set(groups.map((g) => g.id));
  for (const g of [...groups].sort((a, b) => a.name.localeCompare(b.name))) {
    out.push({ id: g.id, label: g.name, kind: "group", projects: rest.filter((p) => p.groupId === g.id) });
  }
  const loose = rest.filter((p) => !p.groupId || !known.has(p.groupId));
  out.push({ id: "projects", label: "Projects", kind: "projects", projects: loose });
  return { sections: out, archived: sortProjects(projects.filter((p) => archived.has(p.id)), prefs.order) };
}

/** Moves `id` to just before `before` (or to the end) within `visible`, returning the new full order. */
export function reorder(visible: string[], id: string, before: string | null): string[] {
  const without = visible.filter((x) => x !== id);
  const at = before === null ? without.length : without.indexOf(before);
  without.splice(at < 0 ? without.length : at, 0, id);
  return without;
}

/**
 * How well `query` matches `text`, higher is better, 0 for no match: whole
 * prefix, word prefix, substring, then letters in order (fuzzy).
 */
export function score(text: string, query: string): number {
  const t = text.toLowerCase();
  const q = query.trim().toLowerCase();
  if (!q) return 1;
  if (t === q) return 100;
  if (t.startsWith(q)) return 80;
  if (t.split(/[\s/#:_-]+/).some((w) => w.startsWith(q))) return 60;
  if (t.includes(q)) return 40;
  let i = 0;
  for (const c of t) if (c === q[i]) i++;
  return i === q.length ? 10 + Math.max(0, 20 - (t.length - q.length)) / 2 : 0;
}

export type SwitchItem = { kind: string; label: string; hint?: string; href: string };

/** The items matching `query`, best first; ties keep their given order. At most `limit`. */
export function rank(items: SwitchItem[], query: string, limit = 30): SwitchItem[] {
  return items
    .map((it, i) => {
      // The hint (a path, a project) only counts on a real substring match, not letters scattered in a path.
      const h = score(it.hint ?? "", query);
      return { it, i, s: Math.max(score(it.label, query), h >= 40 ? h * 0.5 : 0) };
    })
    .filter((x) => x.s > 0)
    .sort((a, b) => b.s - a.s || a.i - b.i)
    .slice(0, limit)
    .map((x) => x.it);
}
