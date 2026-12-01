import { Fragment, type ReactNode } from "react";
import "./Markdown.css";

/**
 * The little markdown agents write in chat: paragraphs, bullet and numbered
 * lists, `- [ ]` checklists, headings, fenced code, **bold**, *italic* and `code`. Builds React nodes, never
 * HTML, so nothing in the text can inject markup.
 */
export function Markdown({ text }: { text: string }) {
  const blocks: ReactNode[] = [];
  const lines = text.replace(/\r\n/g, "\n").split("\n");
  let i = 0;
  while (i < lines.length) {
    const line = lines[i];
    if (/^```/.test(line)) {
      const body: string[] = [];
      i++;
      while (i < lines.length && !/^```/.test(lines[i])) body.push(lines[i++]);
      i++;
      blocks.push(<pre key={blocks.length} className="md-code">{body.join("\n")}</pre>);
      continue;
    }
    const bullet = /^\s*[-*•]\s+/;
    const numbered = /^\s*\d+[.)]\s+/;
    const heading = /^#{1,6}\s+(.*)$/.exec(line);
    if (heading) {
      blocks.push(
        <h4 key={blocks.length} className="md-h">
          {inline(heading[1])}
        </h4>,
      );
      i++;
      continue;
    }
    if (bullet.test(line) || numbered.test(line)) {
      const ordered = numbered.test(line);
      const re = ordered ? numbered : bullet;
      const items: string[] = [];
      while (i < lines.length && re.test(lines[i])) {
        let item = lines[i++].replace(re, "");
        // Indented continuation lines belong to the item.
        while (i < lines.length && /^\s{2,}\S/.test(lines[i]) && !bullet.test(lines[i]) && !numbered.test(lines[i])) {
          item += " " + lines[i++].trim();
        }
        items.push(item);
      }
      const List = ordered ? "ol" : "ul";
      blocks.push(
        <List key={blocks.length} className="md-list">
          {items.map((it, k) => {
            const box = /^\[( |x|X)\]\s+/.exec(it);
            if (!box) return <li key={k}>{inline(it)}</li>;
            const done = box[1] !== " ";
            return (
              <li key={k} className={`md-check ${done ? "done" : ""}`}>
                <span className="md-box" aria-label={done ? "done" : "to do"}>
                  {done ? "✓" : ""}
                </span>
                <span>{inline(it.slice(box[0].length))}</span>
              </li>
            );
          })}
        </List>,
      );
      continue;
    }
    if (!line.trim()) {
      i++;
      continue;
    }
    const para: string[] = [];
    while (
      i < lines.length &&
      lines[i].trim() &&
      !/^```/.test(lines[i]) &&
      !/^#{1,6}\s/.test(lines[i]) &&
      !bullet.test(lines[i]) &&
      !numbered.test(lines[i])
    ) {
      para.push(lines[i++]);
    }
    blocks.push(
      <p key={blocks.length}>
        {para.map((l, k) => (
          <Fragment key={k}>
            {k > 0 && <br />}
            {inline(l)}
          </Fragment>
        ))}
      </p>,
    );
  }
  return <div className="md">{blocks}</div>;
}

function inline(text: string): ReactNode[] {
  const out: ReactNode[] = [];
  const re = /(`[^`]+`|\*\*[^*]+\*\*|\*[^*\s][^*]*\*)/g;
  let last = 0;
  for (const m of text.matchAll(re)) {
    if (m.index! > last) out.push(text.slice(last, m.index));
    const t = m[0];
    if (t.startsWith("`")) out.push(<code key={out.length}>{t.slice(1, -1)}</code>);
    else if (t.startsWith("**")) out.push(<strong key={out.length}>{t.slice(2, -2)}</strong>);
    else out.push(<em key={out.length}>{t.slice(1, -1)}</em>);
    last = m.index! + t.length;
  }
  if (last < text.length) out.push(text.slice(last));
  return out;
}
