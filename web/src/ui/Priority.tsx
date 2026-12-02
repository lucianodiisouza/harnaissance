import { Badge as BadgeBase } from "@/components/ui/badge";
import { cn } from "@/lib/utils";
import { Hint } from "./Hint";

const TONE = ["bad", "warn", "neutral", "ghost"] as const;
const NAME = ["Urgent", "High", "Normal", "Low"];

/** A card's priority, P0 (urgent, red) to P3 (low, quiet). `quiet` hides the default P2. */
export function Priority({ p, quiet, className }: { p: number; quiet?: boolean; className?: string }) {
  if (quiet && p === 2) return null;
  return (
    <Hint text={`${NAME[p] ?? ""} priority`}>
      <BadgeBase variant="tag" tone={TONE[p] ?? "neutral"} className={cn("font-mono", className)}>
        P{p}
      </BadgeBase>
    </Hint>
  );
}
