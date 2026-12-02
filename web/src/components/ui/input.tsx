import * as React from "react";
import { cn } from "@/lib/utils";

const field =
  "w-full font-sans text-body leading-[1.5] text-foreground bg-background border border-input rounded-input px-3 py-[9px] outline-none focus:border-focus focus:[box-shadow:var(--shadow-focus)]";

const Input = React.forwardRef<HTMLInputElement, React.ComponentProps<"input">>(function Input({ className, ...props }, ref) {
  return <input ref={ref} data-slot="input" className={cn(field, className)} {...props} />;
});

export { Input, field as inputClass };
