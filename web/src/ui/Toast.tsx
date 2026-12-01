import type { ReactNode } from "react";
import { cx } from "./cx";
import "./Toast.css";

/** A short message at the bottom of the screen. `ok` for news (click to dismiss), red otherwise. */
export function Toast({ ok, onClick, children }: { ok?: boolean; onClick?: () => void; children: ReactNode }) {
  return (
    <div className={cx("toast", ok && "toast--ok")} role={ok ? "status" : undefined} onClick={onClick}>
      {children}
    </div>
  );
}
