import type { ReactNode } from "react";
import { cx } from "./cx";
import "./Empty.css";

/** One centered muted line where a list would be; `card` puts it on a Card. */
export function Empty({ card, children }: { card?: boolean; children: ReactNode }) {
  return <p className={cx("empty", card && "card")}>{children}</p>;
}

/** A page with nothing on it yet: what it is for, and the button that starts it. */
export function EmptyState({ title, children, action }: { title: string; children: ReactNode; action?: ReactNode }) {
  return (
    <div className="empty-state card">
      <h2>{title}</h2>
      {children}
      {action}
    </div>
  );
}
