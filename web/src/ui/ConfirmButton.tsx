import { useState } from "react";
import { Button } from "./Button";
import "./ConfirmButton.css";

/** A destructive button that asks inline instead of a browser dialog. */
export function ConfirmButton({
  label,
  question,
  onConfirm,
  disabled,
}: {
  label: string;
  question: string;
  onConfirm: () => void;
  disabled?: boolean;
}) {
  const [asking, setAsking] = useState(false);
  if (!asking) {
    return (
      <Button variant="ghost-danger" disabled={disabled} onClick={() => setAsking(true)}>
        {label}
      </Button>
    );
  }
  return (
    <span className="confirm">
      <span className="confirm-q">{question}</span>
      <Button variant="ghost" onClick={() => setAsking(false)}>
        Cancel
      </Button>
      <Button
        variant="danger-solid"
        disabled={disabled}
        onClick={() => {
          setAsking(false);
          onConfirm();
        }}
      >
        {label}
      </Button>
    </span>
  );
}
