import { chunk } from "./util";

function same(a: unknown, b: unknown): void {
  if (JSON.stringify(a) !== JSON.stringify(b)) {
    throw new Error(JSON.stringify(a) + " !== " + JSON.stringify(b));
  }
}

same(chunk([1, 2, 3, 4, 5], 2), [[1, 2], [3, 4], [5]]);
same(chunk([] as number[], 3), []);
same(chunk(["a", "b"], 5), [["a", "b"]]);
const src = [1, 2, 3];
chunk(src, 2);
same(src, [1, 2, 3]);
let threw = false;
try {
  chunk([1], 0);
} catch (e) {
  threw = e instanceof RangeError;
}
if (!threw) throw new Error("size 0 must throw a RangeError");
