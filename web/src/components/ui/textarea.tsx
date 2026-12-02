import * as React from "react";
import { cn } from "@/lib/utils";
import { inputClass } from "./input";

const Textarea = React.forwardRef<HTMLTextAreaElement, React.ComponentProps<"textarea">>(function Textarea(
  { className, ...props },
  ref,
) {
  return <textarea ref={ref} data-slot="textarea" className={cn(inputClass, "resize-y", className)} {...props} />;
});

export { Textarea };
