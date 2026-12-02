import * as React from "react";
import { Slot } from "radix-ui";
import { cva, type VariantProps } from "class-variance-authority";
import { cn } from "@/lib/utils";

const buttonVariants = cva(
  "font-sans text-base leading-[normal] font-medium text-foreground bg-secondary border border-border rounded-button px-3.5 py-2 cursor-pointer enabled:hover:border-border-strong disabled:opacity-45 disabled:cursor-default",
  {
    variants: {
      variant: {
        default: "",
        primary:
          "bg-primary text-primary-foreground border-primary font-semibold enabled:hover:brightness-106 enabled:hover:border-primary disabled:bg-secondary disabled:text-muted-foreground disabled:border-border disabled:opacity-100",
        ghost: "bg-transparent border-transparent text-muted-foreground enabled:hover:text-foreground enabled:hover:border-border",
        danger: "text-destructive",
        "ghost-danger": "bg-transparent border-transparent text-destructive enabled:hover:text-foreground enabled:hover:border-border",
        "danger-solid": "bg-bad-bg text-destructive border-bad-border enabled:hover:border-destructive",
        icon: "bg-transparent border-0 text-muted-foreground text-5xl leading-none px-2 py-0.5 hover:text-foreground phone:min-w-10 phone:min-h-10",
      },
      size: {
        default: "",
        sm: "min-h-8 px-3 py-1 text-sm flex-none",
      },
    },
    defaultVariants: { variant: "default", size: "default" },
  },
);

type ButtonProps = React.ComponentProps<"button"> & VariantProps<typeof buttonVariants> & { asChild?: boolean };

/** The one button. `type` defaults to "button": pass `type="submit"` for the one that submits a form. */
const Button = React.forwardRef<HTMLButtonElement, ButtonProps>(function Button(
  { className, variant, size, asChild = false, type = "button", ...props },
  ref,
) {
  const Comp = asChild ? Slot.Root : "button";
  return (
    <Comp
      ref={ref}
      data-slot="button"
      type={asChild ? undefined : type}
      className={cn(buttonVariants({ variant, size }), className)}
      {...props}
    />
  );
});

export { Button, buttonVariants, type ButtonProps };
