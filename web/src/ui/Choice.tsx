import type { ButtonHTMLAttributes } from "react";
import { Button } from "@/components/ui/button";
import { cx } from "./cx";
import "./Choice.css";

/** A row of selectable pills; the selected one's hint shows underneath. Use it instead of a select. */
export function Choice<T extends string>({
  label,
  options,
  value,
  onChange,
}: {
  label: string;
  options: { value: T; label: string; hint?: string }[];
  value: T;
  onChange: (v: T) => void;
}) {
  const hint = options.find((o) => o.value === value)?.hint;
  return (
    <div className="field">
      <span className="field-label">{label}</span>
      <div className="choice" role="radiogroup" aria-label={label}>
        {options.map((o) => (
          <ChoicePill key={o.value} role="radio" aria-checked={o.value === value} on={o.value === value} onClick={() => onChange(o.value)}>
            {o.label}
          </ChoicePill>
        ))}
      </div>
      {hint && <span className="field-hint">{hint}</span>}
    </div>
  );
}

/** One pill of a Choice, also usable alone (suggested prompts). */
export function ChoicePill({ on, className, ...rest }: ButtonHTMLAttributes<HTMLButtonElement> & { on?: boolean }) {
  return <Button className={cx("choice-item", on && "on", className)} {...rest} />;
}
