import * as React from "react";
import { Dialog as DialogPrimitive } from "radix-ui";
import { cn } from "@/lib/utils";

/*
 * shadcn's Dialog, laid out the app's way: the overlay is a scrolling flex
 * layer and the content sits inside it (Radix's "scrollable overlay"), not
 * portalled, so it inherits the app's type like the rest of the page.
 * `side` turns it into a panel from the right edge (shadcn's Sheet).
 */
const Dialog = DialogPrimitive.Root;
const DialogClose = DialogPrimitive.Close;

const DialogTitle = React.forwardRef<HTMLHeadingElement, React.ComponentProps<typeof DialogPrimitive.Title>>(
  function DialogTitle({ className, ...props }, ref) {
    return <DialogPrimitive.Title ref={ref} data-slot="dialog-title" className={cn("m-0 flex-1", className)} {...props} />;
  },
);

function DialogContent({
  className,
  side,
  children,
  ...props
}: React.ComponentProps<typeof DialogPrimitive.Content> & { side?: boolean }) {
  return (
    <DialogPrimitive.Overlay
      data-slot="dialog-overlay"
      className={cn(
        "fixed inset-0 z-(--z-overlay) flex items-start justify-center overflow-y-auto bg-scrim px-4 pt-[10vh] pb-4 animate-fade motion-reduce:animate-none",
        side && "items-stretch justify-end p-0",
      )}
    >
      <DialogPrimitive.Content
        data-slot="dialog-content"
        aria-describedby={undefined}
        // Focus the dialog itself rather than its first button (the ×), unless a field asked for focus.
        onOpenAutoFocus={(e) => {
          e.preventDefault();
          (e.currentTarget as HTMLElement).focus();
        }}
        className={cn(
          side
            ? "flex h-full w-[min(680px,100%)] flex-col border-l border-border bg-card outline-none animate-slide motion-reduce:animate-none phone:w-full phone:border-l-0 phone:animate-rise"
            : "mb-4 w-[min(560px,100%)] rounded-modal border border-border bg-card px-5 pt-[18px] pb-5 outline-none [box-shadow:var(--shadow-modal)]",
          className,
        )}
        {...props}
      >
        {children}
      </DialogPrimitive.Content>
    </DialogPrimitive.Overlay>
  );
}

function DialogHeader({ className, ...props }: React.ComponentProps<"header">) {
  return <header data-slot="dialog-header" className={cn("mb-3.5 flex items-center", className)} {...props} />;
}

export { Dialog, DialogClose, DialogContent, DialogHeader, DialogTitle };
