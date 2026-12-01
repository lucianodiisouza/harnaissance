import type { ButtonHTMLAttributes, ReactNode } from "react";
import { cx } from "./cx";
import "./Button.css";

export type ButtonVariant = "default" | "primary" | "ghost" | "danger" | "ghost-danger" | "danger-solid" | "icon";

/**
 * The one button. `type` defaults to "button": pass `type="submit"` for the
 * button that submits a form.
 */
export function Button({
  variant = "default",
  size,
  className,
  type = "button",
  ...rest
}: ButtonHTMLAttributes<HTMLButtonElement> & { variant?: ButtonVariant; size?: "sm" }) {
  const v =
    variant === "ghost-danger"
      ? "btn--ghost btn--danger"
      : variant === "default"
        ? null
        : `btn--${variant}`;
  return <button type={type} className={cx("btn", v, size && `btn--${size}`, className)} {...rest} />;
}

/** The × that closes a modal or a drawer. */
export function CloseButton({ onClick }: { onClick: () => void }) {
  return (
    <Button variant="icon" onClick={onClick} aria-label="Close">
      ×
    </Button>
  );
}

/** A row of buttons: right-aligned, or from the start. */
export function Actions({ start, className, children }: { start?: boolean; className?: string; children: ReactNode }) {
  return <div className={cx("actions", start && "actions--start", className)}>{children}</div>;
}
