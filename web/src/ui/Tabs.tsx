import type { ReactNode } from "react";
import { Tabs as TabsRoot, TabsList, TabsTrigger } from "@/components/ui/tabs";

export type TabItem<T extends string> = { id: T; label: ReactNode; href?: string };

/**
 * One set of tabs (shadcn Tabs). Items with `href` are links (a page's
 * views); the others call `onChange`. `pill` for a page's views, `line` for a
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
  return (
    <TabsRoot value={value} onValueChange={(v) => onChange?.(v as T)} activationMode="manual">
      <TabsList variant={variant} aria-label={label} className={className}>
        {items.map((x) =>
          x.href ? (
            <TabsTrigger key={x.id} value={x.id} variant={variant} asChild>
              <a href={x.href}>{x.label}</a>
            </TabsTrigger>
          ) : (
            <TabsTrigger
              key={x.id}
              value={x.id}
              variant={variant}
              // Radix switches on mousedown and focuses the tab from script, which shows a
              // focus ring after a click. Switch on click instead, like a plain button.
              onMouseDown={(e) => e.preventDefault()}
              onClick={() => onChange?.(x.id)}
              ref={
                variant === "chips"
                  ? (el) => {
                      if (el && value === x.id) el.scrollIntoView({ inline: "nearest", block: "nearest" });
                    }
                  : undefined
              }
            >
              {x.label}
            </TabsTrigger>
          ),
        )}
      </TabsList>
    </TabsRoot>
  );
}
