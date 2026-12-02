import { clsx, type ClassValue } from "clsx";
import { extendTailwindMerge } from "tailwind-merge";

// Our type scale has names tailwind-merge does not know ("body"); without this it
// would read `text-body` as a colour and drop it next to `text-foreground`.
const twMerge = extendTailwindMerge({
  extend: { theme: { text: ["3xs", "2xs", "md", "body"] } },
});

/** Joins class names, the later Tailwind utility winning over an earlier one of the same kind. */
export function cn(...inputs: ClassValue[]) {
  return twMerge(clsx(inputs));
}
