import type { Question } from "./api";

/** What was picked and typed for one question. */
export type Answer = { picked: string[]; free: string };

export const ENOUGH = "Enough questions: go ahead with sensible defaults and use placeholders for what is unknown.";

const NONE = "no preference";

/** Reads `meta.questions`, dropping anything malformed; never throws. */
export function parseQuestions(meta: unknown): Question[] {
  const list = (meta as { questions?: unknown } | null | undefined)?.questions;
  if (!Array.isArray(list)) return [];
  const out: Question[] = [];
  for (const q of list) {
    if (!q || typeof q !== "object") continue;
    const r = q as Record<string, unknown>;
    if (typeof r.id !== "string" || typeof r.text !== "string") continue;
    out.push({
      id: r.id,
      text: r.text,
      why: typeof r.why === "string" ? r.why : undefined,
      options: Array.isArray(r.options) ? r.options.filter((o): o is string => typeof o === "string") : [],
      suggested: typeof r.suggested === "string" ? r.suggested : undefined,
      multi: r.multi === true,
      free_text: r.free_text === true,
    });
  }
  return out;
}

/** The answers a question starts with: its suggestion, if any. */
export function initial(q: Question): Answer {
  return { picked: q.suggested ? [q.suggested] : [], free: "" };
}

function line(q: Question, a: Answer): string {
  const free = a.free.trim();
  const parts = free ? [...a.picked, free] : a.picked;
  return `Q: ${q.text}\nA: ${parts.length ? parts.join(", ") : NONE}`;
}

/** One `Q:` / `A:` pair per question, as a single chat message. */
export function formatAnswers(qs: Question[], answers: Record<string, Answer>): string {
  return qs.map((q) => line(q, answers[q.id] ?? { picked: [], free: "" })).join("\n\n");
}

/** The same message, taking each question's suggestion (or "no preference"). */
export function suggestionAnswers(qs: Question[]): string {
  return formatAnswers(qs, Object.fromEntries(qs.map((q) => [q.id, initial(q)])));
}
