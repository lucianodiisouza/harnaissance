import { formatTotal } from "./format";

const got = formatTotal([
  { name: "pen", cents: 250, qty: 2 },
  { name: "ink", cents: 750, qty: 1 },
]);
if (got !== "$12.50") throw new Error("expected $12.50, got " + got);
if (formatTotal([]) !== "$0.00") throw new Error("empty cart should be $0.00");
