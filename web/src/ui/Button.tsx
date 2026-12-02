import type { ReactNode } from "react";
import { Button, type ButtonProps } from "@/components/ui/button";
import { cn } from "@/lib/utils";

export { Button };
export type ButtonVariant = NonNullable<ButtonProps["variant"]>;

/** The × that closes a modal or a drawer. */
export function CloseButton({ onClick }: { onClick?: () => void }) {
  return (
    <Button variant="icon" onClick={onClick} aria-label="Close">
      ×
    </Button>
  );
}

/** A row of buttons: right-aligned, or from the start. */
export function Actions({ start, className, children }: { start?: boolean; className?: string; children: ReactNode }) {
  return (
    <div className={cn("actions mt-1 flex flex-wrap items-center justify-end gap-2", start && "justify-start", className)}>
      {children}
    </div>
  );
}
