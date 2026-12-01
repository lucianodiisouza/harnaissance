import { forwardRef, type FormHTMLAttributes, type InputHTMLAttributes, type ReactNode, type TextareaHTMLAttributes } from "react";
import { cx } from "./cx";
import "./Field.css";

/** Fields stacked with even gaps. A `<form>`, or a `<section>` when nothing submits. */
export function Form({ as: Tag = "form", className, ...rest }: FormHTMLAttributes<HTMLElement> & { as?: "form" | "section" }) {
  return <Tag className={cx("form", className)} {...rest} />;
}

/** A thin line between groups of fields. */
export const FormSep = () => <div className="form-sep" />;

/**
 * A label over its control. `optional` adds "· …" after the label in a lighter
 * weight. A `<label>` wraps the control; with `as="div"` the label is a caption
 * (for a group of pills or a read-only block).
 */
export function Field({
  label,
  optional,
  hint,
  error,
  as = "label",
  children,
}: {
  label: ReactNode;
  optional?: string;
  hint?: ReactNode;
  error?: string | null;
  as?: "label" | "div";
  children: ReactNode;
}) {
  // One text node each ("label ", "· optional"), as the markup was before: split nodes shape a hair differently.
  const head = optional ? (
    <>
      {typeof label === "string" ? `${label} ` : <>{label} </>}
      <span className="field-opt">{`· ${optional}`}</span>
    </>
  ) : (
    label
  );
  const body = (
    <>
      {children}
      {hint && <span className="field-hint">{hint}</span>}
      {error && <FieldError>{error}</FieldError>}
    </>
  );
  if (as === "div") {
    return (
      <div className="field">
        <span className="field-label">{head}</span>
        {body}
      </div>
    );
  }
  return (
    <label className="field">
      {optional ? <span>{head}</span> : label}
      {body}
    </label>
  );
}

/** An error under a form, or inline in a row of buttons. */
export function FieldError({ as: Tag = "p", children }: { as?: "p" | "span"; children: ReactNode }) {
  return <Tag className="field-error">{children}</Tag>;
}

export const Input = forwardRef<HTMLInputElement, InputHTMLAttributes<HTMLInputElement>>(function Input(
  { className, ...rest },
  ref,
) {
  return <input ref={ref} className={cx("input", className)} {...rest} />;
});

/** `code` sets it in mono for TOML and other source. */
export function Textarea({ code, className, ...rest }: TextareaHTMLAttributes<HTMLTextAreaElement> & { code?: boolean }) {
  return <textarea className={cx("input", code && "input--code", className)} {...rest} />;
}

/** A number with its unit: `$` before it, or a unit like `min` after it. */
export function MoneyInput({
  prefix,
  unit,
  ...rest
}: Omit<InputHTMLAttributes<HTMLInputElement>, "type" | "prefix"> & { prefix?: string; unit?: string }) {
  return (
    <div className={cx("money", unit && "money--after")}>
      {prefix && <span>{prefix}</span>}
      <input type="number" className="input" {...rest} />
      {unit && <span>{unit}</span>}
    </div>
  );
}
