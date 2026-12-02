import { useState, type ReactNode } from "react";
import { Popover, PopoverContent, PopoverTrigger } from "@/components/ui/popover";
import { Button } from "@/components/ui/button";
import { cx } from "./cx";
import "./Picker.css";

export type PickerOption<T extends string> = { value: T; label: ReactNode; hint?: string };

/**
 * One value out of a list that may be long (agents, epics, a sort order): a
 * button showing the choice that opens a menu (shadcn Popover). Use `Choice`
 * when the few options should all stay in view.
 */
export function Picker<T extends string>({
  label,
  options,
  value,
  onChange,
  active,
  bare,
  className,
}: {
  /** Shown before the value on the button, and as the menu's name. */
  label: string;
  options: PickerOption<T>[];
  value: T;
  onChange: (v: T) => void;
  /** Marks the button as narrowing something (a filter that is set). */
  active?: boolean;
  /** Leave the label off the button, when a field label already names it. */
  bare?: boolean;
  className?: string;
}) {
  const [open, setOpen] = useState(false);
  const current = options.find((o) => o.value === value);
  return (
    <Popover open={open} onOpenChange={setOpen}>
      <PopoverTrigger asChild>
        <Button className={cx("picker", active && "on", className)} aria-label={label}>
          {!bare && <span className="picker-label">{label}</span>}
          <span className="picker-value">{current?.label ?? value}</span>
          <span className="picker-caret" aria-hidden>
            ▾
          </span>
        </Button>
      </PopoverTrigger>
      <PopoverContent aria-label={label}>
        <div role="listbox" aria-label={label} className="picker-menu">
          {options.map((o) => (
            <Button
              key={o.value}
              role="option"
              aria-selected={o.value === value}
              className={cx("picker-item", o.value === value && "on")}
              onClick={() => {
                onChange(o.value);
                setOpen(false);
              }}
            >
              <span>{o.label}</span>
              {o.hint && <small>{o.hint}</small>}
            </Button>
          ))}
        </div>
      </PopoverContent>
    </Popover>
  );
}
