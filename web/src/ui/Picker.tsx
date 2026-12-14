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
  searchable,
  searchPlaceholder,
  placeholder,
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
  /** Adds a text box to the menu that narrows long option lists as the user types,
   *  matched against each option's value and (string) label. */
  searchable?: boolean;
  searchPlaceholder?: string;
  /** Shown on the button in place of `value` when nothing matches it (no option selected yet). */
  placeholder?: ReactNode;
}) {
  const [open, setOpen] = useState(false);
  const [query, setQuery] = useState("");
  const current = options.find((o) => o.value === value);
  const q = query.trim().toLowerCase();
  const shown =
    searchable && q
      ? options.filter((o) => `${o.value} ${typeof o.label === "string" ? o.label : ""}`.toLowerCase().includes(q))
      : options;
  return (
    <Popover
      open={open}
      onOpenChange={(o) => {
        setOpen(o);
        if (!o) setQuery("");
      }}
    >
      <PopoverTrigger asChild>
        <Button className={cx("picker", active && "on", className)} aria-label={label}>
          {!bare && <span className="picker-label">{label}</span>}
          <span className="picker-value">{current?.label ?? placeholder ?? value}</span>
          <span className="picker-caret" aria-hidden>
            ▾
          </span>
        </Button>
      </PopoverTrigger>
      <PopoverContent aria-label={label}>
        {searchable && (
          <input
            className="picker-search"
            autoFocus
            value={query}
            onChange={(e) => setQuery(e.target.value)}
            placeholder={searchPlaceholder ?? "Filter…"}
            aria-label={`Filter ${label}`}
          />
        )}
        <div role="listbox" aria-label={label} className="picker-menu">
          {shown.map((o) => (
            <Button
              key={o.value}
              role="option"
              aria-selected={o.value === value}
              className={cx("picker-item", o.value === value && "on")}
              onClick={() => {
                onChange(o.value);
                setOpen(false);
                setQuery("");
              }}
            >
              <span>{o.label}</span>
              {o.hint && <small>{o.hint}</small>}
            </Button>
          ))}
          {searchable && shown.length === 0 && <p className="picker-empty">No matches.</p>}
        </div>
      </PopoverContent>
    </Popover>
  );
}
