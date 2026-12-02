import { forwardRef, type HTMLAttributes, type ReactNode } from "react";
import { Badge as BadgeBase } from "@/components/ui/badge";
import { cn } from "@/lib/utils";
import { Pulse } from "./Indicator";
import { Hint } from "./Hint";

export type Tone = "ok" | "bad" | "info" | "warn" | "accent" | "neutral" | "ghost";

/**
 * A rounded label in a tone: a run's status, a card's column, a mode.
 * `outline` draws the tone's border; `compact` sets the line height to the
 * font's own, for pills that sit in a row of text.
 */
export const Pill = forwardRef<
  HTMLSpanElement,
  HTMLAttributes<HTMLSpanElement> & { tone?: Tone; outline?: boolean; compact?: boolean; pulse?: boolean }
>(function Pill({ tone, outline, compact, pulse, className, children, ...rest }, ref) {
  return (
    <BadgeBase
      ref={ref}
      variant="pill"
      tone={tone ?? "none"}
      className={cn(outline && "border", outline && !tone && "border-transparent", compact && "font-sans leading-[normal]", className)}
      {...rest}
    >
      {pulse && <Pulse current />}
      {children}
    </BadgeBase>
  );
});

/** A data token in mono: a model name, a tool and its count. */
export function Chip({ size, muted, children }: { size?: "md"; muted?: boolean; children: ReactNode }) {
  return (
    <BadgeBase variant="chip" className={cn(size === "md" && "px-2.5 py-[3px]", muted && "text-muted-foreground")}>
      {children}
    </BadgeBase>
  );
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
  return (
    <BadgeBase variant="tag" tone={tone} className={cn(size === "sm" && "px-[7px] py-px", sans && "font-sans", className)}>
      {children}
    </BadgeBase>
  );
}

/** A count in the sidebar: warm for review, blue and pulsing for running. */
export function Badge({ n, live }: { n: number; live?: boolean }) {
  if (!n) return null;
  return (
    <Hint text={live ? "running" : "in review"}>
      <BadgeBase variant="count" className={cn(live && "bg-info-bg text-info")}>
        {live && <i className="pulse pulse--badge" />}
        {n}
      </BadgeBase>
    </Hint>
  );
}
