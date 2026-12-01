import type { MouseEvent, ReactNode } from "react";
import { cx } from "./cx";
import "./BackLink.css";

/** The phone's way back to a list (hidden on wider screens, where the list is beside it). */
export function BackLink({
  href,
  label,
  onClick,
  className,
  children = "‹",
}: {
  href: string;
  label?: string;
  onClick?: (e: MouseEvent<HTMLAnchorElement>) => void;
  className?: string;
  children?: ReactNode;
}) {
  return (
    <a className={cx("back", className)} href={href} aria-label={label} onClick={onClick}>
      {children}
    </a>
  );
}
