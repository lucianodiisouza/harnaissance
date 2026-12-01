import type { ReactNode } from "react";
import { cx } from "./cx";
import "./Tabs.css";

export type TabItem<T extends string> = { id: T; label: ReactNode; href?: string };

/**
 * One set of tabs. Items with `href` are links (a page's views); the others
 * are buttons that call `onChange`. `pill` for a page's views, `line` for a
 * panel's sections, `chips` for a scrolling row that keeps the selected one
 * in view.
 */
export function Tabs<T extends string>({
  variant,
  items,
  value,
  onChange,
  label,
  className,
}: {
  variant: "pill" | "line" | "chips";
  items: TabItem<T>[];
  value: T;
  onChange?: (id: T) => void;
  label?: string;
  className?: string;
}) {
  const links = items.some((i) => i.href);
  return (
    <nav className={cx(`tabs-${variant}`, className)} role={links ? undefined : "tablist"} aria-label={label}>
      {items.map((x) =>
        x.href ? (
          <a key={x.id} className={cx("tab", value === x.id && "on")} href={x.href}>
            {x.label}
          </a>
        ) : (
          <button
            key={x.id}
            type="button"
            role="tab"
            aria-selected={value === x.id}
            className={cx("tab", value === x.id && "on")}
            ref={
              variant === "chips"
                ? (el) => {
                    if (el && value === x.id) el.scrollIntoView({ inline: "nearest", block: "nearest" });
                  }
                : undefined
            }
            onClick={() => onChange?.(x.id)}
          >
            {x.label}
          </button>
        ),
      )}
    </nav>
  );
}
