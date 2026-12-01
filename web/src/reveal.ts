import { useEffect, useRef, useState } from "react";

const reduced = () => typeof window !== "undefined" && window.matchMedia?.("(prefers-reduced-motion: reduce)").matches;

/**
 * Text that types itself out: shows `target` from `from` characters on,
 * catching up faster the further behind it is, and stopping at word ends.
 * Follows a target that grows (a reply streaming in); starts over when the
 * target is replaced by something else.
 */
export function useReveal(target: string, from = target.length): string {
  const [n, setN] = useState(() => Math.min(from, target.length));
  const prev = useRef(target);
  useEffect(() => {
    if (!target.startsWith(prev.current.slice(0, n))) setN(0);
    prev.current = target;
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [target]);
  useEffect(() => {
    if (n >= target.length) return;
    if (reduced()) {
      setN(target.length);
      return;
    }
    const id = requestAnimationFrame(() =>
      setN((m) => {
        let next = Math.min(target.length, m + Math.max(3, Math.ceil((target.length - m) / 18)));
        const space = target.slice(next, next + 12).search(/\s/);
        if (space > 0) next += space;
        return Math.min(target.length, next);
      }),
    );
    return () => cancelAnimationFrame(id);
  }, [n, target]);
  return target.slice(0, n);
}
