import type { ReactNode, RefObject } from "react";
import { Button } from "./Button";
import { FieldError, Textarea } from "./Field";
import "./Composer.css";

/**
 * The box at the bottom of a thread. Enter sends, Shift+Enter breaks the
 * line; the box grows up to six lines. The caller owns sending and errors.
 */
export function Composer({
  text,
  setText,
  onSend,
  placeholder,
  hint,
  error,
  send,
  canSend,
  inputRef,
}: {
  text: string;
  setText: (t: string) => void;
  onSend: () => void;
  placeholder: string;
  hint: ReactNode;
  error?: string | null;
  send: string;
  /** Whether the send button is enabled. */
  canSend: boolean;
  inputRef?: RefObject<HTMLTextAreaElement>;
}) {
  return (
    <form
      className="composer"
      onSubmit={(e) => {
        e.preventDefault();
        onSend();
      }}
    >
      <div className="composer-box">
        <Textarea
          ref={inputRef}
          className="composer-input focus:[box-shadow:none]"
          rows={Math.min(6, Math.max(1, text.split("\n").length))}
          value={text}
          placeholder={placeholder}
          onChange={(e) => setText(e.target.value)}
          onKeyDown={(e) => {
            if (e.key === "Enter" && !e.shiftKey && !e.nativeEvent.isComposing) {
              e.preventDefault();
              onSend();
            }
          }}
        />
        <Button type="submit" variant="primary" disabled={!canSend}>
          {send}
        </Button>
      </div>
      <p className="composer-hint">{error ? <FieldError as="span">{error}</FieldError> : hint}</p>
    </form>
  );
}

/** Where the composer was, once nothing more can be said. */
export const ComposerClosed = ({ children }: { children: ReactNode }) => <p className="composer-done">{children}</p>;
