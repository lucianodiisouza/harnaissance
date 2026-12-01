import type { ReactNode } from "react";
import { cx } from "./cx";
import "./CodeBlock.css";

/** A block of source to read or copy: TOML, a command. */
export function CodeBlock({ className, children }: { className?: string; children: ReactNode }) {
  return <pre className={cx("code-block", className)}>{children}</pre>;
}

/** Errors in red mono. Bare under a check's line, or `boxed` on its own. */
export function ErrorBlock({ boxed, className, children }: { boxed?: boolean; className?: string; children: ReactNode }) {
  return <pre className={cx("errors", boxed && "errors--boxed", className)}>{children}</pre>;
}
