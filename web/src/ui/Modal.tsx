import { useEffect, type ReactNode } from "react";
import { CloseButton } from "./Button";
import { cx } from "./cx";
import "./Modal.css";

/** Closes on Escape and on a click outside its child. */
function Scrim({ side, onClose, children }: { side?: boolean; onClose: () => void; children: ReactNode }) {
  useEffect(() => {
    const on = (e: KeyboardEvent) => e.key === "Escape" && onClose();
    window.addEventListener("keydown", on);
    return () => window.removeEventListener("keydown", on);
  }, [onClose]);
  return (
    <div className={cx("scrim", side && "scrim--side")} onMouseDown={(e) => e.target === e.currentTarget && onClose()}>
      {children}
    </div>
  );
}

/** A dialog: title, close button, content. `wide` for lists and previews. */
export function Modal({
  title,
  onClose,
  children,
  wide,
}: {
  title: ReactNode;
  onClose: () => void;
  children: ReactNode;
  wide?: boolean;
}) {
  return (
    <Scrim onClose={onClose}>
      <div className={cx("modal", wide && "modal--wide")} role="dialog" aria-modal="true">
        <header>
          <h2>{title}</h2>
          <CloseButton onClick={onClose} />
        </header>
        {children}
      </div>
    </Scrim>
  );
}

/** A panel from the right edge, the whole screen on a phone. The content brings its own header. */
export function Drawer({ onClose, children }: { onClose: () => void; children: ReactNode }) {
  return (
    <Scrim side onClose={onClose}>
      <aside className="drawer" role="dialog" aria-modal="true">
        {children}
      </aside>
    </Scrim>
  );
}
