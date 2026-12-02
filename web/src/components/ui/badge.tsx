import * as React from "react";
import { cva, type VariantProps } from "class-variance-authority";
import { cn } from "@/lib/utils";

/**
 * A small label. `pill`: a rounded status in a tone. `chip`: a mono data token.
 * `tag`: a small square label. `count`: a number in the sidebar.
 */
const badgeVariants = cva("", {
  variants: {
    variant: {
      pill: "inline-flex items-center gap-1.5 px-2.5 py-0.5 rounded-chip text-xs font-medium whitespace-nowrap",
      chip: "font-mono text-xs font-normal leading-[normal] px-2 py-0.5 rounded-chip bg-border [&_b]:text-brand-fg [&_b]:font-medium [&_b]:ml-1",
      tag: "font-mono text-3xs font-medium leading-[normal] border rounded-xs px-1.5 py-0",
      count: "inline-flex items-center gap-1 font-mono text-3xs font-medium leading-[normal] px-[7px] py-px rounded-chip bg-warn-bg text-warn",
    },
    tone: {
      none: "",
      ok: "text-ok bg-ok-bg border-ok-border",
      bad: "text-bad bg-bad-bg border-bad-border",
      info: "text-info bg-info-bg border-info-border",
      warn: "text-warn bg-warn-bg border-warn-border",
      accent: "text-brand-fg bg-brand-bg border-brand-border",
      neutral: "bg-surface-2 border-border",
      ghost: "text-muted-foreground border-border",
    },
  },
  compoundVariants: [{ variant: "tag", tone: "neutral", className: "text-muted-foreground" }],
  defaultVariants: { variant: "pill", tone: "none" },
});

type BadgeProps = React.ComponentProps<"span"> & VariantProps<typeof badgeVariants>;

const Badge = React.forwardRef<HTMLSpanElement, BadgeProps>(function Badge({ className, variant, tone, ...props }, ref) {
  return <span ref={ref} data-slot="badge" className={cn(badgeVariants({ variant, tone }), className)} {...props} />;
});

export { Badge, badgeVariants, type BadgeProps };
