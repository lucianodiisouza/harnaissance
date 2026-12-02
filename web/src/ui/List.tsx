import { forwardRef, type ButtonHTMLAttributes, type HTMLAttributes, type ReactNode } from "react";
import { Button } from "@/components/ui/button";
import { cx } from "./cx";
import "./List.css";

/**
 * A bordered box of rows. `menu`: a scrolling list of Rows to pick from.
 * `divided`: plain items between hairlines (a `<ul>`).
 */
export const List = forwardRef<HTMLDivElement, HTMLAttributes<HTMLElement> & { variant: "menu" | "divided" }>(function List(
  { variant, className, ...rest },
  ref,
) {
  const c = cx("list", `list--${variant}`, className);
  if (variant === "divided") return <ul className={c} {...rest} />;
  return <div ref={ref} className={c} {...rest} />;
});

/** The line a List shows when it has nothing. */
export const ListEmpty = ({ children }: { children: ReactNode }) => <p className="list-empty">{children}</p>;

/** One pickable line: an icon, a title (and a line under it), then whatever goes at the end. */
export function Row({
  icon,
  title,
  sub,
  selected,
  children,
  className,
  ...rest
}: Omit<ButtonHTMLAttributes<HTMLButtonElement>, "title"> & { icon: ReactNode; title: ReactNode; sub?: ReactNode; selected?: boolean }) {
  return (
    <Button className={cx("row", selected && "sel", className)} {...rest}>
      <span className="row-icon" aria-hidden>
        {icon}
      </span>
      {sub ? (
        <span className="row-main">
          <span className="row-title">{title}</span>
          <code className="row-sub">{sub}</code>
        </span>
      ) : (
        <span className="row-title">{title}</span>
      )}
      {children}
    </Button>
  );
}

/** A link to another card: its title, then an arrow. */
export function LinkRow({ href, children, className }: { href: string; children: ReactNode; className?: string }) {
  return (
    <a className={cx("link-row", className)} href={href}>
      <span>{children}</span>
      <span className="arrow">→</span>
    </a>
  );
}
