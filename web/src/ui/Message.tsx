import { forwardRef, type HTMLAttributes, type ReactNode } from "react";
import { cx } from "./cx";
import { LinkRow } from "./List";
import "./Message.css";

/** Who wrote a message; sets the dot, the name's color and the bubble's tint. */
export type Who = "you" | "planner" | "reviewer" | "harn" | "agent";

export const who = (author: string): Who =>
  author === "you" || author === "planner" || author === "reviewer" || author === "harn" ? author : "agent";

/** A scrolling column of messages. */
export const Thread = forwardRef<HTMLDivElement, HTMLAttributes<HTMLDivElement>>(function Thread({ className, ...rest }, ref) {
  return <div ref={ref} className={cx("thread", className)} {...rest} />;
});

/** A message: a head (unless it follows one by the same author), then its bubble. Yours sit on the right. */
export function Message({ mine, grouped, children }: { mine?: boolean; grouped?: boolean; children: ReactNode }) {
  return <div className={cx("msg", mine && "mine", grouped && "grouped")}>{children}</div>;
}

/** Who wrote it, then whatever follows: a kind, a time, a link to the run. */
export function MessageHead({ who: w, name, children }: { who: Who; name: string; children?: ReactNode }) {
  return (
    <div className="msg-head">
      {w !== "you" && <i className={`av ${w}`} />}
      <b className={w}>{name}</b>
      {children}
    </div>
  );
}

/** A small muted word in a message head: "spec", "review", "working". */
export const Kind = ({ children }: { children: ReactNode }) => <span className="msg-kind">{children}</span>;

/** The message itself. `working` shows typing dots and a line; `streaming` ends it in a caret. */
export function Bubble({
  who: w,
  working,
  streaming,
  className,
  children,
}: {
  who: Who;
  working?: boolean;
  streaming?: boolean;
  className?: string;
  children: ReactNode;
}) {
  return <div className={cx("bubble", w, working && "working", streaming && "streaming", className)}>{children}</div>;
}

/** Three dots while someone works. */
export function Typing() {
  return (
    <span className="typing" aria-hidden>
      <i />
      <i />
      <i />
    </span>
  );
}

/** A review's outcome. */
export function Verdict({ verdict, round }: { verdict: string; round?: number }) {
  return (
    <span className={`verdict ${verdict}`}>
      {verdict === "approve" ? "Approved" : verdict === "changes" ? "Changes requested" : "No verdict"}
      {round ? <span className="verdict-round"> · round {round}</span> : null}
    </span>
  );
}

/** A reviewer's points. */
export function Comments({ items }: { items: string[] }) {
  return (
    <ul className="comments">
      {items.map((c, i) => (
        <li key={i}>{c}</li>
      ))}
    </ul>
  );
}

/** A centered line from harn; red for an error. */
export function SystemNote({ error, time, children }: { error?: boolean; time: ReactNode; children: ReactNode }) {
  return (
    <div className={cx("sys", error ? "error" : "status")}>
      <span>{children}</span>
      <time>{time}</time>
    </div>
  );
}

/** What harn did on the board: one line per action, then links to the cards. */
export function BoardActions({
  time,
  lines,
  cards,
}: {
  time: ReactNode;
  lines: string[];
  cards: { title: string; href: string }[];
}) {
  return (
    <div className="acts">
      <div className="acts-head">
        <span>Board</span>
        <time>{time}</time>
      </div>
      {lines.map((line, i) => (
        <div key={i} className={cx("act", line.startsWith("Could not") && "bad")}>
          {line}
        </div>
      ))}
      {cards.length > 0 && (
        <div className="act-cards">
          {cards.map((c) => (
            <LinkRow key={c.href} href={c.href}>
              {c.title}
            </LinkRow>
          ))}
        </div>
      )}
    </div>
  );
}
