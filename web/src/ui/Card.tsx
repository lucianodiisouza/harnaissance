import type { HTMLAttributes, ReactNode } from "react";
import { cx } from "./cx";
import "./Card.css";

/** A section of a page on its own surface. Renders a `<section>` unless `as` says otherwise. */
export function Card({
  as: Tag = "section",
  className,
  ...rest
}: HTMLAttributes<HTMLElement> & { as?: "section" | "div" | "p" }) {
  return <Tag className={cx("card", className)} {...rest} />;
}

/** A grid of metrics. */
export function Metrics({ children }: { children: ReactNode }) {
  return <section className="metrics">{children}</section>;
}

/** One number with its label and an optional line under it. */
export function Metric({ label, value, sub }: { label: string; value: string; sub?: string }) {
  return (
    <div className="metric">
      <span>{label}</span>
      <strong>{value}</strong>
      {sub && <small>{sub}</small>}
    </div>
  );
}
