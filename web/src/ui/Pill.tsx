import type { HTMLAttributes, ReactNode } from "react";
import { cx } from "./cx";
import { Pulse } from "./Indicator";
import "./Pill.css";

export type Tone = "ok" | "bad" | "info" | "warn" | "accent" | "neutral" | "ghost";

/**
 * A rounded label in a tone: a run's status, a card's column, a mode.
 * `outline` draws the tone's border; `compact` sets the line height to the
 * font's own, for pills that sit in a row of text.
 */
export function Pill({
  tone,
  outline,
  compact,
  pulse,
  className,
  children,
  ...rest
}: HTMLAttributes<HTMLSpanElement> & { tone?: Tone; outline?: boolean; compact?: boolean; pulse?: boolean }) {
  return (
    <span
      className={cx("pill", tone && `pill--${tone}`, outline && "pill--outline", compact && "pill--compact", className)}
      {...rest}
    >
      {pulse && <Pulse current />}
      {children}
    </span>
  );
}

/** A data token in mono: a model name, a tool and its count. */
export function Chip({ size, muted, children }: { size?: "md"; muted?: boolean; children: ReactNode }) {
  return <span className={cx("chip", size && `chip--${size}`, muted && "chip--muted")}>{children}</span>;
}

/** A small square label: a card's project, an agent role. */
export function Tag({
  tone = "accent",
  size,
  sans,
  className,
  children,
}: {
  tone?: "accent" | "neutral";
  size?: "sm";
  sans?: boolean;
  className?: string;
  children: ReactNode;
}) {
  return <span className={cx("tag", `tag--${tone}`, size && `tag--${size}`, sans && "tag--sans", className)}>{children}</span>;
}

/** A count in the sidebar: warm for review, blue and pulsing for running. */
export function Badge({ n, live }: { n: number; live?: boolean }) {
  if (!n) return null;
  return (
    <span className={cx("badge", live && "badge--info")} title={live ? "running" : "in review"}>
      {live && <i className="pulse" />}
      {n}
    </span>
  );
}
