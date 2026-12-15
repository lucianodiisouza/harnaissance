import { reduce, Todo } from "./todos";

function same(a: unknown, b: unknown): void {
  if (JSON.stringify(a) !== JSON.stringify(b)) {
    throw new Error(JSON.stringify(a) + " !== " + JSON.stringify(b));
  }
}

let s: Todo[] = [];
s = reduce(s, { type: "add", text: "a" });
s = reduce(s, { type: "add", text: "b" });
same(s.map((t) => t.text), ["a", "b"]);

// toggling flips the flag both ways
s = reduce(s, { type: "toggle", id: 1 });
same(s[0].done, true);
s = reduce(s, { type: "toggle", id: 1 });
same(s[0].done, false);

// removing drops only that todo, and new ids never repeat
s = reduce(s, { type: "remove", id: 1 });
same(s.map((t) => t.id), [2]);
s = reduce(s, { type: "add", text: "c" });
same(new Set(s.map((t) => t.id)).size, 2);
