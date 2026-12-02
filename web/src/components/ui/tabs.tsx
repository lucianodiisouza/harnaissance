import * as React from "react";
import { Tabs as TabsPrimitive } from "radix-ui";
import { cva, type VariantProps } from "class-variance-authority";
import { cn } from "@/lib/utils";

/*
 * shadcn's Tabs in three looks. `pill`: a page's views. `line`: a panel's
 * sections. `chips`: a scrolling row (the phone board's columns). The root is
 * `display: contents`, so the list is what sits in the parent's layout.
 */
function Tabs({ className, ...props }: React.ComponentProps<typeof TabsPrimitive.Root>) {
  return <TabsPrimitive.Root data-slot="tabs" className={cn("contents", className)} {...props} />;
}

const listVariants = cva("flex", {
  variants: {
    variant: {
      pill: "gap-0.5 rounded-chip border border-border bg-card p-[3px]",
      line: "gap-0.5",
      chips: "gap-1.5 overflow-x-auto [scrollbar-width:none] [&::-webkit-scrollbar]:hidden",
    },
  },
});

const triggerVariants = cva("", {
  variants: {
    variant: {
      pill: "rounded-chip px-3.5 py-[5px] text-md font-medium text-muted-foreground data-[state=inactive]:hover:text-foreground data-[state=active]:bg-foreground data-[state=active]:text-background",
      line: "min-h-10 cursor-pointer rounded-none border-0 border-b-2 border-transparent bg-transparent px-2.5 pt-2 pb-2.5 font-sans text-md leading-[normal] font-medium text-muted-foreground data-[state=inactive]:hover:border-b-border-strong data-[state=inactive]:hover:text-foreground data-[state=active]:border-b-brand data-[state=active]:text-foreground",
      chips: "inline-flex min-h-9 flex-none cursor-pointer items-center gap-[7px] rounded-chip border border-border bg-card px-3 py-1.5 font-sans text-md leading-[normal] font-medium text-muted-foreground data-[state=inactive]:hover:border-border-strong data-[state=active]:border-foreground data-[state=active]:bg-foreground data-[state=active]:text-background",
    },
  },
});

type Variant = VariantProps<typeof listVariants>["variant"];

function TabsList({ className, variant, ...props }: React.ComponentProps<typeof TabsPrimitive.List> & { variant: Variant }) {
  return <TabsPrimitive.List data-slot="tabs-list" className={cn(listVariants({ variant }), className)} {...props} />;
}

const TabsTrigger = React.forwardRef<
  HTMLButtonElement,
  React.ComponentProps<typeof TabsPrimitive.Trigger> & { variant: Variant }
>(function TabsTrigger({ className, variant, ...props }, ref) {
  return <TabsPrimitive.Trigger ref={ref} data-slot="tabs-trigger" className={cn(triggerVariants({ variant }), className)} {...props} />;
});

const TabsContent = TabsPrimitive.Content;

export { Tabs, TabsContent, TabsList, TabsTrigger };
