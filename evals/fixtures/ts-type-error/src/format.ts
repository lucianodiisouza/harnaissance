import { Item, totalCents } from "./cart";

// Formats the cart total as dollars, for example "$12.50".
export function formatTotal(items: Item[]): string {
  const dollars: number = (totalCents(items) / 100).toFixed(2);
  return "$" + dollars;
}
